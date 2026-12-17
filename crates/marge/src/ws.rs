//! The Home Assistant WebSocket API.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::hub::Hub;

pub async fn upgrade(State(hub): State<Arc<Hub>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| async move {
        let _ = session(socket, hub).await;
    })
}

async fn send(socket: &mut WebSocket, v: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(v.to_string().into())).await
}

async fn session(mut socket: WebSocket, hub: Arc<Hub>) -> Result<(), axum::Error> {
    let version = marge_core::HA_VERSION;
    send(&mut socket, json!({"type": "auth_required", "ha_version": version})).await?;
    let authed = match socket.recv().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str::<Value>(&t)
            .ok()
            .is_some_and(|m| m["type"] == "auth" && m["access_token"] == hub.token.as_str()),
        _ => false,
    };
    if !authed {
        send(&mut socket, json!({"type": "auth_invalid", "message": "Invalid access token or password"})).await?;
        return Ok(());
    }
    send(&mut socket, json!({"type": "auth_ok", "ha_version": version})).await?;

    // Subscribed before the first command is read, so no event can fall
    // between a subscribe_events result and the events that follow it.
    let mut bus = hub.subscribe();
    // subscription id -> event type filter (None = every event)
    let mut subs: HashMap<u64, Option<String>> = HashMap::new();

    loop {
        tokio::select! {
            ev = bus.recv() => match ev {
                Ok(ev) => {
                    for (id, filter) in &subs {
                        if filter.as_ref().is_none_or(|f| *f == ev.event_type) {
                            send(&mut socket, json!({"id": id, "type": "event", "event": &*ev})).await?;
                        }
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return Ok(()),
            },
            msg = socket.recv() => {
                let Some(Ok(msg)) = msg else { return Ok(()) };
                let Message::Text(text) = msg else { continue };
                let Ok(cmd) = serde_json::from_str::<Value>(&text) else { continue };
                let Some(id) = cmd["id"].as_u64() else { continue };
                let reply = match cmd["type"].as_str() {
                    Some("subscribe_events") => {
                        subs.insert(id, cmd["event_type"].as_str().map(str::to_string));
                        json!({"id": id, "type": "result", "success": true, "result": null})
                    }
                    Some("get_states") => {
                        json!({"id": id, "type": "result", "success": true, "result": hub.all()})
                    }
                    _ => json!({"id": id, "type": "result", "success": false,
                                "error": {"code": "unknown_command", "message": "Unknown command."}}),
                };
                send(&mut socket, reply).await?;
            }
        }
    }
}

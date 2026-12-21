//! The Home Assistant WebSocket API.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::hub::Hub;
use crate::services::{self, ServiceError};

/// The oracle's limits: 4 MiB a message (aiohttp's default), 64 KiB and
/// ten seconds for the auth message.
const MAX_MESSAGE: usize = 4 << 20;
const MAX_AUTH_MESSAGE: usize = 64 << 10;
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Subscriptions one connection may hold. Each is a copy of every event it
/// matches, so without a bound a client could make one event cost as much
/// as it liked. The oracle has none; real clients hold a handful.
const MAX_SUBSCRIPTIONS: usize = 256;

pub async fn upgrade(State(hub): State<Arc<Hub>>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(MAX_MESSAGE).max_frame_size(MAX_MESSAGE).on_upgrade(move |socket| async move {
        let _ = session(socket, hub).await;
    })
}

async fn send(socket: &mut WebSocket, v: Value) -> Result<(), axum::Error> {
    socket.send(Message::Text(v.to_string().into())).await
}

async fn session(mut socket: WebSocket, hub: Arc<Hub>) -> Result<(), axum::Error> {
    let version = marge_core::HA_VERSION;
    send(&mut socket, json!({"type": "auth_required", "ha_version": version})).await?;
    // As on the oracle, a client that is slow, sends anything but text, or
    // sends too much or not JSON is dropped without an answer.
    let Ok(Some(Ok(Message::Text(text)))) = tokio::time::timeout(AUTH_TIMEOUT, socket.recv()).await else {
        return Ok(());
    };
    if text.len() > MAX_AUTH_MESSAGE {
        return Ok(());
    }
    let Ok(auth) = serde_json::from_str::<Value>(&text) else { return Ok(()) };
    let authed = auth["type"] == "auth" && auth["access_token"].as_str().is_some_and(|t| hub.token_ok(t));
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
                // The client has missed events. Carrying on would leave it
                // with a wrong picture and no way to know, so it is dropped
                // and must reconnect and resync.
                Err(RecvError::Lagged(n)) => {
                    tracing::warn!(behind = n, "websocket client fell behind; disconnecting it");
                    return Ok(());
                }
                Err(RecvError::Closed) => return Ok(()),
            },
            msg = socket.recv() => {
                let Some(Ok(msg)) = msg else { return Ok(()) };
                let Message::Text(text) = msg else { continue };
                let Ok(cmd) = serde_json::from_str::<Value>(&text) else { continue };
                let Some(id) = cmd["id"].as_u64() else { continue };
                let reply = match cmd["type"].as_str() {
                    Some("subscribe_events") => subscribe(&mut subs, id, cmd["event_type"].as_str()),
                    Some("get_states") => {
                        json!({"id": id, "type": "result", "success": true, "result": hub.all()})
                    }
                    Some("call_service") => call_service(&hub, id, &cmd).await,
                    _ => json!({"id": id, "type": "result", "success": false,
                                "error": {"code": "unknown_command", "message": "Unknown command."}}),
                };
                send(&mut socket, reply).await?;
            }
        }
    }
}

/// `subscribe_events`: the reply, and the subscription unless the
/// connection already holds [`MAX_SUBSCRIPTIONS`].
fn subscribe(subs: &mut HashMap<u64, Option<String>>, id: u64, event_type: Option<&str>) -> Value {
    if subs.len() >= MAX_SUBSCRIPTIONS && !subs.contains_key(&id) {
        return json!({"id": id, "type": "result", "success": false, "error": {
            "code": "not_supported",
            "message": format!("Marge allows {MAX_SUBSCRIPTIONS} subscriptions on one connection."),
        }});
    }
    subs.insert(id, event_type.map(str::to_string));
    json!({"id": id, "type": "result", "success": true, "result": null})
}

async fn call_service(hub: &Hub, id: u64, cmd: &Value) -> Value {
    let domain = cmd["domain"].as_str().unwrap_or_default();
    let service = cmd["service"].as_str().unwrap_or_default();
    let mut data = cmd["service_data"].as_object().cloned().unwrap_or_default();
    // `target` is folded into the service data, with a lone entity id as a list.
    if let Some(target) = cmd["target"].as_object() {
        for (k, v) in target {
            let v = if v.is_string() { json!([v]) } else { v.clone() };
            data.insert(k.clone(), v);
        }
    }
    let context = hub.user_context();
    match services::call(hub, domain, service, data, context.clone()).await {
        Ok(_) => json!({"id": id, "type": "result", "success": true, "result": {"context": context}}),
        Err(ServiceError::NotFound) => json!({"id": id, "type": "result", "success": false, "error": {
            "code": "not_found",
            "message": format!("Service {domain}.{service} not found."),
            "translation_domain": "homeassistant",
            "translation_key": "service_not_found",
            "translation_placeholders": {"domain": domain, "service": service},
        }}),
        // Not yet checked against the oracle: no scenario covers this reply.
        Err(ServiceError::NoTarget) => json!({"id": id, "type": "result", "success": false, "error": {
            "code": "invalid_format", "message": "Service call has no target.",
        }}),
        // Checked against the oracle for an unknown key only. Its other
        // validation messages differ in wording.
        Err(ServiceError::Invalid(message)) => json!({"id": id, "type": "result", "success": false, "error": {
            "code": "invalid_format", "message": message,
        }}),
        // Not checked against the oracle, which carries these calls out.
        Err(ServiceError::Unimplemented(what)) => json!({"id": id, "type": "result", "success": false, "error": {
            "code": "not_implemented", "message": format!("Marge does not implement {what} yet."),
        }}),
        // The oracle's code; the message is Marge's own wording.
        Err(ServiceError::Failed(message)) => json!({"id": id, "type": "result", "success": false, "error": {
            "code": "service_validation_error", "message": format!("Validation error: {message}"),
        }}),
        // Not checked against the oracle.
        Err(ServiceError::Internal) => json!({"id": id, "type": "result", "success": false, "error": {
            "code": "unknown_error", "message": "Unknown error",
        }}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_holds_at_most_max_subscriptions() {
        let mut subs = HashMap::new();
        for id in 1..=MAX_SUBSCRIPTIONS as u64 {
            assert_eq!(subscribe(&mut subs, id, None)["success"], true);
        }
        let refused = subscribe(&mut subs, 1000, Some("state_changed"));
        assert_eq!(refused["success"], false);
        assert_eq!(refused["error"]["code"], "not_supported");
        assert_eq!(subs.len(), MAX_SUBSCRIPTIONS);
        assert_eq!(subscribe(&mut subs, 1, Some("x"))["success"], true, "an id already held is replaced");
    }
}

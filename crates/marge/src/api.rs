//! The Home Assistant REST API.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use marge_core::{Event, EventData, SetError};
use serde_json::{Map, Value, json};

use crate::hub::{Change, Hub, SystemClock};
use crate::services::{self, ServiceError};
use crate::ws;

type S = State<Arc<Hub>>;

/// The API, and with `test_clock` the harness's way to move the clock
/// forward: `POST /api/oracle_clock/advance {"seconds": s}`, as the
/// oracle's own test-only integration answers it.
pub fn router(hub: Arc<Hub>, test_clock: Option<Arc<SystemClock>>) -> Router {
    let mut authed = Router::new();
    if let Some(clock) = test_clock {
        let hub = hub.clone();
        authed = authed.route("/api/oracle_clock/advance", post(move |body: Bytes| advance(clock, hub, body)));
    }
    let authed = authed
        .route("/api/", get(root))
        .route("/api/config", get(config))
        .route("/api/states", get(states))
        .route("/api/states/{entity_id}", get(get_state).post(set_state).delete(delete_state))
        .route("/api/events/{event_type}", post(fire_event))
        .route("/api/services/{domain}/{service}", post(call_service))
        .layer(middleware::from_fn_with_state(hub.clone(), require_token));
    Router::new().route("/api/websocket", any(ws::upgrade)).merge(authed).with_state(hub)
}

async fn require_token(State(hub): S, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| hub.token_ok(t));
    if ok { next.run(req).await } else { (StatusCode::UNAUTHORIZED, "401: Unauthorized").into_response() }
}

fn message(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({ "message": text }))).into_response()
}

async fn root() -> Response {
    message(StatusCode::OK, "API running.")
}

async fn config(State(hub): S) -> Json<Value> {
    Json(json!({
        "location_name": "Marge",
        "time_zone": hub.time_zone.name(),
        "state": "RUNNING",
        "version": marge_core::HA_VERSION,
    }))
}

async fn states(State(hub): S) -> Json<Vec<Arc<marge_core::State>>> {
    Json(hub.all())
}

async fn get_state(State(hub): S, Path(entity_id): Path<String>) -> Response {
    match hub.get(&entity_id) {
        Some(s) => Json(s).into_response(),
        None => message(StatusCode::NOT_FOUND, "Entity not found."),
    }
}

/// States are strings. Other JSON scalars are stringified the way the oracle
/// does it. Arrays and objects are not handled yet.
fn state_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) if n.is_f64() => Some(format!("{:?}", n.as_f64().unwrap())),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

async fn set_state(State(hub): S, Path(entity_id): Path<String>, body: Bytes) -> Response {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(&body) else {
        return message(StatusCode::BAD_REQUEST, "State data should be a JSON object.");
    };
    let Some(state) = body.get("state").and_then(state_string) else {
        return message(StatusCode::BAD_REQUEST, "No state specified.");
    };
    let attributes = match body.get("attributes") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    match hub.set(&entity_id, &state, attributes, hub.user_context()) {
        Ok((stored, change)) => {
            let status = if change == Change::Created { StatusCode::CREATED } else { StatusCode::OK };
            (status, Json(stored)).into_response()
        }
        Err(SetError::InvalidEntityId) => message(StatusCode::BAD_REQUEST, "Invalid entity ID specified."),
        Err(SetError::InvalidState) => message(StatusCode::BAD_REQUEST, "Invalid state specified."),
    }
}

async fn delete_state(State(hub): S, Path(entity_id): Path<String>) -> Response {
    if hub.remove(&entity_id, hub.context(None)) {
        message(StatusCode::OK, "Entity removed.")
    } else {
        message(StatusCode::NOT_FOUND, "Entity not found.")
    }
}

async fn fire_event(State(hub): S, Path(event_type): Path<String>, body: Bytes) -> Response {
    let data = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v @ Value::Object(_)) => v,
            _ => return message(StatusCode::BAD_REQUEST, "Event data should be a JSON object"),
        }
    };
    hub.fire(Event {
        event_type: event_type.clone(),
        data: EventData::Custom(data),
        origin: "REMOTE",
        time_fired: hub.now(),
        context: hub.user_context(),
    });
    message(StatusCode::OK, &format!("Event {event_type} fired."))
}

/// Responds with the states the call changed before it returned.
async fn call_service(State(hub): S, Path((domain, service)): Path<(String, String)>, body: Bytes) -> Response {
    let bad_request = || (StatusCode::BAD_REQUEST, "400: Bad Request").into_response();
    let data = if body.is_empty() {
        Map::new()
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(Value::Object(m)) => m,
            _ => return bad_request(),
        }
    };
    match services::call(&hub, &domain, &service, data, hub.user_context()).await {
        Ok(changed) => Json(changed).into_response(),
        Err(ServiceError::NotFound | ServiceError::NoTarget | ServiceError::Invalid(_)) => bad_request(),
        Err(ServiceError::Unimplemented(what)) => {
            tracing::warn!(service = %what, "service call refused: not implemented");
            bad_request()
        }
        // The oracle's status and shape; the message is Marge's own wording.
        Err(ServiceError::Failed(message)) => {
            (StatusCode::BAD_REQUEST, Json(serde_json::json!({"message": message}))).into_response()
        }
        Err(ServiceError::Internal) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "500 Internal Server Error\n\nServer got itself in trouble").into_response()
        }
    }
}

async fn advance(clock: Arc<SystemClock>, hub: Arc<Hub>, body: Bytes) -> Response {
    let seconds = serde_json::from_slice::<Value>(&body).ok().and_then(|b| b.get("seconds").and_then(Value::as_f64));
    match seconds.and_then(|s| std::time::Duration::try_from_secs_f64(s).ok()).filter(|d| !d.is_zero()) {
        Some(by) => {
            clock.advance(by);
            hub.clock_moved.notify_one();
            Json(json!({"offset": clock.offset().as_secs_f64()})).into_response()
        }
        None => (StatusCode::BAD_REQUEST, Json(json!({"message": "seconds must be a positive number"}))).into_response(),
    }
}

//! Service calls: the way anything asks an entity to do something.

use std::sync::Arc;

use chrono::Utc;
use marge_core::{Context, Event, EventData, State};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::hub::Hub;
use crate::mqtt;

#[derive(Debug, PartialEq)]
pub enum ServiceError {
    /// No such domain.service.
    NotFound,
    /// The service acts on entities and the call names none.
    NoTarget,
}

fn exists(domain: &str, service: &str) -> bool {
    matches!(domain, "light" | "switch") && matches!(service, "turn_on" | "turn_off" | "toggle")
}

/// Run a service and return the states it changed. A `call_service` event is
/// fired first, for every call that names a real service and a target.
pub async fn call(
    hub: &Hub,
    domain: &str,
    service: &str,
    data: Map<String, Value>,
    context: Context,
) -> Result<Vec<Arc<State>>, ServiceError> {
    if !exists(domain, service) {
        return Err(ServiceError::NotFound);
    }
    let entity_ids: Vec<String> = match data.get("entity_id") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => return Err(ServiceError::NoTarget),
    };
    hub.fire(Event {
        event_type: "call_service".into(),
        data: EventData::Custom(json!({"domain": domain, "service": service, "service_data": &data})),
        origin: "LOCAL",
        time_fired: Utc::now(),
        context: context.clone(),
    });
    let Some(tx) = hub.mqtt.get() else { return Ok(Vec::new()) };
    let (reply, changed) = oneshot::channel();
    let msg = mqtt::Msg::Service {
        domain: domain.to_string(),
        service: service.to_string(),
        entity_ids,
        data,
        context,
        reply,
    };
    if tx.send(msg).is_err() {
        return Ok(Vec::new());
    }
    Ok(changed.await.unwrap_or_default())
}

//! Service calls: the way anything asks an entity to do something.

use std::sync::Arc;

use chrono::Utc;
use marge_core::{Context, Event, EventData, State};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::hub::Hub;
use crate::{automation, mqtt};

#[derive(Debug, PartialEq)]
pub enum ServiceError {
    /// No such domain.service.
    NotFound,
    /// The service acts on entities and the call names none.
    NoTarget,
}

fn exists(domain: &str, service: &str) -> bool {
    match domain {
        "light" | "switch" => matches!(service, "turn_on" | "turn_off" | "toggle"),
        "automation" => matches!(service, "trigger" | "turn_on" | "turn_off" | "toggle"),
        _ => false,
    }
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
    let (reply, changed) = oneshot::channel();
    let sent = if domain == "automation" {
        let cmd = automation::Cmd { service: service.to_string(), entity_ids, data, context, reply };
        hub.automation.get().is_some_and(|tx| tx.send(cmd).is_ok())
    } else {
        let msg = mqtt::Msg::Service {
            domain: domain.to_string(),
            service: service.to_string(),
            entity_ids,
            data,
            context,
            reply,
        };
        hub.mqtt.get().is_some_and(|tx| tx.send(msg).is_ok())
    };
    if !sent {
        return Ok(Vec::new());
    }
    Ok(changed.await.unwrap_or_default())
}

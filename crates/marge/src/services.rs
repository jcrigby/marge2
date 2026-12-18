//! Service calls: the way anything asks an entity to do something.

use std::sync::Arc;

use chrono::Utc;
use marge_core::light::{self, Params, Refused, TARGET_FIELDS};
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
    /// The call's data is not what the service accepts.
    Invalid(String),
    /// The oracle accepts the call; Marge cannot carry it out yet.
    Unimplemented(String),
    /// The oracle fails on this call with a server error, after firing
    /// `call_service`; Marge does the same.
    Internal,
    /// An entity refused the call while carrying it out, as a failing MQTT
    /// command template does. The text says why, in Marge's words.
    Failed(String),
}

/// Check a call's data before anything happens, as the oracle's service
/// schemas do. Returns the light arguments for a light call.
fn validate(domain: &str, service: &str, data: &Map<String, Value>) -> Result<Params, ServiceError> {
    let refused = |r: Refused| match r {
        Refused::Invalid(m) => ServiceError::Invalid(m),
        Refused::Unimplemented(m) => ServiceError::Unimplemented(m),
    };
    match (domain, service) {
        ("light", "turn_off") => light::parse_turn_off(data).map_err(refused),
        ("light", _) => light::parse_turn_on(data).map_err(refused),
        ("switch", _) => match data.keys().find(|k| !TARGET_FIELDS.contains(&k.as_str())) {
            Some(k) => Err(ServiceError::Invalid(format!("not a valid option at '{k}'"))),
            None => Ok(Params::default()),
        },
        _ => Ok(Params::default()),
    }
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
    let params = validate(domain, service, &data)?;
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
            params,
            context,
            reply,
        };
        hub.mqtt.get().is_some_and(|tx| tx.send(msg).is_ok())
    };
    if !sent {
        return Ok(Vec::new());
    }
    changed.await.unwrap_or(Ok(Vec::new()))
}

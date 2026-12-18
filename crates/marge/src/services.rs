//! Service calls: the way anything asks an entity to do something.

use std::sync::Arc;

use chrono::Utc;
use marge_core::light::{self, Params, Refused, TARGET_FIELDS};
use marge_core::number::{py_float, py_repr_float};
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
        ("switch", _) => only(data, &[]).map(|_| Params::default()),
        ("number", "set_value") => {
            only(data, &["value"])?;
            // The oracle's `vol.Coerce(float)`.
            let value = match data.get("value") {
                None => return Err(ServiceError::Invalid("required key not provided @ data['value']".into())),
                Some(Value::Bool(b)) => Some(*b as i64 as f64),
                Some(Value::Number(n)) => n.as_f64(),
                Some(Value::String(s)) => py_float(s),
                Some(_) => None,
            };
            let value = value.ok_or_else(|| ServiceError::Invalid("expected float for dictionary value @ data['value']".into()))?;
            if !value.is_finite() {
                return Err(ServiceError::Unimplemented(format!("number.set_value with value {}", py_repr_float(value))));
            }
            Ok(Params { value: Some(value), ..Params::default() })
        }
        ("select", "select_option") => {
            only(data, &["option"])?;
            // The oracle's `cv.string`: text, or a number or boolean as Python writes it.
            let option = match data.get("option") {
                None => return Err(ServiceError::Invalid("required key not provided @ data['option']".into())),
                Some(Value::String(s)) => s.clone(),
                Some(Value::Bool(b)) => if *b { "True" } else { "False" }.into(),
                Some(Value::Number(n)) if n.is_f64() => py_repr_float(n.as_f64().unwrap_or_default()),
                Some(Value::Number(n)) => n.to_string(),
                Some(_) => return Err(ServiceError::Invalid("string value is None for dictionary value @ data['option']".into())),
            };
            Ok(Params { option: Some(option), ..Params::default() })
        }
        ("select", "select_next" | "select_previous") => {
            only(data, &["cycle"])?;
            let cycle = match data.get("cycle") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(ServiceError::Invalid("expected bool for dictionary value @ data['cycle']".into())),
            };
            Ok(Params { cycle: Some(cycle), ..Params::default() })
        }
        ("select", _) => only(data, &[]).map(|_| Params::default()),
        _ => Ok(Params::default()),
    }
}

/// Refuse keys other than the target and `allowed`.
fn only(data: &Map<String, Value>, allowed: &[&str]) -> Result<(), ServiceError> {
    match data.keys().find(|k| !TARGET_FIELDS.contains(&k.as_str()) && !allowed.contains(&k.as_str())) {
        Some(k) => Err(ServiceError::Invalid(format!("not a valid option at '{k}'"))),
        None => Ok(()),
    }
}

/// Whether an automation may call `domain.service` with `data`: the service
/// exists, the data passes its checks, and Marge can carry it out from an
/// automation. The text says why not.
pub fn check_for_automation(domain: &str, service: &str, data: &Map<String, Value>) -> Result<(), String> {
    if !exists(domain, service) {
        return Err(format!("action {domain}.{service}: no such service"));
    }
    if domain == "automation" {
        // It would have to re-enter the automation task.
        return Err(format!("action {domain}.{service}: calling automation services from an action is not implemented"));
    }
    validate(domain, service, data).map(|_| ()).map_err(|e| match e {
        ServiceError::Invalid(m) | ServiceError::Unimplemented(m) => format!("action {domain}.{service}: {m}"),
        other => format!("action {domain}.{service}: {other:?}"),
    })
}

fn exists(domain: &str, service: &str) -> bool {
    match domain {
        "light" | "switch" => matches!(service, "turn_on" | "turn_off" | "toggle"),
        "number" => service == "set_value",
        "select" => matches!(service, "select_option" | "select_first" | "select_last" | "select_next" | "select_previous"),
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
    if let Some(k) = TARGET_FIELDS[1..].iter().find(|k| data.contains_key(**k)) {
        // As on an oracle install with no devices, areas, floors or labels:
        // the target names nothing. Marge has none of them to name.
        eprintln!("service {domain}.{service}: target `{k}` ignored: Marge has no {k} registry");
    }
    hub.fire(Event {
        event_type: "call_service".into(),
        data: EventData::Custom(json!({"domain": domain, "service": service, "service_data": &data})),
        origin: "LOCAL",
        time_fired: Utc::now(),
        context: context.clone(),
    });
    let (reply, changed) = oneshot::channel();
    // A task that was never started has no entities, so a call to it
    // changes nothing. One that was started but is gone is a failure, and
    // must not look like a call that worked.
    let sent = if domain == "automation" {
        let cmd = automation::Cmd { service: service.to_string(), entity_ids, data, context, reply };
        match hub.automation.get() {
            None => return Ok(Vec::new()),
            Some(tx) => tx.send(cmd).await.is_ok(),
        }
    } else {
        let msg = mqtt::Msg::Service {
            domain: domain.to_string(),
            service: service.to_string(),
            entity_ids,
            params: Box::new(params),
            context,
            reply,
        };
        match hub.mqtt.get() {
            None => return Ok(Vec::new()),
            Some(tx) => tx.send(msg).await.is_ok(),
        }
    };
    if !sent {
        eprintln!("service {domain}.{service}: the task that carries it out has stopped");
        return Err(ServiceError::Internal);
    }
    changed.await.unwrap_or_else(|_| {
        eprintln!("service {domain}.{service}: the task that carries it out stopped mid-call");
        Err(ServiceError::Internal)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::Hub;

    fn light_call() -> Map<String, Value> {
        json!({"entity_id": "light.x"}).as_object().unwrap().clone()
    }

    /// Without MQTT configured there are no MQTT entities, so the call
    /// changes nothing and succeeds, as a call naming unknown entities does.
    #[tokio::test]
    async fn a_task_never_started_changes_nothing() {
        let hub = Hub::new("t".into());
        assert_eq!(call(&hub, "light", "turn_on", light_call(), Context::new(None)).await.unwrap().len(), 0);
    }

    /// A task that was started and has gone must not look like success.
    #[tokio::test]
    async fn a_task_that_has_stopped_is_a_failure() {
        let hub = Hub::new("t".into());
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let _ = hub.mqtt.set(tx);
        drop(rx);
        assert!(matches!(call(&hub, "light", "turn_on", light_call(), Context::new(None)).await, Err(ServiceError::Internal)));
    }

    /// Nor must one that takes the call and stops before answering.
    #[tokio::test]
    async fn a_task_that_stops_mid_call_is_a_failure() {
        let hub = Hub::new("t".into());
        let (tx, mut rx) = tokio::sync::mpsc::channel::<mqtt::Msg>(1);
        let _ = hub.mqtt.set(tx);
        tokio::spawn(async move {
            drop(rx.recv().await);
        });
        assert!(matches!(call(&hub, "light", "turn_on", light_call(), Context::new(None)).await, Err(ServiceError::Internal)));
    }
}

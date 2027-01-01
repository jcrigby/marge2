//! Service calls: the way anything asks an entity to do something.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use marge_core::automation::{ServiceAction, has_template};
use marge_core::call::Call;
use marge_core::helper::{HelperDomain, SetDatetimeArgs, parse_ha_date, parse_ha_datetime, parse_ha_time};
use marge_core::light::{self, Params, Refused, TARGET_FIELDS};
use marge_core::number::{py_float, py_repr_float};
use marge_core::{Context, Event, EventData, State, called_ids, entity_ids};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::hub::Hub;
use crate::{automation, helper, mqtt, scene};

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
/// schemas do. Returns what the call asks of an MQTT entity; None for a
/// call that is not to one.
fn validate(domain: &str, service: &str, data: &Map<String, Value>) -> Result<Option<Call>, ServiceError> {
    let refused = |r: Refused| match r {
        Refused::Invalid(m) => ServiceError::Invalid(m),
        Refused::Unimplemented(m) => ServiceError::Unimplemented(m),
    };
    let on_off = |params: Params| match service {
        "turn_on" => Some(Call::TurnOn(params)),
        "turn_off" => Some(Call::TurnOff(params)),
        _ => Some(Call::Toggle(params)),
    };
    match (domain, service) {
        ("light", "turn_off") => light::parse_turn_off(data).map(on_off).map_err(refused),
        ("light", _) => light::parse_turn_on(data).map(on_off).map_err(refused),
        ("switch", _) => only(data, &[]).map(|_| on_off(Params::default())),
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
            Ok(Some(Call::SetValue(value)))
        }
        ("select", "select_option") => {
            only(data, &["option"])?;
            // The oracle's `cv.string`: text, or a number or boolean as Python writes it.
            let option = data.get("option").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['option']".into()))?;
            let option = text(option)
                .ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['option']".into()))?;
            Ok(Some(Call::SelectOption(option)))
        }
        ("mqtt", "publish") => publish(data).map(Some),
        ("select", "select_next" | "select_previous") => {
            only(data, &["cycle"])?;
            let cycle = match data.get("cycle") {
                None => true,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(ServiceError::Invalid("expected bool for dictionary value @ data['cycle']".into())),
            };
            Ok(Some(if service == "select_next" { Call::SelectNext { cycle } } else { Call::SelectPrevious { cycle } }))
        }
        ("select", "select_first") => only(data, &[]).map(|_| Some(Call::SelectFirst)),
        ("select", _) => only(data, &[]).map(|_| Some(Call::SelectLast)),
        ("button", "press") => only(data, &[]).map(|_| Some(Call::Press)),
        ("fan", "turn_on") => {
            only(data, &["percentage", "preset_mode"])?;
            let percentage = match data.get("percentage") {
                None => None,
                Some(v) => Some(percentage_arg(v, "percentage")?),
            };
            let preset_mode = match data.get("preset_mode") {
                None => None,
                Some(v) => Some(
                    text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['preset_mode']".into()))?,
                ),
            };
            Ok(Some(Call::FanTurnOn { percentage, preset_mode }))
        }
        ("fan", "turn_off") => only(data, &[]).map(|_| Some(Call::TurnOff(Params::default()))),
        ("fan", "toggle") => only(data, &[]).map(|_| Some(Call::Toggle(Params::default()))),
        ("fan", "set_percentage") => {
            only(data, &["percentage"])?;
            let v = data.get("percentage").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['percentage']".into()))?;
            Ok(Some(Call::FanSetPercentage(percentage_arg(v, "percentage")?)))
        }
        ("fan", "increase_speed" | "decrease_speed") => {
            only(data, &["percentage_step"])?;
            let step = match data.get("percentage_step") {
                None => None,
                Some(v) => Some(percentage_arg(v, "percentage_step")?),
            };
            Ok(Some(if service == "increase_speed" { Call::FanIncreaseSpeed(step) } else { Call::FanDecreaseSpeed(step) }))
        }
        ("fan", "oscillate") => {
            only(data, &["oscillating"])?;
            let v = data.get("oscillating").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['oscillating']".into()))?;
            let osc = boolean(v).ok_or_else(|| ServiceError::Invalid("invalid boolean value for dictionary value @ data['oscillating']".into()))?;
            Ok(Some(Call::FanOscillate(osc)))
        }
        ("fan", "set_direction") => {
            only(data, &["direction"])?;
            let v = data.get("direction").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['direction']".into()))?;
            let dir = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['direction']".into()))?;
            Ok(Some(Call::FanSetDirection(dir)))
        }
        ("fan", "set_preset_mode") => {
            only(data, &["preset_mode"])?;
            let v = data.get("preset_mode").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['preset_mode']".into()))?;
            let pm = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['preset_mode']".into()))?;
            Ok(Some(Call::FanSetPresetMode(pm)))
        }
        ("cover", "open_cover") => {
            only(data, &["speed"])?;
            if let Some(v) = data.get("speed")
                && text(v).is_none()
            {
                return Err(ServiceError::Invalid("string value is None for dictionary value @ data['speed']".into()));
            }
            Ok(Some(Call::OpenCover))
        }
        ("cover", "close_cover") => {
            only(data, &["speed"])?;
            if let Some(v) = data.get("speed")
                && text(v).is_none()
            {
                return Err(ServiceError::Invalid("string value is None for dictionary value @ data['speed']".into()));
            }
            Ok(Some(Call::CloseCover))
        }
        ("cover", "stop_cover") => only(data, &[]).map(|_| Some(Call::StopCover)),
        ("cover", "toggle") => only(data, &[]).map(|_| Some(Call::Toggle(Params::default()))),
        ("cover", "set_cover_position") => {
            only(data, &["position", "speed"])?;
            if let Some(v) = data.get("speed")
                && text(v).is_none()
            {
                return Err(ServiceError::Invalid("string value is None for dictionary value @ data['speed']".into()));
            }
            let v = data.get("position").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['position']".into()))?;
            Ok(Some(Call::SetCoverPosition(percentage_arg(v, "position")?)))
        }
        ("cover", "open_cover_tilt") => only(data, &[]).map(|_| Some(Call::OpenCoverTilt)),
        ("cover", "close_cover_tilt") => only(data, &[]).map(|_| Some(Call::CloseCoverTilt)),
        ("cover", "stop_cover_tilt") => only(data, &[]).map(|_| Some(Call::StopCoverTilt)),
        ("cover", "set_cover_tilt_position") => {
            only(data, &["tilt_position"])?;
            let v = data.get("tilt_position").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['tilt_position']".into()))?;
            Ok(Some(Call::SetCoverTiltPosition(percentage_arg(v, "tilt_position")?)))
        }
        ("cover", "toggle_cover_tilt") => only(data, &[]).map(|_| Some(Call::ToggleCoverTilt)),
        ("climate", "set_hvac_mode") => {
            only(data, &["hvac_mode"])?;
            let v = data.get("hvac_mode").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['hvac_mode']".into()))?;
            let m = hvac_mode_arg(v)?;
            Ok(Some(Call::SetHvacMode(m)))
        }
        ("climate", "set_temperature") => {
            only(data, &["temperature", "target_temp_low", "target_temp_high", "hvac_mode"])?;
            let temperature = match data.get("temperature") {
                None => None,
                Some(v) => Some(float_arg(v, "temperature")?),
            };
            let target_temp_low = match data.get("target_temp_low") {
                None => None,
                Some(v) => Some(float_arg(v, "target_temp_low")?),
            };
            let target_temp_high = match data.get("target_temp_high") {
                None => None,
                Some(v) => Some(float_arg(v, "target_temp_high")?),
            };
            let hvac_mode = match data.get("hvac_mode") {
                None => None,
                Some(v) => Some(hvac_mode_arg(v)?),
            };
            if temperature.is_none() && target_temp_low.is_none() && target_temp_high.is_none() {
                return Err(ServiceError::Invalid("must contain at least one of temperature, target_temp_high, target_temp_low.".into()));
            }
            if temperature.is_some() && (target_temp_low.is_some() || target_temp_high.is_some()) {
                return Err(ServiceError::Invalid("two or more values in the same group of exclusion 'temperature'".into()));
            }
            if target_temp_low.is_some() != target_temp_high.is_some() {
                return Err(ServiceError::Invalid("some but not all values in the same group of inclusion 'temperature'".into()));
            }
            Ok(Some(Call::SetTemperature { temperature, target_temp_low, target_temp_high, hvac_mode }))
        }
        ("climate", "set_humidity") => {
            only(data, &["humidity"])?;
            let v = data.get("humidity").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['humidity']".into()))?;
            let h = int_arg(v, "humidity")?;
            Ok(Some(Call::SetHumidity(h)))
        }
        ("climate", "set_fan_mode") => {
            only(data, &["fan_mode"])?;
            let v = data.get("fan_mode").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['fan_mode']".into()))?;
            let m = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['fan_mode']".into()))?;
            Ok(Some(Call::SetFanMode(m)))
        }
        ("climate", "set_swing_mode") => {
            only(data, &["swing_mode"])?;
            let v = data.get("swing_mode").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['swing_mode']".into()))?;
            let m = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['swing_mode']".into()))?;
            Ok(Some(Call::SetSwingMode(m)))
        }
        ("climate", "set_swing_horizontal_mode") => {
            only(data, &["swing_horizontal_mode"])?;
            let v = data.get("swing_horizontal_mode").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['swing_horizontal_mode']".into()))?;
            let m = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['swing_horizontal_mode']".into()))?;
            Ok(Some(Call::SetSwingHorizontalMode(m)))
        }
        ("climate", "set_preset_mode") => {
            only(data, &["preset_mode"])?;
            let v = data.get("preset_mode").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['preset_mode']".into()))?;
            let m = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['preset_mode']".into()))?;
            Ok(Some(Call::SetPresetMode(m)))
        }
        ("climate", "turn_on" | "turn_off" | "toggle") => only(data, &[]).map(|_| on_off(Params::default())),
        ("automation", "turn_on" | "toggle") => only(data, &[]).map(|_| None),
        ("automation", "turn_off") => {
            only(data, &["stop_actions"])?;
            if let Some(v) = data.get("stop_actions")
                && boolean(v).is_none()
            {
                return Err(ServiceError::Invalid("invalid boolean value for dictionary value @ data['stop_actions']".into()));
            }
            Ok(None)
        }
        ("automation", "trigger") => {
            only(data, &["skip_condition", "variables"])?;
            if let Some(v) = data.get("skip_condition")
                && !v.is_boolean()
            {
                return Err(ServiceError::Invalid("expected bool for dictionary value @ data['skip_condition']".into()));
            }
            if data.contains_key("variables") {
                return Err(ServiceError::Unimplemented("automation.trigger with variables".into()));
            }
            Ok(None)
        }
        ("script", "turn_on" | "toggle") => {
            only(data, &["variables"])?;
            if let Some(v) = data.get("variables")
                && !v.is_object()
            {
                return Err(ServiceError::Invalid("expected a dictionary for dictionary value @ data['variables']".into()));
            }
            Ok(None)
        }
        ("script", "turn_off") => only(data, &[]).map(|_| None),
        ("script", _) => Ok(None),
        ("homeassistant", "turn_on" | "turn_off" | "toggle") => Ok(None),
        ("scene", "turn_on") => {
            only(data, &["transition"])?;
            if let Some(v) = data.get("transition") {
                let _ = float_arg(v, "transition")?;
            }
            Ok(None)
        }
        ("scene", "reload") => exact_keys(data, &[]).map(|_| None),
        ("scene", "apply") => {
            exact_keys(data, &["entities", "transition"])?;
            let entities = data
                .get("entities")
                .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['entities']".into()))?;
            entities_arg(entities)?;
            if let Some(v) = data.get("transition") {
                let _ = float_arg(v, "transition")?;
            }
            Ok(None)
        }
        ("scene", "create") => {
            exact_keys(data, &["scene_id", "entities", "snapshot_entities"])?;
            let scene_id = data
                .get("scene_id")
                .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['scene_id']".into()))?;
            if text(scene_id).is_none_or(|s| !marge_core::scene::is_valid_slug(&s)) {
                return Err(ServiceError::Invalid("invalid slug for dictionary value @ data['scene_id']".into()));
            }
            let mut entity_keys = std::collections::HashSet::new();
            if let Some(v) = data.get("entities") {
                for e in entities_arg(v)? {
                    entity_keys.insert(e.entity_id);
                }
            }
            if let Some(v) = data.get("snapshot_entities") {
                let snap = entity_ids(v).map_err(ServiceError::Invalid)?;
                for eid in snap {
                    if entity_keys.contains(&eid) {
                        return Err(ServiceError::Invalid(
                            "entities and snapshot_entities must not contain the same entity_id".into(),
                        ));
                    }
                }
            }
            if !data.contains_key("entities") && !data.contains_key("snapshot_entities") {
                return Err(ServiceError::Invalid("must contain at least one of entities, snapshot_entities.".into()));
            }
            Ok(None)
        }
        ("scene", "delete") => only(data, &[]).map(|_| None),
        ("input_boolean", "turn_on" | "turn_off" | "toggle") => only(data, &[]).map(|_| None),
        ("input_text", "set_value") => {
            only(data, &["value"])?;
            let v = data
                .get("value")
                .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['value']".into()))?;
            let _ = text(v)
                .ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['value']".into()))?;
            Ok(None)
        }
        ("input_number", "set_value") => {
            only(data, &["value"])?;
            let v = data
                .get("value")
                .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['value']".into()))?;
            let _ = float_arg(v, "value")?;
            Ok(None)
        }
        ("input_number", "increment" | "decrement") => only(data, &[]).map(|_| None),
        ("input_select", "select_option") => {
            only(data, &["option"])?;
            let v = data
                .get("option")
                .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['option']".into()))?;
            let _ = text(v)
                .ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['option']".into()))?;
            Ok(None)
        }
        ("input_select", "select_next" | "select_previous") => {
            only(data, &["cycle"])?;
            if let Some(v) = data.get("cycle")
                && !v.is_boolean()
            {
                return Err(ServiceError::Invalid("expected bool for dictionary value @ data['cycle']".into()));
            }
            Ok(None)
        }
        ("input_select", "select_first" | "select_last") => only(data, &[]).map(|_| None),
        ("input_select", "set_options") => {
            only(data, &["options"])?;
            let v = data
                .get("options")
                .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['options']".into()))?;
            let _ = options_arg(v)?;
            Ok(None)
        }
        ("input_datetime", "set_datetime") => {
            only(data, &["date", "time", "datetime", "timestamp"])?;
            let _ = set_datetime_args(data)?;
            Ok(None)
        }
        (d, "reload") if HelperDomain::from_domain(d).is_some() => exact_keys(data, &[]).map(|_| None),
        _ => Ok(None),
    }
}

fn int_arg(v: &Value, key: &str) -> Result<i64, ServiceError> {
    let n = match v {
        Value::Bool(b) => Some(*b as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    };
    n.ok_or_else(|| ServiceError::Invalid(format!("expected int for dictionary value @ data['{key}']")))
}

fn percentage_arg(v: &Value, key: &str) -> Result<u8, ServiceError> {
    let n = int_arg(v, key)?;
    if !(0..=100).contains(&n) {
        return Err(ServiceError::Invalid(format!("value must be between 0 and 100 for dictionary value @ data['{key}']")));
    }
    Ok(n as u8)
}

fn float_arg(v: &Value, key: &str) -> Result<f64, ServiceError> {
    let n = match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => py_float(s),
        _ => None,
    }
    .filter(|f| f.is_finite());
    n.ok_or_else(|| ServiceError::Invalid(format!("expected float for dictionary value @ data['{key}']")))
}

fn hvac_mode_arg(v: &Value) -> Result<String, ServiceError> {
    let s = text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['hvac_mode']".into()))?;
    const VALID: &[&str] = &["off", "heat", "cool", "heat_cool", "auto", "dry", "fan_only"];
    if !VALID.contains(&s.as_str()) {
        return Err(ServiceError::Invalid(format!("value must be one of {VALID:?} for dictionary value @ data['hvac_mode']")));
    }
    Ok(s)
}

/// The oracle's `cv.string`: text, or a number or boolean as Python writes
/// it.
fn text(v: &Value) -> Option<String> {
    Some(match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::Number(n) if n.is_f64() => py_repr_float(n.as_f64().unwrap_or_default()),
        Value::Number(n) => n.to_string(),
        _ => return None,
    })
}

/// The oracle's `cv.boolean`.
fn boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|n| n != 0.0),
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" => Some(true),
            "0" | "false" | "no" | "off" | "disable" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The data of `mqtt.publish`.
fn publish(data: &Map<String, Value>) -> Result<Call, ServiceError> {
    let bad = |key: &str, why: &str| ServiceError::Invalid(format!("{why} for dictionary value @ data['{key}']"));
    let topic = data.get("topic").ok_or_else(|| ServiceError::Invalid("required key not provided @ data['topic']".into()))?;
    let topic = text(topic).ok_or_else(|| bad("topic", "string value is None"))?;
    if topic.is_empty() || topic.len() > 65535 || topic.contains(['+', '#']) || topic.chars().any(char::is_control) {
        return Err(bad("topic", "not a topic that can be published to"));
    }
    let (mut payload, mut qos, mut retain) = (String::new(), 0, false);
    for (k, v) in data {
        match k.as_str() {
            "topic" => {}
            "payload" if v.is_null() => {}
            "payload" => payload = text(v).ok_or_else(|| bad(k, "value should be a string"))?,
            "qos" => {
                let n = v.as_str().map_or_else(|| marge_core::number::py_int_json(v), |s| s.trim().parse().ok());
                qos = n.and_then(|n| u8::try_from(n).ok()).filter(|n| *n <= 2).ok_or_else(|| bad(k, "value must be one of [0, 1, 2]"))?;
            }
            "retain" => retain = boolean(v).ok_or_else(|| bad(k, "invalid boolean value"))?,
            "evaluate_payload" => {
                if boolean(v).ok_or_else(|| bad(k, "invalid boolean value"))? {
                    return Err(ServiceError::Unimplemented("mqtt.publish with evaluate_payload".into()));
                }
            }
            "message_expiry_interval" => return Err(ServiceError::Unimplemented("mqtt.publish with message_expiry_interval".into())),
            _ => return Err(ServiceError::Invalid(format!("extra keys not allowed @ data['{k}']"))),
        }
    }
    Ok(Call::Publish { topic, payload, qos, retain })
}

/// Refuse keys other than the target and `allowed`.
fn only(data: &Map<String, Value>, allowed: &[&str]) -> Result<(), ServiceError> {
    match data.keys().find(|k| !TARGET_FIELDS.contains(&k.as_str()) && !allowed.contains(&k.as_str())) {
        Some(k) => Err(ServiceError::Invalid(format!("not a valid option at '{k}'"))),
        None => Ok(()),
    }
}

/// Refuse any key not in `allowed` (for non-entity services that take no target).
fn exact_keys(data: &Map<String, Value>, allowed: &[&str]) -> Result<(), ServiceError> {
    match data.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(ServiceError::Invalid(format!("extra keys not allowed @ data['{k}']"))),
        None => Ok(()),
    }
}

fn is_direct_script(domain: &str, service: &str) -> bool {
    domain == "script" && !matches!(service, "turn_on" | "turn_off" | "toggle" | "reload")
}

/// Whether an automation or script may make a call: the service
/// exists, the data passes its checks, and Marge can carry it out from an
/// action. The text says why not. Of data that is a template only the
/// key can be checked before it is rendered.
pub fn check_for_automation(call: &ServiceAction, known_scripts: &std::collections::HashSet<String>) -> Result<(), String> {
    let ServiceAction { domain, service, data, .. } = call;
    let (domain, service) = (domain.as_str(), service.as_str());
    if !exists_with(domain, service, |s| known_scripts.contains(s)) {
        return Err(format!("action {domain}.{service}: no such service"));
    }
    if service == "reload" && matches!(domain, "automation" | "script" | "scene")
        || (service == "reload" && HelperDomain::from_domain(domain).is_some())
    {
        return Err(format!("action {domain}.{service}: calling {domain}.reload from an action is not implemented"));
    }
    let (rendered, data): (Map<_, _>, Map<_, _>) = data.clone().into_iter().partition(|(_, v)| has_template(v));
    let is_no_target = domain == "mqtt"
        || is_direct_script(domain, service)
        || matches!((domain, service), ("scene", "apply" | "create" | "reload"))
        || (service == "reload" && HelperDomain::from_domain(domain).is_some());
    if !is_no_target
        && let Some(ids) = data.get("entity_id")
    {
        let parsed = if domain == "homeassistant" {
            entity_ids(ids).map_err(|e| format!("action {domain}.{service}: {e}"))?
        } else {
            called_ids(ids).map_err(|e| format!("action {domain}.{service}: {e}"))?
        };
        if domain == "homeassistant" {
            for eid in &parsed {
                if let Some((d, _)) = eid.split_once('.')
                    && matches!(d, "automation" | "script")
                {
                    return Err(format!(
                        "action {domain}.{service}: calling homeassistant.{service} targeting {d} from an automation action is not implemented"
                    ));
                }
            }
        }
    }
    if (domain, service) == ("scene", "apply")
        && let Some(v) = data.get("entities")
        && let Ok(parsed) = entities_arg(v)
    {
        for e in &parsed {
            if let Some((d, _)) = e.entity_id.split_once('.')
                && matches!(d, "automation" | "script")
            {
                return Err(format!(
                    "action scene.apply: reproducing {d} from an automation action is not implemented"
                ));
            }
        }
    }
    let why = |e| match e {
        ServiceError::Invalid(m) | ServiceError::Unimplemented(m) => format!("action {domain}.{service}: {m}"),
        other => format!("action {domain}.{service}: {other:?}"),
    };
    for key in rendered.keys() {
        // A key the service knows is refused for its value here, if at all.
        let alone = Map::from_iter([(key.clone(), Value::Null)]);
        match validate(domain, service, &alone) {
            Err(e @ ServiceError::Unimplemented(_)) => return Err(why(e)),
            Err(ServiceError::Invalid(m)) if m.contains("not a valid option") || m.contains("extra keys") => return Err(why(ServiceError::Invalid(m))),
            _ => {}
        }
    }
    if domain == "climate" && service == "set_temperature" {
        let has = |k: &str| data.contains_key(k) || rendered.contains_key(k);
        if !has("temperature") && !has("target_temp_low") && !has("target_temp_high") {
            return Err(why(ServiceError::Invalid("must contain at least one of temperature, target_temp_high, target_temp_low.".into())));
        }
        if has("temperature") && (has("target_temp_low") || has("target_temp_high")) {
            return Err(why(ServiceError::Invalid("two or more values in the same group of exclusion 'temperature'".into())));
        }
        if has("target_temp_low") != has("target_temp_high") {
            return Err(why(ServiceError::Invalid("some but not all values in the same group of inclusion 'temperature'".into())));
        }
    }
    if domain == "scene" && service == "create" {
        let has = |k: &str| data.contains_key(k) || rendered.contains_key(k);
        if !has("entities") && !has("snapshot_entities") {
            return Err(why(ServiceError::Invalid("must contain at least one of entities, snapshot_entities.".into())));
        }
    }
    if domain == "input_datetime" && service == "set_datetime" {
        let has = |k: &str| data.contains_key(k) || rendered.contains_key(k);
        let g_dt = has("date") || has("time");
        let g_datetime = has("datetime");
        let g_ts = has("timestamp");
        let groups = u8::from(g_dt) + u8::from(g_datetime) + u8::from(g_ts);
        if groups == 0 {
            return Err(why(ServiceError::Invalid("must contain at least one of date, time, datetime, timestamp.".into())));
        }
        if groups > 1 {
            return Err(why(ServiceError::Invalid("Cannot use together: date/time, datetime, timestamp".into())));
        }
    }
    match validate(domain, service, &data) {
        // It is there, as a template.
        Err(ServiceError::Invalid(m)) if rendered.keys().any(|k| m == format!("required key not provided @ data['{k}']")) => Ok(()),
        Err(ServiceError::Invalid(m))
            if domain == "climate"
                && service == "set_temperature"
                && (m.starts_with("must contain at least one of temperature")
                    || m.starts_with("some but not all values in the same group of inclusion 'temperature'")) =>
        {
            Ok(())
        }
        Err(ServiceError::Invalid(m))
            if domain == "scene"
                && service == "create"
                && m.starts_with("must contain at least one of entities, snapshot_entities") =>
        {
            Ok(())
        }
        Err(ServiceError::Invalid(m))
            if domain == "input_datetime"
                && service == "set_datetime"
                && m.starts_with("must contain at least one of date, time, datetime, timestamp") =>
        {
            Ok(())
        }
        checked => checked.map(drop).map_err(why),
    }
}

fn is_local_composite(domain: &str) -> bool {
    matches!(domain, "homeassistant" | "scene") || HelperDomain::from_domain(domain).is_some()
}

fn exists_with(domain: &str, service: &str, has_script: impl FnOnce(&str) -> bool) -> bool {
    match domain {
        "light" | "switch" | "homeassistant" => matches!(service, "turn_on" | "turn_off" | "toggle"),
        "number" => service == "set_value",
        "mqtt" => service == "publish",
        "select" => matches!(service, "select_option" | "select_first" | "select_last" | "select_next" | "select_previous"),
        "button" => service == "press",
        "fan" => matches!(
            service,
            "turn_on" | "turn_off" | "toggle" | "set_percentage" | "increase_speed" | "decrease_speed" | "oscillate" | "set_direction" | "set_preset_mode"
        ),
        "cover" => matches!(
            service,
            "open_cover" | "close_cover" | "stop_cover" | "toggle" | "set_cover_position"
                | "open_cover_tilt" | "close_cover_tilt" | "stop_cover_tilt" | "set_cover_tilt_position" | "toggle_cover_tilt"
        ),
        "climate" => matches!(
            service,
            "set_hvac_mode" | "set_temperature" | "set_humidity" | "set_fan_mode"
                | "set_swing_mode" | "set_swing_horizontal_mode" | "set_preset_mode"
                | "turn_on" | "turn_off" | "toggle"
        ),
        "scene" => matches!(service, "turn_on" | "reload" | "apply" | "create" | "delete"),
        "input_boolean" => matches!(service, "turn_on" | "turn_off" | "toggle" | "reload"),
        "input_text" => matches!(service, "set_value" | "reload"),
        "input_number" => matches!(service, "set_value" | "increment" | "decrement" | "reload"),
        "input_select" => matches!(
            service,
            "select_option" | "select_first" | "select_last" | "select_next" | "select_previous" | "set_options" | "reload"
        ),
        "input_datetime" => matches!(service, "set_datetime" | "reload"),
        "automation" => matches!(service, "trigger" | "turn_on" | "turn_off" | "toggle" | "reload"),
        "script" => matches!(service, "turn_on" | "turn_off" | "toggle" | "reload") || has_script(service),
        _ => false,
    }
}

/// The checks every call passes, then its `call_service` event. Returns the
/// entities named and what the call asks of them.
/// `printed` is the text of data that templates made lists or mappings of,
/// for a service that takes text.
fn announce(
    hub: &Hub,
    domain: &str,
    service: &str,
    data: &Map<String, Value>,
    printed: &Map<String, Value>,
    context: &Context,
) -> Result<(Vec<String>, Option<Call>), ServiceError> {
    if !exists_with(domain, service, |s| hub.has_script(s)) {
        return Err(ServiceError::NotFound);
    }
    let entity_ids: Vec<String> = match data.get("entity_id") {
        // Reloading takes no target, and no data (except automation's `id`).
        _ if (domain, service) == ("automation", "reload") => {
            if data.contains_key("id") {
                return Err(ServiceError::Unimplemented("automation.reload of one automation, by id".into()));
            }
            if let Some(k) = data.keys().next() {
                return Err(ServiceError::Invalid(format!("extra keys not allowed @ data['{k}']")));
            }
            Vec::new()
        }
        _ if matches!((domain, service), ("script", "reload") | ("scene", "reload"))
            || (service == "reload" && HelperDomain::from_domain(domain).is_some()) =>
        {
            if let Some(k) = data.keys().next() {
                return Err(ServiceError::Invalid(format!("extra keys not allowed @ data['{k}']")));
            }
            Vec::new()
        }
        _ if matches!((domain, service), ("scene", "apply" | "create")) => Vec::new(),
        // Direct `script.<object_id>` calls take arbitrary variables as data, not targets.
        _ if is_direct_script(domain, service) => Vec::new(),
        // Nor does publishing, for which `entity_id` is a key like any other.
        _ if domain == "mqtt" => Vec::new(),
        // `homeassistant.{turn_on, turn_off, toggle}` makes `entity_id` optional in its schema
        // (logging and returning 200 [] when omitted) and uses strict `cv.entity_ids` (rejecting
        // both `"all"` and `"none"` and `null`).
        None if domain == "homeassistant" => Vec::new(),
        Some(ids) if domain == "homeassistant" => entity_ids(ids).map_err(ServiceError::Invalid)?,
        None | Some(Value::Null) => return Err(ServiceError::NoTarget),
        Some(ids) => called_ids(ids).map_err(ServiceError::Invalid)?,
    };
    let call = if !printed.is_empty()
        && matches!(
            (domain, service),
            ("mqtt", "publish") | ("select", "select_option") | ("input_text", "set_value") | ("input_select", "select_option")
        ) {
        let mut as_text = data.clone();
        as_text.extend(printed.clone());
        validate(domain, service, &as_text)?
    } else {
        validate(domain, service, data)?
    };
    if !is_direct_script(domain, service)
        && !matches!((domain, service), ("scene", "apply" | "create" | "reload"))
        && !(service == "reload" && HelperDomain::from_domain(domain).is_some())
        && let Some(k) = TARGET_FIELDS[1..].iter().find(|k| data.contains_key(**k))
    {
        // As on an oracle install with no devices, areas, floors or labels:
        // the target names nothing. Marge has none of them to name.
        tracing::warn!(service = %format_args!("{domain}.{service}"), target_kind = %k, "target ignored: Marge has no such registry");
    }
    hub.fire(Event {
        event_type: "call_service".into(),
        data: EventData::Custom(json!({"domain": domain, "service": service, "service_data": data})),
        origin: "LOCAL",
        time_fired: hub.now(),
        context: context.clone(),
    });
    Ok((entity_ids, call))
}

/// Carry out `homeassistant.*`, `scene.*`, or `input_*` helper calls.
async fn run_composite(
    hub: &Hub,
    domain: &str,
    service: &str,
    target_ids: Vec<String>,
    data: Map<String, Value>,
    context: Context,
    in_automation: bool,
) -> Result<Vec<Arc<State>>, ServiceError> {
    match (domain, service) {
        ("homeassistant", "turn_on" | "turn_off" | "toggle") => {
            let mut by_domain: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for eid in target_ids {
                if let Some((d, _)) = eid.split_once('.') {
                    if d == "homeassistant" {
                        continue;
                    }
                    by_domain.entry(d.to_string()).or_default().insert(eid);
                }
            }
            let mut changed = Vec::new();
            for (d, ids) in by_domain {
                if !exists_with(&d, service, |s| hub.has_script(s)) {
                    continue;
                }
                if in_automation && matches!(d.as_str(), "automation" | "script") {
                    return Err(ServiceError::Unimplemented(format!(
                        "calling homeassistant.{service} targeting {d} from an automation action"
                    )));
                }
                let sorted_ids: Vec<String> = ids.into_iter().collect();
                let mut sub_data = data.clone();
                for k in &TARGET_FIELDS[1..] {
                    sub_data.remove(*k);
                }
                sub_data.insert("entity_id".into(), json!(sorted_ids));
                let sub = Box::pin(call_inner(hub, &d, service, sub_data, context.clone(), in_automation)).await?;
                changed.extend(sub);
            }
            Ok(changed)
        }
        ("scene", "turn_on") => {
            let transition = data
                .get("transition")
                .and_then(|v| float_arg(v, "transition").ok())
                .map(|t| t.clamp(0.0, 6553.0));
            scene::turn_on(hub, &target_ids, transition, &context, in_automation).await
        }
        ("scene", "apply") => {
            let entities = entities_arg(
                data.get("entities")
                    .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['entities']".into()))?,
            )?;
            let transition = data
                .get("transition")
                .and_then(|v| float_arg(v, "transition").ok())
                .map(|t| t.clamp(0.0, 6553.0));
            scene::reproduce_entities(hub, &entities, transition, &context, in_automation).await
        }
        ("scene", "create") => {
            let scene_id = text(
                data.get("scene_id")
                    .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['scene_id']".into()))?,
            )
            .ok_or_else(|| ServiceError::Invalid("invalid slug for dictionary value @ data['scene_id']".into()))?;
            let entities = match data.get("entities") {
                Some(v) => entities_arg(v)?,
                None => Vec::new(),
            };
            let snapshot_entities = match data.get("snapshot_entities") {
                Some(v) => entity_ids(v).map_err(ServiceError::Invalid)?,
                None => Vec::new(),
            };
            scene::create(hub, scene_id, entities, snapshot_entities)
        }
        ("scene", "delete") => scene::delete(hub, &target_ids),
        ("scene", "reload") => scene::reload(hub, &context).await,
        (d, "reload") if HelperDomain::from_domain(d).is_some() => {
            helper::reload(hub, HelperDomain::from_domain(d).unwrap()).await
        }
        ("input_boolean", "turn_on" | "turn_off" | "toggle") => {
            helper::call_input_boolean(hub, service, &target_ids, &context)
        }
        ("input_text", "set_value") => {
            let val = text(
                data.get("value")
                    .ok_or_else(|| ServiceError::Invalid("required key not provided @ data['value']".into()))?,
            )
            .ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['value']".into()))?;
            helper::call_input_text_set(hub, &target_ids, val, &context)
        }
        ("input_number", "set_value" | "increment" | "decrement") => {
            let val = match data.get("value") {
                Some(v) => Some(float_arg(v, "value")?),
                None => None,
            };
            helper::call_input_number(hub, service, &target_ids, val, &context)
        }
        ("input_select", "select_option" | "select_first" | "select_last" | "select_next" | "select_previous" | "set_options") => {
            let option = match data.get("option") {
                Some(v) => Some(
                    text(v).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['option']".into()))?,
                ),
                None => None,
            };
            let options = match data.get("options") {
                Some(v) => Some(options_arg(v)?),
                None => None,
            };
            let cycle = data.get("cycle").and_then(Value::as_bool).unwrap_or(true);
            helper::call_input_select(hub, service, &target_ids, option, options, cycle, &context)
        }
        ("input_datetime", "set_datetime") => {
            let args = set_datetime_args(&data)?;
            helper::call_input_datetime_set(hub, &target_ids, args, &context)
        }
        _ => Err(ServiceError::NotFound),
    }
}

fn entities_arg(v: &Value) -> Result<Vec<marge_core::scene::SceneEntityState>, ServiceError> {
    let obj = v
        .as_object()
        .ok_or_else(|| ServiceError::Invalid("expected a dictionary for dictionary value @ data['entities']".into()))?;
    marge_core::scene::parse_entities_map(obj).map_err(ServiceError::Invalid)
}

fn options_arg(v: &Value) -> Result<Vec<String>, ServiceError> {
    let list: Vec<String> = match v {
        Value::Array(arr) => arr
            .iter()
            .map(|x| text(x).ok_or_else(|| ServiceError::Invalid("string value is None for dictionary value @ data['options']".into())))
            .collect::<Result<_, _>>()?,
        other => vec![text(other).ok_or_else(|| ServiceError::Invalid("expected a list for dictionary value @ data['options']".into()))?],
    };
    if list.is_empty() {
        return Err(ServiceError::Invalid("length of value must be at least 1 for dictionary value @ data['options']".into()));
    }
    Ok(list)
}

fn set_datetime_args(data: &Map<String, Value>) -> Result<SetDatetimeArgs, ServiceError> {
    let has_date = data.contains_key("date");
    let has_time = data.contains_key("time");
    let has_dt = data.contains_key("datetime");
    let has_ts = data.contains_key("timestamp");
    let groups = u8::from(has_date || has_time) + u8::from(has_dt) + u8::from(has_ts);
    if groups == 0 {
        return Err(ServiceError::Invalid("must contain at least one of date, time, datetime, timestamp.".into()));
    }
    if groups > 1 {
        return Err(ServiceError::Invalid("Cannot use together: date/time, datetime, timestamp".into()));
    }
    let date = match data.get("date") {
        None => None,
        Some(v) => {
            let s = text(v).ok_or_else(|| ServiceError::Invalid("expected date @ data['date']".into()))?;
            Some(parse_ha_date(&s).ok_or_else(|| ServiceError::Invalid(format!("Could not parse date {s:?} @ data['date']")))?)
        }
    };
    let time = match data.get("time") {
        None => None,
        Some(v) => {
            let s = text(v).ok_or_else(|| ServiceError::Invalid("expected time @ data['time']".into()))?;
            Some(parse_ha_time(&s).ok_or_else(|| ServiceError::Invalid(format!("Could not parse time {s:?} @ data['time']")))?)
        }
    };
    let datetime = match data.get("datetime") {
        None => None,
        Some(v) => {
            let s = text(v).ok_or_else(|| ServiceError::Invalid("expected datetime @ data['datetime']".into()))?;
            Some(
                parse_ha_datetime(&s)
                    .map(|(naive, _)| naive)
                    .ok_or_else(|| ServiceError::Invalid(format!("Could not parse datetime {s:?} @ data['datetime']")))?,
            )
        }
    };
    let timestamp = match data.get("timestamp") {
        None => None,
        Some(v) => Some(float_arg(v, "timestamp")?),
    };
    Ok(SetDatetimeArgs { date, time, datetime, timestamp })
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
    call_inner(hub, domain, service, data, context, false).await
}

/// Internal entry point preserving `in_automation` across nested composite calls
/// (`homeassistant.*` -> `scene.*` -> domain) so automation mailbox deadlocks
/// cannot occur even through indirection.
pub(crate) async fn call_inner(
    hub: &Hub,
    domain: &str,
    service: &str,
    data: Map<String, Value>,
    context: Context,
    in_automation: bool,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let collect_bus = is_direct_script(domain, service);
    let mut bus = collect_bus.then(|| hub.subscribe());
    let ctx_id = context.id.clone();
    let (entity_ids, call) = announce(hub, domain, service, &data, &Map::new(), &context)?;
    if is_local_composite(domain) {
        return run_composite(hub, domain, service, entity_ids, data, context, in_automation).await;
    }
    let (reply, mut changed) = oneshot::channel();
    // A task that was never started has no entities, so a call to it
    // changes nothing. One that was started but is gone is a failure, and
    // must not look like a call that worked.
    let sent = if matches!(domain, "automation" | "script") {
        let cmd = automation::Cmd {
            domain: domain.to_string(),
            service: service.to_string(),
            entity_ids,
            data,
            context,
            reply,
        };
        match hub.automation.get() {
            None => return Ok(Vec::new()),
            Some(tx) => tx.send(automation::Msg::Call(Box::new(cmd))).await.is_ok(),
        }
    } else {
        let Some(call) = call else { return Err(ServiceError::NotFound) };
        let msg = mqtt::Msg::Service {
            domain: domain.to_string(),
            service: service.to_string(),
            entity_ids,
            call: Box::new(call),
            context,
            reply,
        };
        match hub.mqtt.get() {
            None => return Ok(Vec::new()),
            Some(tx) => tx.send(msg).await.is_ok(),
        }
    };
    if !sent {
        tracing::error!(service = %format_args!("{domain}.{service}"), "the task that carries out the call has stopped");
        return Err(ServiceError::Internal);
    }
    if let Some(mut rx) = bus.take() {
        let mut collected = Vec::new();
        let res = loop {
            tokio::select! {
                res = &mut changed => break res,
                ev = rx.recv() => match ev {
                    Ok(ev) => {
                        if ev.context.id == ctx_id
                            && let EventData::StateChanged { new_state: Some(s), .. } = &ev.data
                        {
                            collected.push(s.clone());
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, service = %format_args!("{domain}.{service}"), "event bus lagged while collecting script state changes");
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                }
            }
        };
        loop {
            match rx.try_recv() {
                Ok(ev) => {
                    if ev.context.id == ctx_id
                        && let EventData::StateChanged { new_state: Some(s), .. } = &ev.data
                    {
                        collected.push(s.clone());
                    }
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, service = %format_args!("{domain}.{service}"), "event bus lagged while draining script state changes");
                }
                Err(
                    tokio::sync::broadcast::error::TryRecvError::Empty
                    | tokio::sync::broadcast::error::TryRecvError::Closed,
                ) => break,
            }
        }
        return match res {
            Ok(Ok(_)) => Ok(collected),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                tracing::error!(service = %format_args!("{domain}.{service}"), "the task that carries out the call stopped mid-call");
                Err(ServiceError::Internal)
            }
        };
    }
    changed.await.unwrap_or_else(|_| {
        tracing::error!(service = %format_args!("{domain}.{service}"), "the task that carries out the call stopped mid-call");
        Err(ServiceError::Internal)
    })
}

/// A call announced and checked, not yet sent to its entities.
pub enum Prepared {
    Mqtt {
        domain: String,
        service: String,
        entity_ids: Vec<String>,
        call: Box<Call>,
        context: Context,
    },
    Composite {
        domain: String,
        service: String,
        entity_ids: Vec<String>,
        data: Map<String, Value>,
        context: Context,
    },
}

/// The first half of a call that runs alongside others, as an automation's
/// does: the checks and the `call_service` event. `automation.*` and `script.*`
/// calls (except `reload`) are returned as `PreparedCall::Internal` to execute
/// directly inside the engine without re-entering its mailbox.
pub fn prepare(
    hub: &Hub,
    domain: &str,
    service: &str,
    data: Map<String, Value>,
    printed: &Map<String, Value>,
    context: Context,
) -> Result<marge_core::engine::PreparedCall<Prepared>, ServiceError> {
    if (service == "reload" && matches!(domain, "automation" | "script" | "scene"))
        || (service == "reload" && HelperDomain::from_domain(domain).is_some())
    {
        return Err(ServiceError::Unimplemented(format!("calling {domain}.reload from an action")));
    }
    let (entity_ids, call) = announce(hub, domain, service, &data, printed, &context)?;
    if matches!(domain, "automation" | "script") {
        return Ok(marge_core::engine::PreparedCall::Internal(Box::new(marge_core::engine::InternalCall {
            domain: domain.to_string(),
            service: service.to_string(),
            entity_ids,
            data,
            context,
        })));
    }
    if is_local_composite(domain) {
        let mut resolved = data;
        if !printed.is_empty() && matches!((domain, service), ("input_text", "set_value") | ("input_select", "select_option")) {
            resolved.extend(printed.clone());
        }
        return Ok(marge_core::engine::PreparedCall::External(Prepared::Composite {
            domain: domain.to_string(),
            service: service.to_string(),
            entity_ids,
            data: resolved,
            context,
        }));
    }
    let Some(call) = call else { return Err(ServiceError::NotFound) };
    Ok(marge_core::engine::PreparedCall::External(Prepared::Mqtt {
        domain: domain.to_string(),
        service: service.to_string(),
        entity_ids,
        call: Box::new(call),
        context,
    }))
}

/// The second half: the entities decide and send their first messages, and
/// the rest waits for [`resume`]. With `hold_several`, a call that reaches
/// several entities does nothing yet and comes back held.
pub async fn begin(hub: &Hub, call: &Prepared, hold_several: bool) -> Result<mqtt::Begun, ServiceError> {
    match call {
        Prepared::Composite { domain, service, entity_ids, data, context } => {
            run_composite(hub, domain, service, entity_ids.clone(), data.clone(), context.clone(), true).await?;
            Ok(mqtt::Begun::default())
        }
        Prepared::Mqtt { domain, service, entity_ids, call, context } => {
            let Some(tx) = hub.mqtt.get() else { return Ok(mqtt::Begun::default()) };
            let (reply, begun) = oneshot::channel();
            let what = format!("{domain}.{service}");
            let msg = mqtt::Msg::Begin {
                domain: domain.clone(),
                service: service.clone(),
                entity_ids: entity_ids.clone(),
                call: call.clone(),
                context: context.clone(),
                hold_several,
                reply,
            };
            if tx.send(msg).await.is_err() {
                tracing::error!(service = %what, "the task that carries out the call has stopped");
                return Err(ServiceError::Internal);
            }
            begun.await.unwrap_or(Err(ServiceError::Internal))
        }
    }
}

/// The next step of one entity's part of a call that [`begin`] started.
/// With the MQTT task gone the part is finished, as a failure.
pub async fn resume(hub: &Hub, token: u64) -> mqtt::Step {
    let failed = || mqtt::Step::Done(mqtt::Outcome::failed());
    let Some(tx) = hub.mqtt.get() else { return failed() };
    let (reply, step) = oneshot::channel();
    if tx.send(mqtt::Msg::Resume { token, reply }).await.is_err() {
        return failed();
    }
    step.await.unwrap_or_else(|_| failed())
}

/// Abandon one entity's part of a call: nothing more is sent or written.
pub async fn cancel(hub: &Hub, token: u64) {
    if let Some(tx) = hub.mqtt.get() {
        let _ = tx.send(mqtt::Msg::Cancel { token }).await;
    }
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
        assert_eq!(call(&hub, "light", "turn_on", light_call(), hub.context(None)).await.unwrap().len(), 0);
    }

    /// A task that was started and has gone must not look like success.
    #[tokio::test]
    async fn a_task_that_has_stopped_is_a_failure() {
        let hub = Hub::new("t".into());
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let _ = hub.mqtt.set(tx);
        drop(rx);
        assert!(matches!(call(&hub, "light", "turn_on", light_call(), hub.context(None)).await, Err(ServiceError::Internal)));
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
        assert!(matches!(call(&hub, "light", "turn_on", light_call(), hub.context(None)).await, Err(ServiceError::Internal)));
    }
}

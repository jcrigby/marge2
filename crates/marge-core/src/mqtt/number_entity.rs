//! Numbers: a value the device holds within a range, which can be set.

use serde_json::{Map, Value, json};

use super::entity::Command;
use super::fields::Fields;
use super::json_light::Crash;
use super::names::NUMBER_CLASSES;
use super::onoff::Commands;
use super::platform::{COMMAND_SUFFIX, Cx, Meta, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::call::Call;
use crate::number::{py_float, py_format_15, py_int_text, py_is_decimal, py_is_space, py_repr_float};

/// A number: its configuration and its value.
#[derive(Clone, Debug)]
pub struct Number {
    pub state_topic: Option<String>,
    pub value_template: Option<String>,
    pub command_template: Option<String>,
    pub commands: Commands,
    pub min: f64,
    pub max: f64,
    /// The word that clears the value.
    pub payload_reset: String,
    value: Option<String>,
}

/// A value as the oracle holds it: Python's int or float.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NumberValue {
    Int(i128),
    Float(f64),
    /// An int beyond `i128`, held as the float it came from: exact, since
    /// every float that large is whole.
    Whole(f64),
}

impl NumberValue {
    fn as_f64(self) -> f64 {
        match self {
            NumberValue::Int(i) => i as f64,
            NumberValue::Float(f) | NumberValue::Whole(f) => f,
        }
    }

    /// The state the oracle writes: `str()` of an int, 15 significant
    /// digits of a float.
    pub fn state(self) -> String {
        match self {
            NumberValue::Int(i) => i.to_string(),
            NumberValue::Float(f) => py_format_15(f),
            NumberValue::Whole(f) => format!("{f:.0}"),
        }
    }

    /// The payload sent without a command template: `str()` of the value.
    pub fn payload(self) -> String {
        match self {
            NumberValue::Int(i) => i.to_string(),
            NumberValue::Float(f) => py_repr_float(f),
            NumberValue::Whole(f) => format!("{f:.0}"),
        }
    }

    /// The value a command template sees: an int, however large, or a float.
    /// None for an int beyond `i128`, which templates cannot hold.
    pub fn template_value(self) -> Option<minijinja::Value> {
        match self {
            NumberValue::Int(i) => Some(minijinja::Value::from(i)),
            NumberValue::Float(f) => Some(minijinja::Value::from(f)),
            NumberValue::Whole(_) => None,
        }
    }
}

/// A JSON number read as Python's `float()` would, refusing other types.
fn float_field(f: &Fields, key: &str, default: f64) -> Result<f64, String> {
    match f.get(key) {
        None => Ok(default),
        Some(v) => v.as_f64().filter(|x| x.is_finite()).ok_or_else(|| format!("{key} other than a number is not implemented")),
    }
}

impl Platform for Number {
    const META: Meta = Meta {
        domain: "number",
        default_name: "MQTT Number",
        classes: NUMBER_CLASSES,
        lowercase_class: true,
        reserved: &["max", "min", "step"],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Number, String> {
        let state_topic = p.state_topic.take();
        let (device_class, capabilities, fixed) = (p.device_class, &mut *p.capabilities, &mut *p.fixed);
        let commands = Commands::parse(f, state_topic.as_deref())?;
        let min = float_field(f, "min", 0.0)?;
        let max = float_field(f, "max", 100.0)?;
        let step = float_field(f, "step", 1.0)?;
        if step < 1e-3 {
            return Err(format!("step {step} is below 0.001"));
        }
        if min > max {
            return Err("max must be >= min".into());
        }
        let mode = f.text("mode")?.unwrap_or_else(|| "auto".into());
        if !["auto", "box", "slider"].contains(&mode.as_str()) {
            return Err(format!("mode {mode} is not one of auto, box, slider"));
        }
        let unit = match f.get("unit_of_measurement") {
            None | Some(Value::Null) => None,
            Some(_) => f.text("unit_of_measurement")?,
        };
        if let Some(u) = &unit {
            // The oracle rewrites units spelt with the micro sign.
            if u.contains('\u{b5}') {
                return Err(format!("unit {u}: units with the micro sign are not implemented"));
            }
            if device_class == Some("temperature") && u != "°C" && u != "K" {
                return Err(format!("a temperature number in {u} is not implemented (the oracle converts it)"));
            }
            fixed.insert("unit_of_measurement".into(), json!(u));
        }
        capabilities.insert("min".into(), json!(min));
        capabilities.insert("max".into(), json!(max));
        capabilities.insert("step".into(), json!(step));
        capabilities.insert("mode".into(), json!(mode));
        Ok(Number {
            state_topic,
            value_template: f.text("value_template")?,
            command_template: f.text("command_template")?,
            commands,
            min,
            max,
            payload_reset: f.text("payload_reset")?.unwrap_or_else(|| "None".into()),
            value: None,
        })
    }

    fn state_topic(&self) -> Option<&str> {
        self.state_topic.as_deref()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        Tpl::value(&self.value_template).into_iter().chain(Tpl::command(&self.command_template)).collect()
    }

    fn commands(&self) -> Option<&Commands> {
        Some(&self.commands)
    }

    fn carry_over(&mut self, old: &Number, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.value = old.value.clone();
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        if !self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic)) {
            return false;
        }
        // Rendered without a default: a template that fails leaves the
        // payload as it came.
        match self.read(&cx.read_or_keep(self.value_template.is_some(), "", payload)) {
            Some(v) => {
                self.value = v;
                true
            }
            None => false,
        }
    }

    fn shown(&self) -> Option<&str> {
        self.value.as_deref()
    }

    /// The value the oracle saved beside the state; Marge keeps the state,
    /// which shows the same value, or none.
    fn restore(&mut self, state: &str, _: &Map<String, Value>) {
        if self.commands.optimistic {
            self.value = Some(state.to_string()).filter(|s| s != "unknown" && s != "unavailable");
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        let Call::SetValue(value) = call else { return Ok(None) };
        let value = match self.set_value(*value, cx.entity_id) {
            Ok(v) => v,
            Err(message) => return Ok(Some(cx.refuse(&self.commands, message))),
        };
        let payload = match &self.command_template {
            Some(_) => match value.template_value() {
                Some(v) => cx.render_command(COMMAND_SUFFIX, v, Map::new()),
                None => Err(format!("{}: a command template for a value beyond 2**127 is not implemented", cx.entity_id)),
            },
            None => Ok(value.payload()),
        };
        let optimistic = self.commands.optimistic;
        Ok(Some(match payload {
            Err(e) => cx.send(&self.commands, vec![], false, Some(e)),
            Ok(p) => {
                if optimistic {
                    self.value = Some(value.state());
                }
                cx.send(&self.commands, vec![(self.commands.topic.clone(), p)], optimistic, None)
            }
        }))
    }

    type Assumed = Option<String>;

    fn assumed(&self) -> Option<String> {
        self.value.clone()
    }

    fn set_assumed(&mut self, assumed: Option<String>) {
        self.value = assumed;
    }
}

impl Number {
    /// What a state message, after any template, does: None to ignore it,
    /// Some(None) to clear the value, Some(Some(state)) to show a value.
    pub fn read(&self, payload: &str) -> Option<Option<String>> {
        if payload.chars().all(py_is_space) {
            return None;
        }
        if payload == self.payload_reset {
            return Some(None);
        }
        // `isnumeric()` then `int()`, else `float()`. Text that is numeric
        // but not all decimal digits, such as `²`, fails both.
        let value = if payload.chars().all(py_is_decimal) {
            // Beyond i128 the oracle's exact integers are not implemented.
            NumberValue::Int(py_int_text(payload).filter(|i| i.unsigned_abs() < u128::MAX / 2)?)
        } else {
            NumberValue::Float(py_float(payload)?)
        };
        let x = value.as_f64();
        // NaN passes, as on the oracle.
        if x < self.min || x > self.max {
            return None;
        }
        Some(Some(value.state()))
    }

    /// The value `number.set_value` sends: None, with the oracle's message,
    /// when it is out of range; a whole number becomes an int.
    pub fn set_value(&self, value: f64, entity_id: &str) -> Result<NumberValue, String> {
        if value < self.min || value > self.max {
            return Err(format!(
                "Value {} for {entity_id} is outside valid range {} - {}",
                py_repr_float(value),
                py_repr_float(self.min),
                py_repr_float(self.max)
            ));
        }
        Ok(if value.fract() != 0.0 {
            NumberValue::Float(value)
        } else if value.abs() < 2f64.powi(127) {
            NumberValue::Int(value as i128)
        } else {
            NumberValue::Whole(value)
        })
    }
}

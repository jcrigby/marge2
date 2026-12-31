//! MQTT climate (`homeassistant/climate/.../config`), ported from
//! Home Assistant's `components/mqtt/climate.py` and `components/climate/entity.py`.

use serde_json::{Map, Value, json};

use super::entity::Command;
use super::fields::{Fields, scalar_text};
use super::json_light::Crash;
use super::platform::{Cx, Meta, Moment, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::call::Call;
use crate::color::py_round;
use crate::number::{py_float, py_repr_float};

const TARGET_TEMPERATURE: u64 = 1;
const TARGET_TEMPERATURE_RANGE: u64 = 2;
const TARGET_HUMIDITY: u64 = 4;
const FAN_MODE: u64 = 8;
const PRESET_MODE: u64 = 16;
const SWING_MODE: u64 = 32;
const TURN_OFF: u64 = 128;
const TURN_ON: u64 = 256;
const SWING_HORIZONTAL_MODE: u64 = 512;

const VALID_HVAC_MODES: &[&str] = &["off", "heat", "cool", "heat_cool", "auto", "dry", "fan_only"];
const VALID_HVAC_ACTIONS: &[&str] = &["cooling", "defrosting", "drying", "fan", "heating", "idle", "off", "preheating"];

const DEFAULT_MIN_TEMP_C: f64 = 7.0;
const DEFAULT_MAX_TEMP_C: f64 = 35.0;
const DEFAULT_INIT_TEMP_C: f64 = 21.0;

const ACTION_VAL_SUFFIX: &str = "\u{1}act_val";
const CURR_HUM_VAL_SUFFIX: &str = "\u{1}chum_val";
const CURR_TEMP_VAL_SUFFIX: &str = "\u{1}ctmp_val";
const FAN_VAL_SUFFIX: &str = "\u{1}fan_val";
const FAN_CMD_SUFFIX: &str = "\u{1}fan_cmd";
const HUM_VAL_SUFFIX: &str = "\u{1}hum_val";
const HUM_CMD_SUFFIX: &str = "\u{1}hum_cmd";
const MODE_VAL_SUFFIX: &str = "\u{1}mode_val";
const MODE_CMD_SUFFIX: &str = "\u{1}mode_cmd";
const POW_CMD_SUFFIX: &str = "\u{1}pow_cmd";
const PRESET_VAL_SUFFIX: &str = "\u{1}pr_val";
const PRESET_CMD_SUFFIX: &str = "\u{1}pr_cmd";
const SWING_VAL_SUFFIX: &str = "\u{1}sw_val";
const SWING_CMD_SUFFIX: &str = "\u{1}sw_cmd";
const SWING_H_VAL_SUFFIX: &str = "\u{1}swh_val";
const SWING_H_CMD_SUFFIX: &str = "\u{1}swh_cmd";
const TEMP_VAL_SUFFIX: &str = "\u{1}tmp_val";
const TEMP_CMD_SUFFIX: &str = "\u{1}tmp_cmd";
const TEMP_HI_VAL_SUFFIX: &str = "\u{1}thi_val";
const TEMP_HI_CMD_SUFFIX: &str = "\u{1}thi_cmd";
const TEMP_LO_VAL_SUFFIX: &str = "\u{1}tlo_val";
const TEMP_LO_CMD_SUFFIX: &str = "\u{1}tlo_cmd";

/// Target humidity preserves Python's `int` (from `climate.set_humidity`) vs
/// `float` (from `target_humidity_state_topic`) JSON serialization.
#[derive(Clone, Copy, Debug, PartialEq)]
enum HumidityVal {
    Int(i64),
    Float(f64),
}

impl HumidityVal {
    fn to_json(self) -> Value {
        match self {
            HumidityVal::Int(i) => json!(i),
            HumidityVal::Float(f) => json!(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClimateAssumed {
    hvac_mode: Option<String>,
    target_temperature: Option<f64>,
    target_temp_low: Option<f64>,
    target_temp_high: Option<f64>,
    parked_target_temperature: Option<f64>,
    parked_target_temperature_range: Option<(Option<f64>, Option<f64>)>,
    target_humidity: Option<HumidityVal>,
    fan_mode: Option<String>,
    swing_mode: Option<String>,
    swing_horizontal_mode: Option<String>,
    preset_mode: Option<String>,
}

/// An MQTT climate (HVAC) entity.
#[derive(Clone, Debug)]
pub struct Climate {
    pub optimistic: bool,
    pub retain: bool,
    pub payload_on: String,
    pub payload_off: String,
    pub value_template: Option<String>,

    pub power_command_topic: Option<String>,
    pub power_command_template: Option<String>,
    pub action_topic: Option<String>,
    pub action_template: Option<String>,
    pub current_humidity_topic: Option<String>,
    pub current_humidity_template: Option<String>,
    pub current_temperature_topic: Option<String>,
    pub current_temperature_template: Option<String>,

    pub mode_state_topic: Option<String>,
    pub mode_state_template: Option<String>,
    pub mode_command_topic: Option<String>,
    pub mode_command_template: Option<String>,
    pub hvac_modes: Vec<String>,

    pub temperature_state_topic: Option<String>,
    pub temperature_state_template: Option<String>,
    pub temperature_command_topic: Option<String>,
    pub temperature_command_template: Option<String>,

    pub temperature_low_state_topic: Option<String>,
    pub temperature_low_state_template: Option<String>,
    pub temperature_low_command_topic: Option<String>,
    pub temperature_low_command_template: Option<String>,

    pub temperature_high_state_topic: Option<String>,
    pub temperature_high_state_template: Option<String>,
    pub temperature_high_command_topic: Option<String>,
    pub temperature_high_command_template: Option<String>,

    pub target_humidity_state_topic: Option<String>,
    pub target_humidity_state_template: Option<String>,
    pub target_humidity_command_topic: Option<String>,
    pub target_humidity_command_template: Option<String>,
    pub min_humidity: f64,
    pub max_humidity: f64,

    pub fan_mode_state_topic: Option<String>,
    pub fan_mode_state_template: Option<String>,
    pub fan_mode_command_topic: Option<String>,
    pub fan_mode_command_template: Option<String>,
    pub fan_modes: Vec<String>,

    pub swing_mode_state_topic: Option<String>,
    pub swing_mode_state_template: Option<String>,
    pub swing_mode_command_topic: Option<String>,
    pub swing_mode_command_template: Option<String>,
    pub swing_modes: Vec<String>,

    pub swing_horizontal_mode_state_topic: Option<String>,
    pub swing_horizontal_mode_state_template: Option<String>,
    pub swing_horizontal_mode_command_topic: Option<String>,
    pub swing_horizontal_mode_command_template: Option<String>,
    pub swing_horizontal_modes: Vec<String>,

    pub preset_mode_state_topic: Option<String>,
    pub preset_mode_value_template: Option<String>,
    pub preset_mode_command_topic: Option<String>,
    pub preset_mode_command_template: Option<String>,
    pub preset_modes: Vec<String>,

    pub native_fahrenheit: bool,
    pub precision: f64,
    pub min_temp: f64,
    pub max_temp: f64,
    pub temp_step: f64,
    pub single_and_range_setpoints: bool,
    pub features: u64,

    hvac_mode: Option<String>,
    hvac_action: Option<String>,
    current_temperature: Option<f64>,
    target_temperature: Option<f64>,
    target_temp_low: Option<f64>,
    target_temp_high: Option<f64>,
    parked_target_temperature: Option<f64>,
    parked_target_temperature_range: Option<(Option<f64>, Option<f64>)>,
    current_humidity: Option<f64>,
    target_humidity: Option<HumidityVal>,
    fan_mode: Option<String>,
    swing_mode: Option<String>,
    swing_horizontal_mode: Option<String>,
    preset_mode: Option<String>,
    intermediates: Vec<ClimateAssumed>,
}

fn c_to_f(c: f64) -> f64 {
    c * 9.0 / 5.0 + 32.0
}

fn f_to_c(f: f64) -> f64 {
    (f - 32.0) * 5.0 / 9.0
}

/// HA `helpers/temperature.py:display_temp` (system unit is always `"°C"`).
fn display_temp_value(val: f64, native_fahrenheit: bool, precision: f64, as_int_if_tenth: bool) -> Value {
    let c = if native_fahrenheit { f_to_c(val) } else { val };
    if (precision - 0.5).abs() < f64::EPSILON {
        json!(py_round(c * 2.0) as f64 / 2.0)
    } else if (precision - 0.1).abs() < f64::EPSILON {
        if as_int_if_tenth && !native_fahrenheit {
            json!(py_round(c))
        } else {
            json!(py_round(c * 10.0) as f64 / 10.0)
        }
    } else {
        json!(py_round(c))
    }
}

fn display_temp_f64(val: f64, native_fahrenheit: bool, precision: f64) -> f64 {
    let c = if native_fahrenheit { f_to_c(val) } else { val };
    if (precision - 0.5).abs() < f64::EPSILON {
        py_round(c * 2.0) as f64 / 2.0
    } else if (precision - 0.1).abs() < f64::EPSILON {
        py_round(c * 10.0) as f64 / 10.0
    } else {
        py_round(c) as f64
    }
}

fn parse_opt_float(f: &Fields, key: &str) -> Result<Option<f64>, String> {
    match f.get(key) {
        None => Ok(None),
        Some(v) => {
            let n = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => py_float(s),
                _ => None,
            }
            .filter(|n| n.is_finite())
            .ok_or_else(|| format!("{key} is not a number"))?;
            Ok(Some(n))
        }
    }
}

fn parse_string_list(f: &Fields, key: &str) -> Result<Option<Vec<String>>, String> {
    match f.get(key) {
        None => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(scalar_text(item).ok_or_else(|| format!("{key} holds something that is not text"))?);
            }
            Ok(Some(out))
        }
        Some(v) => Ok(Some(vec![scalar_text(v).ok_or_else(|| format!("{key} holds something that is not text"))?])),
    }
}

impl Climate {
    fn snapshot(&self) -> ClimateAssumed {
        ClimateAssumed {
            hvac_mode: self.hvac_mode.clone(),
            target_temperature: self.target_temperature,
            target_temp_low: self.target_temp_low,
            target_temp_high: self.target_temp_high,
            parked_target_temperature: self.parked_target_temperature,
            parked_target_temperature_range: self.parked_target_temperature_range,
            target_humidity: self.target_humidity,
            fan_mode: self.fan_mode.clone(),
            swing_mode: self.swing_mode.clone(),
            swing_horizontal_mode: self.swing_horizontal_mode.clone(),
            preset_mode: self.preset_mode.clone(),
        }
    }

    fn require(&self, bits: u64, any: bool, service: &str, cx: &Cx) -> Option<Command> {
        let ok = if any { self.features & bits != 0 } else { (self.features & bits) == bits };
        if ok {
            None
        } else {
            Some(cx.refuse_raw(format!("Entity {} does not support action climate.{service}", cx.entity_id)))
        }
    }

    fn read_topic<'p>(&self, specific_tpl: bool, specific_suffix: &str, payload: &'p str, cx: &Cx) -> Option<std::borrow::Cow<'p, str>> {
        if specific_tpl {
            cx.read(true, specific_suffix, payload)
        } else if self.value_template.is_some() {
            cx.read(true, "", payload)
        } else {
            Some(std::borrow::Cow::Borrowed(payload))
        }
    }

    /// Parse a float payload like HA's `_parse_float_payload`:
    /// `None` = ignore (empty or invalid), `Some(None)` = clear (`"None"`), `Some(Some(f))` = value.
    fn parse_float_msg(&self, specific_tpl: bool, suffix: &str, payload: &str, cx: &Cx) -> Option<Option<f64>> {
        let said = self.read_topic(specific_tpl, suffix, payload, cx)?;
        if said.is_empty() {
            return None;
        }
        if said.as_ref() == "None" {
            return Some(None);
        }
        py_float(&said).filter(|n| n.is_finite()).map(Some)
    }

    fn park_single_setpoint(&mut self) {
        if self.single_and_range_setpoints && self.target_temperature.is_some() {
            self.parked_target_temperature = self.target_temperature.take();
        }
    }

    fn park_range_setpoints(&mut self) {
        if self.single_and_range_setpoints && (self.target_temp_low.is_some() || self.target_temp_high.is_some()) {
            self.parked_target_temperature_range = Some((self.target_temp_low.take(), self.target_temp_high.take()));
        }
    }

    fn swap_setpoints(&mut self, mode: &str) {
        if !self.single_and_range_setpoints {
            return;
        }
        let opt_single = self.optimistic || self.temperature_state_topic.is_none();
        let opt_range = self.optimistic
            || (self.temperature_low_state_topic.is_none() && self.temperature_high_state_topic.is_none());
        if mode == "heat_cool" {
            if opt_single {
                self.park_single_setpoint();
            }
            if opt_range
                && self.target_temp_low.is_none()
                && self.target_temp_high.is_none()
                && let Some((lo, hi)) = self.parked_target_temperature_range
            {
                self.target_temp_low = lo;
                self.target_temp_high = hi;
            }
        } else if mode == "heat" || mode == "cool" {
            if opt_range {
                self.park_range_setpoints();
            }
            if opt_single
                && self.target_temperature.is_none()
                && let Some(t) = self.parked_target_temperature
            {
                self.target_temperature = Some(t);
            }
        }
    }

    fn render_cmd(&self, has_tpl: bool, suffix: &str, raw: minijinja::Value, fallback: String, cx: &Cx) -> Result<String, String> {
        if has_tpl {
            cx.render_command(suffix, raw, Map::new())
        } else {
            Ok(fallback)
        }
    }

    fn apply_set_hvac_mode(&mut self, mode: &str, cx: &Cx) -> Result<(Option<(String, String)>, bool), String> {
        let msg = if let Some(topic) = &self.mode_command_topic {
            let payload = self.render_cmd(
                self.mode_command_template.is_some(),
                MODE_CMD_SUFFIX,
                minijinja::Value::from(mode),
                mode.to_string(),
                cx,
            )?;
            Some((topic.clone(), payload))
        } else {
            None
        };
        let wrote = self.optimistic || self.mode_state_topic.is_none();
        if wrote {
            self.hvac_mode = Some(mode.to_string());
            self.swap_setpoints(mode);
        }
        Ok((msg, wrote))
    }

    fn check_temp_range(&self, ha_temp: f64) -> Result<f64, String> {
        let native = if self.native_fahrenheit { c_to_f(ha_temp) } else { ha_temp };
        let min_show = display_temp_f64(self.min_temp, self.native_fahrenheit, self.precision);
        let max_show = display_temp_f64(self.max_temp, self.native_fahrenheit, self.precision);
        if (native < self.min_temp && ha_temp < min_show) || (native > self.max_temp && ha_temp > max_show) {
            return Err(format!(
                "Provided temperature {} is not valid. Accepted range is {} to {}",
                py_repr_float(ha_temp),
                py_repr_float(min_show),
                py_repr_float(max_show),
            ));
        }
        Ok(native.clamp(self.min_temp, self.max_temp))
    }
}

impl Platform for Climate {
    const META: Meta = Meta {
        domain: "climate",
        default_name: "MQTT HVAC",
        classes: &[],
        lowercase_class: false,
        reserved: &[
            "fan_modes",
            "hvac_modes",
            "max_humidity",
            "max_temp",
            "min_humidity",
            "min_temp",
            "preset_modes",
            "swing_horizontal_modes",
            "swing_modes",
            "target_temp_step",
            "current_humidity",
            "current_temperature",
            "fan_mode",
            "hvac_action",
            "preset_mode",
            "swing_horizontal_mode",
            "swing_mode",
            "humidity",
            "temperature",
            "target_temp_high",
            "target_temp_low",
        ],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Climate, String> {
        if p.state_topic.is_some() {
            return Err("climate does not take state_topic".into());
        }
        let optimistic = f.flag("optimistic", false)?;
        let retain = f.flag("retain", false)?;
        let payload_on = f.text("payload_on")?.unwrap_or_else(|| "ON".into());
        let payload_off = f.text("payload_off")?.unwrap_or_else(|| "OFF".into());
        let value_template = f.text("value_template")?;

        let power_command_topic = f.text("power_command_topic")?;
        let power_command_template = f.text("power_command_template")?;
        let action_topic = f.text("action_topic")?;
        let action_template = f.text("action_template")?;
        let current_humidity_topic = f.text("current_humidity_topic")?;
        let current_humidity_template = f.text("current_humidity_template")?;
        let current_temperature_topic = f.text("current_temperature_topic")?;
        let current_temperature_template = f.text("current_temperature_template")?;

        let mode_state_topic = f.text("mode_state_topic")?;
        let mode_state_template = f.text("mode_state_template")?;
        let mode_command_topic = f.text("mode_command_topic")?;
        let mode_command_template = f.text("mode_command_template")?;
        let hvac_modes = match parse_string_list(f, "modes")? {
            None => vec!["auto", "off", "cool", "heat", "dry", "fan_only"].into_iter().map(str::to_string).collect(),
            Some(list) => {
                for m in &list {
                    if !VALID_HVAC_MODES.contains(&m.as_str()) {
                        return Err(format!("invalid hvac mode {m}"));
                    }
                }
                list
            }
        };

        let temperature_state_topic = f.text("temperature_state_topic")?;
        let temperature_state_template = f.text("temperature_state_template")?;
        let temperature_command_topic = f.text("temperature_command_topic")?;
        let temperature_command_template = f.text("temperature_command_template")?;

        let temperature_low_state_topic = f.text("temperature_low_state_topic")?;
        let temperature_low_state_template = f.text("temperature_low_state_template")?;
        let temperature_low_command_topic = f.text("temperature_low_command_topic")?;
        let temperature_low_command_template = f.text("temperature_low_command_template")?;

        let temperature_high_state_topic = f.text("temperature_high_state_topic")?;
        let temperature_high_state_template = f.text("temperature_high_state_template")?;
        let temperature_high_command_topic = f.text("temperature_high_command_topic")?;
        let temperature_high_command_template = f.text("temperature_high_command_template")?;

        let target_humidity_state_topic = f.text("target_humidity_state_topic")?;
        let target_humidity_state_template = f.text("target_humidity_state_template")?;
        let target_humidity_command_topic = f.text("target_humidity_command_topic")?;
        let target_humidity_command_template = f.text("target_humidity_command_template")?;
        if target_humidity_state_topic.is_some() && target_humidity_command_topic.is_none() {
            return Err("target_humidity_state_topic requires target_humidity_command_topic".into());
        }
        let min_humidity = parse_opt_float(f, "min_humidity")?.unwrap_or(30.0);
        let max_humidity = parse_opt_float(f, "max_humidity")?.unwrap_or(99.0);
        if min_humidity < 0.0 || max_humidity > 100.0 || min_humidity >= max_humidity {
            return Err("min_humidity and max_humidity must satisfy 0 <= min_humidity < max_humidity <= 100".into());
        }

        let fan_mode_state_topic = f.text("fan_mode_state_topic")?;
        let fan_mode_state_template = f.text("fan_mode_state_template")?;
        let fan_mode_command_topic = f.text("fan_mode_command_topic")?;
        let fan_mode_command_template = f.text("fan_mode_command_template")?;
        let fan_modes = parse_string_list(f, "fan_modes")?
            .unwrap_or_else(|| vec!["auto", "low", "medium", "high"].into_iter().map(str::to_string).collect());

        let swing_mode_state_topic = f.text("swing_mode_state_topic")?;
        let swing_mode_state_template = f.text("swing_mode_state_template")?;
        let swing_mode_command_topic = f.text("swing_mode_command_topic")?;
        let swing_mode_command_template = f.text("swing_mode_command_template")?;
        let swing_modes = parse_string_list(f, "swing_modes")?
            .unwrap_or_else(|| vec!["on".to_string(), "off".to_string()]);

        let swing_horizontal_mode_state_topic = f.text("swing_horizontal_mode_state_topic")?;
        let swing_horizontal_mode_state_template = f.text("swing_horizontal_mode_state_template")?;
        let swing_horizontal_mode_command_topic = f.text("swing_horizontal_mode_command_topic")?;
        let swing_horizontal_mode_command_template = f.text("swing_horizontal_mode_command_template")?;
        let swing_horizontal_modes = parse_string_list(f, "swing_horizontal_modes")?
            .unwrap_or_else(|| vec!["on".to_string(), "off".to_string()]);

        let preset_mode_command_topic = f.text("preset_mode_command_topic")?;
        let preset_modes_opt = parse_string_list(f, "preset_modes")?;
        if preset_mode_command_topic.is_some() != preset_modes_opt.is_some() {
            return Err("preset_mode_command_topic and preset_modes must be specified together".into());
        }
        let raw_presets = preset_modes_opt.unwrap_or_default();
        if raw_presets.iter().any(|m| m == "none") {
            return Err("preset_modes must not include preset mode 'none'".into());
        }
        let preset_modes = if raw_presets.is_empty() {
            Vec::new()
        } else {
            let mut out = vec!["none".to_string()];
            out.extend(raw_presets);
            out
        };
        let preset_mode_state_topic = f.text("preset_mode_state_topic")?;
        let preset_mode_value_template = f.text("preset_mode_value_template")?;
        let preset_mode_command_template = f.text("preset_mode_command_template")?;

        let native_fahrenheit = match f.text("temperature_unit")?.as_deref() {
            None | Some("C" | "c") => false,
            Some("F" | "f") => true,
            Some(u) => return Err(format!("invalid temperature_unit {u}")),
        };
        let precision = match parse_opt_float(f, "precision")? {
            None => 0.1,
            Some(p) if (p - 0.1).abs() < f64::EPSILON || (p - 0.5).abs() < f64::EPSILON || (p - 1.0).abs() < f64::EPSILON => p,
            Some(p) => return Err(format!("precision {p} must be 0.1, 0.5, or 1.0")),
        };
        let min_temp_explicit = parse_opt_float(f, "min_temp")?;
        let max_temp_explicit = parse_opt_float(f, "max_temp")?;
        let min_temp = min_temp_explicit.unwrap_or_else(|| if native_fahrenheit { c_to_f(DEFAULT_MIN_TEMP_C) } else { DEFAULT_MIN_TEMP_C });
        let max_temp = max_temp_explicit.unwrap_or_else(|| if native_fahrenheit { c_to_f(DEFAULT_MAX_TEMP_C) } else { DEFAULT_MAX_TEMP_C });
        let init_temp = parse_opt_float(f, "initial")?
            .unwrap_or_else(|| if native_fahrenheit { c_to_f(DEFAULT_INIT_TEMP_C) } else { DEFAULT_INIT_TEMP_C });
        let temp_step = parse_opt_float(f, "temp_step")?.unwrap_or(1.0);

        let mut features = TURN_OFF | TURN_ON;
        if temperature_state_topic.is_some() || temperature_command_topic.is_some() {
            features |= TARGET_TEMPERATURE;
        }
        if temperature_low_state_topic.is_some()
            || temperature_low_command_topic.is_some()
            || temperature_high_state_topic.is_some()
            || temperature_high_command_topic.is_some()
        {
            features |= TARGET_TEMPERATURE_RANGE;
        }
        if target_humidity_command_topic.is_some() {
            features |= TARGET_HUMIDITY;
        }
        if fan_mode_state_topic.is_some() || fan_mode_command_topic.is_some() {
            features |= FAN_MODE;
        }
        if preset_mode_command_topic.is_some() {
            features |= PRESET_MODE;
        }
        if swing_mode_state_topic.is_some() || swing_mode_command_topic.is_some() {
            features |= SWING_MODE;
        }
        if swing_horizontal_mode_state_topic.is_some() || swing_horizontal_mode_command_topic.is_some() {
            features |= SWING_HORIZONTAL_MODE;
        }

        // Capabilities
        p.capabilities.insert("hvac_modes".into(), json!(hvac_modes));
        p.capabilities.insert("temperature_unit".into(), json!("°C"));
        p.capabilities.insert("min_temp".into(), display_temp_value(min_temp, native_fahrenheit, precision, min_temp_explicit.is_none()));
        p.capabilities.insert("max_temp".into(), display_temp_value(max_temp, native_fahrenheit, precision, max_temp_explicit.is_none()));
        if temp_step != 0.0 {
            p.capabilities.insert("target_temp_step".into(), json!(temp_step));
        }
        if features & TARGET_HUMIDITY != 0 {
            p.capabilities.insert("min_humidity".into(), json!(min_humidity));
            p.capabilities.insert("max_humidity".into(), json!(max_humidity));
        }
        if features & FAN_MODE != 0 {
            p.capabilities.insert("fan_modes".into(), json!(fan_modes));
        }
        if features & PRESET_MODE != 0 {
            p.capabilities.insert("preset_modes".into(), json!(preset_modes));
        }
        if features & SWING_MODE != 0 {
            p.capabilities.insert("swing_modes".into(), json!(swing_modes));
        }
        if features & SWING_HORIZONTAL_MODE != 0 {
            p.capabilities.insert("swing_horizontal_modes".into(), json!(swing_horizontal_modes));
        }
        p.fixed.insert("supported_features".into(), json!(features));

        let target_temperature = if temperature_state_topic.is_none() || optimistic { Some(init_temp) } else { None };
        let target_temp_low = if temperature_low_state_topic.is_none() || optimistic { Some(init_temp) } else { None };
        let target_temp_high = if temperature_high_state_topic.is_none() || optimistic { Some(init_temp) } else { None };
        let fan_mode = if fan_mode_state_topic.is_none() || optimistic { Some("low".into()) } else { None };
        let swing_mode = if swing_mode_state_topic.is_none() || optimistic { Some("off".into()) } else { None };
        let swing_horizontal_mode = if swing_horizontal_mode_state_topic.is_none() || optimistic { Some("off".into()) } else { None };
        let hvac_mode = if (mode_state_topic.is_none() || optimistic) && !hvac_modes.is_empty() {
            if hvac_modes.iter().any(|m| m == "off") {
                Some("off".into())
            } else {
                Some(hvac_modes[0].clone())
            }
        } else {
            None
        };
        let preset_mode = if preset_mode_command_topic.is_some() { Some("none".into()) } else { None };

        let single_and_range_setpoints = hvac_modes.iter().any(|m| m == "heat_cool")
            && hvac_modes.iter().any(|m| m == "heat" || m == "cool");

        Ok(Climate {
            optimistic,
            retain,
            payload_on,
            payload_off,
            value_template,
            power_command_topic,
            power_command_template,
            action_topic,
            action_template,
            current_humidity_topic,
            current_humidity_template,
            current_temperature_topic,
            current_temperature_template,
            mode_state_topic,
            mode_state_template,
            mode_command_topic,
            mode_command_template,
            hvac_modes,
            temperature_state_topic,
            temperature_state_template,
            temperature_command_topic,
            temperature_command_template,
            temperature_low_state_topic,
            temperature_low_state_template,
            temperature_low_command_topic,
            temperature_low_command_template,
            temperature_high_state_topic,
            temperature_high_state_template,
            temperature_high_command_topic,
            temperature_high_command_template,
            target_humidity_state_topic,
            target_humidity_state_template,
            target_humidity_command_topic,
            target_humidity_command_template,
            min_humidity,
            max_humidity,
            fan_mode_state_topic,
            fan_mode_state_template,
            fan_mode_command_topic,
            fan_mode_command_template,
            fan_modes,
            swing_mode_state_topic,
            swing_mode_state_template,
            swing_mode_command_topic,
            swing_mode_command_template,
            swing_modes,
            swing_horizontal_mode_state_topic,
            swing_horizontal_mode_state_template,
            swing_horizontal_mode_command_topic,
            swing_horizontal_mode_command_template,
            swing_horizontal_modes,
            preset_mode_state_topic,
            preset_mode_value_template,
            preset_mode_command_topic,
            preset_mode_command_template,
            preset_modes,
            native_fahrenheit,
            precision,
            min_temp,
            max_temp,
            temp_step,
            single_and_range_setpoints,
            features,
            hvac_mode,
            hvac_action: None,
            current_temperature: None,
            target_temperature,
            target_temp_low,
            target_temp_high,
            parked_target_temperature: None,
            parked_target_temperature_range: None,
            current_humidity: None,
            target_humidity: None,
            fan_mode,
            swing_mode,
            swing_horizontal_mode,
            preset_mode,
            intermediates: Vec::new(),
        })
    }

    fn state_topic(&self) -> Option<&str> {
        None
    }

    fn other_topics(&self) -> Vec<&str> {
        [
            self.action_topic.as_deref(),
            self.current_humidity_topic.as_deref(),
            self.current_temperature_topic.as_deref(),
            self.mode_state_topic.as_deref(),
            self.temperature_state_topic.as_deref(),
            self.temperature_low_state_topic.as_deref(),
            self.temperature_high_state_topic.as_deref(),
            self.target_humidity_state_topic.as_deref(),
            self.fan_mode_state_topic.as_deref(),
            self.swing_mode_state_topic.as_deref(),
            self.swing_horizontal_mode_state_topic.as_deref(),
            self.preset_mode_state_topic.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        let mut out = Vec::new();
        if let Some(t) = Tpl::value(&self.value_template) {
            out.push(t);
        }
        let pairs: [(&str, &str, Option<&str>); 22] = [
            ("action_template", ACTION_VAL_SUFFIX, self.action_template.as_deref()),
            ("current_humidity_template", CURR_HUM_VAL_SUFFIX, self.current_humidity_template.as_deref()),
            ("current_temperature_template", CURR_TEMP_VAL_SUFFIX, self.current_temperature_template.as_deref()),
            ("mode_state_template", MODE_VAL_SUFFIX, self.mode_state_template.as_deref()),
            ("mode_command_template", MODE_CMD_SUFFIX, self.mode_command_template.as_deref()),
            ("power_command_template", POW_CMD_SUFFIX, self.power_command_template.as_deref()),
            ("temperature_state_template", TEMP_VAL_SUFFIX, self.temperature_state_template.as_deref()),
            ("temperature_command_template", TEMP_CMD_SUFFIX, self.temperature_command_template.as_deref()),
            ("temperature_low_state_template", TEMP_LO_VAL_SUFFIX, self.temperature_low_state_template.as_deref()),
            ("temperature_low_command_template", TEMP_LO_CMD_SUFFIX, self.temperature_low_command_template.as_deref()),
            ("temperature_high_state_template", TEMP_HI_VAL_SUFFIX, self.temperature_high_state_template.as_deref()),
            ("temperature_high_command_template", TEMP_HI_CMD_SUFFIX, self.temperature_high_command_template.as_deref()),
            ("target_humidity_state_template", HUM_VAL_SUFFIX, self.target_humidity_state_template.as_deref()),
            ("target_humidity_command_template", HUM_CMD_SUFFIX, self.target_humidity_command_template.as_deref()),
            ("fan_mode_state_template", FAN_VAL_SUFFIX, self.fan_mode_state_template.as_deref()),
            ("fan_mode_command_template", FAN_CMD_SUFFIX, self.fan_mode_command_template.as_deref()),
            ("swing_mode_state_template", SWING_VAL_SUFFIX, self.swing_mode_state_template.as_deref()),
            ("swing_mode_command_template", SWING_CMD_SUFFIX, self.swing_mode_command_template.as_deref()),
            ("swing_horizontal_mode_state_template", SWING_H_VAL_SUFFIX, self.swing_horizontal_mode_state_template.as_deref()),
            ("swing_horizontal_mode_command_template", SWING_H_CMD_SUFFIX, self.swing_horizontal_mode_command_template.as_deref()),
            ("preset_mode_value_template", PRESET_VAL_SUFFIX, self.preset_mode_value_template.as_deref()),
            ("preset_mode_command_template", PRESET_CMD_SUFFIX, self.preset_mode_command_template.as_deref()),
        ];
        for (key, suffix, src) in pairs {
            if let Some(source) = src {
                out.push(Tpl { key: key.into(), suffix: suffix.into(), source });
            }
        }
        out
    }

    fn assumed_state(&self) -> bool {
        false
    }

    fn carry_over(&mut self, old: &Climate, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        if old.hvac_mode.is_some() {
            self.hvac_mode = old.hvac_mode.clone();
        }
        self.hvac_action = old.hvac_action.clone();
        self.current_temperature = old.current_temperature;
        if old.target_temperature.is_some() {
            self.target_temperature = old.target_temperature;
        }
        if old.target_temp_low.is_some() {
            self.target_temp_low = old.target_temp_low;
        }
        if old.target_temp_high.is_some() {
            self.target_temp_high = old.target_temp_high;
        }
        self.parked_target_temperature = old.parked_target_temperature;
        self.parked_target_temperature_range = old.parked_target_temperature_range;
        self.current_humidity = old.current_humidity;
        self.target_humidity = old.target_humidity;
        if old.fan_mode.is_some() {
            self.fan_mode = old.fan_mode.clone();
        }
        if old.swing_mode.is_some() {
            self.swing_mode = old.swing_mode.clone();
        }
        if old.swing_horizontal_mode.is_some() {
            self.swing_horizontal_mode = old.swing_horizontal_mode.clone();
        }
        if old.preset_mode.is_some() {
            self.preset_mode = old.preset_mode.clone();
        }
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        let before = (self.snapshot(), self.hvac_action.clone(), self.current_temperature, self.current_humidity);

        if self.current_temperature_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(v) = self.parse_float_msg(self.current_temperature_template.is_some(), CURR_TEMP_VAL_SUFFIX, payload, cx)
        {
            self.current_temperature = v;
        }

        if self.current_humidity_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(v) = self.parse_float_msg(self.current_humidity_template.is_some(), CURR_HUM_VAL_SUFFIX, payload, cx)
        {
            self.current_humidity = v;
        }

        if self.target_humidity_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(v) = self.parse_float_msg(self.target_humidity_state_template.is_some(), HUM_VAL_SUFFIX, payload, cx)
        {
            self.target_humidity = v.map(HumidityVal::Float);
        }

        if self.temperature_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(v) = self.parse_float_msg(self.temperature_state_template.is_some(), TEMP_VAL_SUFFIX, payload, cx)
        {
            self.target_temperature = v;
            if v.is_some() {
                self.park_range_setpoints();
            }
        }

        if self.temperature_low_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(v) = self.parse_float_msg(self.temperature_low_state_template.is_some(), TEMP_LO_VAL_SUFFIX, payload, cx)
        {
            self.target_temp_low = v;
            if v.is_some() {
                self.park_single_setpoint();
            }
        }

        if self.temperature_high_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(v) = self.parse_float_msg(self.temperature_high_state_template.is_some(), TEMP_HI_VAL_SUFFIX, payload, cx)
        {
            self.target_temp_high = v;
            if v.is_some() {
                self.park_single_setpoint();
            }
        }

        if self.action_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = self.read_topic(self.action_template.is_some(), ACTION_VAL_SUFFIX, payload, cx)
            && !said.is_empty()
        {
            if said.as_ref() == "None" {
                self.hvac_action = None;
            } else if VALID_HVAC_ACTIONS.contains(&said.as_ref()) {
                self.hvac_action = Some(said.into_owned());
            }
        }

        if self.mode_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = self.read_topic(self.mode_state_template.is_some(), MODE_VAL_SUFFIX, payload, cx)
            && !said.is_empty()
        {
            if said.as_ref() == "None" {
                self.hvac_mode = None;
            } else if self.hvac_modes.iter().any(|m| m == said.as_ref()) {
                self.hvac_mode = Some(said.into_owned());
            }
        }

        if self.fan_mode_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = self.read_topic(self.fan_mode_state_template.is_some(), FAN_VAL_SUFFIX, payload, cx)
            && !said.is_empty()
        {
            if said.as_ref() == "None" {
                self.fan_mode = None;
            } else if self.fan_modes.iter().any(|m| m == said.as_ref()) {
                self.fan_mode = Some(said.into_owned());
            }
        }

        if self.swing_mode_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = self.read_topic(self.swing_mode_state_template.is_some(), SWING_VAL_SUFFIX, payload, cx)
            && !said.is_empty()
        {
            if said.as_ref() == "None" {
                self.swing_mode = None;
            } else if self.swing_modes.iter().any(|m| m == said.as_ref()) {
                self.swing_mode = Some(said.into_owned());
            }
        }

        if self.swing_horizontal_mode_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = self.read_topic(self.swing_horizontal_mode_state_template.is_some(), SWING_H_VAL_SUFFIX, payload, cx)
            && !said.is_empty()
        {
            if said.as_ref() == "None" {
                self.swing_horizontal_mode = None;
            } else if self.swing_horizontal_modes.iter().any(|m| m == said.as_ref()) {
                self.swing_horizontal_mode = Some(said.into_owned());
            }
        }

        if self.preset_mode_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = self.read_topic(self.preset_mode_value_template.is_some(), PRESET_VAL_SUFFIX, payload, cx)
        {
            if said.as_ref() == "none" || said.as_ref() == "None" {
                self.preset_mode = Some("none".into());
            } else if !said.is_empty() && self.preset_modes.iter().any(|m| m == said.as_ref()) {
                self.preset_mode = Some(said.into_owned());
            }
        }

        before != (self.snapshot(), self.hvac_action.clone(), self.current_temperature, self.current_humidity)
    }

    fn shown(&self) -> Option<&str> {
        self.hvac_mode.as_deref()
    }

    fn attributes(&self, a: &mut Map<String, Value>) {
        let fmt_opt = |opt: Option<f64>| match opt {
            None => Value::Null,
            Some(v) => display_temp_value(v, self.native_fahrenheit, self.precision, false),
        };
        a.insert("current_temperature".into(), fmt_opt(self.current_temperature));
        if self.features & TARGET_TEMPERATURE != 0 {
            a.insert("temperature".into(), fmt_opt(self.target_temperature));
        }
        if self.features & TARGET_TEMPERATURE_RANGE != 0 {
            a.insert("target_temp_high".into(), fmt_opt(self.target_temp_high));
            a.insert("target_temp_low".into(), fmt_opt(self.target_temp_low));
        }
        if let Some(h) = self.current_humidity {
            a.insert("current_humidity".into(), json!(h));
        }
        if self.features & TARGET_HUMIDITY != 0 {
            a.insert("humidity".into(), self.target_humidity.map_or(Value::Null, HumidityVal::to_json));
        }
        if self.features & FAN_MODE != 0 {
            a.insert("fan_mode".into(), json!(self.fan_mode));
        }
        if let Some(act) = &self.hvac_action {
            a.insert("hvac_action".into(), json!(act));
        }
        if self.features & PRESET_MODE != 0 {
            a.insert("preset_mode".into(), json!(self.preset_mode));
        }
        if self.features & SWING_MODE != 0 {
            a.insert("swing_mode".into(), json!(self.swing_mode));
        }
        if self.features & SWING_HORIZONTAL_MODE != 0 {
            a.insert("swing_horizontal_mode".into(), json!(self.swing_horizontal_mode));
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        self.intermediates.clear();
        match call {
            Call::SetHvacMode(mode) => {
                if !self.hvac_modes.iter().any(|m| m == mode) {
                    return Ok(Some(cx.refuse_raw(format!(
                        "HVAC mode {mode} is not valid. Valid HVAC modes are: {}",
                        self.hvac_modes.join(", ")
                    ))));
                }
                match self.apply_set_hvac_mode(mode, cx) {
                    Ok((msg, wrote)) => Ok(Some(cx.send_raw(self.retain, msg.into_iter().collect(), wrote, None))),
                    Err(e) => Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                }
            }
            Call::SetTemperature { temperature, target_temp_low, target_temp_high, hvac_mode } => {
                if let Some(r) = self.require(TARGET_TEMPERATURE | TARGET_TEMPERATURE_RANGE, true, "set_temperature", cx) {
                    return Ok(Some(r));
                }
                if temperature.is_some() && self.features & TARGET_TEMPERATURE == 0 {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Entity {} does not support setting a single target temperature",
                        cx.entity_id
                    ))));
                }
                if (target_temp_low.is_some() || target_temp_high.is_some()) && self.features & TARGET_TEMPERATURE_RANGE == 0 {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Entity {} does not support setting a target temperature range",
                        cx.entity_id
                    ))));
                }
                if let (Some(lo), Some(hi)) = (target_temp_low, target_temp_high)
                    && lo > hi
                {
                    return Ok(Some(cx.refuse_raw("Target temperature low cannot be higher than target temperature high".into())));
                }
                let temp_native = match temperature {
                    Some(t) => match self.check_temp_range(*t) {
                        Ok(v) => Some(v),
                        Err(msg) => return Ok(Some(cx.refuse_raw(msg))),
                    },
                    None => None,
                };
                let lo_native = match target_temp_low {
                    Some(t) => match self.check_temp_range(*t) {
                        Ok(v) => Some(v),
                        Err(msg) => return Ok(Some(cx.refuse_raw(msg))),
                    },
                    None => None,
                };
                let hi_native = match target_temp_high {
                    Some(t) => match self.check_temp_range(*t) {
                        Ok(v) => Some(v),
                        Err(msg) => return Ok(Some(cx.refuse_raw(msg))),
                    },
                    None => None,
                };

                let mut messages = Vec::new();
                let mut writes = Vec::new();
                let mut template_err: Option<String> = None;

                if let Some(mode) = hvac_mode {
                    match self.apply_set_hvac_mode(mode, cx) {
                        Ok((msg, wrote)) => {
                            if let Some(m) = msg {
                                messages.push(m);
                            }
                            if wrote {
                                writes.push(self.snapshot());
                            }
                        }
                        Err(e) => template_err = Some(e),
                    }
                }

                let mut temp_wrote = false;
                if template_err.is_none()
                    && let Some(t) = temp_native
                {
                    let mut ok = true;
                    if let Some(topic) = &self.temperature_command_topic {
                        match self.render_cmd(
                            self.temperature_command_template.is_some(),
                            TEMP_CMD_SUFFIX,
                            minijinja::Value::from(t),
                            py_repr_float(t),
                            cx,
                        ) {
                            Ok(p) => messages.push((topic.clone(), p)),
                            Err(e) => {
                                template_err = Some(e);
                                ok = false;
                            }
                        }
                    }
                    if ok && (self.optimistic || self.temperature_state_topic.is_none()) {
                        self.target_temperature = Some(t);
                        self.park_range_setpoints();
                        temp_wrote = true;
                    }
                }
                if template_err.is_none()
                    && let Some(lo) = lo_native
                {
                    let mut ok = true;
                    if let Some(topic) = &self.temperature_low_command_topic {
                        match self.render_cmd(
                            self.temperature_low_command_template.is_some(),
                            TEMP_LO_CMD_SUFFIX,
                            minijinja::Value::from(lo),
                            py_repr_float(lo),
                            cx,
                        ) {
                            Ok(p) => messages.push((topic.clone(), p)),
                            Err(e) => {
                                template_err = Some(e);
                                ok = false;
                            }
                        }
                    }
                    if ok && (self.optimistic || self.temperature_low_state_topic.is_none()) {
                        self.target_temp_low = Some(lo);
                        self.park_single_setpoint();
                        temp_wrote = true;
                    }
                }
                if template_err.is_none()
                    && let Some(hi) = hi_native
                {
                    let mut ok = true;
                    if let Some(topic) = &self.temperature_high_command_topic {
                        match self.render_cmd(
                            self.temperature_high_command_template.is_some(),
                            TEMP_HI_CMD_SUFFIX,
                            minijinja::Value::from(hi),
                            py_repr_float(hi),
                            cx,
                        ) {
                            Ok(p) => messages.push((topic.clone(), p)),
                            Err(e) => {
                                template_err = Some(e);
                                ok = false;
                            }
                        }
                    }
                    if ok && (self.optimistic || self.temperature_high_state_topic.is_none()) {
                        self.target_temp_high = Some(hi);
                        self.park_single_setpoint();
                        temp_wrote = true;
                    }
                }

                if template_err.is_none() && temp_wrote {
                    writes.push(self.snapshot());
                }
                let write_state = !writes.is_empty();
                if writes.len() > 1 {
                    writes.pop();
                    self.intermediates = writes;
                }
                Ok(Some(cx.send_raw(self.retain, messages, write_state, template_err)))
            }
            Call::SetHumidity(hum) => {
                if let Some(r) = self.require(TARGET_HUMIDITY, false, "set_humidity", cx) {
                    return Ok(Some(r));
                }
                let hf = *hum as f64;
                if hf < self.min_humidity || hf > self.max_humidity {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Provided humidity {hum} is not valid. Accepted range is {} to {}",
                        py_repr_float(self.min_humidity),
                        py_repr_float(self.max_humidity),
                    ))));
                }
                let msg = if let Some(topic) = &self.target_humidity_command_topic {
                    let payload = match self.render_cmd(
                        self.target_humidity_command_template.is_some(),
                        HUM_CMD_SUFFIX,
                        minijinja::Value::from(*hum),
                        hum.to_string(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    vec![(topic.clone(), payload)]
                } else {
                    vec![]
                };
                let wrote = self.optimistic || self.target_humidity_state_topic.is_none();
                if wrote {
                    self.target_humidity = Some(HumidityVal::Int(*hum));
                }
                Ok(Some(cx.send_raw(self.retain, msg, wrote, None)))
            }
            Call::SetFanMode(mode) => {
                if let Some(r) = self.require(FAN_MODE, false, "set_fan_mode", cx) {
                    return Ok(Some(r));
                }
                if !self.fan_modes.iter().any(|m| m == mode) {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Fan mode {mode} is not valid. Valid fan modes are: {}",
                        self.fan_modes.join(", ")
                    ))));
                }
                let msg = if let Some(topic) = &self.fan_mode_command_topic {
                    let payload = match self.render_cmd(
                        self.fan_mode_command_template.is_some(),
                        FAN_CMD_SUFFIX,
                        minijinja::Value::from(mode.as_str()),
                        mode.clone(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    vec![(topic.clone(), payload)]
                } else {
                    vec![]
                };
                let wrote = self.optimistic || self.fan_mode_state_topic.is_none();
                if wrote {
                    self.fan_mode = Some(mode.clone());
                }
                Ok(Some(cx.send_raw(self.retain, msg, wrote, None)))
            }
            Call::SetSwingMode(mode) => {
                if let Some(r) = self.require(SWING_MODE, false, "set_swing_mode", cx) {
                    return Ok(Some(r));
                }
                if !self.swing_modes.iter().any(|m| m == mode) {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Swing mode {mode} is not valid. Valid swing modes are: {}",
                        self.swing_modes.join(", ")
                    ))));
                }
                let msg = if let Some(topic) = &self.swing_mode_command_topic {
                    let payload = match self.render_cmd(
                        self.swing_mode_command_template.is_some(),
                        SWING_CMD_SUFFIX,
                        minijinja::Value::from(mode.as_str()),
                        mode.clone(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    vec![(topic.clone(), payload)]
                } else {
                    vec![]
                };
                let wrote = self.optimistic || self.swing_mode_state_topic.is_none();
                if wrote {
                    self.swing_mode = Some(mode.clone());
                }
                Ok(Some(cx.send_raw(self.retain, msg, wrote, None)))
            }
            Call::SetSwingHorizontalMode(mode) => {
                if let Some(r) = self.require(SWING_HORIZONTAL_MODE, false, "set_swing_horizontal_mode", cx) {
                    return Ok(Some(r));
                }
                if !self.swing_horizontal_modes.iter().any(|m| m == mode) {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Swing horizontal mode {mode} is not valid. Valid swing horizontal modes are: {}",
                        self.swing_horizontal_modes.join(", ")
                    ))));
                }
                let msg = if let Some(topic) = &self.swing_horizontal_mode_command_topic {
                    let payload = match self.render_cmd(
                        self.swing_horizontal_mode_command_template.is_some(),
                        SWING_H_CMD_SUFFIX,
                        minijinja::Value::from(mode.as_str()),
                        mode.clone(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    vec![(topic.clone(), payload)]
                } else {
                    vec![]
                };
                let wrote = self.optimistic || self.swing_horizontal_mode_state_topic.is_none();
                if wrote {
                    self.swing_horizontal_mode = Some(mode.clone());
                }
                Ok(Some(cx.send_raw(self.retain, msg, wrote, None)))
            }
            Call::SetPresetMode(mode) => {
                if let Some(r) = self.require(PRESET_MODE, false, "set_preset_mode", cx) {
                    return Ok(Some(r));
                }
                if !self.preset_modes.iter().any(|m| m == mode) {
                    return Ok(Some(cx.refuse_raw(format!(
                        "Preset mode {mode} is not valid. Valid preset modes are: {}",
                        self.preset_modes.join(", ")
                    ))));
                }
                let msg = if let Some(topic) = &self.preset_mode_command_topic {
                    let payload = match self.render_cmd(
                        self.preset_mode_command_template.is_some(),
                        PRESET_CMD_SUFFIX,
                        minijinja::Value::from(mode.as_str()),
                        mode.clone(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    vec![(topic.clone(), payload)]
                } else {
                    vec![]
                };
                let wrote = self.optimistic || self.preset_mode_state_topic.is_none();
                if wrote {
                    self.preset_mode = Some(mode.clone());
                }
                Ok(Some(cx.send_raw(self.retain, msg, wrote, None)))
            }
            Call::TurnOn(_) => {
                if let Some(topic) = &self.power_command_topic {
                    let payload = match self.render_cmd(
                        self.power_command_template.is_some(),
                        POW_CMD_SUFFIX,
                        minijinja::Value::from(self.payload_on.as_str()),
                        self.payload_on.clone(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    return Ok(Some(cx.send_raw(self.retain, vec![(topic.clone(), payload)], false, None)));
                }
                let target = if self.hvac_modes.len() == 2 && self.hvac_modes.iter().any(|m| m == "off") {
                    self.hvac_modes.iter().find(|m| m.as_str() != "off").cloned()
                } else {
                    ["heat_cool", "heat", "cool"]
                        .into_iter()
                        .find(|cand| self.hvac_modes.iter().any(|m| m == cand))
                        .map(str::to_string)
                };
                let Some(mode) = target else { return Err(Crash) };
                match self.apply_set_hvac_mode(&mode, cx) {
                    Ok((msg, wrote)) => Ok(Some(cx.send_raw(self.retain, msg.into_iter().collect(), wrote, None))),
                    Err(e) => Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                }
            }
            Call::TurnOff(_) => {
                if let Some(topic) = &self.power_command_topic {
                    let payload = match self.render_cmd(
                        self.power_command_template.is_some(),
                        POW_CMD_SUFFIX,
                        minijinja::Value::from(self.payload_off.as_str()),
                        self.payload_off.clone(),
                        cx,
                    ) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    };
                    let wrote = self.optimistic;
                    if wrote {
                        self.hvac_mode = Some("off".into());
                    }
                    return Ok(Some(cx.send_raw(self.retain, vec![(topic.clone(), payload)], wrote, None)));
                }
                if !self.hvac_modes.iter().any(|m| m == "off") {
                    return Err(Crash);
                }
                match self.apply_set_hvac_mode("off", cx) {
                    Ok((msg, wrote)) => Ok(Some(cx.send_raw(self.retain, msg.into_iter().collect(), wrote, None))),
                    Err(e) => Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                }
            }
            Call::Toggle(_) => {
                if self.hvac_mode.as_deref() == Some("off") {
                    self.command(&Call::TurnOn(Default::default()), cx)
                } else {
                    self.command(&Call::TurnOff(Default::default()), cx)
                }
            }
            _ => Ok(None),
        }
    }

    type Assumed = ClimateAssumed;

    fn assumed(&self) -> ClimateAssumed {
        self.snapshot()
    }

    fn set_assumed(&mut self, assumed: ClimateAssumed) {
        self.hvac_mode = assumed.hvac_mode;
        self.target_temperature = assumed.target_temperature;
        self.target_temp_low = assumed.target_temp_low;
        self.target_temp_high = assumed.target_temp_high;
        self.parked_target_temperature = assumed.parked_target_temperature;
        self.parked_target_temperature_range = assumed.parked_target_temperature_range;
        self.target_humidity = assumed.target_humidity;
        self.fan_mode = assumed.fan_mode;
        self.swing_mode = assumed.swing_mode;
        self.swing_horizontal_mode = assumed.swing_horizontal_mode;
        self.preset_mode = assumed.preset_mode;
    }

    fn take_intermediates(&mut self) -> Vec<ClimateAssumed> {
        std::mem::take(&mut self.intermediates)
    }

    fn assume(&mut self, now: &ClimateAssumed, was: &ClimateAssumed, moment: Moment) {
        if moment != Moment::AllSent {
            return;
        }
        if now.hvac_mode != was.hvac_mode {
            self.hvac_mode = now.hvac_mode.clone();
        }
        if now.target_temperature != was.target_temperature {
            self.target_temperature = now.target_temperature;
        }
        if now.target_temp_low != was.target_temp_low {
            self.target_temp_low = now.target_temp_low;
        }
        if now.target_temp_high != was.target_temp_high {
            self.target_temp_high = now.target_temp_high;
        }
        if now.parked_target_temperature != was.parked_target_temperature {
            self.parked_target_temperature = now.parked_target_temperature;
        }
        if now.parked_target_temperature_range != was.parked_target_temperature_range {
            self.parked_target_temperature_range = now.parked_target_temperature_range;
        }
        if now.target_humidity != was.target_humidity {
            self.target_humidity = now.target_humidity;
        }
        if now.fan_mode != was.fan_mode {
            self.fan_mode = now.fan_mode.clone();
        }
        if now.swing_mode != was.swing_mode {
            self.swing_mode = now.swing_mode.clone();
        }
        if now.swing_horizontal_mode != was.swing_horizontal_mode {
            self.swing_horizontal_mode = now.swing_horizontal_mode.clone();
        }
        if now.preset_mode != was.preset_mode {
            self.preset_mode = now.preset_mode.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::Call;
    use crate::mqtt::{Config, Kind, MqttEntity};
    use crate::template::Templates;
    use proptest::prelude::*;

    #[test]
    fn climate_validates_modes_humidity_and_presets() {
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "modes": ["bogus"]})).is_err());
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "target_humidity_state_topic": "h"})).is_err());
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "min_humidity": 80, "max_humidity": 50})).is_err());
        assert!(Config::parse(
            Kind::Climate,
            &json!({"name": "H", "preset_mode_command_topic": "p", "preset_modes": ["none"]})
        ).is_err());
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "precision": 0.25})).is_err());

        // M1: Accept case-insensitive C/F, reject °C/°F.
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "temperature_unit": "f"})).is_ok());
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "temperature_unit": "c"})).is_ok());
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "temperature_unit": "°F"})).is_err());
        assert!(Config::parse(Kind::Climate, &json!({"name": "H", "temperature_unit": "°C"})).is_err());

        // M6: min_humidity: 0 is valid; optimistic set_humidity emits integer.
        let cfg = Config::parse(
            Kind::Climate,
            &json!({"name": "H", "min_humidity": 0, "target_humidity_command_topic": "h/set"}),
        )
        .unwrap();
        let mut e = MqttEntity::new(cfg);
        let cmd = e.command(&Call::SetHumidity(55)).unwrap().unwrap();
        assert!(cmd.refused.is_none());
        assert_eq!(e.attributes()["humidity"], json!(55));
        assert!(e.attributes()["humidity"].is_i64());

        // H4: precision=1.0 with min_temp=10.6, max_temp=29.4 accepts 10.7 and 29.3.
        let cfg = Config::parse(
            Kind::Climate,
            &json!({"name": "H", "min_temp": 10.6, "max_temp": 29.4, "precision": 1.0, "temperature_command_topic": "t/set"}),
        )
        .unwrap();
        let mut e = MqttEntity::new(cfg);
        for t in [10.7, 29.3] {
            let cmd = e
                .command(&Call::SetTemperature {
                    temperature: Some(t),
                    target_temp_low: None,
                    target_temp_high: None,
                    hvac_mode: None,
                })
                .unwrap()
                .unwrap();
            assert!(cmd.refused.is_none(), "expected {t} accepted, got {:?}", cmd.refused);
        }

        // H5: non-optimistic temperature_state_topic is not parked by optimistic set_hvac_mode.
        let cfg = Config::parse(
            Kind::Climate,
            &json!({
                "name": "H",
                "modes": ["off", "heat", "cool", "heat_cool"],
                "mode_command_topic": "m/set",
                "temperature_state_topic": "t",
                "temperature_low_command_topic": "tl/set",
                "temperature_high_command_topic": "th/set"
            }),
        )
        .unwrap();
        let mut e = MqttEntity::new(cfg);
        assert!(e.on_message("t", "22.0", &Templates::default(), "k"));
        assert_eq!(e.attributes()["temperature"], json!(22.0));
        let _ = e.command(&Call::SetHvacMode("heat_cool".into())).unwrap().unwrap();
        assert_eq!(e.attributes()["temperature"], json!(22.0));

        // L1: banker's rounding for precision 0.1 (20.25 -> 20.2).
        assert_eq!(display_temp_value(20.25, false, 0.1, false), json!(20.2));

        // Default climate has features = 384 (TURN_ON | TURN_OFF), min=7, max=35.
        let cfg = Config::parse(Kind::Climate, &json!({"name": "H"})).unwrap();
        assert_eq!(cfg.fixed["supported_features"], json!(384));
        assert_eq!(cfg.capabilities["min_temp"], json!(7));
        assert_eq!(cfg.capabilities["max_temp"], json!(35));
    }

    proptest! {
        #[test]
        fn climate_c_f_roundtrip_and_display_finite(c in -40.0f64..100.0) {
            let f = c_to_f(c);
            let back = f_to_c(f);
            prop_assert!((back - c).abs() < 1e-9);
            for prec in [0.1, 0.5, 1.0] {
                let v = display_temp_f64(c, false, prec);
                prop_assert!(v.is_finite());
            }
        }
    }
}

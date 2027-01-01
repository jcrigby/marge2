//! Home Assistant input helpers (`input_boolean`, `input_text`, `input_number`,
//! `input_select`, `input_datetime`): YAML configuration parsing, state/attribute
//! rendering, restore rules, reload updates, and pure service transitions.

use std::collections::HashSet;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use regex_automata::meta::Regex;
use regex_automata::{Anchored, Input};
use serde_json::{Map, Value, json};

use crate::number::py_float;
use crate::scene::is_valid_slug;
use crate::zone::Zone;

/// The five YAML input helper domains.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HelperDomain {
    InputBoolean,
    InputText,
    InputNumber,
    InputSelect,
    InputDatetime,
}

impl HelperDomain {
    pub const ALL: [Self; 5] = [
        Self::InputBoolean,
        Self::InputText,
        Self::InputNumber,
        Self::InputSelect,
        Self::InputDatetime,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InputBoolean => "input_boolean",
            Self::InputText => "input_text",
            Self::InputNumber => "input_number",
            Self::InputSelect => "input_select",
            Self::InputDatetime => "input_datetime",
        }
    }

    pub fn file_name(self) -> &'static str {
        match self {
            Self::InputBoolean => "input_boolean.yaml",
            Self::InputText => "input_text.yaml",
            Self::InputNumber => "input_number.yaml",
            Self::InputSelect => "input_select.yaml",
            Self::InputDatetime => "input_datetime.yaml",
        }
    }

    pub fn from_domain(domain: &str) -> Option<Self> {
        match domain {
            "input_boolean" => Some(Self::InputBoolean),
            "input_text" => Some(Self::InputText),
            "input_number" => Some(Self::InputNumber),
            "input_select" => Some(Self::InputSelect),
            "input_datetime" => Some(Self::InputDatetime),
            _ => None,
        }
    }
}

/// Error returned when a helper service call fails validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperError {
    /// HA `vol.Invalid` / `probatio.Invalid`: REST returns `400: Bad Request`.
    Invalid(String),
    /// HA `ServiceValidationError`: REST returns `400 {"message": "..."}`.
    Validation(String),
}

// --------------------------------------------------------------------------
// Common YAML validation helpers

fn cv_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn cv_boolean(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" => Some(true),
            "0" | "false" | "no" | "off" | "disable" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn cv_float(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => py_float(s),
        _ => None,
    }
    .filter(|f| f.is_finite())
}

fn cv_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(*b as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn cv_icon(v: &Value) -> Result<String, String> {
    let s = cv_string(v).ok_or("icon must be text")?;
    let t = s.trim();
    if t.contains(':') && !t.chars().any(char::is_whitespace) {
        Ok(t.to_string())
    } else {
        Err(format!("Icons should be specified in the form \"prefix:name\", got {s:?}"))
    }
}

fn check_slug(object_id: &str) -> Result<(), String> {
    if !is_valid_slug(object_id) {
        return Err(format!("invalid slug {object_id:?}"));
    }
    Ok(())
}

fn check_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("extra keys not allowed @ data['{k}']"));
        }
    }
    Ok(())
}

fn opt_name(obj: &Map<String, Value>) -> Result<Option<String>, String> {
    match obj.get("name") {
        None => Ok(None),
        Some(v) => cv_string(v).map(Some).ok_or_else(|| "name must be text".into()),
    }
}

fn opt_icon(obj: &Map<String, Value>) -> Result<Option<String>, String> {
    match obj.get("icon") {
        None => Ok(None),
        Some(v) => cv_icon(v).map(Some),
    }
}

fn insert_common_attrs(attrs: &mut Map<String, Value>, name: Option<&str>, icon: Option<&str>) {
    attrs.insert("editable".into(), Value::Bool(false));
    if let Some(n) = name
        && !n.is_empty()
    {
        attrs.insert("friendly_name".into(), json!(n));
    }
    if let Some(ic) = icon {
        attrs.insert("icon".into(), json!(ic));
    }
}

/// Format a finite float as Home Assistant's `Entity._stringify_state` does:
/// Python's `f"{v:.15}"` (15 significant digits; switches to scientific notation
/// when exponent < -4 or >= 14; fixed notation always contains `.0` for integers).
pub fn format_ha_float(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let neg = v.is_sign_negative();
    let abs = v.abs();
    // Format with 14 digits after decimal in scientific notation => 15 significant digits.
    let sci = format!("{abs:.14e}");
    let (mantissa, exp_str) = sci.split_once('e').expect("scientific format");
    let exp: i32 = exp_str.parse().expect("exponent");
    // Strip dot to get 15 significant digits.
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let trimmed = digits.trim_end_matches('0');
    let sig = if trimmed.is_empty() { "0" } else { trimmed };

    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if (-4..14).contains(&exp) {
        if exp >= 0 {
            let int_len = (exp as usize) + 1;
            if sig.len() <= int_len {
                out.push_str(sig);
                for _ in 0..(int_len - sig.len()) {
                    out.push('0');
                }
                out.push_str(".0");
            } else {
                out.push_str(&sig[..int_len]);
                out.push('.');
                out.push_str(&sig[int_len..]);
            }
        } else {
            out.push_str("0.");
            for _ in 0..((-exp - 1) as usize) {
                out.push('0');
            }
            out.push_str(sig);
        }
    } else {
        if sig.len() == 1 {
            out.push_str(sig);
        } else {
            out.push_str(&sig[..1]);
            out.push('.');
            out.push_str(&sig[1..]);
        }
        out.push('e');
        if exp >= 0 {
            out.push('+');
            out.push_str(&format!("{exp:02}"));
        } else {
            out.push('-');
            out.push_str(&format!("{:02}", -exp));
        }
    }
    out
}

// --------------------------------------------------------------------------
// 1. input_boolean

#[derive(Clone, Debug, PartialEq)]
pub struct InputBooleanConfig {
    pub object_id: String,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub initial: Option<bool>,
}

impl InputBooleanConfig {
    pub fn parse(object_id: &str, v: &Value) -> Result<Self, String> {
        check_slug(object_id)?;
        let empty = Map::new();
        let obj = match v {
            Value::Null => &empty,
            Value::Object(m) => m,
            _ => return Err(format!("input_boolean.{object_id}: expected a dictionary or null")),
        };
        check_keys(obj, &["name", "initial", "icon"])?;
        let name = opt_name(obj)?;
        let icon = opt_icon(obj)?;
        let initial = match obj.get("initial") {
            None => None,
            Some(v) => Some(cv_boolean(v).ok_or("invalid boolean value @ data['initial']")?),
        };
        Ok(Self { object_id: object_id.to_string(), name, icon, initial })
    }
}

#[derive(Clone, Debug)]
pub struct InputBoolean {
    pub config: InputBooleanConfig,
    pub is_on: bool,
}

impl InputBoolean {
    pub fn new(config: InputBooleanConfig, restored: Option<&str>) -> Self {
        let is_on = match config.initial {
            Some(b) => b,
            None => restored == Some("on"),
        };
        Self { config, is_on }
    }

    pub fn update_config(&mut self, config: InputBooleanConfig) {
        self.config = config;
    }

    pub fn turn_on(&mut self) {
        self.is_on = true;
    }

    pub fn turn_off(&mut self) {
        self.is_on = false;
    }

    pub fn toggle(&mut self) {
        self.is_on = !self.is_on;
    }

    pub fn state_and_attrs(&self) -> (String, Map<String, Value>) {
        let state = if self.is_on { "on" } else { "off" }.to_string();
        let mut attrs = Map::new();
        insert_common_attrs(&mut attrs, self.config.name.as_deref(), self.config.icon.as_deref());
        (state, attrs)
    }
}

// --------------------------------------------------------------------------
// 2. input_text

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextMode {
    Text,
    Password,
}

impl TextMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Password => "password",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputTextConfig {
    pub object_id: String,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub unit_of_measurement: Option<String>,
    pub initial: Option<String>,
    pub min: usize,
    pub max: usize,
    pub pattern: Option<String>,
    pub mode: TextMode,
}

impl InputTextConfig {
    pub fn parse(object_id: &str, v: &Value) -> Result<Self, String> {
        check_slug(object_id)?;
        let empty = Map::new();
        let obj = match v {
            Value::Null => &empty,
            Value::Object(m) => m,
            _ => return Err(format!("input_text.{object_id}: expected a dictionary or null")),
        };
        check_keys(obj, &["name", "min", "max", "initial", "icon", "unit_of_measurement", "pattern", "mode"])?;
        let name = opt_name(obj)?;
        let icon = opt_icon(obj)?;
        let unit_of_measurement = match obj.get("unit_of_measurement") {
            None => None,
            Some(v) => Some(cv_string(v).ok_or("unit_of_measurement must be text")?),
        };
        let min_i = match obj.get("min") {
            None => 0,
            Some(v) => cv_int(v).ok_or("expected int @ data['min']")?,
        };
        if !(0..=255).contains(&min_i) {
            return Err("min must be between 0 and 255".into());
        }
        let max_i = match obj.get("max") {
            None => 100,
            Some(v) => cv_int(v).ok_or("expected int @ data['max']")?,
        };
        if !(1..=255).contains(&max_i) {
            return Err("max must be between 1 and 255".into());
        }
        let (min, max) = (min_i as usize, max_i as usize);
        if min > max {
            return Err(format!("Maximum length ({max}) is not greater than or equal to minimum length ({min})"));
        }
        let initial = match obj.get("initial") {
            None => None,
            Some(v) => {
                let s = cv_string(v).ok_or("initial must be text")?;
                let len = s.chars().count();
                if len < min || len > max {
                    return Err(format!("Initial value has length {len}, outside {min}..={max}"));
                }
                Some(s)
            }
        };
        let pattern = match obj.get("pattern") {
            None => None,
            Some(v) => {
                let p = cv_string(v).ok_or("pattern must be text")?;
                Regex::new(&p).map_err(|e| format!("invalid or unsupported pattern {p:?}: {e}"))?;
                Some(p)
            }
        };
        let mode = match obj.get("mode") {
            None => TextMode::Text,
            Some(v) => match cv_string(v).as_deref() {
                Some("text") => TextMode::Text,
                Some("password") => TextMode::Password,
                _ => return Err("mode must be 'text' or 'password'".into()),
            },
        };
        Ok(Self { object_id: object_id.to_string(), name, icon, unit_of_measurement, initial, min, max, pattern, mode })
    }
}

#[derive(Clone, Debug)]
pub struct InputText {
    pub config: InputTextConfig,
    compiled: Option<Regex>,
    pub value: Option<String>,
}

impl InputText {
    fn compile(pattern: Option<&str>) -> Option<Regex> {
        pattern.and_then(|p| Regex::new(p).ok())
    }

    fn is_valid_with(min: usize, max: usize, compiled: Option<&Regex>, val: &str) -> bool {
        let len = val.chars().count();
        if len < min || len > max {
            return false;
        }
        if let Some(re) = compiled {
            // Python `re.Pattern.match` is anchored at the start of the string.
            let input = Input::new(val).anchored(Anchored::Yes);
            if !re.is_match(input) {
                return false;
            }
        }
        true
    }

    pub fn new(config: InputTextConfig, restored: Option<&str>) -> Self {
        let compiled = Self::compile(config.pattern.as_deref());
        let valid_initial = config
            .initial
            .as_deref()
            .filter(|s| Self::is_valid_with(config.min, config.max, compiled.as_ref(), s))
            .map(str::to_string);
        let value = if valid_initial.is_some() {
            valid_initial
        } else {
            restored
                .filter(|s| *s != "unknown" && *s != "unavailable")
                .filter(|s| Self::is_valid_with(config.min, config.max, compiled.as_ref(), s))
                .map(str::to_string)
        };
        Self { config, compiled, value }
    }

    pub fn update_config(&mut self, config: InputTextConfig) {
        let compiled = Self::compile(config.pattern.as_deref());
        if let Some(cur) = &self.value
            && !Self::is_valid_with(config.min, config.max, compiled.as_ref(), cur)
        {
            self.value = config
                .initial
                .as_deref()
                .filter(|s| Self::is_valid_with(config.min, config.max, compiled.as_ref(), s))
                .map(str::to_string);
        }
        self.config = config;
        self.compiled = compiled;
    }

    /// Returns `true` if accepted and updated, `false` if invalid (HA logs a
    /// warning and returns 200 without modifying state).
    pub fn set_value(&mut self, val: String) -> bool {
        if !Self::is_valid_with(self.config.min, self.config.max, self.compiled.as_ref(), &val) {
            return false;
        }
        self.value = Some(val);
        true
    }

    pub fn state_and_attrs(&self) -> (String, Map<String, Value>) {
        let state = self.value.clone().unwrap_or_else(|| "unknown".into());
        let mut attrs = Map::new();
        insert_common_attrs(&mut attrs, self.config.name.as_deref(), self.config.icon.as_deref());
        attrs.insert("min".into(), json!(self.config.min));
        attrs.insert("max".into(), json!(self.config.max));
        attrs.insert(
            "pattern".into(),
            self.config.pattern.as_ref().map_or(Value::Null, |p| json!(p)),
        );
        attrs.insert("mode".into(), json!(self.config.mode.as_str()));
        if let Some(uom) = &self.config.unit_of_measurement {
            attrs.insert("unit_of_measurement".into(), json!(uom));
        }
        (state, attrs)
    }
}

// --------------------------------------------------------------------------
// 3. input_number

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberMode {
    Slider,
    Box,
}

impl NumberMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Slider => "slider",
            Self::Box => "box",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputNumberConfig {
    pub object_id: String,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub unit_of_measurement: Option<String>,
    pub device_class: Option<String>,
    pub initial: Option<f64>,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub mode: NumberMode,
}

impl InputNumberConfig {
    pub fn parse(object_id: &str, v: &Value) -> Result<Self, String> {
        check_slug(object_id)?;
        let obj = v
            .as_object()
            .ok_or_else(|| format!("input_number.{object_id}: expected a dictionary"))?;
        check_keys(
            obj,
            &["name", "min", "max", "initial", "step", "icon", "unit_of_measurement", "device_class", "mode"],
        )?;
        let min = obj
            .get("min")
            .ok_or("required key not provided @ data['min']")
            .and_then(|v| cv_float(v).ok_or("expected float @ data['min']"))?;
        let max = obj
            .get("max")
            .ok_or("required key not provided @ data['max']")
            .and_then(|v| cv_float(v).ok_or("expected float @ data['max']"))?;
        if min >= max {
            return Err(format!("Maximum value ({max}) is not greater than minimum value ({min})"));
        }
        let step = match obj.get("step") {
            None => 1.0,
            Some(v) => cv_float(v).ok_or("expected float @ data['step']")?,
        };
        if step < 1e-9 {
            return Err("step must be at least 1e-9".into());
        }
        let initial = match obj.get("initial") {
            None => None,
            Some(v) => {
                let f = cv_float(v).ok_or("expected float @ data['initial']")?;
                if f < min || f > max {
                    return Err(format!("Initial value {f} not in range {min}..={max}"));
                }
                Some(f)
            }
        };
        let name = opt_name(obj)?;
        let icon = opt_icon(obj)?;
        let unit_of_measurement = match obj.get("unit_of_measurement") {
            None => None,
            Some(v) => Some(cv_string(v).ok_or("unit_of_measurement must be text")?),
        };
        if obj.contains_key("device_class") {
            return Err("input_number device_class is not implemented".into());
        }
        let device_class = None;
        let mode = match obj.get("mode") {
            None => NumberMode::Slider,
            Some(v) => match cv_string(v).as_deref() {
                Some("slider") => NumberMode::Slider,
                Some("box") => NumberMode::Box,
                _ => return Err("mode must be 'slider' or 'box'".into()),
            },
        };
        Ok(Self {
            object_id: object_id.to_string(),
            name,
            icon,
            unit_of_measurement,
            device_class,
            initial,
            min,
            max,
            step,
            mode,
        })
    }
}

#[derive(Clone, Debug)]
pub struct InputNumber {
    pub config: InputNumberConfig,
    /// HA preserves `_initial_value` across `async_update_config` reloads.
    pub initial_attr: Option<f64>,
    pub value: f64,
}

impl InputNumber {
    pub fn new(config: InputNumberConfig, restored: Option<&str>) -> Self {
        let initial_attr = config.initial;
        let value = if let Some(init) = config.initial {
            init
        } else if let Some(r) = restored
            .and_then(py_float)
            .filter(|f| f.is_finite() && *f >= config.min && *f <= config.max)
        {
            r
        } else {
            config.min
        };
        Self { config, initial_attr, value }
    }

    pub fn update_config(&mut self, config: InputNumberConfig) {
        self.value = self.value.clamp(config.min, config.max);
        self.config = config;
    }

    pub fn set_value(&mut self, val: f64) -> Result<(), HelperError> {
        if !val.is_finite() || val < self.config.min || val > self.config.max {
            return Err(HelperError::Invalid(format!(
                "Invalid value for input_number.{}: {} (range {} - {})",
                self.config.object_id, val, self.config.min, self.config.max
            )));
        }
        self.value = val;
        Ok(())
    }

    pub fn increment(&mut self) {
        self.value = (self.value + self.config.step).min(self.config.max);
    }

    pub fn decrement(&mut self) {
        self.value = (self.value - self.config.step).max(self.config.min);
    }

    pub fn state_and_attrs(&self) -> (String, Map<String, Value>) {
        let state = format_ha_float(self.value);
        let mut attrs = Map::new();
        attrs.insert(
            "initial".into(),
            self.initial_attr.map_or(Value::Null, |v| json!(v)),
        );
        insert_common_attrs(&mut attrs, self.config.name.as_deref(), self.config.icon.as_deref());
        attrs.insert("min".into(), json!(self.config.min));
        attrs.insert("max".into(), json!(self.config.max));
        attrs.insert("step".into(), json!(self.config.step));
        attrs.insert("mode".into(), json!(self.config.mode.as_str()));
        if let Some(uom) = &self.config.unit_of_measurement {
            attrs.insert("unit_of_measurement".into(), json!(uom));
        }
        if let Some(dc) = &self.config.device_class {
            attrs.insert("device_class".into(), json!(dc));
        }
        (state, attrs)
    }
}

// --------------------------------------------------------------------------
// 4. input_select

#[derive(Clone, Debug, PartialEq)]
pub struct InputSelectConfig {
    pub object_id: String,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub initial: Option<String>,
    pub options: Vec<String>,
}

impl InputSelectConfig {
    pub fn parse(object_id: &str, v: &Value) -> Result<Self, String> {
        check_slug(object_id)?;
        let obj = v
            .as_object()
            .ok_or_else(|| format!("input_select.{object_id}: expected a dictionary"))?;
        check_keys(obj, &["name", "options", "initial", "icon"])?;
        let raw_opts = obj
            .get("options")
            .ok_or("required key not provided @ data['options']")?;
        let list: Vec<String> = match raw_opts {
            Value::Array(arr) => arr
                .iter()
                .map(|x| cv_string(x).ok_or_else(|| "option must be text".to_string()))
                .collect::<Result<_, _>>()?,
            other => vec![cv_string(other).ok_or("options must be a list of strings")?],
        };
        if list.is_empty() {
            return Err("options must not be empty".into());
        }
        // YAML deduplicates options preserving first-seen order (matching HA).
        let mut seen = HashSet::with_capacity(list.len());
        let mut options = Vec::with_capacity(list.len());
        for o in list {
            if seen.insert(o.clone()) {
                options.push(o);
            }
        }
        let initial = match obj.get("initial") {
            None => None,
            Some(v) => {
                let s = cv_string(v).ok_or("initial must be text")?;
                if !options.contains(&s) {
                    return Err(format!("initial state {s:?} is not part of the options: {options:?}"));
                }
                Some(s)
            }
        };
        let name = opt_name(obj)?;
        let icon = opt_icon(obj)?;
        Ok(Self { object_id: object_id.to_string(), name, icon, initial, options })
    }
}

#[derive(Clone, Debug)]
pub struct InputSelect {
    pub config: InputSelectConfig,
    pub options: Vec<String>,
    pub current: Option<String>,
}

impl InputSelect {
    pub fn new(config: InputSelectConfig, restored: Option<&str>) -> Self {
        let options = config.options.clone();
        let current = if let Some(init) = &config.initial {
            Some(init.clone())
        } else if let Some(r) = restored.filter(|r| options.iter().any(|o| o == r)) {
            Some(r.to_string())
        } else {
            options.first().cloned()
        };
        Self { config, options, current }
    }

    pub fn update_config(&mut self, config: InputSelectConfig) {
        self.options = config.options.clone();
        self.config = config;
        // HA does NOT reset current_option if removed; state becomes "unknown".
    }

    pub fn select_option(&mut self, opt: String) -> Result<(), HelperError> {
        if !self.options.contains(&opt) {
            return Err(HelperError::Validation(format!(
                "Option {opt} is not valid for input_select.{}. Valid options are: {}",
                self.config.object_id,
                self.options.join(", ")
            )));
        }
        self.current = Some(opt);
        Ok(())
    }

    pub fn select_first(&mut self) {
        if let Some(first) = self.options.first() {
            self.current = Some(first.clone());
        }
    }

    pub fn select_last(&mut self) {
        if let Some(last) = self.options.last() {
            self.current = Some(last.clone());
        }
    }

    pub fn select_next(&mut self, cycle: bool) {
        if self.options.is_empty() {
            return;
        }
        let Some(cur) = &self.current else {
            self.select_first();
            return;
        };
        let idx = self.options.iter().position(|o| o == cur).unwrap_or(0);
        let next = if idx + 1 >= self.options.len() {
            if cycle { 0 } else { self.options.len() - 1 }
        } else {
            idx + 1
        };
        self.current = Some(self.options[next].clone());
    }

    pub fn select_previous(&mut self, cycle: bool) {
        if self.options.is_empty() {
            return;
        }
        let Some(cur) = &self.current else {
            self.select_last();
            return;
        };
        let idx = self.options.iter().position(|o| o == cur).unwrap_or(0);
        let prev = if idx == 0 {
            if cycle { self.options.len() - 1 } else { 0 }
        } else {
            idx - 1
        };
        self.current = Some(self.options[prev].clone());
    }

    pub fn set_options(&mut self, new_options: Vec<String>) -> Result<(), HelperError> {
        if new_options.is_empty() {
            return Err(HelperError::Invalid("options must not be empty".into()));
        }
        let mut seen = HashSet::with_capacity(new_options.len());
        let mut dups = Vec::new();
        for o in &new_options {
            if !seen.insert(o.as_str()) && !dups.contains(&o.as_str()) {
                dups.push(o.as_str());
            }
        }
        if !dups.is_empty() {
            return Err(HelperError::Validation(format!(
                "Options for input_select.{} contain duplicates: {}",
                self.config.object_id,
                dups.join(", ")
            )));
        }
        self.options = new_options;
        if self.current.as_ref().is_none_or(|c| !self.options.contains(c)) {
            self.current = self.options.first().cloned();
        }
        Ok(())
    }

    pub fn state_and_attrs(&self) -> (String, Map<String, Value>) {
        let state = self
            .current
            .as_ref()
            .filter(|c| self.options.contains(c))
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        let mut attrs = Map::new();
        attrs.insert("options".into(), json!(self.options));
        insert_common_attrs(&mut attrs, self.config.name.as_deref(), self.config.icon.as_deref());
        (state, attrs)
    }
}

// --------------------------------------------------------------------------
// 5. input_datetime

pub fn parse_ha_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok()
}

fn parse_ascii_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

pub fn parse_ha_time(s: &str) -> Option<NaiveTime> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let h = parse_ascii_u32(parts[0])?;
    let m = parse_ascii_u32(parts[1])?;
    let sec = if parts.len() == 3 { parse_ascii_u32(parts[2])? } else { 0 };
    NaiveTime::from_hms_opt(h, m, sec)
}

fn parse_ha_time_with_frac(s: &str) -> Option<NaiveTime> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let h = parse_ascii_u32(parts[0])?;
    let m = parse_ascii_u32(parts[1])?;
    let (sec, nano) = if parts.len() == 3 {
        if let Some((whole, frac)) = parts[2].split_once('.') {
            let s = parse_ascii_u32(whole)?;
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let frac_trimmed = &frac[..frac.len().min(9)];
            let mut padded = frac_trimmed.to_string();
            while padded.len() < 9 {
                padded.push('0');
            }
            let n: u32 = padded.parse().ok()?;
            (s, n)
        } else {
            (parse_ascii_u32(parts[2])?, 0)
        }
    } else {
        (0, 0)
    };
    NaiveTime::from_hms_nano_opt(h, m, sec, nano)
}

/// Parse an ISO-8601 / HA datetime string, returning `(NaiveDateTime, Option<DateTime<Utc>>)`.
/// The `Option<DateTime<Utc>>` is `Some` when the input included an explicit timezone offset.
pub fn parse_ha_datetime(s: &str) -> Option<(NaiveDateTime, Option<DateTime<Utc>>)> {
    let s = s.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some((dt.naive_local(), Some(dt.with_timezone(&Utc))));
    }
    // Space separator with offset, e.g. "2026-01-01 12:00:00+02:00" or "Z"
    if let Some((d_part, t_part)) = s.split_once(' ').or_else(|| s.split_once('T')) {
        let normalized = format!("{d_part}T{t_part}");
        if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
            return Some((dt.naive_local(), Some(dt.with_timezone(&Utc))));
        }
        for fmt in [
            "%Y-%m-%dT%H:%M:%S%.f%:z",
            "%Y-%m-%dT%H:%M:%S%.f%#z",
            "%Y-%m-%dT%H:%M%:z",
            "%Y-%m-%dT%H:%M%#z",
        ] {
            if let Ok(dt) = DateTime::parse_from_str(&normalized, fmt) {
                return Some((dt.naive_local(), Some(dt.with_timezone(&Utc))));
            }
        }
        let date = parse_ha_date(d_part)?;
        let time = parse_ha_time_with_frac(t_part)?;
        return Some((NaiveDateTime::new(date, time), None));
    }
    None
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputDatetimeConfig {
    pub object_id: String,
    pub name: Option<String>,
    pub icon: Option<String>,
    pub has_date: bool,
    pub has_time: bool,
    pub initial: Option<String>,
}

impl InputDatetimeConfig {
    pub fn parse(object_id: &str, v: &Value) -> Result<Self, String> {
        check_slug(object_id)?;
        let obj = v
            .as_object()
            .ok_or_else(|| format!("input_datetime.{object_id}: expected a dictionary"))?;
        check_keys(obj, &["name", "has_date", "has_time", "icon", "initial"])?;
        let has_date = match obj.get("has_date") {
            None => false,
            Some(v) => cv_boolean(v).ok_or("invalid boolean @ data['has_date']")?,
        };
        let has_time = match obj.get("has_time") {
            None => false,
            Some(v) => cv_boolean(v).ok_or("invalid boolean @ data['has_time']")?,
        };
        if !has_date && !has_time {
            return Err("Entity needs at least a date or a time".into());
        }
        let name = opt_name(obj)?;
        let icon = opt_icon(obj)?;
        let initial = match obj.get("initial") {
            None => None,
            Some(v) => {
                let s = cv_string(v).ok_or("initial must be text")?;
                if s.is_empty() {
                    None
                } else {
                    // Validate initial syntax according to has_date / has_time.
                    let ok = match (has_date, has_time) {
                        (true, true) => parse_ha_datetime(&s).is_some(),
                        (true, false) => parse_ha_date(&s).is_some(),
                        (false, true) => parse_ha_time(&s).is_some(),
                        (false, false) => false,
                    };
                    if !ok {
                        return Err(format!("Could not parse initial value {s:?}"));
                    }
                    Some(s)
                }
            }
        };
        Ok(Self { object_id: object_id.to_string(), name, icon, has_date, has_time, initial })
    }
}

#[derive(Clone, Debug, Default)]
pub struct SetDatetimeArgs {
    pub date: Option<NaiveDate>,
    pub time: Option<NaiveTime>,
    pub datetime: Option<NaiveDateTime>,
    pub timestamp: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct InputDatetime {
    pub config: InputDatetimeConfig,
    /// Stored as local `(NaiveDate, NaiveTime)` in the hub's configured timezone.
    pub current: NaiveDateTime,
}

impl InputDatetime {
    fn parse_initial(has_date: bool, has_time: bool, s: &str, now_local: NaiveDateTime, tz: &Zone) -> Option<NaiveDateTime> {
        match (has_date, has_time) {
            (true, true) => {
                let (naive, aware) = parse_ha_datetime(s)?;
                Some(match aware {
                    Some(utc) => tz.shown(utc),
                    None => naive,
                })
            }
            (true, false) => {
                let d = parse_ha_date(s)?;
                Some(NaiveDateTime::new(d, NaiveTime::MIN))
            }
            (false, true) => {
                let t = parse_ha_time(s)?;
                Some(NaiveDateTime::new(now_local.date(), t))
            }
            (false, false) => None,
        }
    }

    pub fn new(config: InputDatetimeConfig, restored: Option<&str>, now: DateTime<Utc>, tz: &Zone) -> Self {
        let now_local = tz.shown(now);
        let default_dt = NaiveDateTime::new(now_local.date(), NaiveTime::MIN);
        let current = if let Some(init) = &config.initial {
            Self::parse_initial(config.has_date, config.has_time, init, now_local, tz).unwrap_or(default_dt)
        } else if let Some(r) = restored {
            Self::parse_initial(config.has_date, config.has_time, r, now_local, tz).unwrap_or(default_dt)
        } else {
            default_dt
        };
        Self { config, current }
    }

    pub fn update_config(&mut self, config: InputDatetimeConfig) {
        self.config = config;
    }

    pub fn set_datetime(&mut self, args: SetDatetimeArgs, tz: &Zone) -> Result<(), HelperError> {
        let (mut date, mut time) = if let Some(ts) = args.timestamp {
            if !ts.is_finite() {
                return Err(HelperError::Invalid("timestamp out of range".into()));
            }
            let floor = ts.floor();
            let mut secs = floor as i64;
            let mut micros = ((ts - floor) * 1e6).round() as u32;
            if micros >= 1_000_000 {
                secs = secs.checked_add(1).ok_or_else(|| HelperError::Invalid("timestamp out of range".into()))?;
                micros = 0;
            }
            let utc = DateTime::from_timestamp(secs, micros * 1000)
                .ok_or_else(|| HelperError::Invalid("timestamp out of range".into()))?;
            if !(1..=9999).contains(&utc.year()) {
                return Err(HelperError::Invalid("timestamp out of range".into()));
            }
            let local = tz.shown(utc);
            if !(1..=9999).contains(&local.year()) {
                return Err(HelperError::Invalid("timestamp out of range".into()));
            }
            (Some(local.date()), Some(local.time()))
        } else if let Some(dt) = args.datetime {
            // HA takes `.date()` and `.time()` verbatim without converting tz.
            (Some(dt.date()), Some(dt.time()))
        } else {
            (args.date, args.time)
        };
        if !self.config.has_date {
            date = None;
        }
        if !self.config.has_time {
            time = None;
        }
        if date.is_none() && time.is_none() {
            return Err(HelperError::Invalid("Nothing to set".into()));
        }
        let final_date = date.unwrap_or_else(|| self.current.date());
        let final_time = time.unwrap_or_else(|| self.current.time());
        self.current = NaiveDateTime::new(final_date, final_time);
        Ok(())
    }

    pub fn state_and_attrs(&self, tz: &Zone) -> (String, Map<String, Value>) {
        let d = self.current.date();
        let t = self.current.time();
        let state = match (self.config.has_date, self.config.has_time) {
            (true, true) => format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                d.year(),
                d.month(),
                d.day(),
                t.hour(),
                t.minute(),
                t.second()
            ),
            (true, false) => format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day()),
            (false, true) => format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second()),
            (false, false) => "unknown".into(),
        };
        let mut attrs = Map::new();
        attrs.insert("has_date".into(), Value::Bool(self.config.has_date));
        attrs.insert("has_time".into(), Value::Bool(self.config.has_time));
        insert_common_attrs(&mut attrs, self.config.name.as_deref(), self.config.icon.as_deref());
        if self.config.has_date {
            attrs.insert("year".into(), json!(d.year()));
            attrs.insert("month".into(), json!(d.month()));
            attrs.insert("day".into(), json!(d.day()));
        }
        if self.config.has_time {
            attrs.insert("hour".into(), json!(t.hour()));
            attrs.insert("minute".into(), json!(t.minute()));
            attrs.insert("second".into(), json!(t.second()));
        }
        if self.config.has_time && !self.config.has_date {
            let secs: i64 = (t.hour() as i64) * 3600 + (t.minute() as i64) * 60 + (t.second() as i64);
            attrs.insert("timestamp".into(), json!(secs));
        } else if self.config.has_date && !self.config.has_time {
            let midnight = NaiveDateTime::new(d, NaiveTime::MIN);
            attrs.insert("timestamp".into(), json!(tz.to_timestamp(midnight)));
        } else if self.config.has_date && self.config.has_time {
            attrs.insert("timestamp".into(), json!(tz.to_timestamp(self.current)));
        }
        (state, attrs)
    }
}

// --------------------------------------------------------------------------
// YAML file loaders

#[cfg(feature = "yaml")]
fn load_map<T>(text: &str, domain: &str, parse: impl Fn(&str, &Value) -> Result<T, String>) -> Result<Vec<T>, String> {
    match crate::yaml::read_mapping(text)? {
        crate::yaml::MappingDocument::Empty => Ok(Vec::new()),
        crate::yaml::MappingDocument::Mapping(entries) => {
            let mut out = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let val = v.map_err(|e| format!("{domain}.{k}: {e}"))?;
                let parsed = parse(&k, &val).map_err(|e| format!("{domain}.{k}: {e}"))?;
                out.push(parsed);
            }
            Ok(out)
        }
        crate::yaml::MappingDocument::Other => Err(format!("{domain}.yaml must be a mapping")),
    }
}

#[cfg(feature = "yaml")]
pub fn load_input_booleans(text: &str) -> Result<Vec<InputBooleanConfig>, String> {
    load_map(text, "input_boolean", InputBooleanConfig::parse)
}

#[cfg(feature = "yaml")]
pub fn load_input_texts(text: &str) -> Result<Vec<InputTextConfig>, String> {
    load_map(text, "input_text", InputTextConfig::parse)
}

#[cfg(feature = "yaml")]
pub fn load_input_numbers(text: &str) -> Result<Vec<InputNumberConfig>, String> {
    load_map(text, "input_number", InputNumberConfig::parse)
}

#[cfg(feature = "yaml")]
pub fn load_input_selects(text: &str) -> Result<Vec<InputSelectConfig>, String> {
    load_map(text, "input_select", InputSelectConfig::parse)
}

#[cfg(feature = "yaml")]
pub fn load_input_datetimes(text: &str) -> Result<Vec<InputDatetimeConfig>, String> {
    load_map(text, "input_datetime", InputDatetimeConfig::parse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn format_ha_float_matches_python() {
        assert_eq!(format_ha_float(0.0), "0.0");
        assert_eq!(format_ha_float(-0.0), "-0.0");
        assert_eq!(format_ha_float(1.0), "1.0");
        assert_eq!(format_ha_float(20.0), "20.0");
        assert_eq!(format_ha_float(21.25), "21.25");
        assert_eq!(format_ha_float(0.1 + 0.2), "0.3");
        assert_eq!(format_ha_float(1e-4), "0.0001");
        assert_eq!(format_ha_float(1e-5), "1e-05");
        assert_eq!(format_ha_float(1e14), "1e+14");
        assert_eq!(format_ha_float(1.5e15), "1.5e+15");
        assert_eq!(format_ha_float(-3.5), "-3.5");
    }

    #[test]
    fn input_text_regex_match_is_start_anchored() {
        let cfg = InputTextConfig::parse("g", &json!({"min": 2, "max": 10, "pattern": "[a-z]+"})).unwrap();
        let mut t = InputText::new(cfg, None);
        assert_eq!(t.state_and_attrs().0, "unknown");
        assert!(!t.set_value("a".into())); // too short
        assert!(!t.set_value("1234".into())); // doesn't match start
        assert!(t.set_value("abc123".into())); // start-anchored match succeeds
        assert_eq!(t.state_and_attrs().0, "abc123");

        // Invalid or unsupported regex patterns are rejected loudly at parse time.
        assert!(InputTextConfig::parse("bad", &json!({"pattern": "[unclosed"})).is_err());
        assert!(InputTextConfig::parse("la", &json!({"pattern": "(?=abc)[a-z]+"})).is_err());

        // Unimplemented device_class on input_number is rejected loudly at parse time.
        assert!(InputNumberConfig::parse("n", &json!({"min": 0, "max": 10, "device_class": "temperature"})).is_err());
    }

    #[test]
    fn input_select_cycle_and_duplicates() {
        let cfg = InputSelectConfig::parse("s", &json!({"options": ["a", "b", "a", "c"]})).unwrap();
        assert_eq!(cfg.options, vec!["a", "b", "c"]);
        let mut s = InputSelect::new(cfg, None);
        assert_eq!(s.state_and_attrs().0, "a");
        s.select_previous(false);
        assert_eq!(s.state_and_attrs().0, "a");
        s.select_previous(true);
        assert_eq!(s.state_and_attrs().0, "c");
        s.select_next(true);
        assert_eq!(s.state_and_attrs().0, "a");
        assert!(s.set_options(vec!["x".into(), "x".into()]).is_err());
        s.set_options(vec!["x".into(), "y".into()]).unwrap();
        assert_eq!(s.state_and_attrs().0, "x");
    }

    #[test]
    fn input_datetime_partial_updates_and_timestamps() {
        let tz = Zone::utc();
        let now = DateTime::from_timestamp(1_767_225_600, 0).unwrap();
        let cfg = InputDatetimeConfig::parse(
            "appt",
            &json!({"has_date": true, "has_time": true, "initial": "2026-06-01 14:30:00"}),
        )
        .unwrap();
        let mut dt = InputDatetime::new(cfg, None, now, &tz);
        dt.set_datetime(SetDatetimeArgs { date: parse_ha_date("2026-07-04"), ..Default::default() }, &tz)
            .unwrap();
        let (st, attrs) = dt.state_and_attrs(&tz);
        assert_eq!(st, "2026-07-04 14:30:00");
        assert_eq!(attrs["year"], json!(2026));
        assert_eq!(attrs["month"], json!(7));
        assert_eq!(attrs["day"], json!(4));
        assert_eq!(attrs["hour"], json!(14));
        assert_eq!(attrs["minute"], json!(30));
        assert_eq!(attrs["second"], json!(0));

        // Fractional timestamp preserves microseconds in timestamp attribute.
        dt.set_datetime(SetDatetimeArgs { timestamp: Some(1_780_000_000.5), ..Default::default() }, &tz)
            .unwrap();
        assert_eq!(dt.state_and_attrs(&tz).1["timestamp"], json!(1_780_000_000.5));

        // Years outside 1..=9999 are rejected.
        let ny = Zone::named("America/New_York").unwrap();
        assert!(dt.set_datetime(SetDatetimeArgs { timestamp: Some(1e12), ..Default::default() }, &ny).is_err());
        assert!(dt.set_datetime(SetDatetimeArgs { timestamp: Some(-1e11), ..Default::default() }, &ny).is_err());

        // Strict HA parse_time rejects fractional seconds and leading '+'.
        assert!(parse_ha_time("08:15:30.5").is_none());
        assert!(parse_ha_time("+8:+15:+30").is_none());
        assert!(parse_ha_time("08:15:30").is_some());
        // While parse_ha_datetime still accepts fractional seconds.
        assert!(parse_ha_datetime("2026-01-01 08:15:30.5").is_some());
    }

    proptest! {
        #[test]
        fn input_number_inc_dec_always_stays_in_bounds(
            min in -1000.0f64..1000.0,
            span in 0.1f64..1000.0,
            step in 0.01f64..500.0,
            ops in proptest::collection::vec(any::<bool>(), 0..30),
        ) {
            let max = min + span;
            let cfg = InputNumberConfig {
                object_id: "n".into(),
                name: None,
                icon: None,
                unit_of_measurement: None,
                device_class: None,
                initial: None,
                min,
                max,
                step,
                mode: NumberMode::Slider,
            };
            let mut n = InputNumber::new(cfg, None);
            for inc in ops {
                if inc { n.increment(); } else { n.decrement(); }
                prop_assert!(n.value >= min && n.value <= max);
                let s = format_ha_float(n.value);
                prop_assert!(py_float(&s).is_some());
            }
        }
    }
}

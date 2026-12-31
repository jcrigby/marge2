//! MQTT cover (`homeassistant/cover/.../config`), ported from
//! Home Assistant's `components/mqtt/cover.py` and `components/cover/entity.py`.

use serde_json::{Map, Value, json};

use super::entity::Command;
use super::fields::Fields;
use super::json_light::{Crash, py_int_text};
use super::names::COVER_CLASSES;
use super::platform::{Cx, Meta, Moment, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::call::Call;
use crate::color::py_round;
use crate::number::py_float;

/// Overflow-free `ranged_value_to_percentage((closed + 1, open), val)` in `f64`.
fn cover_ranged_to_pct(closed: i64, open: i64, val: f64) -> i64 {
    let c = closed as f64;
    let range = open as f64 - c;
    ((val - c) * 100.0 / range).floor() as i64
}

/// Overflow-free `percentage_to_ranged_value((closed + 1, open), pct)` in `f64`.
fn cover_pct_to_ranged(closed: i64, open: i64, pct: u8) -> f64 {
    let c = closed as f64;
    let range = open as f64 - c;
    (pct as f64) * range / 100.0 + c
}

const OPEN: u64 = 1;
const CLOSE: u64 = 2;
const SET_POSITION: u64 = 4;
const STOP: u64 = 8;
const OPEN_TILT: u64 = 16;
const CLOSE_TILT: u64 = 32;
const STOP_TILT: u64 = 64;
const SET_TILT_POSITION: u64 = 128;
const TILT_FEATURES: u64 = OPEN_TILT | CLOSE_TILT | STOP_TILT | SET_TILT_POSITION;

const POS_VAL_SUFFIX: &str = "\u{1}pos_val";
const POS_CMD_SUFFIX: &str = "\u{1}pos_cmd";
const TILT_VAL_SUFFIX: &str = "\u{1}tilt_val";
const TILT_CMD_SUFFIX: &str = "\u{1}tilt_cmd";

#[derive(Clone, Debug, PartialEq)]
pub struct CoverAssumed {
    is_closed: Option<bool>,
    is_opening: bool,
    is_closing: bool,
    current_position: Option<u8>,
    current_tilt_position: Option<u8>,
    last_toggle_open: bool,
}

/// An MQTT cover.
#[derive(Clone, Debug)]
pub struct Cover {
    pub command_topic: Option<String>,
    pub state_topic: Option<String>,
    pub value_template: Option<String>,
    pub position_topic: Option<String>,
    pub position_template: Option<String>,
    pub set_position_topic: Option<String>,
    pub set_position_template: Option<String>,
    pub tilt_command_topic: Option<String>,
    pub tilt_command_template: Option<String>,
    pub tilt_status_topic: Option<String>,
    pub tilt_status_template: Option<String>,

    pub retain: bool,
    pub optimistic: bool,
    pub tilt_optimistic_config: bool,
    pub tilt_optimistic: bool,

    pub payload_open: Option<String>,
    pub payload_close: Option<String>,
    pub payload_stop: Option<String>,
    pub payload_stop_tilt: Option<String>,

    pub position_closed: i64,
    pub position_open: i64,

    pub state_closed: String,
    pub state_closing: String,
    pub state_open: String,
    pub state_opening: String,
    pub state_stopped: String,

    pub tilt_min: i64,
    pub tilt_max: i64,
    pub legacy_tilt: bool,
    pub tilt_opened_value: i64,
    pub tilt_closed_value: i64,
    pub legacy_closed_pct: u8,
    pub open_tilt_position: u8,
    pub closed_tilt_positions: Vec<u8>,
    pub tilt_start_angle: Option<i64>,
    pub tilt_end_angle: Option<i64>,

    pub features: u64,

    is_closed: Option<bool>,
    is_opening: bool,
    is_closing: bool,
    current_position: Option<u8>,
    current_tilt_position: Option<u8>,
    last_toggle_open: bool,
}

fn opt_nullable_text(f: &Fields, key: &str, default: &str) -> Result<Option<String>, String> {
    match f.get(key) {
        None => Ok(Some(default.to_string())),
        Some(Value::Null) => Ok(None),
        Some(_) => f.text(key),
    }
}

fn parse_i64(f: &Fields, key: &str, default: i64) -> Result<i64, String> {
    match f.get(key) {
        None => Ok(default),
        Some(v) => match v {
            Value::Number(n) => n.as_i64().ok_or_else(|| format!("{key} is not an integer")),
            Value::String(s) => py_int_text(s).ok_or_else(|| format!("{key} is not an integer")),
            _ => Err(format!("{key} is not an integer")),
        },
    }
}

fn parse_opt_i64(f: &Fields, key: &str) -> Result<Option<i64>, String> {
    match f.get(key) {
        None => Ok(None),
        Some(_) => parse_i64(f, key, 0).map(Some),
    }
}

impl Cover {
    fn snapshot(&self) -> CoverAssumed {
        CoverAssumed {
            is_closed: self.is_closed,
            is_opening: self.is_opening,
            is_closing: self.is_closing,
            current_position: self.current_position,
            current_tilt_position: self.current_tilt_position,
            last_toggle_open: self.last_toggle_open,
        }
    }

    fn require(&self, bits: u64, service: &str, cx: &Cx) -> Option<Command> {
        if (self.features & bits) == bits {
            None
        } else {
            Some(cx.refuse_raw(format!("Entity {} does not support action cover.{service}", cx.entity_id)))
        }
    }

    fn config_vars(&self) -> Map<String, Value> {
        let mut vars = Map::new();
        vars.insert("position_open".into(), json!(self.position_open));
        vars.insert("position_closed".into(), json!(self.position_closed));
        vars.insert("tilt_min".into(), json!(self.tilt_min));
        vars.insert("tilt_max".into(), json!(self.tilt_max));
        vars
    }

    fn update_state(&mut self, state: Option<&str>) {
        match state {
            Some("opening") => {
                self.is_closed = Some(false);
                self.is_opening = true;
                self.is_closing = false;
                self.last_toggle_open = true;
            }
            Some("closing") => {
                self.is_closed = Some(false);
                self.is_opening = false;
                self.is_closing = true;
                self.last_toggle_open = false;
            }
            Some("open") => {
                self.is_closed = Some(false);
                self.is_opening = false;
                self.is_closing = false;
            }
            Some("closed") => {
                self.is_closed = Some(true);
                self.is_opening = false;
                self.is_closing = false;
                self.last_toggle_open = true;
            }
            _ => {
                self.is_closed = None;
                self.is_opening = false;
                self.is_closing = false;
            }
        }
    }

    fn tilt_payload_received(&mut self, raw_num: f64) -> bool {
        let payload = py_round(raw_num);
        let in_range = (self.tilt_min <= payload && payload <= self.tilt_max)
            || (self.tilt_max <= payload && payload <= self.tilt_min);
        if !in_range {
            return false;
        }
        let pct = cover_ranged_to_pct(self.tilt_min, self.tilt_max, payload as f64).clamp(0, 100) as u8;
        if self.current_tilt_position != Some(pct) {
            self.current_tilt_position = Some(pct);
            return true;
        }
        false
    }

    fn closed_tilt_target(&self) -> u8 {
        if self.closed_tilt_positions.len() == 1 {
            return self.closed_tilt_positions[0];
        }
        if let (Some(start), Some(end)) = (self.tilt_start_angle, self.tilt_end_angle) {
            if start.abs() > end.abs() {
                return 0;
            }
            if end.abs() > start.abs() {
                return 100;
            }
        }
        if self.current_tilt_position.is_none_or(|p| p <= 50) { 0 } else { 100 }
    }

    fn set_tilt_position_cmd(&mut self, tilt_pct: u8, cx: &Cx) -> Command {
        let Some(topic) = self.tilt_command_topic.clone() else {
            return cx.send_raw(self.retain, vec![], false, None);
        };
        let tilt_ranged = py_round(cover_pct_to_ranged(self.tilt_min, self.tilt_max, tilt_pct));
        let payload = if self.tilt_command_template.is_some() {
            let mut vars = self.config_vars();
            vars.insert("tilt_position".into(), json!(tilt_pct));
            match cx.render_command(TILT_CMD_SUFFIX, minijinja::Value::from(tilt_ranged), vars) {
                Ok(p) => p,
                Err(e) => return cx.send_raw(self.retain, vec![], false, Some(e)),
            }
        } else {
            tilt_ranged.to_string()
        };
        if self.tilt_optimistic {
            self.current_tilt_position = Some(tilt_pct);
        }
        cx.send_raw(self.retain, vec![(topic, payload)], self.tilt_optimistic, None)
    }

    fn open_tilt_cmd(&mut self, cx: &Cx) -> Command {
        if !self.legacy_tilt {
            return self.set_tilt_position_cmd(self.open_tilt_position, cx);
        }
        let Some(topic) = self.tilt_command_topic.clone() else {
            return cx.send_raw(self.retain, vec![], false, None);
        };
        let val = self.tilt_opened_value;
        let payload = if self.tilt_command_template.is_some() {
            let mut vars = self.config_vars();
            vars.insert("tilt_position".into(), json!(val));
            match cx.render_command(TILT_CMD_SUFFIX, minijinja::Value::from(val), vars) {
                Ok(p) => p,
                Err(e) => return cx.send_raw(self.retain, vec![], false, Some(e)),
            }
        } else {
            val.to_string()
        };
        if self.tilt_optimistic {
            self.current_tilt_position = Some(self.open_tilt_position);
        }
        cx.send_raw(self.retain, vec![(topic, payload)], self.tilt_optimistic, None)
    }

    fn close_tilt_cmd(&mut self, cx: &Cx) -> Command {
        if !self.legacy_tilt {
            let target = self.closed_tilt_target();
            return self.set_tilt_position_cmd(target, cx);
        }
        let Some(topic) = self.tilt_command_topic.clone() else {
            return cx.send_raw(self.retain, vec![], false, None);
        };
        let val = self.tilt_closed_value;
        let payload = if self.tilt_command_template.is_some() {
            let mut vars = self.config_vars();
            vars.insert("tilt_position".into(), json!(val));
            match cx.render_command(TILT_CMD_SUFFIX, minijinja::Value::from(val), vars) {
                Ok(p) => p,
                Err(e) => return cx.send_raw(self.retain, vec![], false, Some(e)),
            }
        } else {
            val.to_string()
        };
        if self.tilt_optimistic {
            self.current_tilt_position = Some(self.legacy_closed_pct);
        }
        cx.send_raw(self.retain, vec![(topic, payload)], self.tilt_optimistic, None)
    }
}

impl Platform for Cover {
    const META: Meta = Meta {
        domain: "cover",
        default_name: "MQTT Cover",
        classes: COVER_CLASSES,
        lowercase_class: true,
        reserved: &[
            "current_position",
            "current_tilt_position",
            "open_tilt_position",
            "closed_tilt_positions",
            "tilt_start_angle",
            "tilt_end_angle",
        ],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Cover, String> {
        let state_topic = p.state_topic.take();
        let command_topic = f.text("command_topic")?;
        let value_template = f.text("value_template")?;
        let position_topic = f.text("position_topic")?;
        let position_template = f.text("position_template")?;
        let set_position_topic = f.text("set_position_topic")?;
        let set_position_template = f.text("set_position_template")?;
        let tilt_command_topic = f.text("tilt_command_topic")?;
        let tilt_command_template = f.text("tilt_command_template")?;
        let tilt_status_topic = f.text("tilt_status_topic")?;
        let tilt_status_template = f.text("tilt_status_template")?;

        if set_position_topic.is_some() && position_topic.is_none() {
            return Err("set_position_topic requires position_topic".into());
        }
        if value_template.is_some() && state_topic.is_none() {
            return Err("value_template requires state_topic".into());
        }
        if position_template.is_some() && position_topic.is_none() {
            return Err("position_template requires position_topic".into());
        }
        if set_position_template.is_some() && set_position_topic.is_none() {
            return Err("set_position_template requires set_position_topic".into());
        }
        if tilt_command_template.is_some() && tilt_command_topic.is_none() {
            return Err("tilt_command_template requires tilt_command_topic".into());
        }
        if tilt_status_template.is_some() && tilt_status_topic.is_none() {
            return Err("tilt_status_template requires tilt_status_topic".into());
        }

        let opt_flag = f.flag("optimistic", false)?;
        let tilt_optimistic_config = f.flag("tilt_optimistic", false)?;
        let retain = f.flag("retain", false)?;

        let payload_open = opt_nullable_text(f, "payload_open", "OPEN")?;
        let payload_close = opt_nullable_text(f, "payload_close", "CLOSE")?;
        let payload_stop = opt_nullable_text(f, "payload_stop", "STOP")?;
        let payload_stop_tilt = opt_nullable_text(f, "payload_stop_tilt", "STOP")?;

        let position_closed = parse_i64(f, "position_closed", 0)?;
        let position_open = parse_i64(f, "position_open", 100)?;
        if position_open == position_closed {
            return Err("position_open and position_closed must differ".into());
        }

        let state_closed = f.text("state_closed")?.unwrap_or_else(|| "closed".into());
        let state_closing = f.text("state_closing")?.unwrap_or_else(|| "closing".into());
        let state_open = f.text("state_open")?.unwrap_or_else(|| "open".into());
        let state_opening = f.text("state_opening")?.unwrap_or_else(|| "opening".into());
        let state_stopped = f.text("state_stopped")?.unwrap_or_else(|| "stopped".into());

        let tilt_min = parse_i64(f, "tilt_min", 0)?;
        let tilt_max = parse_i64(f, "tilt_max", 100)?;
        if tilt_max == tilt_min {
            return Err("tilt_min and tilt_max must differ".into());
        }

        let legacy_opened = parse_opt_i64(f, "tilt_opened_value")?;
        let legacy_closed = parse_opt_i64(f, "tilt_closed_value")?;
        let tilt_start_angle = parse_opt_i64(f, "tilt_start_angle")?;
        let tilt_end_angle = parse_opt_i64(f, "tilt_end_angle")?;
        let open_tilt_opt = parse_opt_i64(f, "open_tilt_position")?;
        let closed_tilt_opt: Option<Vec<u8>> = match f.get("closed_tilt_positions") {
            None => None,
            Some(v) => {
                let items = match v {
                    Value::Array(a) => a.as_slice(),
                    other => std::slice::from_ref(other),
                };
                if items.is_empty() {
                    return Err("closed_tilt_positions must not be empty".into());
                }
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    let n = item.as_i64().ok_or("closed_tilt_positions must contain integers")?;
                    if n != 0 && n != 100 {
                        return Err("closed_tilt_positions values must be 0 or 100".into());
                    }
                    if out.contains(&(n as u8)) {
                        return Err("closed_tilt_positions must contain unique values".into());
                    }
                    out.push(n as u8);
                }
                out.sort_unstable();
                Some(out)
            }
        };

        if tilt_start_angle.is_some() != tilt_end_angle.is_some() {
            return Err("tilt_start_angle and tilt_end_angle must be specified together".into());
        }
        if let (Some(s), Some(e)) = (tilt_start_angle, tilt_end_angle)
            && (!(-90..=90).contains(&s) || !(-90..=90).contains(&e) || s == e)
        {
            return Err("tilt_start_angle and tilt_end_angle must be distinct angles in -90..=90".into());
        }
        if let Some(o) = open_tilt_opt
            && !(0..=100).contains(&o)
        {
            return Err("open_tilt_position must be in 0..=100".into());
        }

        let has_legacy = legacy_opened.is_some() || legacy_closed.is_some();
        let has_modern = tilt_start_angle.is_some() || open_tilt_opt.is_some() || closed_tilt_opt.is_some();
        if has_legacy && has_modern {
            return Err("legacy tilt options cannot be combined with modern tilt options".into());
        }
        let legacy_tilt = !has_modern;
        let tilt_opened_value = legacy_opened.unwrap_or(100);
        let tilt_closed_value = legacy_closed.unwrap_or(0);

        let (open_tilt_position, closed_tilt_positions, legacy_closed_pct) = if legacy_tilt {
            let open_raw = cover_ranged_to_pct(tilt_min, tilt_max, tilt_opened_value as f64);
            let closed_raw = cover_ranged_to_pct(tilt_min, tilt_max, tilt_closed_value as f64);
            let legacy_closed = closed_raw.clamp(0, 100) as u8;
            if open_raw == closed_raw {
                (100, vec![0], legacy_closed)
            } else {
                let cap_open = open_raw.clamp(0, 100) as u8;
                let cap_closed = if closed_raw <= open_raw { vec![0] } else { vec![100] };
                (cap_open, cap_closed, legacy_closed)
            }
        } else {
            let open_pct = if let Some(o) = open_tilt_opt {
                o as u8
            } else if let (Some(s), Some(e)) = (tilt_start_angle, tilt_end_angle) {
                py_round(((-s as f64) * 100.0) / ((e - s) as f64)).clamp(0, 100) as u8
            } else {
                100
            };
            let closed = if let Some(c) = closed_tilt_opt {
                c
            } else if let (Some(s), Some(e)) = (tilt_start_angle, tilt_end_angle) {
                if s.abs() == e.abs() {
                    vec![0, 100]
                } else if s.abs() > e.abs() {
                    vec![0]
                } else {
                    vec![100]
                }
            } else if open_pct == 0 {
                vec![100]
            } else {
                vec![0]
            };
            if closed.contains(&open_pct) {
                return Err("open_tilt_position must not be in closed_tilt_positions".into());
            }
            (open_pct, closed, 0)
        };

        let mut features = 0u64;
        if command_topic.is_some() {
            if payload_open.is_some() {
                features |= OPEN;
            }
            if payload_close.is_some() {
                features |= CLOSE;
            }
            if payload_stop.is_some() {
                features |= STOP;
            }
        }
        if set_position_topic.is_some() {
            features |= SET_POSITION;
        }
        if tilt_command_topic.is_some() {
            features |= TILT_FEATURES;
        }

        if features & SET_TILT_POSITION != 0 {
            p.capabilities.insert("open_tilt_position".into(), json!(open_tilt_position));
            p.capabilities.insert("closed_tilt_positions".into(), json!(closed_tilt_positions));
            if let (Some(s), Some(e)) = (tilt_start_angle, tilt_end_angle) {
                p.capabilities.insert("tilt_start_angle".into(), json!(s));
                p.capabilities.insert("tilt_end_angle".into(), json!(e));
            }
        }
        p.fixed.insert("supported_features".into(), json!(features));

        let no_position = set_position_topic.is_none() && position_topic.is_none();
        let optimistic_position = set_position_topic.is_some() && position_topic.is_none();
        let no_state = command_topic.is_none() && state_topic.is_none();
        let optimistic_state = command_topic.is_some() && state_topic.is_none();
        let no_tilt = tilt_command_topic.is_none() && tilt_status_topic.is_none();
        let optimistic_tilt = tilt_command_topic.is_some() && tilt_status_topic.is_none();

        let optimistic = opt_flag || ((no_position || optimistic_position) && (no_state || optimistic_state) && (no_tilt || optimistic_tilt));
        let tilt_optimistic = tilt_optimistic_config || tilt_status_topic.is_none();

        Ok(Cover {
            command_topic,
            state_topic,
            value_template,
            position_topic,
            position_template,
            set_position_topic,
            set_position_template,
            tilt_command_topic,
            tilt_command_template,
            tilt_status_topic,
            tilt_status_template,
            retain,
            optimistic,
            tilt_optimistic_config,
            tilt_optimistic,
            payload_open,
            payload_close,
            payload_stop,
            payload_stop_tilt,
            position_closed,
            position_open,
            state_closed,
            state_closing,
            state_open,
            state_opening,
            state_stopped,
            tilt_min,
            tilt_max,
            legacy_tilt,
            tilt_opened_value,
            tilt_closed_value,
            legacy_closed_pct,
            open_tilt_position,
            closed_tilt_positions,
            tilt_start_angle,
            tilt_end_angle,
            features,
            is_closed: None,
            is_opening: false,
            is_closing: false,
            current_position: None,
            current_tilt_position: None,
            last_toggle_open: true,
        })
    }

    fn state_topic(&self) -> Option<&str> {
        self.state_topic.as_deref()
    }

    fn other_topics(&self) -> Vec<&str> {
        [self.position_topic.as_deref(), self.tilt_status_topic.as_deref()].into_iter().flatten().collect()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        let mut out = Vec::new();
        if let Some(t) = Tpl::value(&self.value_template) {
            out.push(t);
        }
        let pairs: [(&str, &str, Option<&str>); 4] = [
            ("position_template", POS_VAL_SUFFIX, self.position_template.as_deref()),
            ("set_position_template", POS_CMD_SUFFIX, self.set_position_template.as_deref()),
            ("tilt_status_template", TILT_VAL_SUFFIX, self.tilt_status_template.as_deref()),
            ("tilt_command_template", TILT_CMD_SUFFIX, self.tilt_command_template.as_deref()),
        ];
        for (key, suffix, src) in pairs {
            if let Some(source) = src {
                out.push(Tpl { key: key.into(), suffix: suffix.into(), source });
            }
        }
        out
    }

    fn assumed_state(&self) -> bool {
        self.optimistic
    }

    fn carry_over(&mut self, old: &Cover, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.is_closed = old.is_closed;
        self.is_opening = old.is_opening;
        self.is_closing = old.is_closing;
        self.current_position = old.current_position;
        self.current_tilt_position = old.current_tilt_position;
        self.last_toggle_open = old.last_toggle_open;
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        let before = self.snapshot();

        if self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read(self.value_template.is_some(), "", payload)
            && !said.is_empty()
        {
            if said.as_ref() == self.state_stopped {
                let target = if self.position_topic.is_some() {
                    if self.current_position == Some(0) { "closed" } else { "open" }
                } else if matches!(self.shown(), Some("closed" | "closing")) {
                    "closed"
                } else {
                    "open"
                };
                self.update_state(Some(target));
            } else if said.as_ref() == self.state_opening {
                self.update_state(Some("opening"));
            } else if said.as_ref() == self.state_closing {
                self.update_state(Some("closing"));
            } else if said.as_ref() == self.state_open {
                self.update_state(Some("open"));
            } else if said.as_ref() == self.state_closed {
                self.update_state(Some("closed"));
            } else if said.as_ref() == "None" {
                self.update_state(None);
            }
        }

        if self.position_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read_with(self.position_template.is_some(), POS_VAL_SUFFIX, payload, self.config_vars())
            && !said.is_empty()
        {
            let pos_val: Option<f64> = match serde_json::from_str::<Value>(&said) {
                Ok(Value::Object(map)) if !map.is_empty() => {
                    // HA checks `"position" not in payload_dict` and returns early before reading tilt_position.
                    let Some(pos) = map.get("position") else {
                        return before != self.snapshot();
                    };
                    if let Some(tp) = map.get("tilt_position") {
                        if !self.tilt_optimistic_config {
                            self.tilt_optimistic = false;
                        }
                        if let Some(n) = tp.as_f64().or_else(|| tp.as_str().and_then(py_float)) {
                            self.tilt_payload_received(n);
                        }
                    }
                    pos.as_f64().or_else(|| pos.as_str().and_then(py_float))
                }
                _ => py_float(&said),
            };
            if let Some(n) = pos_val
                && n.is_finite()
            {
                let pct = cover_ranged_to_pct(self.position_closed, self.position_open, n).clamp(0, 100) as u8;
                self.current_position = Some(pct);
                if self.state_topic.is_none() {
                    self.update_state(Some(if pct == 0 { "closed" } else { "open" }));
                }
            }
        }

        if self.tilt_status_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read_with(self.tilt_status_template.is_some(), TILT_VAL_SUFFIX, payload, self.config_vars())
            && !said.is_empty()
            && let Some(n) = py_float(&said)
            && n.is_finite()
        {
            self.tilt_payload_received(n);
        }

        before != self.snapshot()
    }

    fn shown(&self) -> Option<&str> {
        if self.is_opening {
            Some("opening")
        } else if self.is_closing {
            Some("closing")
        } else {
            match self.is_closed {
                None => None,
                Some(true) => Some("closed"),
                Some(false) => Some("open"),
            }
        }
    }

    fn attributes(&self, a: &mut Map<String, Value>) {
        a.insert("is_closed".into(), json!(self.is_closed));
        if let Some(p) = self.current_position {
            a.insert("current_position".into(), json!(p));
        }
        if let Some(t) = self.current_tilt_position {
            a.insert("current_tilt_position".into(), json!(t));
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        match call {
            Call::OpenCover => {
                if let Some(r) = self.require(OPEN, "open_cover", cx) {
                    return Ok(Some(r));
                }
                let msg = match (&self.command_topic, &self.payload_open) {
                    (Some(t), Some(p)) => vec![(t.clone(), p.clone())],
                    _ => vec![],
                };
                if self.optimistic {
                    self.update_state(Some("open"));
                    if self.position_topic.is_some() {
                        self.current_position = Some(100);
                    }
                }
                Ok(Some(cx.send_raw(self.retain, msg, self.optimistic, None)))
            }
            Call::CloseCover => {
                if let Some(r) = self.require(CLOSE, "close_cover", cx) {
                    return Ok(Some(r));
                }
                let msg = match (&self.command_topic, &self.payload_close) {
                    (Some(t), Some(p)) => vec![(t.clone(), p.clone())],
                    _ => vec![],
                };
                if self.optimistic {
                    self.update_state(Some("closed"));
                    if self.position_topic.is_some() {
                        self.current_position = Some(0);
                    }
                }
                Ok(Some(cx.send_raw(self.retain, msg, self.optimistic, None)))
            }
            Call::StopCover => {
                if let Some(r) = self.require(STOP, "stop_cover", cx) {
                    return Ok(Some(r));
                }
                let msg = match (&self.command_topic, &self.payload_stop) {
                    (Some(t), Some(p)) => vec![(t.clone(), p.clone())],
                    _ => vec![],
                };
                Ok(Some(cx.send_raw(self.retain, msg, false, None)))
            }
            Call::SetCoverPosition(pos) => {
                if let Some(r) = self.require(SET_POSITION, "set_cover_position", cx) {
                    return Ok(Some(r));
                }
                let Some(topic) = self.set_position_topic.clone() else {
                    return Ok(Some(cx.send_raw(self.retain, vec![], false, None)));
                };
                let ranged = py_round(cover_pct_to_ranged(self.position_closed, self.position_open, *pos));
                let payload = if self.set_position_template.is_some() {
                    let mut vars = self.config_vars();
                    vars.insert("position".into(), json!(pos));
                    match cx.render_command(POS_CMD_SUFFIX, minijinja::Value::from(ranged), vars) {
                        Ok(p) => p,
                        Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], false, Some(e)))),
                    }
                } else {
                    ranged.to_string()
                };
                if self.optimistic {
                    self.update_state(Some(if (*pos as i64) <= self.position_closed { "closed" } else { "open" }));
                    self.current_position = Some(*pos);
                }
                Ok(Some(cx.send_raw(self.retain, vec![(topic, payload)], self.optimistic, None)))
            }
            Call::Toggle(_) => {
                if let Some(r) = self.require(OPEN | CLOSE, "toggle", cx) {
                    return Ok(Some(r));
                }
                let next = if (self.features & STOP != 0) && (self.is_closing || self.is_opening) {
                    Call::StopCover
                } else if self.is_closed == Some(true) || self.is_closing {
                    Call::OpenCover
                } else if self.current_position == Some(100) || self.is_opening || self.last_toggle_open {
                    Call::CloseCover
                } else {
                    Call::OpenCover
                };
                self.command(&next, cx)
            }
            Call::OpenCoverTilt => {
                if let Some(r) = self.require(OPEN_TILT, "open_cover_tilt", cx) {
                    return Ok(Some(r));
                }
                Ok(Some(self.open_tilt_cmd(cx)))
            }
            Call::CloseCoverTilt => {
                if let Some(r) = self.require(CLOSE_TILT, "close_cover_tilt", cx) {
                    return Ok(Some(r));
                }
                Ok(Some(self.close_tilt_cmd(cx)))
            }
            Call::StopCoverTilt => {
                if let Some(r) = self.require(STOP_TILT, "stop_cover_tilt", cx) {
                    return Ok(Some(r));
                }
                // HA publishes empty payload when payload_stop_tilt is null.
                let msg = match &self.tilt_command_topic {
                    Some(t) => vec![(t.clone(), self.payload_stop_tilt.clone().unwrap_or_default())],
                    None => vec![],
                };
                Ok(Some(cx.send_raw(self.retain, msg, false, None)))
            }
            Call::SetCoverTiltPosition(pos) => {
                if let Some(r) = self.require(SET_TILT_POSITION, "set_cover_tilt_position", cx) {
                    return Ok(Some(r));
                }
                Ok(Some(self.set_tilt_position_cmd(*pos, cx)))
            }
            Call::ToggleCoverTilt => {
                if let Some(r) = self.require(OPEN_TILT | CLOSE_TILT, "toggle_cover_tilt", cx) {
                    return Ok(Some(r));
                }
                let is_closed = if self.legacy_tilt {
                    self.current_tilt_position.is_some_and(|p| p <= self.legacy_closed_pct)
                } else {
                    self.current_tilt_position.is_some_and(|p| self.closed_tilt_positions.contains(&p))
                };
                Ok(Some(if is_closed { self.open_tilt_cmd(cx) } else { self.close_tilt_cmd(cx) }))
            }
            _ => Ok(None),
        }
    }

    type Assumed = CoverAssumed;

    fn assumed(&self) -> CoverAssumed {
        self.snapshot()
    }

    fn set_assumed(&mut self, assumed: CoverAssumed) {
        self.is_closed = assumed.is_closed;
        self.is_opening = assumed.is_opening;
        self.is_closing = assumed.is_closing;
        self.current_position = assumed.current_position;
        self.current_tilt_position = assumed.current_tilt_position;
        self.last_toggle_open = assumed.last_toggle_open;
    }

    fn assume(&mut self, now: &CoverAssumed, was: &CoverAssumed, moment: Moment) {
        if moment != Moment::AllSent {
            return;
        }
        if now.is_closed != was.is_closed {
            self.is_closed = now.is_closed;
        }
        if now.is_opening != was.is_opening {
            self.is_opening = now.is_opening;
        }
        if now.is_closing != was.is_closing {
            self.is_closing = now.is_closing;
        }
        if now.current_position != was.current_position {
            self.current_position = now.current_position;
        }
        if now.current_tilt_position != was.current_tilt_position {
            self.current_tilt_position = now.current_tilt_position;
        }
        if now.last_toggle_open != was.last_toggle_open {
            self.last_toggle_open = now.last_toggle_open;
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
    use serde_json::json;

    #[test]
    fn cover_validates_topic_dependencies_and_tilt_modes() {
        // set_position_topic without position_topic refused.
        assert!(Config::parse(Kind::Cover, &json!({"name": "C", "set_position_topic": "p/set"})).is_err());
        // value_template without state_topic refused.
        assert!(Config::parse(Kind::Cover, &json!({"name": "C", "value_template": "{{ value }}"})).is_err());
        // Legacy + modern tilt options refused.
        assert!(Config::parse(
            Kind::Cover,
            &json!({"name": "C", "tilt_command_topic": "t", "tilt_opened_value": 100, "open_tilt_position": 50})
        ).is_err());
        // Modern tilt start without end angle refused.
        assert!(Config::parse(Kind::Cover, &json!({"name": "C", "tilt_command_topic": "t", "tilt_start_angle": -45})).is_err());
        // closed_tilt_positions rejects values other than 0/100 and duplicates (M4).
        assert!(Config::parse(Kind::Cover, &json!({"name": "C", "tilt_command_topic": "t", "closed_tilt_positions": [50]})).is_err());
        assert!(Config::parse(Kind::Cover, &json!({"name": "C", "tilt_command_topic": "t", "closed_tilt_positions": [0, 0]})).is_err());
        // payload_stop: null drops STOP bit (8) -> features = OPEN(1) | CLOSE(2) = 3.
        let cfg = Config::parse(
            Kind::Cover,
            &json!({"name": "G", "command_topic": "g/set", "payload_stop": null}),
        )
        .unwrap();
        assert_eq!(cfg.fixed["supported_features"], json!(3));

        // H1: Extreme i64 bounds must never overflow.
        assert!(Config::parse(
            Kind::Cover,
            &json!({"name": "O1", "tilt_command_topic": "o1/t", "tilt_min": i64::MAX, "tilt_max": 0})
        ).is_ok());

        // L1: Half-to-even rounding for tilt_start_angle=-1, tilt_end_angle=7 -> 12.5 -> 12.
        let cfg = Config::parse(
            Kind::Cover,
            &json!({"name": "A", "tilt_command_topic": "t", "tilt_start_angle": -1, "tilt_end_angle": 7}),
        )
        .unwrap();
        assert_eq!(cfg.capabilities["open_tilt_position"], json!(12));

        // H3: Symmetric [-90, 90] close_cover_tilt when current_tilt_position is None sends "0".
        let cfg = Config::parse(
            Kind::Cover,
            &json!({"name": "S", "tilt_command_topic": "t", "tilt_start_angle": -90, "tilt_end_angle": 90}),
        )
        .unwrap();
        let mut e = MqttEntity::new(cfg);
        let cmd = e.command(&Call::CloseCoverTilt).unwrap().unwrap();
        assert_eq!(cmd.messages, vec![("t".into(), "0".into())]);

        // M2: position_template sees position_open / position_closed.
        let cfg = Config::parse(
            Kind::Cover,
            &json!({"name": "P", "position_topic": "p", "position_open": 100, "position_template": "{{ position_open - (value | int) }}"}),
        )
        .unwrap();
        let mut templates = Templates::default();
        for (suffix, src) in cfg.templates() {
            templates.set(&format!("k{suffix}"), src).unwrap();
        }
        let mut e = MqttEntity::new(cfg);
        assert!(e.on_message("p", "30", &templates, "k"));
        assert_eq!(e.attributes()["current_position"], json!(70));

        // M3: JSON on position_topic without "position" ignores tilt_position.
        assert!(!e.on_message("p", r#"{"tilt_position": 50}"#, &templates, "k"));
        assert!(!e.attributes().contains_key("current_tilt_position"));
    }

    proptest! {
        #[test]
        fn cover_extreme_and_inverted_ranges_never_panic(
            closed in i64::MIN..=i64::MAX,
            open in i64::MIN..=i64::MAX,
            pct in 0u8..=100,
        ) {
            prop_assume!(closed != open);
            let ranged = cover_pct_to_ranged(closed, open, pct);
            prop_assert!(ranged.is_finite());
            let back = cover_ranged_to_pct(closed, open, ranged);
            prop_assert!(back.clamp(0, 100) <= 100);
        }
    }
}

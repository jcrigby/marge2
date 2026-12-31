//! MQTT fan (`homeassistant/fan/.../config`), ported from
//! Home Assistant's `components/mqtt/fan.py` and `components/fan/entity.py`.

use serde_json::{Map, Value, json};

use super::entity::Command;
use super::fields::{Fields, scalar_text};
use super::json_light::{Crash, py_int_text};
use super::onoff::Commands;
use super::platform::{COMMAND_SUFFIX, Cx, Meta, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::call::Call;

const SET_SPEED: u64 = 1;
const OSCILLATE: u64 = 2;
const DIRECTION: u64 = 4;
const PRESET_MODE: u64 = 8;
const TURN_OFF: u64 = 16;
const TURN_ON: u64 = 32;

const PCT_VAL_SUFFIX: &str = "\u{1}pct_val";
const PCT_CMD_SUFFIX: &str = "\u{1}pct_cmd";
const PRESET_VAL_SUFFIX: &str = "\u{1}pr_val";
const PRESET_CMD_SUFFIX: &str = "\u{1}pr_cmd";
const OSC_VAL_SUFFIX: &str = "\u{1}osc_val";
const OSC_CMD_SUFFIX: &str = "\u{1}osc_cmd";
const DIR_VAL_SUFFIX: &str = "\u{1}dir_val";
const DIR_CMD_SUFFIX: &str = "\u{1}dir_cmd";

/// HA `util/scaling.py`: `ranged_value_to_percentage((low, high), value)`.
/// Computed in `f64` so extreme `i64` bounds cannot overflow.
pub(super) fn ranged_value_to_percentage(low: i64, high: i64, value: f64) -> i64 {
    let offset = low as f64 - 1.0;
    let range = high as f64 - offset;
    ((value - offset) * 100.0 / range).floor() as i64
}

/// HA `util/scaling.py`: `percentage_to_ranged_value((low, high), percentage)`.
pub(super) fn percentage_to_ranged_value(low: i64, high: i64, percentage: u8) -> f64 {
    let offset = low as f64 - 1.0;
    let range = high as f64 - offset;
    (percentage as f64) * range / 100.0 + offset
}

#[derive(Clone, Debug, PartialEq)]
pub struct FanAssumed {
    value: Option<String>,
    percentage: Option<u8>,
    preset_mode: Option<String>,
    oscillating: Option<bool>,
    direction: Option<String>,
}

/// An MQTT fan.
#[derive(Clone, Debug)]
pub struct Fan {
    pub commands: Commands,
    pub state_topic: Option<String>,
    pub state_value_template: Option<String>,
    pub command_template: Option<String>,
    pub payload_on: String,
    pub payload_off: String,

    pub percentage_command_topic: Option<String>,
    pub percentage_command_template: Option<String>,
    pub percentage_state_topic: Option<String>,
    pub percentage_value_template: Option<String>,
    pub payload_reset_percentage: String,
    pub speed_range_min: i64,
    pub speed_range_max: i64,
    pub speed_count: i64,

    pub preset_mode_command_topic: Option<String>,
    pub preset_mode_command_template: Option<String>,
    pub preset_mode_state_topic: Option<String>,
    pub preset_mode_value_template: Option<String>,
    pub payload_reset_preset_mode: String,
    pub preset_modes: Vec<String>,

    pub oscillation_command_topic: Option<String>,
    pub oscillation_command_template: Option<String>,
    pub oscillation_state_topic: Option<String>,
    pub oscillation_value_template: Option<String>,
    pub payload_oscillation_on: String,
    pub payload_oscillation_off: String,

    pub direction_command_topic: Option<String>,
    pub direction_command_template: Option<String>,
    pub direction_state_topic: Option<String>,
    pub direction_value_template: Option<String>,

    pub optimistic_percentage: bool,
    pub optimistic_preset_mode: bool,
    pub optimistic_oscillation: bool,
    pub optimistic_direction: bool,
    pub features: u64,

    value: Option<String>,
    percentage: Option<u8>,
    preset_mode: Option<String>,
    oscillating: Option<bool>,
    direction: Option<String>,
    intermediates: Vec<FanAssumed>,
}

fn parse_pos_int(f: &Fields, key: &str, default: i64) -> Result<i64, String> {
    match f.get(key) {
        None => Ok(default),
        Some(v) => {
            let n = match v {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            }
            .ok_or_else(|| format!("{key} is not an integer"))?;
            if n <= 0 {
                return Err(format!("{key} must be > 0"));
            }
            Ok(n)
        }
    }
}

fn parse_string_list(f: &Fields, key: &str) -> Result<Option<Vec<String>>, String> {
    match f.get(key) {
        None => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = scalar_text(item).ok_or_else(|| format!("{key} holds something that is not text"))?;
                out.push(s);
            }
            Ok(Some(out))
        }
        Some(v) => {
            let s = scalar_text(v).ok_or_else(|| format!("{key} holds something that is not text"))?;
            Ok(Some(vec![s]))
        }
    }
}

impl Fan {
    fn snapshot(&self) -> FanAssumed {
        FanAssumed {
            value: self.value.clone(),
            percentage: self.percentage,
            preset_mode: self.preset_mode.clone(),
            oscillating: self.oscillating,
            direction: self.direction.clone(),
        }
    }

    fn require(&self, bits: u64, any: bool, service: &str, cx: &Cx) -> Option<Command> {
        let ok = if any { self.features & bits != 0 } else { (self.features & bits) == bits };
        if ok {
            None
        } else {
            Some(cx.refuse(&self.commands, format!("Entity {} does not support action fan.{service}", cx.entity_id)))
        }
    }

    fn render_opt_cmd(&self, has_tpl: bool, suffix: &str, raw: minijinja::Value, fallback: String, cx: &Cx) -> Result<String, String> {
        if has_tpl {
            cx.render_command(suffix, raw, Map::new())
        } else {
            Ok(fallback)
        }
    }

    fn pct_command(&self, pct: u8, cx: &Cx) -> Result<Option<(String, String)>, String> {
        let Some(topic) = &self.percentage_command_topic else { return Ok(None) };
        let ranged = percentage_to_ranged_value(self.speed_range_min, self.speed_range_max, pct).ceil() as i64;
        let payload = self.render_opt_cmd(
            self.percentage_command_template.is_some(),
            PCT_CMD_SUFFIX,
            minijinja::Value::from(ranged),
            ranged.to_string(),
            cx,
        )?;
        Ok(Some((topic.clone(), payload)))
    }

    fn preset_command(&self, preset: &str, cx: &Cx) -> Result<Option<(String, String)>, String> {
        let Some(topic) = &self.preset_mode_command_topic else { return Ok(None) };
        let payload = self.render_opt_cmd(
            self.preset_mode_command_template.is_some(),
            PRESET_CMD_SUFFIX,
            minijinja::Value::from(preset),
            preset.to_string(),
            cx,
        )?;
        Ok(Some((topic.clone(), payload)))
    }

    fn adjust_speed(&mut self, modifier: i64, step: Option<u8>, cx: &Cx) -> Command {
        let current = self.percentage.unwrap_or(0) as i64;
        let next = if let Some(s) = step {
            (current + (s as i64) * modifier).clamp(0, 100) as u8
        } else {
            let speed_index = percentage_to_ranged_value(1, self.speed_count, current as u8).ceil() as i64;
            ranged_value_to_percentage(1, self.speed_count, (speed_index + modifier) as f64).clamp(0, 100) as u8
        };
        let msg = match self.pct_command(next, cx) {
            Ok(Some(m)) => vec![m],
            Ok(None) => vec![],
            Err(e) => return cx.send(&self.commands, vec![], false, Some(e)),
        };
        if self.optimistic_percentage {
            self.percentage = Some(next);
        }
        cx.send(&self.commands, msg, self.optimistic_percentage, None)
    }
}

impl Platform for Fan {
    const META: Meta = Meta {
        domain: "fan",
        default_name: "MQTT Fan",
        classes: &[],
        lowercase_class: false,
        reserved: &["direction", "oscillating", "percentage_step", "percentage", "preset_mode", "preset_modes"],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Fan, String> {
        let state_topic = p.state_topic.take();
        let opt_flag = f.flag("optimistic", false)?;
        let commands = Commands::parse(f, state_topic.as_deref())?;
        let state_value_template = f.text("state_value_template")?;
        let command_template = f.text("command_template")?;
        let payload_on = f.text("payload_on")?.unwrap_or_else(|| "ON".into());
        let payload_off = f.text("payload_off")?.unwrap_or_else(|| "OFF".into());

        let percentage_command_topic = f.text("percentage_command_topic")?;
        let percentage_command_template = f.text("percentage_command_template")?;
        let percentage_state_topic = f.text("percentage_state_topic")?;
        let percentage_value_template = f.text("percentage_value_template")?;
        let payload_reset_percentage = f.text("payload_reset_percentage")?.unwrap_or_else(|| "None".into());
        let speed_range_min = parse_pos_int(f, "speed_range_min", 1)?;
        let speed_range_max = parse_pos_int(f, "speed_range_max", 100)?;
        if speed_range_min >= speed_range_max {
            return Err("speed_range_max must be > speed_range_min".into());
        }

        let preset_mode_command_topic = f.text("preset_mode_command_topic")?;
        let preset_modes_opt = parse_string_list(f, "preset_modes")?;
        if preset_mode_command_topic.is_some() != preset_modes_opt.is_some() {
            return Err("preset_mode_command_topic and preset_modes must be specified together".into());
        }
        let preset_modes = preset_modes_opt.unwrap_or_default();
        let preset_mode_command_template = f.text("preset_mode_command_template")?;
        let preset_mode_state_topic = f.text("preset_mode_state_topic")?;
        let preset_mode_value_template = f.text("preset_mode_value_template")?;
        let payload_reset_preset_mode = f.text("payload_reset_preset_mode")?.unwrap_or_else(|| "None".into());
        if preset_modes.iter().any(|m| m == &payload_reset_preset_mode) {
            return Err("preset_modes must not contain payload_reset_preset_mode".into());
        }

        let oscillation_command_topic = f.text("oscillation_command_topic")?;
        let oscillation_command_template = f.text("oscillation_command_template")?;
        let oscillation_state_topic = f.text("oscillation_state_topic")?;
        let oscillation_value_template = f.text("oscillation_value_template")?;
        let payload_oscillation_on = f.text("payload_oscillation_on")?.unwrap_or_else(|| "oscillate_on".into());
        let payload_oscillation_off = f.text("payload_oscillation_off")?.unwrap_or_else(|| "oscillate_off".into());

        let direction_command_topic = f.text("direction_command_topic")?;
        let direction_command_template = f.text("direction_command_template")?;
        let direction_state_topic = f.text("direction_state_topic")?;
        let direction_value_template = f.text("direction_value_template")?;

        let mut features = TURN_OFF | TURN_ON;
        if percentage_command_topic.is_some() {
            features |= SET_SPEED;
        }
        if oscillation_command_topic.is_some() {
            features |= OSCILLATE;
        }
        if direction_command_topic.is_some() {
            features |= DIRECTION;
        }
        if preset_mode_command_topic.is_some() {
            features |= PRESET_MODE;
        }

        let speed_count = if percentage_command_topic.is_some() {
            (speed_range_max as i128 - speed_range_min as i128 + 1).min(100) as i64
        } else {
            100
        };

        if features & (SET_SPEED | PRESET_MODE) != 0 {
            p.capabilities.insert("preset_modes".into(), json!(preset_modes));
        }
        p.fixed.insert("supported_features".into(), json!(features));

        let optimistic_percentage = opt_flag || percentage_state_topic.is_none();
        let optimistic_preset_mode = opt_flag || preset_mode_state_topic.is_none();
        let optimistic_oscillation = opt_flag || oscillation_state_topic.is_none();
        let optimistic_direction = opt_flag || direction_state_topic.is_none();
        let oscillating = if oscillation_state_topic.is_some() { Some(false) } else { None };

        Ok(Fan {
            commands,
            state_topic,
            state_value_template,
            command_template,
            payload_on,
            payload_off,
            percentage_command_topic,
            percentage_command_template,
            percentage_state_topic,
            percentage_value_template,
            payload_reset_percentage,
            speed_range_min,
            speed_range_max,
            speed_count,
            preset_mode_command_topic,
            preset_mode_command_template,
            preset_mode_state_topic,
            preset_mode_value_template,
            payload_reset_preset_mode,
            preset_modes,
            oscillation_command_topic,
            oscillation_command_template,
            oscillation_state_topic,
            oscillation_value_template,
            payload_oscillation_on,
            payload_oscillation_off,
            direction_command_topic,
            direction_command_template,
            direction_state_topic,
            direction_value_template,
            optimistic_percentage,
            optimistic_preset_mode,
            optimistic_oscillation,
            optimistic_direction,
            features,
            value: None,
            percentage: None,
            preset_mode: None,
            oscillating,
            direction: None,
            intermediates: Vec::new(),
        })
    }

    fn state_topic(&self) -> Option<&str> {
        self.state_topic.as_deref()
    }

    fn other_topics(&self) -> Vec<&str> {
        [
            self.percentage_state_topic.as_deref(),
            self.preset_mode_state_topic.as_deref(),
            self.oscillation_state_topic.as_deref(),
            self.direction_state_topic.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        let mut out = Vec::new();
        if let Some(s) = self.state_value_template.as_deref() {
            out.push(Tpl { key: "state_value_template".into(), suffix: "".into(), source: s });
        }
        if let Some(t) = Tpl::command(&self.command_template) {
            out.push(t);
        }
        let pairs: [(&str, &str, Option<&str>); 8] = [
            ("percentage_value_template", PCT_VAL_SUFFIX, self.percentage_value_template.as_deref()),
            ("percentage_command_template", PCT_CMD_SUFFIX, self.percentage_command_template.as_deref()),
            ("preset_mode_value_template", PRESET_VAL_SUFFIX, self.preset_mode_value_template.as_deref()),
            ("preset_mode_command_template", PRESET_CMD_SUFFIX, self.preset_mode_command_template.as_deref()),
            ("oscillation_value_template", OSC_VAL_SUFFIX, self.oscillation_value_template.as_deref()),
            ("oscillation_command_template", OSC_CMD_SUFFIX, self.oscillation_command_template.as_deref()),
            ("direction_value_template", DIR_VAL_SUFFIX, self.direction_value_template.as_deref()),
            ("direction_command_template", DIR_CMD_SUFFIX, self.direction_command_template.as_deref()),
        ];
        for (key, suffix, src) in pairs {
            if let Some(source) = src {
                out.push(Tpl { key: key.into(), suffix: suffix.into(), source });
            }
        }
        out
    }

    fn commands(&self) -> Option<&Commands> {
        Some(&self.commands)
    }

    fn carry_over(&mut self, old: &Fan, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.value = old.value.clone();
        self.percentage = old.percentage;
        self.preset_mode = old.preset_mode.clone();
        if old.oscillating.is_some() {
            self.oscillating = old.oscillating;
        }
        self.direction = old.direction.clone();
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        let mut changed = false;

        if self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read(self.state_value_template.is_some(), "", payload)
            && !said.is_empty()
        {
            let next = if said.as_ref() == self.payload_on {
                Some(Some("on".to_string()))
            } else if said.as_ref() == self.payload_off {
                Some(Some("off".to_string()))
            } else if said.as_ref() == "None" {
                Some(None)
            } else {
                None
            };
            if let Some(v) = next
                && self.value != v
            {
                self.value = v;
                changed = true;
            }
        }

        if self.percentage_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read(self.percentage_value_template.is_some(), PCT_VAL_SUFFIX, payload)
            && !said.is_empty()
        {
            if said.as_ref() == self.payload_reset_percentage {
                if self.percentage.is_some() {
                    self.percentage = None;
                    changed = true;
                }
            } else if let Some(n) = py_int_text(&said) {
                let pct = ranged_value_to_percentage(self.speed_range_min, self.speed_range_max, n as f64);
                if (0..=100).contains(&pct) {
                    let pct = pct as u8;
                    if self.percentage != Some(pct) {
                        self.percentage = Some(pct);
                        changed = true;
                    }
                }
            }
        }

        if self.preset_mode_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read(self.preset_mode_value_template.is_some(), PRESET_VAL_SUFFIX, payload)
        {
            if said.as_ref() == self.payload_reset_preset_mode {
                if self.preset_mode.is_some() {
                    self.preset_mode = None;
                    changed = true;
                }
            } else if !said.is_empty() && self.preset_modes.iter().any(|m| m == said.as_ref()) {
                let next = Some(said.into_owned());
                if self.preset_mode != next {
                    self.preset_mode = next;
                    changed = true;
                }
            }
        }

        if self.oscillation_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read(self.oscillation_value_template.is_some(), OSC_VAL_SUFFIX, payload)
            && !said.is_empty()
        {
            let next = if said.as_ref() == self.payload_oscillation_on {
                Some(true)
            } else if said.as_ref() == self.payload_oscillation_off {
                Some(false)
            } else {
                None
            };
            if let Some(b) = next
                && self.oscillating != Some(b)
            {
                self.oscillating = Some(b);
                changed = true;
            }
        }

        if self.direction_state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
            && let Some(said) = cx.read(self.direction_value_template.is_some(), DIR_VAL_SUFFIX, payload)
            && !said.is_empty()
        {
            let next = Some(said.into_owned());
            if self.direction != next {
                self.direction = next;
                changed = true;
            }
        }

        changed
    }

    fn shown(&self) -> Option<&str> {
        self.value.as_deref()
    }

    fn attributes(&self, a: &mut Map<String, Value>) {
        if self.features & DIRECTION != 0 {
            a.insert("direction".into(), json!(self.direction));
        }
        if self.features & OSCILLATE != 0 {
            a.insert("oscillating".into(), json!(self.oscillating));
        }
        if self.features & SET_SPEED != 0 {
            a.insert("percentage".into(), json!(self.percentage));
            a.insert("percentage_step".into(), json!(100.0 / (self.speed_count as f64)));
        }
        if self.features & (SET_SPEED | PRESET_MODE) != 0 {
            a.insert("preset_mode".into(), json!(self.preset_mode));
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        self.intermediates.clear();
        match call {
            Call::FanTurnOn { percentage, preset_mode } => {
                if let Some(refused) = self.require(TURN_ON, false, "turn_on", cx) {
                    return Ok(Some(refused));
                }
                if let Some(pm) = preset_mode
                    && !self.preset_modes.iter().any(|m| m == pm)
                {
                    return Ok(Some(cx.refuse(
                        &self.commands,
                        format!("Preset mode {pm} is not valid, valid preset modes are: {}", self.preset_modes.join(", ")),
                    )));
                }
                let on_payload = match self.render_opt_cmd(
                    self.command_template.is_some(),
                    COMMAND_SUFFIX,
                    minijinja::Value::from(self.payload_on.as_str()),
                    self.payload_on.clone(),
                    cx,
                ) {
                    Ok(p) => p,
                    Err(e) => return Ok(Some(cx.send(&self.commands, vec![], false, Some(e)))),
                };
                let mut messages = vec![(self.commands.topic.clone(), on_payload)];
                let mut writes: Vec<FanAssumed> = Vec::new();
                let mut template_err: Option<String> = None;

                if let Some(pct) = percentage.filter(|&p| p > 0) {
                    if self.percentage_command_topic.is_none() {
                        return Err(Crash);
                    }
                    match self.pct_command(pct, cx) {
                        Ok(Some(m)) => {
                            messages.push(m);
                            if self.optimistic_percentage {
                                self.percentage = Some(pct);
                                writes.push(self.snapshot());
                            }
                        }
                        Ok(None) => {}
                        Err(e) => template_err = Some(e),
                    }
                }
                if template_err.is_none()
                    && let Some(pm) = preset_mode.as_deref().filter(|s| !s.is_empty())
                {
                    match self.preset_command(pm, cx) {
                        Ok(Some(m)) => {
                            messages.push(m);
                            if self.optimistic_preset_mode {
                                self.preset_mode = Some(pm.to_string());
                                writes.push(self.snapshot());
                            }
                        }
                        Ok(None) => {}
                        Err(e) => template_err = Some(e),
                    }
                }
                if template_err.is_none() && self.commands.optimistic {
                    self.value = Some("on".into());
                    writes.push(self.snapshot());
                }
                let write_state = !writes.is_empty();
                if writes.len() > 1 {
                    // Pop the final snapshot (captured as `now` by `command_held`); keep earlier ones as intermediates.
                    writes.pop();
                    self.intermediates = writes;
                }
                Ok(Some(cx.send(&self.commands, messages, write_state, template_err)))
            }
            Call::TurnOff(_) => {
                if let Some(refused) = self.require(TURN_OFF, false, "turn_off", cx) {
                    return Ok(Some(refused));
                }
                let payload = match self.render_opt_cmd(
                    self.command_template.is_some(),
                    COMMAND_SUFFIX,
                    minijinja::Value::from(self.payload_off.as_str()),
                    self.payload_off.clone(),
                    cx,
                ) {
                    Ok(p) => p,
                    Err(e) => return Ok(Some(cx.send(&self.commands, vec![], false, Some(e)))),
                };
                let optimistic = self.commands.optimistic;
                if optimistic {
                    self.value = Some("off".into());
                }
                Ok(Some(cx.send(&self.commands, vec![(self.commands.topic.clone(), payload)], optimistic, None)))
            }
            Call::Toggle(_) => {
                if let Some(refused) = self.require(TURN_ON | TURN_OFF, true, "toggle", cx) {
                    return Ok(Some(refused));
                }
                if self.value.as_deref() == Some("on") {
                    self.command(&Call::TurnOff(Default::default()), cx)
                } else {
                    self.command(&Call::FanTurnOn { percentage: None, preset_mode: None }, cx)
                }
            }
            Call::FanSetPercentage(pct) => {
                if let Some(refused) = self.require(SET_SPEED, false, "set_percentage", cx) {
                    return Ok(Some(refused));
                }
                let msg = match self.pct_command(*pct, cx) {
                    Ok(Some(m)) => vec![m],
                    Ok(None) => vec![],
                    Err(e) => return Ok(Some(cx.send(&self.commands, vec![], false, Some(e)))),
                };
                if self.optimistic_percentage {
                    self.percentage = Some(*pct);
                }
                Ok(Some(cx.send(&self.commands, msg, self.optimistic_percentage, None)))
            }
            Call::FanIncreaseSpeed(step) => {
                if let Some(refused) = self.require(SET_SPEED, false, "increase_speed", cx) {
                    return Ok(Some(refused));
                }
                Ok(Some(self.adjust_speed(1, *step, cx)))
            }
            Call::FanDecreaseSpeed(step) => {
                if let Some(refused) = self.require(SET_SPEED, false, "decrease_speed", cx) {
                    return Ok(Some(refused));
                }
                Ok(Some(self.adjust_speed(-1, *step, cx)))
            }
            Call::FanOscillate(osc) => {
                if let Some(refused) = self.require(OSCILLATE, false, "oscillate", cx) {
                    return Ok(Some(refused));
                }
                let Some(topic) = self.oscillation_command_topic.clone() else {
                    return Ok(Some(cx.send(&self.commands, vec![], false, None)));
                };
                let raw = if *osc { &self.payload_oscillation_on } else { &self.payload_oscillation_off };
                let payload = match self.render_opt_cmd(
                    self.oscillation_command_template.is_some(),
                    OSC_CMD_SUFFIX,
                    minijinja::Value::from(raw.as_str()),
                    raw.clone(),
                    cx,
                ) {
                    Ok(p) => p,
                    Err(e) => return Ok(Some(cx.send(&self.commands, vec![], false, Some(e)))),
                };
                if self.optimistic_oscillation {
                    self.oscillating = Some(*osc);
                }
                Ok(Some(cx.send(&self.commands, vec![(topic, payload)], self.optimistic_oscillation, None)))
            }
            Call::FanSetDirection(dir) => {
                if let Some(refused) = self.require(DIRECTION, false, "set_direction", cx) {
                    return Ok(Some(refused));
                }
                let Some(topic) = self.direction_command_topic.clone() else {
                    return Ok(Some(cx.send(&self.commands, vec![], false, None)));
                };
                let payload = match self.render_opt_cmd(
                    self.direction_command_template.is_some(),
                    DIR_CMD_SUFFIX,
                    minijinja::Value::from(dir.as_str()),
                    dir.clone(),
                    cx,
                ) {
                    Ok(p) => p,
                    Err(e) => return Ok(Some(cx.send(&self.commands, vec![], false, Some(e)))),
                };
                if self.optimistic_direction {
                    self.direction = Some(dir.clone());
                }
                Ok(Some(cx.send(&self.commands, vec![(topic, payload)], self.optimistic_direction, None)))
            }
            Call::FanSetPresetMode(pm) => {
                if let Some(refused) = self.require(SET_SPEED | PRESET_MODE, true, "set_preset_mode", cx) {
                    return Ok(Some(refused));
                }
                if !self.preset_modes.iter().any(|m| m == pm) {
                    return Ok(Some(cx.refuse(
                        &self.commands,
                        format!("Preset mode {pm} is not valid, valid preset modes are: {}", self.preset_modes.join(", ")),
                    )));
                }
                let msg = match self.preset_command(pm, cx) {
                    Ok(Some(m)) => vec![m],
                    Ok(None) => vec![],
                    Err(e) => return Ok(Some(cx.send(&self.commands, vec![], false, Some(e)))),
                };
                if self.optimistic_preset_mode {
                    self.preset_mode = Some(pm.clone());
                }
                Ok(Some(cx.send(&self.commands, msg, self.optimistic_preset_mode, None)))
            }
            _ => Ok(None),
        }
    }

    type Assumed = FanAssumed;

    fn assumed(&self) -> FanAssumed {
        self.snapshot()
    }

    fn set_assumed(&mut self, assumed: FanAssumed) {
        self.value = assumed.value;
        self.percentage = assumed.percentage;
        self.preset_mode = assumed.preset_mode;
        self.oscillating = assumed.oscillating;
        self.direction = assumed.direction;
    }

    fn take_intermediates(&mut self) -> Vec<FanAssumed> {
        std::mem::take(&mut self.intermediates)
    }

    fn assume(&mut self, now: &FanAssumed, was: &FanAssumed, moment: super::platform::Moment) {
        if moment != super::platform::Moment::AllSent {
            return;
        }
        if now.value != was.value {
            self.value = now.value.clone();
        }
        if now.percentage != was.percentage {
            self.percentage = now.percentage;
        }
        if now.preset_mode != was.preset_mode {
            self.preset_mode = now.preset_mode.clone();
        }
        if now.oscillating != was.oscillating {
            self.oscillating = now.oscillating;
        }
        if now.direction != was.direction {
            self.direction = now.direction.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mqtt::{Config, Kind};
    use proptest::prelude::*;

    #[test]
    fn fan_validates_speed_range_and_preset_pairs() {
        assert!(Config::parse(Kind::Fan, &json!({"command_topic": "c", "speed_range_min": 0})).is_err());
        assert!(Config::parse(Kind::Fan, &json!({"command_topic": "c", "speed_range_min": 5, "speed_range_max": 5})).is_err());
        assert!(Config::parse(Kind::Fan, &json!({"command_topic": "c", "preset_modes": ["a"]})).is_err());
        assert!(Config::parse(Kind::Fan, &json!({"command_topic": "c", "preset_mode_command_topic": "p"})).is_err());
        assert!(Config::parse(
            Kind::Fan,
            &json!({"command_topic": "c", "preset_mode_command_topic": "p", "preset_modes": ["None"]})
        ).is_err());
        // Extreme i64 bounds must never overflow.
        let cfg = Config::parse(
            Kind::Fan,
            &json!({"command_topic": "c", "percentage_command_topic": "p", "speed_range_min": 1, "speed_range_max": i64::MAX}),
        )
        .unwrap();
        assert_eq!(cfg.fixed["supported_features"], json!(49));
    }

    proptest! {
        #[test]
        fn fan_scaling_stays_within_bounds(
            min in 1i64..=50,
            span in 1i64..=200,
            pct in 0u8..=100,
        ) {
            let max = min + span;
            let ranged = percentage_to_ranged_value(min, max, pct).ceil() as i64;
            prop_assert!(ranged >= min - 1 && ranged <= max);
            let back = ranged_value_to_percentage(min, max, ranged as f64);
            prop_assert!((0..=100).contains(&back));
        }

        #[test]
        fn fan_extreme_i64_ranges_never_panic(
            a in 1i64..=i64::MAX - 1,
            pct in 0u8..=100,
        ) {
            let max = i64::MAX;
            let ranged = percentage_to_ranged_value(a, max, pct);
            prop_assert!(ranged.is_finite());
            let _ = ranged_value_to_percentage(a, max, ranged);
        }
    }
}

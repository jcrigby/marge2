//! MQTT lights of the default schema (`schema: basic`, or no schema at all):
//! one topic per attribute in each direction, each with an optional template.
//!
//! Ported from the oracle's `components/mqtt/light/schema_basic.py`. The
//! attributes shown are worked out exactly as for JSON lights, from the same
//! [`LightState`]; only what arrives and what is sent differ.

use serde_json::{Map, Value, json};

use super::json_light::{Crash, LightConfig, LightState, Parsed, Schema, count, flag, py_int_text};
use crate::color;
use crate::light::{self, Action, ColorMode, Modes, Params, White};
use crate::number::py_float;

const EFFECT: u64 = 4;
const DEFAULT_MIN_KELVIN: i64 = 2000;
const DEFAULT_MAX_KELVIN: i64 = 6535;

/// The attributes a basic light has a topic for, in the order the oracle
/// subscribes to their state topics. A message on a topic shared by several
/// is handled by each in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    State,
    Brightness,
    Rgb,
    Rgbw,
    Rgbww,
    ColorMode,
    ColorTemp,
    Effect,
    Hs,
    Xy,
    White,
}

impl Part {
    pub const ALL: [Part; 11] = [
        Part::State, Part::Brightness, Part::Rgb, Part::Rgbw, Part::Rgbww, Part::ColorMode, Part::ColorTemp,
        Part::Effect, Part::Hs, Part::Xy, Part::White,
    ];

    fn prefix(self) -> &'static str {
        match self {
            Part::State => "state",
            Part::Brightness => "brightness",
            Part::Rgb => "rgb",
            Part::Rgbw => "rgbw",
            Part::Rgbww => "rgbww",
            Part::ColorMode => "color_mode",
            Part::ColorTemp => "color_temp",
            Part::Effect => "effect",
            Part::Hs => "hs",
            Part::Xy => "xy",
            Part::White => "white",
        }
    }

    /// The discovery key of this part's state topic. The light's own on/off
    /// state topic is the common `state_topic`.
    pub fn state_topic_key(self) -> Option<String> {
        match self {
            Part::State => Some("state_topic".into()),
            Part::White => None,
            p => Some(format!("{}_state_topic", p.prefix())),
        }
    }

    pub fn value_template_key(self) -> Option<String> {
        match self {
            Part::White => None,
            p => Some(format!("{}_value_template", p.prefix())),
        }
    }

    fn command_topic_key(self) -> Option<String> {
        match self {
            Part::State | Part::ColorMode => None,
            p => Some(format!("{}_command_topic", p.prefix())),
        }
    }

    fn command_template_key(self) -> Option<String> {
        match self {
            Part::State | Part::ColorMode | Part::White => None,
            p => Some(format!("{}_command_template", p.prefix())),
        }
    }
}

/// Discovery fields a basic light understands, beyond the common ones.
pub(super) fn fields() -> Vec<String> {
    let mut f: Vec<String> = [
        "command_topic", "schema", "brightness_scale", "color_temp_kelvin", "effect_list", "max_mireds", "min_mireds",
        "max_kelvin", "min_kelvin", "on_command_type", "payload_on", "payload_off", "white_scale", "optimistic",
        "retain",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for p in Part::ALL {
        f.extend(p.state_topic_key().filter(|k| k != "state_topic"));
        f.extend(p.value_template_key());
        f.extend(p.command_topic_key());
        f.extend(p.command_template_key());
    }
    f
}

/// When the on payload goes to the command topic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OnCommand {
    /// Before the other attributes.
    First,
    /// After them.
    Last,
    /// Never: setting a brightness switches the light on.
    Brightness,
}

/// What a basic light's discovery payload adds to [`LightConfig`].
#[derive(Clone, Debug, PartialEq)]
pub struct Basic {
    state_topics: Vec<(Part, String)>,
    command_topics: Vec<(Part, String)>,
    /// Parts with a value template.
    value_templates: Vec<Part>,
    /// Parts with a command template.
    command_templates: Vec<Part>,
    pub on_command: OnCommand,
    pub payload_on: String,
    pub payload_off: String,
    /// The `optimistic` flag as given.
    optimistic: bool,
}

impl Basic {
    fn state_topic(&self, part: Part) -> Option<&str> {
        self.state_topics.iter().find(|(p, _)| *p == part).map(|(_, t)| t.as_str())
    }

    fn command_topic(&self, part: Part) -> Option<&str> {
        self.command_topics.iter().find(|(p, _)| *p == part).map(|(_, t)| t.as_str())
    }

    /// Topics to subscribe to, besides the common ones.
    pub fn topics(&self) -> impl Iterator<Item = &str> {
        self.state_topics.iter().filter(|(p, _)| *p != Part::State).map(|(_, t)| t.as_str())
    }

    /// The parts listening on `topic`, in the oracle's order.
    pub fn parts_on(&self, topic: &str) -> Vec<Part> {
        let mut parts: Vec<Part> =
            self.state_topics.iter().filter(|(_, t)| super::topic_matches(t, topic)).map(|(p, _)| *p).collect();
        parts.sort();
        parts
    }

    pub fn has_value_template(&self, part: Part) -> bool {
        self.value_templates.contains(&part)
    }

    fn has_command_template(&self, part: Part) -> bool {
        self.command_templates.contains(&part)
    }

    /// An attribute follows what was asked rather than what the device says.
    fn optimistic(&self, part: Part) -> bool {
        let none = |p: Part| self.state_topic(p).is_none();
        self.optimistic
            || match part {
                Part::Brightness => {
                    (self.command_topic(Part::Brightness).is_some() && none(Part::Brightness))
                        || (self.command_topic(Part::Brightness).is_none() && none(Part::Rgb))
                }
                p => none(p),
            }
    }

    /// The template suffix under which each of the light's templates is
    /// stored, with the discovery key it came from.
    pub fn template_keys(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for p in &self.value_templates {
            let k = p.value_template_key().unwrap();
            out.push((format!("\u{1}{k}"), k));
        }
        for p in &self.command_templates {
            let k = p.command_template_key().unwrap();
            out.push((format!("\u{1}{k}"), k));
        }
        out
    }
}

pub fn value_template_suffix(part: Part) -> String {
    format!("\u{1}{}", part.value_template_key().unwrap())
}

pub fn command_template_suffix(part: Part) -> String {
    format!("\u{1}{}", part.command_template_key().unwrap())
}

fn text(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Err(format!("{key} is not text")),
    }
}

/// A topic the light publishes to: no wildcards, as in the original.
fn publish_topic(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    let t = text(obj, key)?;
    if let Some(t) = &t
        && (t.is_empty() || t.contains(['+', '#'])) {
            return Err(format!("{key} {t:?} is not a topic that can be published to"));
        }
    Ok(t)
}

/// Read a basic light's discovery payload, with abbreviations expanded.
/// Returns the config, its capability attributes and its fixed attributes.
pub fn parse(obj: &Map<String, Value>) -> Result<Parsed, String> {
    let mut state_topics = Vec::new();
    let mut command_topics = Vec::new();
    let mut value_templates = Vec::new();
    let mut command_templates = Vec::new();
    for p in Part::ALL {
        if let Some(k) = p.state_topic_key()
            && let Some(t) = text(obj, &k)? {
                state_topics.push((p, t));
            }
        if let Some(k) = p.command_topic_key()
            && let Some(t) = publish_topic(obj, &k)? {
                command_topics.push((p, t));
            }
        if p.value_template_key().is_some_and(|k| obj.contains_key(&k)) {
            value_templates.push(p);
        }
        if p.command_template_key().is_some_and(|k| obj.contains_key(&k)) {
            command_templates.push(p);
        }
    }
    publish_topic(obj, "command_topic")?;
    let on_command = match text(obj, "on_command_type")?.as_deref() {
        None | Some("last") => OnCommand::Last,
        Some("first") => OnCommand::First,
        Some("brightness") => OnCommand::Brightness,
        Some(o) => return Err(format!("on_command_type {o} is not one of first, last, brightness")),
    };
    let has = |p: Part| command_topics.iter().any(|(q, _)| *q == p);
    // The original's order: each colour topic present names the initial
    // mode, the later one winning; several make it unknown.
    let mut modes = Vec::new();
    for (part, mode) in [
        (Part::ColorTemp, ColorMode::ColorTemp),
        (Part::Hs, ColorMode::Hs),
        (Part::Rgb, ColorMode::Rgb),
        (Part::Rgbw, ColorMode::Rgbw),
        (Part::Rgbww, ColorMode::Rgbww),
        (Part::White, ColorMode::White),
        (Part::Xy, ColorMode::Xy),
    ] {
        if has(part) {
            modes.push(mode);
        }
    }
    if modes.is_empty() {
        modes.push(if has(Part::Brightness) { ColorMode::Brightness } else { ColorMode::Onoff });
    }
    let modes = Modes::new(&modes)?;
    let min_kelvin = match count(obj, "max_mireds", 0)?.filter(|m| *m != 0) {
        Some(m) => color::mired_to_kelvin(m as f64).ok_or("max_mireds is zero")?,
        None => count(obj, "min_kelvin", 1)?.unwrap_or(DEFAULT_MIN_KELVIN),
    };
    let max_kelvin = match count(obj, "min_mireds", 0)?.filter(|m| *m != 0) {
        Some(m) => color::mired_to_kelvin(m as f64).ok_or("min_mireds is zero")?,
        None => count(obj, "max_kelvin", 1)?.unwrap_or(DEFAULT_MAX_KELVIN),
    };
    let effect_list = match obj.get("effect_list") {
        None => Value::Null,
        Some(v) => {
            let list = match v {
                Value::Array(a) => a.clone(),
                other => vec![other.clone()],
            };
            if list.iter().any(|e| !e.is_string()) {
                return Err("effect_list holds something that is not text".into());
            }
            Value::Array(list)
        }
    };
    let features = if has(Part::Effect) { EFFECT } else { 0 };
    let basic = Basic {
        state_topics,
        command_topics,
        value_templates,
        command_templates,
        on_command,
        payload_on: text(obj, "payload_on")?.unwrap_or_else(|| "ON".into()),
        payload_off: text(obj, "payload_off")?.unwrap_or_else(|| "OFF".into()),
        optimistic: flag(obj, "optimistic", false)?,
    };
    let config = LightConfig {
        modes,
        brightness: true,
        brightness_scale: count(obj, "brightness_scale", 1)?.unwrap_or(255) as f64,
        kelvin: flag(obj, "color_temp_kelvin", false)?,
        min_kelvin,
        max_kelvin,
        features,
        effect_list,
        flash_short: 0,
        flash_long: 0,
        white_scale: count(obj, "white_scale", 1)?.unwrap_or(255) as f64,
        schema: Schema::Basic(Box::new(basic)),
    };
    let mut capabilities = Map::new();
    if config.modes.has(ColorMode::ColorTemp) {
        capabilities.insert("min_color_temp_kelvin".into(), json!(config.min_kelvin));
        capabilities.insert("max_color_temp_kelvin".into(), json!(config.max_kelvin));
    }
    if config.features & EFFECT != 0 {
        capabilities.insert("effect_list".into(), config.effect_list.clone());
    }
    capabilities.insert("supported_color_modes".into(), json!(config.modes.names()));
    let mut fixed = Map::new();
    fixed.insert("supported_features".into(), json!(config.features));
    Ok((config, capabilities, fixed))
}

/// Python's `str(payload).split(",")` with each piece through `int()`.
fn ints(payload: &str) -> Option<Vec<i64>> {
    payload.split(',').map(py_int_text).collect()
}

/// Python's `str(payload).split(",", 2)` with each piece through `float()`.
fn floats(payload: &str) -> Option<Vec<f64>> {
    payload.splitn(3, ',').map(py_float).collect()
}

/// Python's `round(x)` on a float: an error for NaN and the infinities.
fn round(x: f64) -> Result<i64, Crash> {
    if x.is_finite() { Ok(color::py_round(x)) } else { Err(Crash) }
}

impl LightState {
    /// One part's handling of a message, its value template already
    /// applied. On `Err` the oracle raised: what was changed before that
    /// stays, but the state is not written.
    pub fn on_basic(
        &mut self,
        config: &LightConfig,
        basic: &Basic,
        on: &mut Option<String>,
        part: Part,
        payload: &str,
    ) -> Result<(), Crash> {
        if payload.is_empty() {
            return Ok(());
        }
        let follows_mode = basic.optimistic || basic.state_topic(Part::ColorMode).is_none();
        match part {
            Part::State => {
                if payload == basic.payload_on {
                    *on = Some("on".into());
                } else if payload == basic.payload_off {
                    *on = Some("off".into());
                } else if payload == "None" {
                    *on = None;
                }
            }
            Part::Brightness => {
                let v = py_float(payload).ok_or(Crash)?;
                if v == 0.0 {
                    return Ok(());
                }
                self.brightness = Some(round(v / config.brightness_scale * 255.0)?.min(255));
            }
            Part::Rgb | Part::Rgbw | Part::Rgbww => {
                let (mode, n) = match part {
                    Part::Rgb => (ColorMode::Rgb, 3),
                    Part::Rgbw => (ColorMode::Rgbw, 4),
                    _ => (ColorMode::Rgbww, 5),
                };
                let mut c = ints(payload).ok_or(Crash)?;
                // The original keeps a colour with the wrong number of
                // channels and fails only when showing it.
                if c.len() != n {
                    eprintln!("light: ignoring a {} message of {} values: {payload:?}", mode.name(), c.len());
                    return Ok(());
                }
                if follows_mode {
                    self.mode = Some(mode);
                }
                if basic.state_topic(Part::Brightness).is_none() {
                    let f: Vec<f64> = c.iter().map(|v| *v as f64).collect();
                    let rgb = match mode {
                        ColorMode::Rgb => [c[0], c[1], c[2]],
                        ColorMode::Rgbw => color::rgbw_to_rgb(f[0], f[1], f[2], f[3]),
                        _ => color::rgbww_to_rgb(f[0], f[1], f[2], f[3], f[4], config.min_kelvin as f64, config.max_kelvin as f64)
                            .ok_or(Crash)?,
                    };
                    let brightness = *rgb.iter().max().unwrap();
                    if brightness == 0 {
                        return Ok(());
                    }
                    self.brightness = Some(brightness);
                    c = c.iter().map(|v| color::py_round(*v as f64 / brightness as f64 * 255.0).min(255)).collect();
                }
                match mode {
                    ColorMode::Rgb => self.rgb = Some([c[0], c[1], c[2]]),
                    ColorMode::Rgbw => self.rgbw = Some([c[0], c[1], c[2], c[3]]),
                    _ => self.rgbww = Some([c[0], c[1], c[2], c[3], c[4]]),
                }
            }
            Part::ColorMode => {
                self.mode = match payload {
                    "unknown" => None,
                    m => Some(ColorMode::parse(m).ok_or(Crash)?),
                };
            }
            Part::ColorTemp => {
                if follows_mode {
                    self.mode = Some(ColorMode::ColorTemp);
                }
                let v = py_int_text(payload).ok_or(Crash)?;
                let k = if config.kelvin { v } else { color::mired_to_kelvin(v as f64).ok_or(Crash)? };
                self.kelvin = Some(json!(k));
            }
            Part::Effect => self.effect = Some(json!(payload)),
            Part::Hs | Part::Xy => {
                let Some(v) = floats(payload) else {
                    // A bad hs value is logged and dropped; a bad xy value raises.
                    return if part == Part::Hs { Ok(()) } else { Err(Crash) };
                };
                if v.len() != 2 {
                    eprintln!("light: ignoring a colour message of {} values: {payload:?}", v.len());
                    return Ok(());
                }
                if part == Part::Hs {
                    if follows_mode {
                        self.mode = Some(ColorMode::Hs);
                    }
                    self.hs = Some((v[0], v[1]));
                } else {
                    if follows_mode {
                        self.mode = Some(ColorMode::Xy);
                    }
                    self.xy = Some((v[0], v[1]));
                }
            }
            Part::White => {}
        }
        Ok(())
    }

    /// `light.turn_on` on a basic light. `render` applies a part's command
    /// template to a value and its extra variables.
    pub fn basic_turn_on(
        &mut self,
        config: &LightConfig,
        basic: &Basic,
        on: &mut Option<String>,
        optimistic: bool,
        p: &Params,
        render: &dyn Fn(Part, Value, Map<String, Value>) -> Result<String, String>,
    ) -> Result<Sent, Crash> {
        let is_on = on.as_deref() == Some("on");
        match light::turn_on(&config.light(self, is_on), p.clone()).ok_or(Crash)? {
            Action::On(q) => Ok(self.basic_send_on(config, basic, on, optimistic, q, render)),
            Action::Off(_) => Ok(self.basic_turn_off(basic, on, optimistic)),
        }
    }

    pub fn basic_turn_off(&mut self, basic: &Basic, on: &mut Option<String>, optimistic: bool) -> Sent {
        if optimistic {
            *on = Some("off".into());
        }
        Sent { messages: vec![(None, basic.payload_off.clone())], write: optimistic, error: None }
    }

    /// The original's `async_turn_on`, given an already fitted call.
    fn basic_send_on(
        &mut self,
        config: &LightConfig,
        basic: &Basic,
        on: &mut Option<String>,
        optimistic: bool,
        mut p: Params,
        render: &dyn Fn(Part, Value, Map<String, Value>) -> Result<String, String>,
    ) -> Sent {
        let mut sent = Sent { messages: Vec::new(), write: false, error: None };
        if let Err(e) = self.basic_send_parts(config, basic, &mut p, render, &mut sent) {
            // The original raises before writing the state.
            sent.error = Some(e);
            sent.write = false;
            return sent;
        }
        if optimistic {
            *on = Some("on".into());
            sent.write = true;
        }
        sent
    }

    fn basic_send_parts(
        &mut self,
        config: &LightConfig,
        basic: &Basic,
        p: &mut Params,
        render: &dyn Fn(Part, Value, Map<String, Value>) -> Result<String, String>,
        sent: &mut Sent,
    ) -> Result<(), String> {
        let follows_mode = basic.optimistic || basic.state_topic(Part::ColorMode).is_none();
        let payload = |part: Part, value: Value, vars: Map<String, Value>, plain: String| -> Result<String, String> {
            if basic.has_command_template(part) { render(part, value, vars) } else { Ok(plain) }
        };
        // Whether an attribute follows the call; if so the state is written.
        let follows = |part: Part, sent: &mut Sent| -> bool {
            let yes = basic.optimistic(part);
            sent.write |= yes;
            yes
        };
        let to = |part: Part| basic.command_topic(part).map(str::to_string);
        let has = |part: Part| basic.command_topic(part).is_some();

        if basic.on_command == OnCommand::First {
            sent.messages.push((None, basic.payload_on.clone()));
            sent.write = true;
        } else if basic.on_command == OnCommand::Brightness && p.brightness.is_none() && p.white.is_none() {
            p.brightness = Some(self.brightness.filter(|b| *b != 0).unwrap_or(255));
        }
        // Colours are dimmed by the brightness unless it has its own topic.
        let own = self.brightness;
        let requested = p.brightness;
        let scale = |c: &[i64], brightness: Option<i64>| -> Vec<i64> {
            let b = match brightness {
                Some(b) => b,
                None if has(Part::Brightness) => 255,
                None => requested.filter(|b| *b != 0).or(own.filter(|b| *b != 0)).unwrap_or(255),
            };
            c.iter().map(|v| (*v as f64 * b as f64 / 255.0) as i64).collect()
        };
        let rgbx = |part: Part, c: &[i64]| -> Result<String, String> {
            let names: &[&str] = match c.len() {
                3 => &["red", "green", "blue"],
                4 => &["red", "green", "blue", "white"],
                _ => &["red", "green", "blue", "cold_white", "warm_white"],
            };
            let text = c.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(",");
            let vars = names.iter().zip(c).map(|(n, v)| (n.to_string(), json!(v))).collect();
            payload(part, json!(text), vars, text.clone())
        };
        let f = crate::number::py_repr_float;

        if let (Some((h, s)), true) = (p.hs, has(Part::Hs)) {
            let plain = format!("{},{}", f(h), f(s));
            let vars = Map::from_iter([("hue".to_string(), json!(h)), ("sat".to_string(), json!(s))]);
            sent.messages.push((to(Part::Hs), payload(Part::Hs, json!(plain), vars, plain.clone())?));
            if follows(Part::Hs, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::Hs);
                }
                self.hs = Some((h, s));
            }
        }
        if let (Some(c), true) = (p.rgb, has(Part::Rgb)) {
            sent.messages.push((to(Part::Rgb), rgbx(Part::Rgb, &scale(&c, None))?));
            if follows(Part::Rgb, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::Rgb);
                }
                self.rgb = Some(c);
            }
        }
        if let (Some(c), true) = (p.rgbw, has(Part::Rgbw)) {
            sent.messages.push((to(Part::Rgbw), rgbx(Part::Rgbw, &scale(&c, None))?));
            if follows(Part::Rgbw, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::Rgbw);
                }
                self.rgbw = Some(c);
            }
        }
        if let (Some(c), true) = (p.rgbww, has(Part::Rgbww)) {
            sent.messages.push((to(Part::Rgbww), rgbx(Part::Rgbww, &scale(&c, None))?));
            if follows(Part::Rgbww, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::Rgbww);
                }
                self.rgbww = Some(c);
            }
        }
        if let (Some((x, y)), true) = (p.xy, has(Part::Xy)) {
            let plain = format!("{},{}", f(x), f(y));
            let vars = Map::from_iter([("x".to_string(), json!(x)), ("y".to_string(), json!(y))]);
            sent.messages.push((to(Part::Xy), payload(Part::Xy, json!(plain), vars, plain.clone())?));
            if follows(Part::Xy, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::Xy);
                }
                self.xy = Some((x, y));
            }
        }
        if let Some(b) = p.brightness {
            // Without a brightness topic, the brightness goes out as the
            // current colour dimmed to it.
            let dimmed = if has(Part::Brightness) {
                let scale = config.brightness_scale;
                let device = (color::py_round(b as f64 / 255.0 * scale) as f64).min(scale).max(1.0) as i64;
                Some((Part::Brightness, payload(Part::Brightness, json!(device), Map::new(), device.to_string())?))
            } else if p.rgb.is_none() && has(Part::Rgb) {
                let c = self.rgb.unwrap_or([255; 3]);
                Some((Part::Rgb, rgbx(Part::Rgb, &scale(&c, Some(b)))?))
            } else if p.rgbw.is_none() && has(Part::Rgbw) {
                let c = self.rgbw.unwrap_or([255; 4]);
                Some((Part::Rgbw, rgbx(Part::Rgbw, &scale(&c, Some(b)))?))
            } else if p.rgbww.is_none() && has(Part::Rgbww) {
                let c = self.rgbww.unwrap_or([255; 5]);
                Some((Part::Rgbww, rgbx(Part::Rgbww, &scale(&c, Some(b)))?))
            } else {
                None
            };
            if let Some((part, text)) = dimmed {
                sent.messages.push((to(part), text));
                if follows(Part::Brightness, sent) {
                    self.brightness = Some(b);
                }
            }
        }
        if let (Some(k), true) = (p.color_temp_kelvin, has(Part::ColorTemp)) {
            let v = if config.kelvin { k } else { color::kelvin_to_mired(k as f64).ok_or("division by zero")? };
            sent.messages.push((to(Part::ColorTemp), payload(Part::ColorTemp, json!(v), Map::new(), v.to_string())?));
            if follows(Part::ColorTemp, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::ColorTemp);
                }
                self.kelvin = Some(json!(k));
            }
        }
        if let (Some(e), true, Value::Array(list)) = (&p.effect, has(Part::Effect), &config.effect_list)
            && list.iter().any(|l| l.as_str() == Some(e)) {
                sent.messages.push((to(Part::Effect), payload(Part::Effect, json!(e), Map::new(), e.clone())?));
                if follows(Part::Effect, sent) {
                    self.effect = Some(json!(e));
                }
            }
        if let (Some(w), true) = (p.white, has(Part::White)) {
            let w = match w {
                White::Current => 1,
                White::Level(w) => w,
            };
            let scale = config.white_scale;
            let device = (color::py_round(w as f64 / 255.0 * scale) as f64).min(scale) as i64;
            sent.messages.push((to(Part::White), device.to_string()));
            if follows(Part::Brightness, sent) {
                if follows_mode {
                    self.mode = Some(ColorMode::White);
                }
                self.brightness = Some(w);
            }
        }
        if basic.on_command == OnCommand::Last {
            sent.messages.push((None, basic.payload_on.clone()));
            sent.write = true;
        }
        Ok(())
    }
}

/// What a command sends: each message's topic, where None is the light's
/// own command topic, and payload, in order. `error` means the call failed
/// after sending the messages before it.
#[derive(Debug, PartialEq)]
pub struct Sent {
    pub messages: Vec<(Option<String>, String)>,
    pub write: bool,
    pub error: Option<String>,
}


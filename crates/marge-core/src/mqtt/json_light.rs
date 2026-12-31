//! MQTT lights that speak JSON (`schema: json`), as Zigbee2MQTT's do.
//!
//! Ported from the oracle's `components/mqtt/light/schema_json.py` and the
//! attribute logic in `components/light/entity.py`. The device's messages
//! are read with Python's coercions (`"12"` is 12, `3.9` is 3, `true` is 1),
//! and colour values are not clamped, because the oracle does neither.

use serde_json::{Map, Value, json};

use super::fields::Fields;
use crate::color;
use crate::light::{self, Action, ColorMode, Flash, Modes, Params, White};

const EFFECT: u64 = 4;
const FLASH: u64 = 8;
const TRANSITION: u64 = 32;
const DEFAULT_MIN_KELVIN: i64 = 2000;
const DEFAULT_MAX_KELVIN: i64 = 6535;

/// A JSON light's configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct LightConfig {
    pub modes: Modes,
    /// The `brightness` flag. Without it, colours are sent pre-scaled by
    /// the requested brightness.
    pub brightness: bool,
    pub brightness_scale: f64,
    /// Colour temperature travels in kelvin rather than mireds.
    pub kelvin: bool,
    pub min_kelvin: i64,
    pub max_kelvin: i64,
    pub features: u64,
    pub effect_list: Value,
    pub flash_short: i64,
    pub flash_long: i64,
    pub white_scale: f64,
    pub schema: Schema,
}

/// A light's config, its capability attributes and its fixed attributes.
pub type Parsed = (LightConfig, Map<String, Value>, Map<String, Value>);

/// How the light talks to its device.
#[derive(Clone, Debug, PartialEq)]
pub enum Schema {
    /// One JSON document each way, on the state and command topics.
    Json,
    /// A topic per attribute.
    Basic(Box<super::basic_light::Basic>),
    /// Custom command/value templates on shared state and command topics.
    Template(Box<super::template_light::TemplateLight>),
}

/// The colour temperature range: mireds, when given and not zero, win over
/// kelvin, as in the original; zero kelvin would later divide by zero
/// there, so it is refused here. All four fields are read either way.
pub(super) fn kelvin_range(f: &Fields) -> Result<(i64, i64), String> {
    let (max_mireds, min_mireds) = (f.count("max_mireds", 0)?, f.count("min_mireds", 0)?);
    let (min_kelvin, max_kelvin) = (f.count("min_kelvin", 1)?, f.count("max_kelvin", 1)?);
    let min = match max_mireds.filter(|m| *m != 0) {
        Some(m) => color::mired_to_kelvin(m as f64).ok_or("max_mireds is zero")?,
        None => min_kelvin.unwrap_or(DEFAULT_MIN_KELVIN),
    };
    let max = match min_mireds.filter(|m| *m != 0) {
        Some(m) => color::mired_to_kelvin(m as f64).ok_or("min_mireds is zero")?,
        None => max_kelvin.unwrap_or(DEFAULT_MAX_KELVIN),
    };
    Ok((min, max))
}

impl LightConfig {
    /// Read the light part of a discovery payload, with abbreviations
    /// already expanded. Returns the config, its capability attributes and
    /// its fixed attributes.
    pub(super) fn parse(f: &Fields) -> Result<Parsed, String> {
        let brightness = f.flag("brightness", false)?;
        let modes = match f.get("supported_color_modes") {
            None if brightness => Modes::new(&[ColorMode::Brightness])?,
            None => Modes::new(&[ColorMode::Onoff])?,
            Some(v) => {
                let list = match v {
                    Value::Array(a) => a.clone(),
                    other => vec![other.clone()],
                };
                let modes: Vec<ColorMode> = list
                    .iter()
                    .map(|m| m.as_str().and_then(ColorMode::parse).ok_or_else(|| format!("{m} is not a colour mode")))
                    .collect::<Result<_, _>>()?;
                Modes::new(&modes)?
            }
        };
        let brightness_scale = f.count("brightness_scale", 1)?.unwrap_or(255) as f64;
        let white_scale = f.count("white_scale", 1)?.unwrap_or(255) as f64;
        let (min_kelvin, max_kelvin) = kelvin_range(f)?;
        let effect = f.flag("effect", false)?;
        let features = if effect { EFFECT } else { 0 }
            | if f.flag("flash", true)? { FLASH } else { 0 }
            | if f.flag("transition", true)? { TRANSITION } else { 0 };
        let effect_list = match f.get("effect_list") {
            None => Value::Null,
            Some(v) => {
                let list = match v {
                    Value::Array(a) => a.clone(),
                    other => vec![other.clone()],
                };
                Value::Array(
                    list.iter()
                        .map(|e| match e {
                            Value::String(_) => Ok(e.clone()),
                            _ => Err("effect_list holds something that is not text".to_string()),
                        })
                        .collect::<Result<_, _>>()?,
                )
            }
        };
        let config = LightConfig {
            brightness,
            brightness_scale,
            kelvin: f.flag("color_temp_kelvin", false)?,
            min_kelvin,
            max_kelvin,
            features,
            effect_list,
            flash_short: f.count("flash_time_short", 0)?.unwrap_or(2),
            flash_long: f.count("flash_time_long", 0)?.unwrap_or(10),
            white_scale,
            modes,
            schema: Schema::Json,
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

    /// Rediscovery of a JSON light ORs the new features into the old ones on
    /// the oracle, so a feature once offered stays (with a null effect list
    /// when the new config has none). Updates the shown attributes to match.
    pub(super) fn keep_features(
        &mut self,
        old: &LightConfig,
        capabilities: &mut Map<String, Value>,
        fixed: &mut Map<String, Value>,
    ) {
        if !(matches!(self.schema, Schema::Json) && matches!(old.schema, Schema::Json)) {
            return;
        }
        self.features |= old.features;
        if self.features & EFFECT != 0 {
            capabilities.insert("effect_list".into(), self.effect_list.clone());
        }
        fixed.insert("supported_features".into(), json!(self.features));
    }

    pub(super) fn light<'a>(&'a self, state: &LightState, is_on: bool) -> light::Light<'a> {
        light::Light {
            modes: &self.modes,
            min_kelvin: self.min_kelvin,
            max_kelvin: self.max_kelvin,
            effect: self.features & EFFECT != 0,
            flash: self.features & FLASH != 0,
            transition: self.features & TRANSITION != 0,
            is_on,
            brightness: state.brightness,
        }
    }
}

/// What the light last reported, or was last told when it is optimistic.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LightState {
    /// None is the oracle's "unknown": a light of several modes that has not
    /// said which one it is in.
    pub mode: Option<ColorMode>,
    pub brightness: Option<i64>,
    pub(super) hs: Option<(f64, f64)>,
    pub(super) rgb: Option<[i64; 3]>,
    pub(super) rgbw: Option<[i64; 4]>,
    pub(super) rgbww: Option<[i64; 5]>,
    pub(super) xy: Option<(f64, f64)>,
    /// A number, kept as sent: a device speaking kelvin may send a fraction.
    pub(super) kelvin: Option<Value>,
    pub(super) effect: Option<Value>,
}

use crate::number::py_float_json as py_float_of;

/// Python's `int(text)`, or None beyond the range of `i64`.
pub(super) fn py_int_text(s: &str) -> Option<i64> {
    crate::number::py_int_text(s).and_then(|n| i64::try_from(n).ok())
}

/// Python's `int(v)`, or None beyond the range of `i64`.
fn py_int_of(v: &Value) -> Option<i64> {
    crate::number::py_int_json(v).and_then(|n| i64::try_from(n).ok())
}

/// Python's truthiness of a JSON value.
pub(super) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The oracle's ways of failing on a message or a call: it raises, and the
/// state is not written, or the caller gets a server error.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crash;

fn pair(v: &Value) -> Option<(f64, f64)> {
    match v.as_array()?.as_slice() {
        [a, b] => Some((a.as_f64()?, b.as_f64()?)),
        _ => None,
    }
}

/// Colour channels as saved: N integers, each 0..=255.
fn channels<const N: usize>(v: &Value) -> Option<[i64; N]> {
    ints::<N>(v).filter(|c| c.iter().all(|x| (0..=255).contains(x)))
}

fn ints<const N: usize>(v: &Value) -> Option<[i64; N]> {
    let a = v.as_array()?;
    let mut out = [0; N];
    if a.len() != N {
        return None;
    }
    for (o, x) in out.iter_mut().zip(a) {
        *o = x.as_i64()?;
    }
    Some(out)
}

impl LightState {
    /// Take on one attribute of a state saved before a restart, as the
    /// oracle sets the attribute it shows from: null clears it. The saved
    /// file is read back from disk, so a brightness or colour channel
    /// outside 0..=255, which Marge never saves, is taken as absent.
    pub(super) fn restore(&mut self, key: &str, v: &Value) {
        match key {
            "brightness" => self.brightness = v.as_i64().filter(|b| (0..=255).contains(b)),
            "color_mode" => self.mode = v.as_str().and_then(ColorMode::parse),
            "color_temp_kelvin" => self.kelvin = (!v.is_null()).then(|| v.clone()),
            "effect" => self.effect = (!v.is_null()).then(|| v.clone()),
            "hs_color" => self.hs = pair(v),
            "xy_color" => self.xy = pair(v),
            "rgb_color" => self.rgb = channels::<3>(v),
            "rgbw_color" => self.rgbw = channels::<4>(v),
            "rgbww_color" => self.rgbww = channels::<5>(v),
            _ => {}
        }
    }

    pub fn new(config: &LightConfig) -> LightState {
        LightState { mode: config.modes.only(), ..LightState::default() }
    }

    /// The colour part of a state message. Nothing changes unless every
    /// value the mode needs is there and usable.
    fn update_color(&mut self, config: &LightConfig, msg: &Map<String, Value>) -> Result<(), Crash> {
        let Some(mode) = msg["color_mode"].as_str().and_then(ColorMode::parse).filter(|m| config.modes.has(*m)) else {
            return Ok(());
        };
        let color = msg.get("color").and_then(Value::as_object);
        let f = |k: &str| color.and_then(|c| c.get(k)).and_then(py_float_of);
        let i = |k: &str| color.and_then(|c| c.get(k)).and_then(py_int_of);
        match mode {
            ColorMode::ColorTemp => {
                let Some(v) = msg.get("color_temp") else { return Ok(()) };
                if config.kelvin {
                    // The original keeps whatever was sent; only numbers are
                    // kept here, as anything else breaks its later writes.
                    if v.is_number() {
                        self.kelvin = Some(v.clone());
                    } else {
                        return Ok(());
                    }
                } else {
                    let Some(mired) = py_float_of(v).filter(|_| !v.is_string()) else { return Ok(()) };
                    self.kelvin = Some(json!(color::mired_to_kelvin(mired).ok_or(Crash)?));
                }
            }
            ColorMode::Hs => match (f("h"), f("s")) {
                (Some(h), Some(s)) => self.hs = Some((h, s)),
                _ => return Ok(()),
            },
            ColorMode::Rgb => match (i("r"), i("g"), i("b")) {
                (Some(r), Some(g), Some(b)) => self.rgb = Some([r, g, b]),
                _ => return Ok(()),
            },
            ColorMode::Rgbw => match (i("r"), i("g"), i("b"), i("w")) {
                (Some(r), Some(g), Some(b), Some(w)) => self.rgbw = Some([r, g, b, w]),
                _ => return Ok(()),
            },
            ColorMode::Rgbww => match (i("r"), i("g"), i("b"), i("c"), i("w")) {
                (Some(r), Some(g), Some(b), Some(c), Some(w)) => self.rgbww = Some([r, g, b, c, w]),
                _ => return Ok(()),
            },
            ColorMode::Xy => match (f("x"), f("y")) {
                (Some(x), Some(y)) => self.xy = Some((x, y)),
                _ => return Ok(()),
            },
            ColorMode::White => {}
            ColorMode::Brightness | ColorMode::Onoff => return Ok(()),
        }
        self.mode = Some(mode);
        Ok(())
    }

    /// A message from the device. `on` is the entity's on/off value.
    /// Returns false when the state must not be written: the message was
    /// not a JSON object with a `state` key, or the oracle would fail on it.
    pub fn on_message(&mut self, config: &LightConfig, on: &mut Option<String>, payload: &str) -> bool {
        let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(payload) else { return false };
        match msg.get("state") {
            None => return false,
            Some(Value::String(s)) if s == "ON" => *on = Some("on".into()),
            Some(Value::String(s)) if s == "OFF" => *on = Some("off".into()),
            Some(Value::Null) => *on = None,
            Some(_) => {}
        }
        if msg.contains_key("color_mode") && self.update_color(config, &msg).is_err() {
            return false;
        }
        if config.modes.brightness()
            && let Some(v) = msg.get("brightness").filter(|v| truthy(v)) {
                let n = match v {
                    Value::Bool(_) => Some(1.0),
                    Value::Number(n) => n.as_f64(),
                    _ => None,
                };
                if let Some(n) = n {
                    self.brightness = Some(color::device_to_brightness(config.brightness_scale, n));
                }
            }
        // The original tests `supported_features and EFFECT`, which is true
        // for any light with a feature, so effects are read even from lights
        // that do not support them. Only their attribute stays hidden.
        if config.features != 0
            && let Some(e) = msg.get("effect") {
                self.effect = Some(e.clone());
            }
        true
    }

    /// Whether the oracle can show this state. A light that is on must be
    /// in one of its modes, or, while an effect runs, in on/off or
    /// brightness mode; otherwise writing the state fails.
    pub fn valid(&self, config: &LightConfig, is_on: bool) -> bool {
        let Some(mode) = self.mode.filter(|_| is_on) else { return true };
        if config.modes.has(mode) {
            return true;
        }
        let effect = if config.features & EFFECT != 0 { self.effect.as_ref() } else { None };
        let running = effect.is_some_and(|e| !e.is_null() && e.as_str() != Some("off") && e.as_str() != Some(""));
        running && (mode == ColorMode::Onoff || (mode == ColorMode::Brightness && config.modes.brightness()))
    }

    /// The state attributes, for a light that can be reached.
    pub fn attributes(&self, config: &LightConfig, is_on: bool, a: &mut Map<String, Value>) {
        let modes = &config.modes;
        let mode = if is_on { Some(self.mode) } else { None };
        if config.features & EFFECT != 0 {
            let effect = if is_on { self.effect.clone().unwrap_or(Value::Null) } else { Value::Null };
            a.insert("effect".into(), effect);
        }
        a.insert(
            "color_mode".into(),
            match mode {
                None => Value::Null,
                Some(None) => json!("unknown"),
                Some(Some(m)) => json!(m.name()),
            },
        );
        let current = mode.flatten();
        if modes.brightness() {
            let shown = current.filter(|m| m.has_brightness()).and(self.brightness);
            a.insert("brightness".into(), json!(shown));
        }
        if modes.has(ColorMode::ColorTemp) {
            let shown = if current == Some(ColorMode::ColorTemp) { self.kelvin.clone().unwrap_or(Value::Null) } else { Value::Null };
            a.insert("color_temp_kelvin".into(), shown);
        }
        if !(modes.color() || modes.has(ColorMode::ColorTemp)) {
            return;
        }
        for key in ["hs_color", "rgb_color", "xy_color"] {
            a.insert(key.into(), Value::Null);
        }
        if modes.has(ColorMode::Rgbw) {
            a.insert("rgbw_color".into(), Value::Null);
        }
        if modes.has(ColorMode::Rgbww) {
            a.insert("rgbww_color".into(), Value::Null);
        }
        let mut put = |hs: (f64, f64), rgb: [i64; 3], xy: (f64, f64)| {
            a.insert("hs_color".into(), json!([hs.0, hs.1]));
            a.insert("rgb_color".into(), json!(rgb));
            a.insert("xy_color".into(), json!([xy.0, xy.1]));
        };
        let f3 = |c: [i64; 3]| c.map(|v| v as f64);
        match current {
            Some(ColorMode::Hs) => {
                if let Some((h, s)) = self.hs {
                    put((color::py_round_to(h, 3), color::py_round_to(s, 3)), color::hs_to_rgb(h, s), color::hs_to_xy(h, s));
                }
            }
            Some(ColorMode::Xy) => {
                if let Some((x, y)) = self.xy {
                    put(color::xy_to_hs(x, y), color::xy_to_rgb(x, y), (color::py_round_to(x, 6), color::py_round_to(y, 6)));
                }
            }
            Some(ColorMode::Rgb) => {
                if let Some(rgb) = self.rgb {
                    let [r, g, b] = f3(rgb);
                    put(color::rgb_to_hs(r, g, b), rgb, color::rgb_to_xy(r, g, b));
                }
            }
            Some(ColorMode::Rgbw) => {
                if let Some(rgbw) = self.rgbw {
                    let [r, g, b] = f3(color::rgbw_to_rgb(rgbw[0] as f64, rgbw[1] as f64, rgbw[2] as f64, rgbw[3] as f64));
                    put(color::rgb_to_hs(r, g, b), [r as i64, g as i64, b as i64], color::rgb_to_xy(r, g, b));
                    a.insert("rgbw_color".into(), json!(rgbw));
                }
            }
            Some(ColorMode::Rgbww) => {
                if let Some(c) = self.rgbww {
                    let rgb = color::rgbww_to_rgb(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64, c[4] as f64,
                                                  config.min_kelvin as f64, config.max_kelvin as f64);
                    if let Some(rgb) = rgb {
                        let [r, g, b] = f3(rgb);
                        put(color::rgb_to_hs(r, g, b), rgb, color::rgb_to_xy(r, g, b));
                        a.insert("rgbww_color".into(), json!(c));
                    }
                }
            }
            Some(ColorMode::ColorTemp) => {
                if let Some(k) = self.kelvin.as_ref().and_then(Value::as_f64).filter(|k| *k != 0.0) {
                    let (h, s) = color::temperature_to_hs(k);
                    put((color::py_round_to(h, 3), color::py_round_to(s, 3)), color::hs_to_rgb(h, s), color::hs_to_xy(h, s));
                }
            }
            _ => {}
        }
    }

    /// `light.turn_on`: fit the call to the light, then build the message.
    pub fn turn_on(&mut self, config: &LightConfig, on: &mut Option<String>, optimistic: bool, p: &Params) -> Result<Value, Crash> {
        let is_on = on.as_deref() == Some("on");
        match light::turn_on(&config.light(self, is_on), p.clone()).ok_or(Crash)? {
            Action::On(q) => self.send_on(config, on, optimistic, q),
            Action::Off(q) => Ok(self.send_off(on, optimistic, &q, config)),
        }
    }

    /// `light.turn_off`.
    pub fn turn_off(&mut self, config: &LightConfig, on: &mut Option<String>, optimistic: bool, p: &Params) -> Value {
        let is_on = on.as_deref() == Some("on");
        let q = light::filter_off(&config.light(self, is_on), p.clone());
        self.send_off(on, optimistic, &q, config)
    }

    /// `light.toggle`: `turn_off` when the light is on, else `turn_on`,
    /// with the same fitting and the same brightness-zero rule.
    pub fn toggle(&mut self, config: &LightConfig, on: &mut Option<String>, optimistic: bool, p: &Params) -> Result<Value, Crash> {
        if on.as_deref() == Some("on") {
            Ok(self.turn_off(config, on, optimistic, p))
        } else {
            self.turn_on(config, on, optimistic, p)
        }
    }

    fn flash_and_transition(config: &LightConfig, p: &Params, msg: &mut Map<String, Value>) {
        if let Some(t) = &p.transition {
            msg.insert("transition".into(), json!(t));
        }
        match p.flash {
            Some(Flash::Long) => {
                msg.insert("flash".into(), json!(config.flash_long));
            }
            Some(Flash::Short) => {
                msg.insert("flash".into(), json!(config.flash_short));
            }
            None => {}
        }
    }

    fn send_off(&mut self, on: &mut Option<String>, optimistic: bool, p: &Params, config: &LightConfig) -> Value {
        let mut msg = Map::new();
        msg.insert("state".into(), json!("OFF"));
        Self::flash_and_transition(config, p, &mut msg);
        if optimistic {
            *on = Some("off".into());
        }
        Value::Object(msg)
    }

    /// The original's `async_turn_on`, given an already fitted call.
    fn send_on(&mut self, config: &LightConfig, on: &mut Option<String>, optimistic: bool, mut p: Params) -> Result<Value, Crash> {
        let modes = &config.modes;
        let mut msg = Map::new();
        msg.insert("state".into(), json!("ON"));
        // Without the brightness flag, colours go out already dimmed, and
        // the brightness is not sent on its own.
        let scale = |c: &[i64], p: &mut Params| -> Vec<i64> {
            let b = if config.brightness { 255 } else { p.brightness.take().unwrap_or(255) };
            c.iter().map(|v| color::py_round(*v as f64 / 255.0 * b as f64)).collect()
        };
        if let (Some((h, s)), true) = (p.hs, modes.has(ColorMode::Hs)) {
            msg.insert("color".into(), json!({"h": h, "s": s}));
            if optimistic {
                self.mode = Some(ColorMode::Hs);
                self.hs = Some((h, s));
            }
        }
        if let (Some(c), true) = (p.rgb, modes.has(ColorMode::Rgb)) {
            let c = scale(&c, &mut p);
            msg.insert("color".into(), json!({"r": c[0], "g": c[1], "b": c[2]}));
            if optimistic {
                self.mode = Some(ColorMode::Rgb);
                self.rgb = Some([c[0], c[1], c[2]]);
            }
        }
        if let (Some(c), true) = (p.rgbw, modes.has(ColorMode::Rgbw)) {
            let c = scale(&c, &mut p);
            msg.insert("color".into(), json!({"r": c[0], "g": c[1], "b": c[2], "w": c[3]}));
            if optimistic {
                self.mode = Some(ColorMode::Rgbw);
                self.rgbw = Some([c[0], c[1], c[2], c[3]]);
            }
        }
        if let (Some(c), true) = (p.rgbww, modes.has(ColorMode::Rgbww)) {
            let c = scale(&c, &mut p);
            msg.insert("color".into(), json!({"r": c[0], "g": c[1], "b": c[2], "c": c[3], "w": c[4]}));
            if optimistic {
                self.mode = Some(ColorMode::Rgbww);
                self.rgbww = Some([c[0], c[1], c[2], c[3], c[4]]);
            }
        }
        if let (Some((x, y)), true) = (p.xy, modes.has(ColorMode::Xy)) {
            msg.insert("color".into(), json!({"x": x, "y": y}));
            if optimistic {
                self.mode = Some(ColorMode::Xy);
                self.xy = Some((x, y));
            }
        }
        Self::flash_and_transition(config, &p, &mut msg);
        if let (Some(b), true) = (p.brightness, modes.brightness()) {
            msg.insert("brightness".into(), json!(color::brightness_to_device(config.brightness_scale, b as f64)));
            if optimistic {
                self.brightness = Some(b);
            }
        }
        if let Some(k) = p.color_temp_kelvin {
            let sent = if config.kelvin { k } else { color::kelvin_to_mired(k as f64).ok_or(Crash)? };
            msg.insert("color_temp".into(), json!(sent));
            if optimistic {
                self.mode = Some(ColorMode::ColorTemp);
                self.kelvin = Some(json!(k));
                self.hs = None;
            }
        }
        if let Some(e) = &p.effect {
            msg.insert("effect".into(), json!(e));
            if optimistic {
                self.effect = Some(json!(e));
            }
        }
        if let (Some(w), true) = (p.white, modes.has(ColorMode::White)) {
            // `true` reaches here only through toggle, where it counts as 1.
            let w = match w {
                White::Current => 1,
                White::Level(w) => w,
            };
            let level = (color::py_round(w as f64 / 255.0 * config.white_scale) as f64).min(config.white_scale).max(1.0);
            msg.insert("white".into(), json!(level as i64));
            if optimistic {
                self.mode = Some(ColorMode::White);
                self.brightness = Some(w);
            }
        }
        if optimistic {
            *on = Some("on".into());
        }
        Ok(Value::Object(msg))
    }
}

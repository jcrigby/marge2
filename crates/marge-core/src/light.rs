//! Light service calls: what `light.turn_on`, `turn_off` and `toggle`
//! accept, and how a call is fitted to a light before the light sees it.
//!
//! Ported from the oracle's `components/light` (`const.py` for the schema,
//! `helper.py` and `services.py` for the processing). Arguments are coerced
//! the way its validators coerce them: `"12"` and `12.9` are both brightness
//! 12, out-of-range brightness is clamped, out-of-range colours are refused.

use serde_json::{Map, Value};

use crate::color;
use crate::number::{py_float, py_repr_float};

/// Light colour modes, named as the oracle names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ColorMode {
    // Declared in alphabetical order of their names, which is the order the
    // oracle lists supported modes in.
    Brightness,
    ColorTemp,
    Hs,
    Onoff,
    Rgb,
    Rgbw,
    Rgbww,
    White,
    Xy,
}

impl ColorMode {
    pub const ALL: [ColorMode; 9] = [
        ColorMode::Brightness, ColorMode::ColorTemp, ColorMode::Hs, ColorMode::Onoff, ColorMode::Rgb,
        ColorMode::Rgbw, ColorMode::Rgbww, ColorMode::White, ColorMode::Xy,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ColorMode::Brightness => "brightness",
            ColorMode::ColorTemp => "color_temp",
            ColorMode::Hs => "hs",
            ColorMode::Onoff => "onoff",
            ColorMode::Rgb => "rgb",
            ColorMode::Rgbw => "rgbw",
            ColorMode::Rgbww => "rgbww",
            ColorMode::White => "white",
            ColorMode::Xy => "xy",
        }
    }

    pub fn parse(name: &str) -> Option<ColorMode> {
        ColorMode::ALL.into_iter().find(|m| m.name() == name)
    }

    /// Modes that carry a colour, as opposed to white or plain brightness.
    pub fn is_color(self) -> bool {
        matches!(self, ColorMode::Hs | ColorMode::Xy | ColorMode::Rgb | ColorMode::Rgbw | ColorMode::Rgbww)
    }

    /// Every mode but on/off has a brightness.
    pub fn has_brightness(self) -> bool {
        self != ColorMode::Onoff
    }
}

/// A light's supported colour modes, kept in the order the oracle shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct Modes(Vec<ColorMode>);

impl Modes {
    /// The oracle's `valid_supported_color_modes`.
    pub fn new(modes: &[ColorMode]) -> Result<Modes, String> {
        let mut m = modes.to_vec();
        m.sort();
        m.dedup();
        let invalid = m.is_empty()
            || (m.len() > 1 && (m.contains(&ColorMode::Brightness) || m.contains(&ColorMode::Onoff)))
            || (m.contains(&ColorMode::White) && !m.iter().any(|c| c.is_color()));
        if invalid || m.len() != modes.len() {
            return Err(format!("invalid supported_color_modes {:?}", modes.iter().map(|c| c.name()).collect::<Vec<_>>()));
        }
        Ok(Modes(m))
    }

    pub fn has(&self, mode: ColorMode) -> bool {
        self.0.contains(&mode)
    }

    pub fn brightness(&self) -> bool {
        self.0.iter().any(|m| m.has_brightness())
    }

    pub fn color(&self) -> bool {
        self.0.iter().any(|m| m.is_color())
    }

    pub fn only(&self) -> Option<ColorMode> {
        match self.0[..] {
            [m] => Some(m),
            _ => None,
        }
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.0.iter().map(|m| m.name()).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flash {
    Short,
    Long,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum White {
    /// `white: true`: white at the light's current brightness.
    Current,
    Level(i64),
}

/// The arguments of a light service call, validated and coerced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Params {
    /// Seconds. A value clamped to a bound becomes that bound as an
    /// integer, as in the original, and is sent to devices as one.
    pub transition: Option<serde_json::Number>,
    pub brightness: Option<i64>,
    pub brightness_step: Option<i64>,
    pub brightness_step_pct: Option<f64>,
    pub color_temp_kelvin: Option<i64>,
    pub hs: Option<(f64, f64)>,
    pub rgb: Option<[i64; 3]>,
    pub rgbw: Option<[i64; 4]>,
    pub rgbww: Option<[i64; 5]>,
    pub xy: Option<(f64, f64)>,
    pub white: Option<White>,
    pub flash: Option<Flash>,
    pub effect: Option<String>,
}

/// Why a call was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// The oracle refuses it too. The text is for people; only the text for
    /// an unknown key was checked against the oracle.
    Invalid(String),
    /// The oracle accepts it; Marge cannot do it yet.
    Unimplemented(String),
}

/// Keys every entity service accepts for choosing its targets.
pub const TARGET_FIELDS: [&str; 5] = ["entity_id", "device_id", "area_id", "floor_id", "label_id"];

/// Python's `int(v)`. None where Python raises.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(*b as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Value::String(s) => {
            let t = s.trim();
            let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
            let ok = !digits.is_empty()
                && !digits.starts_with('_')
                && !digits.ends_with('_')
                && !digits.contains("__")
                && digits.bytes().all(|b| b.is_ascii_digit() || b == b'_');
            if !ok {
                return None;
            }
            let n: i128 = digits.replace('_', "").parse().unwrap_or(i128::MAX);
            let n = if t.starts_with('-') { -n } else { n };
            Some(n.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
        }
        _ => None,
    }
}

/// Python's `float(v)`. None where Python raises.
fn py_float_of(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => py_float(s),
        _ => None,
    }
}

/// `Coerce(tuple)`: a list, or the characters of a string.
fn py_tuple(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Array(a) => Some(a.clone()),
        Value::String(s) => Some(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) => Some(o.keys().map(|k| Value::String(k.clone())).collect()),
        _ => None,
    }
}

/// `cv.string`.
fn cv_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) if n.is_f64() => n.as_f64().map(py_repr_float),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn bad(key: &str, what: &str) -> Refused {
    Refused::Invalid(format!("{what} for dictionary value @ data['{key}']"))
}

fn int_in(key: &str, v: &Value, lo: i64, hi: i64) -> Result<i64, Refused> {
    let n = py_int(v).ok_or_else(|| bad(key, "expected int"))?;
    if (lo..=hi).contains(&n) { Ok(n) } else { Err(bad(key, &format!("value must be between {lo} and {hi}"))) }
}

fn float_in(key: &str, v: &Value, lo: f64, hi: f64) -> Result<f64, Refused> {
    let n = py_float_of(v).ok_or_else(|| bad(key, "expected float"))?;
    if n >= lo && n <= hi { Ok(n) } else { Err(bad(key, &format!("value must be between {lo} and {hi}"))) }
}

/// `Coerce(int)` then `Clamp`.
fn int_clamped(key: &str, v: &Value, lo: i64, hi: i64) -> Result<i64, Refused> {
    Ok(py_int(v).ok_or_else(|| bad(key, "expected int"))?.clamp(lo, hi))
}

fn exact<const N: usize, T>(key: &str, v: &Value, each: impl Fn(&Value) -> Result<T, Refused>) -> Result<[T; N], Refused> {
    let items = py_tuple(v).ok_or_else(|| bad(key, "expected a list"))?;
    if items.len() != N {
        return Err(bad(key, &format!("expected a list of {N}")));
    }
    let out: Vec<T> = items.iter().map(each).collect::<Result<_, _>>()?;
    Ok(out.try_into().unwrap_or_else(|_| unreachable!("length checked")))
}

/// Groups of arguments of which a call may give at most one.
const EXCLUSIVE: [&[&str]; 2] = [
    &["brightness", "brightness_pct", "brightness_step", "brightness_step_pct"],
    &["profile", "color_name", "color_temp_kelvin", "hs_color", "rgb_color", "rgbw_color", "rgbww_color", "xy_color", "white"],
];

/// The oracle's `Clamp(min=0, max=6553)` on a float: a value outside the
/// range becomes the bound itself, which is an integer.
fn transition(t: f64) -> serde_json::Number {
    if t < 0.0 {
        0.into()
    } else if t > 6553.0 {
        6553.into()
    } else {
        serde_json::Number::from_f64(t).unwrap_or_else(|| 0.into())
    }
}

/// Validate the data of a `turn_on` or `toggle` call, and turn
/// `brightness_pct` into `brightness`.
pub fn parse_turn_on(data: &Map<String, Value>) -> Result<Params, Refused> {
    for group in EXCLUSIVE {
        let given: Vec<&&str> = group.iter().filter(|k| data.contains_key(**k)).collect();
        if given.len() > 1 {
            return Err(Refused::Invalid(format!("two or more values in the same group of exclusion '{}'", given[0])));
        }
    }
    let mut p = Params::default();
    for (key, v) in data {
        let k = key.as_str();
        match k {
            _ if TARGET_FIELDS.contains(&k) => {}
            "transition" => p.transition = Some(transition(py_float_of(v).ok_or_else(|| bad(k, "expected float"))?)),
            "brightness" => p.brightness = Some(int_clamped(k, v, 0, 255)?),
            "brightness_pct" => p.brightness = Some(color::py_round(255.0 * float_in(k, v, 0.0, 100.0)? / 100.0)),
            "brightness_step" => p.brightness_step = Some(int_clamped(k, v, -255, 255)?),
            "brightness_step_pct" => {
                p.brightness_step_pct = Some(py_float_of(v).ok_or_else(|| bad(k, "expected float"))?.clamp(-100.0, 100.0))
            }
            "color_temp_kelvin" => p.color_temp_kelvin = Some(int_in(k, v, 0, i64::MAX)?),
            "hs_color" => {
                let [h, s] = exact(k, v, |x| Ok(x.clone()))?;
                p.hs = Some((float_in(k, &h, 0.0, 360.0)?, float_in(k, &s, 0.0, 100.0)?));
            }
            "rgb_color" => p.rgb = Some(exact(k, v, |x| int_in(k, x, 0, 255))?),
            "rgbw_color" => p.rgbw = Some(exact(k, v, |x| int_in(k, x, 0, 255))?),
            "rgbww_color" => p.rgbww = Some(exact(k, v, |x| int_in(k, x, 0, 255))?),
            "xy_color" => {
                let [x, y] = exact(k, v, |c| float_in(k, c, 0.0, 1.0))?;
                p.xy = Some((x, y));
            }
            "white" => {
                p.white = Some(match v {
                    Value::Bool(true) => White::Current,
                    _ => White::Level(int_clamped(k, v, 0, 255)?),
                })
            }
            "flash" => {
                p.flash = Some(match v.as_str() {
                    Some("short") => Flash::Short,
                    Some("long") => Flash::Long,
                    _ => return Err(bad(k, "value must be one of ['long', 'short']")),
                })
            }
            "effect" => p.effect = Some(cv_string(v).ok_or_else(|| bad(k, "expected str"))?),
            "color_name" | "profile" => return Err(Refused::Unimplemented(format!("light.turn_on with {k}"))),
            _ => return Err(Refused::Invalid(format!("not a valid option at '{k}'"))),
        }
    }
    Ok(p)
}

/// Validate the data of a `turn_off` call: only `transition` and `flash`.
pub fn parse_turn_off(data: &Map<String, Value>) -> Result<Params, Refused> {
    if let Some(k) = data.keys().find(|k| !TARGET_FIELDS.contains(&k.as_str()) && !["transition", "flash"].contains(&k.as_str())) {
        return Err(Refused::Invalid(format!("not a valid option at '{k}'")));
    }
    parse_turn_on(data)
}

/// What a light offers, as far as fitting a call to it goes.
#[derive(Clone, Debug)]
pub struct Light<'a> {
    pub modes: &'a Modes,
    pub min_kelvin: i64,
    pub max_kelvin: i64,
    pub effect: bool,
    pub flash: bool,
    pub transition: bool,
    pub is_on: bool,
    /// The brightness the light last reported, whatever its colour mode.
    pub brightness: Option<i64>,
}

/// What a `turn_on` call comes to for one light.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    On(Params),
    Off(Params),
}

/// The oracle's `_color_xy_to_temperature_kelvin`.
fn xy_to_kelvin(light: &Light, (x, y): (f64, f64)) -> i64 {
    let k = color::xy_to_temperature(x, y).unwrap_or(light.max_kelvin);
    light.min_kelvin.max(light.max_kelvin.min(k))
}

/// The oracle's `process_turn_on_params`, `filter_turn_on_params` and the
/// decision in `_async_handle_light_on_service`. None where the oracle
/// divides by zero, which it reports as a server error.
pub fn turn_on(light: &Light, mut p: Params) -> Option<Action> {
    let modes = light.modes;
    let (min_k, max_k) = (light.min_kelvin as f64, light.max_kelvin as f64);
    if p.brightness_step.is_some() || p.brightness_step_pct.is_some() {
        let mut b = if light.is_on { light.brightness.unwrap_or(0) } else { 0 };
        if let Some(step) = p.brightness_step.take() {
            b += step;
        } else if let Some(step) = p.brightness_step_pct.take() {
            let pct = color::py_round(b as f64 / 255.0 * 100.0) as f64;
            b = color::py_round((pct + step) / 100.0 * 255.0);
        }
        p.brightness = Some(b.clamp(0, 255));
    }

    if let Some(k) = p.color_temp_kelvin {
        if !modes.has(ColorMode::ColorTemp) && modes.has(ColorMode::Rgbww) {
            p.color_temp_kelvin = None;
            let b = p.brightness.or(light.brightness.filter(|b| *b != 0)).unwrap_or(255);
            p.rgbww = Some(color::temperature_to_rgbww(k as f64, b as f64, min_k, max_k)?);
        } else if !modes.has(ColorMode::ColorTemp) {
            p.color_temp_kelvin = None;
            if modes.color() {
                p.hs = Some(color::temperature_to_hs(k as f64));
            }
        }
    }

    let f = |a: [i64; 3]| a.map(|c| c as f64);
    if let (Some((h, s)), false) = (p.hs, modes.has(ColorMode::Hs)) {
        p.hs = None;
        if modes.has(ColorMode::Rgb) {
            p.rgb = Some(color::hs_to_rgb(h, s));
        } else if modes.has(ColorMode::Rgbw) {
            let [r, g, b] = f(color::hs_to_rgb(h, s));
            p.rgbw = Some(color::rgb_to_rgbw(r, g, b));
        } else if modes.has(ColorMode::Rgbww) {
            let [r, g, b] = f(color::hs_to_rgb(h, s));
            p.rgbww = Some(color::rgb_to_rgbww(r, g, b, min_k, max_k)?);
        } else if modes.has(ColorMode::Xy) {
            p.xy = Some(color::hs_to_xy(h, s));
        } else if modes.has(ColorMode::ColorTemp) {
            p.color_temp_kelvin = Some(xy_to_kelvin(light, color::hs_to_xy(h, s)));
        }
    } else if let (Some(rgb), false) = (p.rgb, modes.has(ColorMode::Rgb)) {
        p.rgb = None;
        let [r, g, b] = f(rgb);
        if modes.has(ColorMode::Rgbw) {
            p.rgbw = Some(color::rgb_to_rgbw(r, g, b));
        } else if modes.has(ColorMode::Rgbww) {
            p.rgbww = Some(color::rgb_to_rgbww(r, g, b, min_k, max_k)?);
        } else if modes.has(ColorMode::Hs) {
            p.hs = Some(color::rgb_to_hs(r, g, b));
        } else if modes.has(ColorMode::Xy) {
            p.xy = Some(color::rgb_to_xy(r, g, b));
        } else if modes.has(ColorMode::ColorTemp) {
            p.color_temp_kelvin = Some(xy_to_kelvin(light, color::rgb_to_xy(r, g, b)));
        }
    } else if let (Some((x, y)), false) = (p.xy, modes.has(ColorMode::Xy)) {
        p.xy = None;
        if modes.has(ColorMode::Hs) {
            p.hs = Some(color::xy_to_hs(x, y));
        } else if modes.has(ColorMode::Rgb) {
            p.rgb = Some(color::xy_to_rgb(x, y));
        } else if modes.has(ColorMode::Rgbw) {
            let [r, g, b] = f(color::xy_to_rgb(x, y));
            p.rgbw = Some(color::rgb_to_rgbw(r, g, b));
        } else if modes.has(ColorMode::Rgbww) {
            let [r, g, b] = f(color::xy_to_rgb(x, y));
            p.rgbww = Some(color::rgb_to_rgbww(r, g, b, min_k, max_k)?);
        } else if modes.has(ColorMode::ColorTemp) {
            p.color_temp_kelvin = Some(xy_to_kelvin(light, (x, y)));
        }
    } else if let (Some([r, g, b, w]), false) = (p.rgbw, modes.has(ColorMode::Rgbw)) {
        p.rgbw = None;
        let rgb = color::rgbw_to_rgb(r as f64, g as f64, b as f64, w as f64);
        let [r, g, b] = f(rgb);
        if modes.has(ColorMode::Rgb) {
            p.rgb = Some(rgb);
        } else if modes.has(ColorMode::Rgbww) {
            p.rgbww = Some(color::rgb_to_rgbww(r, g, b, min_k, max_k)?);
        } else if modes.has(ColorMode::Hs) {
            p.hs = Some(color::rgb_to_hs(r, g, b));
        } else if modes.has(ColorMode::Xy) {
            p.xy = Some(color::rgb_to_xy(r, g, b));
        } else if modes.has(ColorMode::ColorTemp) {
            p.color_temp_kelvin = Some(xy_to_kelvin(light, color::rgb_to_xy(r, g, b)));
        }
    } else if let (Some([r, g, b, c, w]), false) = (p.rgbww, modes.has(ColorMode::Rgbww)) {
        p.rgbww = None;
        let rgb = color::rgbww_to_rgb(r as f64, g as f64, b as f64, c as f64, w as f64, min_k, max_k)?;
        let [r, g, b] = f(rgb);
        if modes.has(ColorMode::Rgb) {
            p.rgb = Some(rgb);
        } else if modes.has(ColorMode::Rgbw) {
            p.rgbw = Some(color::rgb_to_rgbw(r, g, b));
        } else if modes.has(ColorMode::Hs) {
            p.hs = Some(color::rgb_to_hs(r, g, b));
        } else if modes.has(ColorMode::Xy) {
            p.xy = Some(color::rgb_to_xy(r, g, b));
        } else if modes.has(ColorMode::ColorTemp) {
            p.color_temp_kelvin = Some(xy_to_kelvin(light, color::rgb_to_xy(r, g, b)));
        }
    }

    // `white: true` means the light's own brightness; a light that has none
    // makes the oracle fail further on.
    if p.white == Some(White::Current) {
        p.white = light.brightness.map(White::Level);
        if p.white.is_none() && modes.has(ColorMode::White) {
            return None;
        }
    }
    if let (Some(White::Level(w)), true) = (p.white, modes.has(ColorMode::White)) {
        p.white = Some(White::Level(p.brightness.take().unwrap_or(w)));
    }

    if p.brightness == Some(0) || p.white == Some(White::Level(0)) {
        return Some(Action::Off(filter_off(light, p)));
    }
    if !light.effect {
        p.effect = None;
    }
    if !light.flash {
        p.flash = None;
    }
    if !light.transition {
        p.transition = None;
    }
    if !modes.brightness() {
        p.brightness = None;
    }
    if !modes.has(ColorMode::ColorTemp) {
        p.color_temp_kelvin = None;
    }
    if !modes.has(ColorMode::Hs) {
        p.hs = None;
    }
    if !modes.has(ColorMode::Rgb) {
        p.rgb = None;
    }
    if !modes.has(ColorMode::Rgbw) {
        p.rgbw = None;
    }
    if !modes.has(ColorMode::Rgbww) {
        p.rgbww = None;
    }
    if !modes.has(ColorMode::White) {
        p.white = None;
    }
    if !modes.has(ColorMode::Xy) {
        p.xy = None;
    }
    Some(Action::On(p))
}

/// The oracle's `filter_turn_off_params`: only transition and flash, and
/// only where the light has them.
pub fn filter_off(light: &Light, p: Params) -> Params {
    Params {
        transition: p.transition.filter(|_| light.transition),
        flash: p.flash.filter(|_| light.flash),
        ..Params::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn data(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    /// Each row was a call the oracle accepted, with what it made of it.
    #[test]
    fn coercion_follows_the_oracle() {
        let on = |v| parse_turn_on(&data(v)).unwrap();
        assert_eq!(on(json!({"brightness": 300})).brightness, Some(255));
        assert_eq!(on(json!({"brightness": -5})).brightness, Some(0));
        assert_eq!(on(json!({"brightness": 127.6})).brightness, Some(127));
        assert_eq!(on(json!({"brightness": "12"})).brightness, Some(12));
        assert_eq!(on(json!({"brightness_pct": 33.3})).brightness, Some(85));
        assert_eq!(on(json!({"rgb_color": ["10", 2.9, 0]})).rgb, Some([10, 2, 0]));
        assert_eq!(on(json!({"color_temp_kelvin": "3000"})).color_temp_kelvin, Some(3000));
        assert_eq!(on(json!({"color_temp_kelvin": 0})).color_temp_kelvin, Some(0));
        assert_eq!(on(json!({"transition": 10000})).transition, Some(6553.into()));
        assert_eq!(on(json!({"transition": -1})).transition, Some(0.into()));
        assert_eq!(on(json!({"transition": 2})).transition, serde_json::Number::from_f64(2.0));
        assert_eq!(on(json!({"effect": 12})).effect.as_deref(), Some("12"));
        assert_eq!(on(json!({"white": true})).white, Some(White::Current));
        assert_eq!(on(json!({"white": 0})).white, Some(White::Level(0)));
        assert_eq!(on(json!({"brightness_step_pct": -200})).brightness_step_pct, Some(-100.0));
        assert_eq!(on(json!({"entity_id": "light.x", "area_id": "kitchen"})), Params::default());
    }

    /// Each row was a call the oracle refused.
    #[test]
    fn refusals_follow_the_oracle() {
        for v in [json!({"brightness": "x"}), json!({"brightness_pct": 150}), json!({"hs_color": [400, 50]}),
                  json!({"hs_color": [30]}), json!({"rgb_color": [256, 0, 0]}), json!({"xy_color": [1.5, 0.2]}),
                  json!({"color_temp_kelvin": -5}), json!({"flash": "medium"}), json!({"bogus": 1}),
                  json!({"rgb_color": [1, 2, 3], "hs_color": [1, 2]}), json!({"brightness": 10, "brightness_pct": 10}),
                  json!({"kelvin": 3000}), json!({"color_temp": 300})] {
            assert!(matches!(parse_turn_on(&data(v.clone())), Err(Refused::Invalid(_))), "{v}");
        }
        assert_eq!(parse_turn_on(&data(json!({"bogus": 1}))), Err(Refused::Invalid("not a valid option at 'bogus'".into())));
        assert!(matches!(parse_turn_off(&data(json!({"brightness": 1}))), Err(Refused::Invalid(_))));
        assert!(parse_turn_off(&data(json!({"transition": 1, "flash": "long"}))).is_ok());
        for v in [json!({"color_name": "red"}), json!({"profile": "relax"})] {
            assert!(matches!(parse_turn_on(&data(v)), Err(Refused::Unimplemented(_))));
        }
    }

    fn light(modes: &Modes) -> Light<'_> {
        Light { modes, min_kelvin: 2000, max_kelvin: 6535, effect: false, flash: true, transition: true, is_on: true,
                brightness: None }
    }

    /// Conversions the oracle made, read off the commands it sent.
    #[test]
    fn calls_are_fitted_to_the_light() {
        let on = |modes: &[ColorMode], v: Value| {
            let m = Modes::new(modes).unwrap();
            turn_on(&light(&m), parse_turn_on(&data(v)).unwrap())
        };
        use ColorMode::*;
        let p = |a: Option<Action>| match a { Some(Action::On(p)) => p, other => panic!("{other:?}") };
        assert_eq!(p(on(&[Xy, ColorTemp], json!({"hs_color": [30, 80]}))).xy, Some((0.565, 0.391)));
        assert_eq!(p(on(&[Xy, ColorTemp], json!({"rgb_color": [10, 200, 30]}))).xy, Some((0.174, 0.724)));
        assert_eq!(p(on(&[Hs, ColorTemp], json!({"xy_color": [0.3, 0.3]}))).hs, Some((234.0, 11.765)));
        assert_eq!(p(on(&[Rgb], json!({"color_temp_kelvin": 3000}))).rgb, Some([255, 177, 110]));
        assert_eq!(p(on(&[Rgbw], json!({"hs_color": [0, 100]}))).rgbw, Some([255, 0, 0, 0]));
        assert_eq!(p(on(&[ColorTemp], json!({"rgb_color": [255, 0, 0]}))).color_temp_kelvin, Some(6279)); // sent as 159 mireds
        assert_eq!(p(on(&[ColorTemp], json!({"hs_color": [0, 0]}))).color_temp_kelvin, Some(5962));
        assert_eq!(p(on(&[ColorTemp], json!({"xy_color": [0.1, 0.1858]}))).color_temp_kelvin, Some(6535));
        assert_eq!(p(on(&[Hs], json!({"color_temp_kelvin": 0}))).hs, Some((15.981, 100.0)));
        assert_eq!(p(on(&[Xy, ColorTemp], json!({"white": 100}))), Params::default());
        assert_eq!(p(on(&[Rgb, White], json!({"white": 50, "brightness": 200}))).white, Some(super::White::Level(200)));
        assert_eq!(on(&[Hs], json!({"brightness": -5, "transition": 3})), Some(Action::Off(Params { transition: serde_json::Number::from_f64(3.0), ..Params::default() })));
        assert_eq!(on(&[Rgb, White], json!({"white": true})), None, "the oracle fails here");
        let m = Modes::new(&[Rgbww]).unwrap();
        let w = Light { min_kelvin: 2700, max_kelvin: 6500, ..light(&m) };
        assert_eq!(p(turn_on(&w, parse_turn_on(&data(json!({"color_temp_kelvin": 4000}))).unwrap())).rgbww, Some([0, 0, 0, 141, 114]));
        assert_eq!(p(turn_on(&w, parse_turn_on(&data(json!({"color_temp_kelvin": 3000, "brightness": 100}))).unwrap())).rgbww,
                   Some([0, 0, 0, 17, 83]));
        assert_eq!(p(turn_on(&w, parse_turn_on(&data(json!({"hs_color": [200, 40]}))).unwrap())).rgbww, Some([0, 159, 255, 243, 243]));
    }

    #[test]
    fn supported_modes_follow_the_oracle() {
        use ColorMode::*;
        for bad in [&[Onoff, Xy][..], &[White], &[Xy, Xy], &[], &[Brightness, Hs]] {
            assert!(Modes::new(bad).is_err(), "{bad:?}");
        }
        assert_eq!(Modes::new(&[Xy, ColorTemp]).unwrap().names(), ["color_temp", "xy"]);
        assert_eq!(Modes::new(&[White, Hs]).unwrap().names(), ["hs", "white"]);
    }

    proptest! {
        /// Whatever a call holds, parsing never panics, and whatever it
        /// accepts fits the ranges the oracle enforces.
        #[test]
        fn parsed_values_are_in_range(entries in proptest::collection::btree_map(
            proptest::sample::select(vec!["brightness", "brightness_pct", "brightness_step", "transition", "hs_color",
                "rgb_color", "xy_color", "color_temp_kelvin", "white", "flash", "effect", "rgbww_color"]),
            prop_oneof![Just(json!(null)), Just(json!(true)), (-500i64..500).prop_map(|n| json!(n)),
                        (-500.0..500.0f64).prop_map(|n| json!(n)), Just(json!("12")), Just(json!("x")), Just(json!("short")),
                        Just(json!([1, 2])), Just(json!([0.5, 0.2])), Just(json!([1, 2, 3])), Just(json!([300, "4", 5.5]))], 0..4)) {
            let d: Map<String, Value> = entries.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
            if let Ok(p) = parse_turn_on(&d) {
                prop_assert!(p.brightness.is_none_or(|b| (0..=255).contains(&b)));
                prop_assert!(p.transition.as_ref().is_none_or(|t| (0.0..=6553.0).contains(&t.as_f64().unwrap())));
                prop_assert!(p.hs.is_none_or(|(h, s)| (0.0..=360.0).contains(&h) && (0.0..=100.0).contains(&s)));
                prop_assert!(p.rgb.is_none_or(|c| c.iter().all(|v| (0..=255).contains(v))));
                prop_assert!(p.xy.is_none_or(|(x, y)| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)));
                let m = Modes::new(&[ColorMode::Rgbww, ColorMode::White]).unwrap();
                let _ = turn_on(&light(&m), p);
            }
        }

        /// After fitting, a call only asks a light for what it can do.
        #[test]
        fn fitted_calls_only_use_supported_modes(
            modes in proptest::sample::subsequence(vec![ColorMode::ColorTemp, ColorMode::Hs, ColorMode::Rgb, ColorMode::Rgbw,
                                                        ColorMode::Rgbww, ColorMode::White, ColorMode::Xy], 1..4),
            which in 0..6usize, a in 0.0..1.0f64, b in 0.0..1.0f64, bri in proptest::option::of(1..=255i64)) {
            let Ok(m) = Modes::new(&modes) else { return Ok(()) };
            let mut p = Params { brightness: bri, ..Params::default() };
            match which {
                0 => p.hs = Some((a * 360.0, b * 100.0)),
                1 => p.rgb = Some([(a * 255.0) as i64, (b * 255.0) as i64, 7]),
                2 => p.xy = Some((a, b)),
                3 => p.color_temp_kelvin = Some(1000 + (a * 9000.0) as i64),
                4 => p.rgbw = Some([(a * 255.0) as i64, 1, 2, (b * 255.0) as i64]),
                _ => p.rgbww = Some([(a * 255.0) as i64, 1, 2, 3, (b * 255.0) as i64]),
            }
            if let Some(Action::On(q)) = turn_on(&light(&m), p) {
                use ColorMode::*;
                for (given, mode) in [(q.hs.is_some(), Hs), (q.rgb.is_some(), Rgb), (q.rgbw.is_some(), Rgbw),
                                      (q.rgbww.is_some(), Rgbww), (q.xy.is_some(), Xy), (q.color_temp_kelvin.is_some(), ColorTemp)] {
                    prop_assert!(!given || m.has(mode), "{:?} sent to {:?}", mode, m);
                }
            }
        }
    }
}

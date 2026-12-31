//! MQTT lights that speak the template schema (`schema: template`),
//! ported from Home Assistant's `components/mqtt/light/schema_template.py`.

use serde_json::{Map, Value, json};

use super::fields::Fields;
use super::json_light::{Crash, LightConfig, LightState, Parsed, Schema, kelvin_range, py_int_text};
use super::platform::Cx;
use crate::color;
use crate::light::{self, ColorMode, Flash, Modes, Params};

const EFFECT: u64 = 4;
const FLASH: u64 = 8;
const TRANSITION: u64 = 32;

/// Template-schema light configuration (beyond shared [`LightConfig`] fields).
#[derive(Clone, Debug, PartialEq)]
pub struct TemplateLight {
    pub has_state_template: bool,
    pub has_brightness_template: bool,
    pub has_color_temp_template: bool,
    pub has_rgb_templates: bool,
    pub has_effect_template: bool,
    pub has_red: bool,
    pub has_green: bool,
    pub has_blue: bool,
}

pub const CMD_ON_SUFFIX: &str = "\u{1}cmd_on";
pub const CMD_OFF_SUFFIX: &str = "\u{1}cmd_off";
pub const STATE_TPL_SUFFIX: &str = "\u{1}tpl_state";
pub const BRI_TPL_SUFFIX: &str = "\u{1}tpl_bri";
pub const CT_TPL_SUFFIX: &str = "\u{1}tpl_ct";
pub const RED_TPL_SUFFIX: &str = "\u{1}tpl_r";
pub const GREEN_TPL_SUFFIX: &str = "\u{1}tpl_g";
pub const BLUE_TPL_SUFFIX: &str = "\u{1}tpl_b";
pub const EFFECT_TPL_SUFFIX: &str = "\u{1}tpl_fx";

impl TemplateLight {
    /// `(suffix, discovery_key)` pairs for every configured template on this light.
    pub fn template_keys(&self) -> Vec<(&'static str, &'static str)> {
        let mut keys = vec![
            (CMD_ON_SUFFIX, "command_on_template"),
            (CMD_OFF_SUFFIX, "command_off_template"),
        ];
        if self.has_state_template {
            keys.push((STATE_TPL_SUFFIX, "state_template"));
        }
        if self.has_brightness_template {
            keys.push((BRI_TPL_SUFFIX, "brightness_template"));
        }
        if self.has_color_temp_template {
            keys.push((CT_TPL_SUFFIX, "color_temp_template"));
        }
        if self.has_red {
            keys.push((RED_TPL_SUFFIX, "red_template"));
        }
        if self.has_green {
            keys.push((GREEN_TPL_SUFFIX, "green_template"));
        }
        if self.has_blue {
            keys.push((BLUE_TPL_SUFFIX, "blue_template"));
        }
        if self.has_effect_template {
            keys.push((EFFECT_TPL_SUFFIX, "effect_template"));
        }
        keys
    }
}

/// Read the template-schema part of a light's discovery payload.
pub(super) fn parse(f: &Fields) -> Result<Parsed, String> {
    if f.text("command_on_template")?.is_none() {
        return Err("template light has no command_on_template".into());
    }
    if f.text("command_off_template")?.is_none() {
        return Err("template light has no command_off_template".into());
    }
    let has_state_template = f.text("state_template")?.is_some();
    let has_brightness_template = f.text("brightness_template")?.is_some();
    let has_color_temp_template = f.text("color_temp_template")?.is_some();
    let has_red = f.text("red_template")?.is_some();
    let has_green = f.text("green_template")?.is_some();
    let has_blue = f.text("blue_template")?.is_some();
    let has_rgb_templates = has_red && has_green && has_blue;
    let has_effect_template = f.text("effect_template")?.is_some();

    let (min_kelvin, max_kelvin) = kelvin_range(f)?;
    let kelvin = f.flag("color_temp_kelvin", false)?;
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

    let mut raw_modes = Vec::new();
    if has_color_temp_template {
        raw_modes.push(ColorMode::ColorTemp);
    }
    if has_rgb_templates {
        raw_modes.push(ColorMode::Hs);
    }
    if raw_modes.is_empty() {
        raw_modes.push(if has_brightness_template { ColorMode::Brightness } else { ColorMode::Onoff });
    }
    let modes = Modes::new(&raw_modes)?;
    let features = FLASH | TRANSITION | if effect_list.is_array() { EFFECT } else { 0 };

    let tpl = TemplateLight {
        has_state_template,
        has_brightness_template,
        has_color_temp_template,
        has_rgb_templates,
        has_effect_template,
        has_red,
        has_green,
        has_blue,
    };
    let config = LightConfig {
        brightness: has_brightness_template,
        brightness_scale: 255.0,
        kelvin,
        min_kelvin,
        max_kelvin,
        features,
        effect_list,
        flash_short: 2,
        flash_long: 10,
        white_scale: 255.0,
        modes,
        schema: Schema::Template(Box::new(tpl)),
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

pub(super) fn update_color_mode(config: &LightConfig, state: &mut LightState) {
    if config.modes.only().is_some() {
        return;
    }
    state.mode = Some(if state.hs.is_some() { ColorMode::Hs } else { ColorMode::ColorTemp });
}

/// Process a state-topic payload for a template-schema light.
pub(super) fn on_message(
    config: &LightConfig,
    tpl: &TemplateLight,
    value: &mut Option<String>,
    state: &mut LightState,
    payload: &str,
    cx: &Cx,
) -> bool {
    let before = (value.clone(), state.clone());

    if let Some(sv) = cx.read(tpl.has_state_template, STATE_TPL_SUFFIX, payload) {
        match sv.as_ref() {
            "" => {}
            "on" => *value = Some("on".into()),
            "off" => *value = Some("off".into()),
            "None" => *value = None,
            _ => {}
        }
    }

    if tpl.has_brightness_template
        && let Some(bv) = cx.read(true, BRI_TPL_SUFFIX, payload)
        && !bv.is_empty()
        && let Some(n) = py_int_text(&bv)
        && n != 0
    {
        state.brightness = Some(n);
    }

    if tpl.has_color_temp_template
        && let Some(ctv) = cx.read(true, CT_TPL_SUFFIX, payload)
        && !ctv.is_empty()
    {
        if !config.kelvin && ctv.as_ref() == "None" {
            state.kelvin = None;
            update_color_mode(config, state);
        } else if let Some(n) = py_int_text(&ctv) {
            if config.kelvin {
                state.kelvin = Some(json!(n));
                update_color_mode(config, state);
            } else if let Some(k) = color::mired_to_kelvin(n as f64) {
                state.kelvin = Some(json!(k));
                update_color_mode(config, state);
            } else {
                // Zero mired raises ZeroDivisionError in HA before writing state.
                (*value, *state) = before;
                return false;
            }
        }
    }

    if tpl.has_rgb_templates
        && let (Some(rv), Some(gv), Some(bv)) = (
            cx.read(true, RED_TPL_SUFFIX, payload),
            cx.read(true, GREEN_TPL_SUFFIX, payload),
            cx.read(true, BLUE_TPL_SUFFIX, payload),
        )
        && !rv.is_empty()
        && !gv.is_empty()
        && !bv.is_empty()
    {
        if rv.as_ref() == "None" && gv.as_ref() == "None" && bv.as_ref() == "None" {
            state.hs = None;
            update_color_mode(config, state);
        } else if let (Some(r), Some(g), Some(b)) = (py_int_text(&rv), py_int_text(&gv), py_int_text(&bv)) {
            let (h, s) = color::rgb_to_hs(r as f64, g as f64, b as f64);
            if !h.is_finite() || !s.is_finite() {
                // Negative RGB with max == 0 raises ZeroDivisionError in HA.
                (*value, *state) = before;
                return false;
            }
            state.hs = Some((h, s));
            update_color_mode(config, state);
        }
    }

    if tpl.has_effect_template
        && let Some(fx) = cx.read(true, EFFECT_TPL_SUFFIX, payload)
        && !fx.is_empty()
    {
        let Some(list) = config.effect_list.as_array() else {
            // HA indexes self._config[CONF_EFFECT_LIST], raising KeyError before state write.
            (*value, *state) = before;
            return false;
        };
        if list.iter().any(|e| e.as_str() == Some(fx.as_ref())) {
            state.effect = Some(Value::String(fx.into_owned()));
        }
    }

    before != (value.clone(), state.clone())
}

/// Build the `command_on_template` payload and update optimistic state if enabled.
/// Returns `Ok(Err(msg))` when rendering the command template fails (HTTP 400).
pub(super) fn turn_on(
    config: &LightConfig,
    tpl: &TemplateLight,
    value: &mut Option<String>,
    state: &mut LightState,
    optimistic: bool,
    params: &Params,
    cx: &Cx,
) -> Result<Result<String, String>, Crash> {
    let is_on = value.as_deref() == Some("on");
    let p = match light::turn_on(&config.light(state, is_on), params.clone()).ok_or(Crash)? {
        light::Action::On(p) => p,
        light::Action::Off(p) => return turn_off(config, value, state, optimistic, &p, cx),
    };
    let mut vars = Map::new();
    vars.insert("state".into(), json!(true));

    if let Some(b) = p.brightness {
        vars.insert("brightness".into(), json!(b));
    }

    if let Some(k) = p.color_temp_kelvin {
        let ct = if config.kelvin {
            k
        } else {
            color::kelvin_to_mired(k as f64).ok_or(Crash)?
        };
        vars.insert("color_temp".into(), json!(ct));
    }

    if let Some((h, s)) = p.hs {
        let brightness = if tpl.has_brightness_template {
            255
        } else {
            p.brightness.or(state.brightness).unwrap_or(255)
        };
        // Match Python's `color_hsv_to_RGB(h, s, brightness / 255 * 100)` rounding.
        let v = (brightness as f64 / 255.0 * 100.0) / 100.0;
        let (r, g, b) = color::colorsys_hsv_to_rgb(h / 360.0, s / 100.0, v);
        vars.insert("red".into(), json!(color::py_round(r * 255.0)));
        vars.insert("green".into(), json!(color::py_round(g * 255.0)));
        vars.insert("blue".into(), json!(color::py_round(b * 255.0)));
        vars.insert("hue".into(), json!(h));
        vars.insert("sat".into(), json!(s));
    }

    if let Some(fx) = &p.effect {
        vars.insert("effect".into(), json!(fx));
    }

    if let Some(fl) = p.flash {
        vars.insert("flash".into(), json!(match fl { Flash::Short => "short", Flash::Long => "long" }));
    }

    if let Some(tr) = p.transition.and_then(|n| n.as_f64()) {
        vars.insert("transition".into(), json!(tr));
    }

    let rendered = match cx.render_command(CMD_ON_SUFFIX, minijinja::Value::from(()), vars) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };

    if optimistic {
        *value = Some("on".into());
        if let Some(b) = p.brightness {
            state.brightness = Some(b);
        }
        if let Some(k) = p.color_temp_kelvin {
            state.kelvin = Some(json!(k));
            state.hs = None;
            update_color_mode(config, state);
        }
        if let Some((h, s)) = p.hs {
            state.kelvin = None;
            state.hs = Some((h, s));
            update_color_mode(config, state);
        }
        if let Some(fx) = p.effect {
            state.effect = Some(Value::String(fx));
        }
    }

    Ok(Ok(rendered))
}

/// Build the `command_off_template` payload and update optimistic state if enabled.
/// Returns `Ok(Err(msg))` when rendering the command template fails (HTTP 400).
pub(super) fn turn_off(
    config: &LightConfig,
    value: &mut Option<String>,
    state: &LightState,
    optimistic: bool,
    params: &Params,
    cx: &Cx,
) -> Result<Result<String, String>, Crash> {
    let is_on = value.as_deref() == Some("on");
    let p = light::filter_off(&config.light(state, is_on), params.clone());
    let mut vars = Map::new();
    vars.insert("state".into(), json!(false));
    if let Some(tr) = p.transition.and_then(|n| n.as_f64()) {
        vars.insert("transition".into(), json!(tr));
    }
    let rendered = match cx.render_command(CMD_OFF_SUFFIX, minijinja::Value::from(()), vars) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };
    if optimistic {
        *value = Some("off".into());
    }
    Ok(Ok(rendered))
}

#[cfg(test)]
mod tests {
    use crate::call::Call;
    use crate::light::Params;
    use crate::mqtt::{Config, Kind, MqttEntity};
    use crate::template::Templates;
    use serde_json::{Map, json};

    fn make_entity(payload: serde_json::Value) -> (MqttEntity, Templates) {
        let cfg = Config::parse(Kind::Light, &payload).unwrap();
        let mut templates = Templates::default();
        for (suffix, src) in cfg.templates() {
            templates.set(&format!("k{suffix}"), src).unwrap();
        }
        (MqttEntity::new(cfg), templates)
    }

    #[test]
    fn template_light_validates_required_templates_and_modes() {
        // Missing command_on_template or command_off_template refused loudly.
        assert!(Config::parse(
            Kind::Light,
            &json!({"name": "L", "schema": "template", "command_topic": "c", "command_off_template": "off"})
        ).is_err());
        assert!(Config::parse(
            Kind::Light,
            &json!({"name": "L", "schema": "template", "command_topic": "c", "command_on_template": "on"})
        ).is_err());

        // Minimal template light: onoff mode, optimistic (no state_topic), features = 40.
        let cfg = Config::parse(
            Kind::Light,
            &json!({
                "name": "L",
                "schema": "template",
                "command_topic": "c",
                "command_on_template": "on",
                "command_off_template": "off"
            }),
        )
        .unwrap();
        assert_eq!(cfg.capabilities["supported_color_modes"], json!(["onoff"]));
        assert_eq!(cfg.fixed["supported_features"], json!(40));

        // Brightness + color_temp + rgb templates filter to [color_temp, hs] and effect_list -> 44.
        let cfg = Config::parse(
            Kind::Light,
            &json!({
                "name": "L",
                "schema": "template",
                "command_topic": "c",
                "state_topic": "s",
                "state_template": "{{ value }}",
                "brightness_template": "{{ value }}",
                "color_temp_template": "{{ value }}",
                "red_template": "{{ value }}",
                "green_template": "{{ value }}",
                "blue_template": "{{ value }}",
                "effect_list": ["a"],
                "command_on_template": "on",
                "command_off_template": "off"
            }),
        )
        .unwrap();
        assert_eq!(cfg.capabilities["supported_color_modes"], json!(["color_temp", "hs"]));
        assert_eq!(cfg.fixed["supported_features"], json!(44));

        // Unimplemented/unknown keys on template light are refused loudly.
        assert!(Config::parse(
            Kind::Light,
            &json!({
                "name": "L",
                "schema": "template",
                "command_topic": "c",
                "command_on_template": "on",
                "command_off_template": "off",
                "bogus_key": true
            })
        ).is_err());
    }

    #[test]
    fn template_light_command_render_error_returns_validation_error_not_crash() {
        let (mut entity, templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "command_on_template": "{{ 1 / 0 }}",
            "command_off_template": "{{ 1 / 0 }}"
        }));
        let cmd = entity
            .command_with(&Call::TurnOn(Params::default()), &templates, "k", "light.l")
            .expect("render error must not crash (HTTP 500)")
            .expect("command produced");
        assert!(cmd.messages.is_empty());
        assert!(!cmd.write_state);
        assert!(cmd.error.is_some());
        assert_eq!(entity.state(), "unknown");
    }

    #[test]
    fn template_light_negative_rgb_and_zero_mired_and_missing_effect_list_abort_cleanly() {
        // Negative RGB (-10, 0, 0) must not produce non-finite hs_color or corrupt state.
        let (mut entity, templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "state_topic": "s",
            "state_template": "{{ value_json.s }}",
            "red_template": "{{ value_json.r }}",
            "green_template": "{{ value_json.g }}",
            "blue_template": "{{ value_json.b }}",
            "command_on_template": "on",
            "command_off_template": "off"
        }));
        assert!(!entity.on_message("s", r#"{"s":"on","r":-10,"g":0,"b":0}"#, &templates, "k"));
        assert_eq!(entity.state(), "unknown");

        // Zero mired raises ZeroDivisionError in HA and must abort state write.
        let (mut entity, templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "state_topic": "s",
            "state_template": "{{ value_json.s }}",
            "color_temp_template": "{{ value_json.ct }}",
            "command_on_template": "on",
            "command_off_template": "off"
        }));
        assert!(!entity.on_message("s", r#"{"s":"on","ct":0}"#, &templates, "k"));
        assert_eq!(entity.state(), "unknown");

        // color_temp_kelvin: true does not clear kelvin on "None".
        let (mut entity, templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "state_topic": "s",
            "state_template": "{{ value_json.s }}",
            "color_temp_template": "{{ value_json.ct }}",
            "color_temp_kelvin": true,
            "command_on_template": "on",
            "command_off_template": "off"
        }));
        assert!(entity.on_message("s", r#"{"s":"on","ct":3000}"#, &templates, "k"));
        assert_eq!(entity.attributes()["color_temp_kelvin"], json!(3000));
        assert!(!entity.on_message("s", r#"{"s":"on","ct":"None"}"#, &templates, "k"));
        assert_eq!(entity.attributes()["color_temp_kelvin"], json!(3000));

        // effect_template without effect_list aborts state write (KeyError in HA).
        let (mut entity, templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "state_topic": "s",
            "state_template": "{{ value_json.s }}",
            "effect_template": "{{ value_json.fx }}",
            "command_on_template": "on",
            "command_off_template": "off"
        }));
        assert!(!entity.on_message("s", r#"{"s":"on","fx":"rainbow"}"#, &templates, "k"));
        assert_eq!(entity.state(), "unknown");
    }

    #[test]
    fn template_light_restore_matches_ha_schema_template() {
        let (mut entity, _templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "color_temp_template": "{{ value }}",
            "red_template": "{{ value }}",
            "green_template": "{{ value }}",
            "blue_template": "{{ value }}",
            "command_on_template": "on",
            "command_off_template": "off"
        }));
        // Optimistic (no state_template). Passing rgb_color/color_mode must not be restored,
        // while brightness/hs_color/color_temp_kelvin/effect are restored when truthy.
        let mut attrs = Map::new();
        attrs.insert("brightness".into(), json!(120));
        attrs.insert("hs_color".into(), json!([180.0, 50.0]));
        attrs.insert("color_temp_kelvin".into(), json!(3000));
        attrs.insert("color_mode".into(), json!("color_temp"));
        entity.restore("on", &attrs);
        assert_eq!(entity.state(), "on");
        let a = entity.attributes();
        // hs_color triggered _update_color_mode -> color_mode becomes "hs", not restored "color_temp".
        assert_eq!(a["color_mode"], json!("hs"));
        assert_eq!(a["hs_color"], json!([180.0, 50.0]));
        assert_eq!(a["brightness"], json!(120));
    }

    #[test]
    fn template_light_hs_scaling_matches_python_rounding() {
        // Without brightness_template, RGB is scaled by `(brightness / 255 * 100) / 100`.
        let (mut entity, templates) = make_entity(json!({
            "name": "L",
            "schema": "template",
            "command_topic": "c",
            "red_template": "{{ value }}",
            "green_template": "{{ value }}",
            "blue_template": "{{ value }}",
            "command_on_template": "{{ red }},{{ green }},{{ blue }}",
            "command_off_template": "off"
        }));
        let params = Params {
            brightness: Some(100),
            hs: Some((120.0, 100.0)),
            ..Params::default()
        };
        let cmd = entity
            .command_with(&Call::TurnOn(params), &templates, "k", "light.l")
            .unwrap()
            .unwrap();
        assert_eq!(cmd.messages, vec![("c".into(), "0,100,0".into())]);
    }
}

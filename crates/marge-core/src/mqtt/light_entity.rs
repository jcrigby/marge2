//! Lights, of either schema: the configuration [`json_light`] and
//! [`basic_light`] read, and the state they keep.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::basic_light::{self, Basic, Part};
use super::entity::Command;
use super::fields::Fields;
use super::json_light::{Crash, LightConfig, LightState, Schema, truthy};
use super::onoff::Commands;
use super::platform::{Cx, Meta, Moment, Parsing, Platform, Tpl};
use super::template_light;
use super::topic_matches;
use crate::call::Call;

/// A light: its configuration, and what it last reported or was told.
#[derive(Clone, Debug)]
pub struct Light {
    pub config: LightConfig,
    pub commands: Commands,
    pub state_topic: Option<String>,
    /// A basic or template light's templates, by discovery key.
    pub templates: BTreeMap<String, String>,
    /// "on" or "off"; None is unknown.
    value: Option<String>,
    /// Brightness, colour and effect. Remembered while the light is off.
    state: LightState,
}

/// A basic light's attributes restored after a restart, in the oracle's
/// order, each with the part whose being assumed allows it.
const RESTORED_PARTS: [(&str, Part); 11] = [
    ("brightness", Part::Brightness),
    ("rgb_color", Part::Rgb),
    ("hs_color", Part::Rgb),
    ("rgbw_color", Part::Rgbw),
    ("rgbww_color", Part::Rgbww),
    ("color_mode", Part::ColorMode),
    ("color_temp_kelvin", Part::ColorTemp),
    ("effect", Part::Effect),
    ("hs_color", Part::Hs),
    ("xy_color", Part::Xy),
    ("hs_color", Part::Xy),
];

/// The light's schema, as given; None when it is not text.
fn schema(f: &Fields) -> Result<String, String> {
    let s = match f.get("schema") {
        None => "basic".to_string(),
        Some(Value::String(s)) => s.to_lowercase(),
        Some(_) => return Err("schema is not text".into()),
    };
    if !["basic", "json", "template"].contains(&s.as_str()) {
        return Err(format!("light schema {s} is not implemented"));
    }
    Ok(s)
}

impl Light {
    /// A basic-schema light's topics and templates.
    pub fn basic(&self) -> Option<&Basic> {
        match &self.config.schema {
            Schema::Basic(b) => Some(b),
            Schema::Json | Schema::Template(_) => None,
        }
    }

    fn is_on(&self) -> bool {
        self.value.as_deref() == Some("on")
    }
}

/// A message to a basic light. Each attribute listening on the topic
/// reads it in turn. One that fails part way, as the oracle's handlers
/// can, keeps what it had already changed but asks for no write; the
/// change shows at the next write. True when anything changed.
fn on_basic(
    (config, basic): (&LightConfig, &Basic),
    value: &mut Option<String>,
    state: &mut LightState,
    (topic, payload): (&str, &str),
    cx: &Cx,
) -> bool {
    let mut changed = false;
    for part in basic.parts_on(topic) {
        let template = basic.has_value_template(part);
        let suffix = if template { basic_light::value_template_suffix(part) } else { String::new() };
        let Some(text) = cx.read(template, &suffix, payload) else { continue };
        let before = (value.clone(), state.clone());
        if state.on_basic(config, basic, value, part, &text).is_err() {
            continue;
        }
        changed |= before != (value.clone(), state.clone());
    }
    changed
}

impl Platform for Light {
    const META: Meta = Meta {
        domain: "light",
        default_name: "MQTT JSON Light",
        classes: &[],
        lowercase_class: false,
        reserved: &[
            "brightness", "color_mode", "color_temp_kelvin", "effect", "effect_list", "hs_color",
            "max_color_temp_kelvin", "min_color_temp_kelvin", "rgb_color", "rgbw_color", "rgbww_color",
            "supported_color_modes", "xy_color",
        ],
        takes_commands: true,
    };

    fn default_name(f: &Fields) -> Result<&'static str, String> {
        Ok(match schema(f)?.as_str() {
            "basic" => "MQTT LightEntity",
            "template" => "MQTT Template Light",
            _ => Self::META.default_name,
        })
    }

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Light, String> {
        let state_topic = p.state_topic.take();
        let mut commands = Commands::parse(f, state_topic.as_deref())?;
        let (config, caps, fix) = match schema(f)?.as_str() {
            "basic" => basic_light::parse(f)?,
            "template" => template_light::parse(f)?,
            _ => LightConfig::parse(f)?,
        };
        p.capabilities.extend(caps);
        p.fixed.extend(fix);
        let mut templates = BTreeMap::new();
        match &config.schema {
            Schema::Basic(basic) => {
                for (_, key) in basic.template_keys() {
                    let source = f.text(&key)?.ok_or_else(|| format!("{key} is not text"))?;
                    templates.insert(key, source);
                }
            }
            Schema::Template(tpl) => {
                if !tpl.has_state_template {
                    commands.optimistic = true;
                }
                for (_, key) in tpl.template_keys() {
                    let source = f.text(key)?.ok_or_else(|| format!("{key} is not text"))?;
                    templates.insert(key.to_string(), source);
                }
            }
            Schema::Json => {}
        }
        let state = LightState::new(&config);
        Ok(Light { config, commands, state_topic, templates, value: None, state })
    }

    fn state_topic(&self) -> Option<&str> {
        self.state_topic.as_deref()
    }

    fn other_topics(&self) -> Vec<&str> {
        self.basic().into_iter().flat_map(|b| b.topics()).collect()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        match &self.config.schema {
            Schema::Basic(basic) => basic
                .template_keys()
                .into_iter()
                .filter_map(|(suffix, key)| {
                    let source = self.templates.get(&key)?;
                    Some(Tpl { key: key.into(), suffix: suffix.into(), source })
                })
                .collect(),
            Schema::Template(tpl) => tpl
                .template_keys()
                .into_iter()
                .filter_map(|(suffix, key)| {
                    let source = self.templates.get(key)?;
                    Some(Tpl { key: key.into(), suffix: suffix.into(), source })
                })
                .collect(),
            Schema::Json => vec![],
        }
    }

    fn commands(&self) -> Option<&Commands> {
        Some(&self.commands)
    }

    /// As the oracle's setup does: the light's mode becomes its only mode,
    /// or unknown, while the values it last reported are kept.
    fn carry_over(&mut self, old: &Light, capabilities: &mut Map<String, Value>, fixed: &mut Map<String, Value>) {
        self.config.keep_features(&old.config, capabilities, fixed);
        self.value = old.value.clone();
        self.state = old.state.clone();
        self.state.mode = self.config.modes.only();
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        let Light { config, value, state, .. } = self;
        match &config.schema {
            Schema::Basic(basic) => on_basic((config, basic), value, state, (topic, payload), cx),
            Schema::Template(tpl) => {
                self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
                    && template_light::on_message(config, tpl, value, state, payload, cx)
            }
            Schema::Json => {
                self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic))
                    && self.state.on_message(&self.config, &mut self.value, payload)
            }
        }
    }

    fn shown(&self) -> Option<&str> {
        self.value.as_deref()
    }

    fn writable(&self) -> bool {
        self.state.valid(&self.config, self.is_on())
    }

    fn attributes(&self, a: &mut Map<String, Value>) {
        self.state.attributes(&self.config, self.is_on(), a);
    }

    /// A JSON light takes back on or off and every colour attribute it showed;
    /// a template light takes back on or off and truthy brightness/hs_color/
    /// color_temp_kelvin/effect when optimistic; a basic light takes back on or
    /// off when it has no state topic, and each attribute it assumes when set.
    fn restore(&mut self, state: &str, attributes: &Map<String, Value>) {
        let on = Some(if state == "on" { "on" } else { "off" }.to_string());
        if matches!(self.config.schema, Schema::Template(_)) {
            if self.commands.optimistic {
                self.value = on;
                if let Some(v) = attributes.get("brightness").filter(|v| truthy(v)) {
                    self.state.restore("brightness", v);
                }
                if let Some(v) = attributes.get("hs_color").filter(|v| truthy(v)) {
                    self.state.restore("hs_color", v);
                    template_light::update_color_mode(&self.config, &mut self.state);
                }
                if let Some(v) = attributes.get("color_temp_kelvin").filter(|v| truthy(v)) {
                    self.state.restore("color_temp_kelvin", v);
                }
                if let Some(v) = attributes.get("effect").filter(|v| truthy(v)) {
                    self.state.restore("effect", v);
                }
            }
            return;
        }
        let Some(basic) = self.basic() else {
            if self.commands.optimistic {
                self.value = on;
                for (key, v) in attributes {
                    // A colour mode that was null leaves the light's own.
                    if key != "color_mode" || !v.is_null() {
                        self.state.restore(key, v);
                    }
                }
            }
            return;
        };
        let parts: Vec<(&str, Part)> = RESTORED_PARTS.iter().filter(|(_, p)| basic.optimistic(*p)).copied().collect();
        if self.state_topic.is_none() {
            self.value = on;
        }
        for (key, _) in parts {
            if let Some(v) = attributes.get(key).filter(|v| truthy(v)) {
                self.state.restore(key, v);
            }
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        let is_on = self.is_on();
        let Light { config, commands, value, state, .. } = self;
        let (topic, optimistic) = (&commands.topic, commands.optimistic);
        Ok(Some(match &config.schema {
            Schema::Basic(basic) => {
                let render = |part: Part, v: Value, vars: Map<String, Value>| {
                    cx.render_command(&basic_light::command_template_suffix(part), minijinja::Value::from_serialize(&v), vars)
                };
                let sent = match call {
                    Call::TurnOn(p) => state.basic_turn_on(config, basic, value, optimistic, p, &render)?,
                    Call::TurnOff(_) => state.basic_turn_off(basic, value, optimistic),
                    Call::Toggle(_) if is_on => state.basic_turn_off(basic, value, optimistic),
                    Call::Toggle(p) => state.basic_turn_on(config, basic, value, optimistic, p, &render)?,
                    _ => return Ok(None),
                };
                let messages = sent.messages.into_iter().map(|(t, p)| (t.unwrap_or_else(|| topic.clone()), p)).collect();
                cx.send(commands, messages, sent.write, sent.error)
            }
            Schema::Template(tpl) => {
                let rendered = match call {
                    Call::TurnOn(p) => template_light::turn_on(config, tpl, value, state, optimistic, p, cx)?,
                    Call::TurnOff(p) => template_light::turn_off(config, value, state, optimistic, p, cx)?,
                    Call::Toggle(p) if is_on => template_light::turn_off(config, value, state, optimistic, p, cx)?,
                    Call::Toggle(p) => template_light::turn_on(config, tpl, value, state, optimistic, p, cx)?,
                    _ => return Ok(None),
                };
                match rendered {
                    Ok(payload) => cx.send(commands, vec![(topic.clone(), payload)], optimistic, None),
                    Err(e) => cx.send(commands, vec![], false, Some(e)),
                }
            }
            Schema::Json => {
                let payload = match call {
                    Call::TurnOn(p) => state.turn_on(config, value, optimistic, p)?,
                    Call::TurnOff(p) => state.turn_off(config, value, optimistic, p),
                    Call::Toggle(p) => state.toggle(config, value, optimistic, p)?,
                    _ => return Ok(None),
                };
                cx.send(commands, vec![(topic.clone(), payload.to_string())], optimistic, None)
            }
        }))
    }

    /// On or off, and brightness, colour and effect; boxed, being large.
    type Assumed = Box<(Option<String>, LightState)>;

    fn assumed(&self) -> Self::Assumed {
        Box::new((self.value.clone(), self.state.clone()))
    }

    fn set_assumed(&mut self, assumed: Self::Assumed) {
        (self.value, self.state) = *assumed;
    }

    /// Brightness, colour and effect as the first message goes out, and
    /// only when the command changed them: one that sets them to what they
    /// were is not told apart from one that leaves them alone. On or off
    /// once all are out, as the oracle's basic light does.
    fn assume(&mut self, now: &Self::Assumed, was: &Self::Assumed, moment: Moment) {
        let ((value, state), (_, was)) = (&**now, &**was);
        match moment {
            Moment::FirstSent if state != was => self.state = state.clone(),
            Moment::FirstSent => {}
            Moment::AllSent => self.value = value.clone(),
        }
    }
}

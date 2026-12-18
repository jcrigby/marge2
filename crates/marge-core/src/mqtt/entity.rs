use std::borrow::Cow;
use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::basic_light::{self, Part};
use super::fields::{Fields, scalar_text};
use super::json_light::{Crash, LightConfig, LightState, Schema};
use super::names::{BINARY_SENSOR_CLASSES, NUMBER_CLASSES, SENSOR_CLASSES, SWITCH_CLASSES};
use super::number_entity::Number;
use super::onoff::{self, Commands, Switch, Words};
use super::select::Select;
use super::sensor::{Read, Sensor};
use super::{slug_refusal, slugify, topic_matches};
use crate::light::Params;
use crate::template::{self, Templates};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Sensor,
    BinarySensor,
    Switch,
    Light,
    Number,
    Select,
}

/// JSON attributes a device may not set, whatever the entity. Read off the
/// oracle by sending every one of them and seeing which came through.
const RESERVED_ATTRIBUTES: &[&str] = &[
    "assumed_state", "available", "device_class", "device_info", "entity_category", "entity_id", "entity_picture",
    "entity_registry_enabled_default", "extra_state_attributes", "force_update", "friendly_name", "icon",
    "should_poll", "state", "supported_features", "unique_id", "unit_of_measurement",
];

impl Kind {
    pub fn from_component(component: &str) -> Option<Kind> {
        match component {
            "sensor" => Some(Kind::Sensor),
            "binary_sensor" => Some(Kind::BinarySensor),
            "switch" => Some(Kind::Switch),
            "light" => Some(Kind::Light),
            "number" => Some(Kind::Number),
            "select" => Some(Kind::Select),
            _ => None,
        }
    }

    pub fn domain(self) -> &'static str {
        match self {
            Kind::Sensor => "sensor",
            Kind::BinarySensor => "binary_sensor",
            Kind::Switch => "switch",
            Kind::Light => "light",
            Kind::Number => "number",
            Kind::Select => "select",
        }
    }

    /// The device classes this kind accepts, each with the name it lends.
    fn classes(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Kind::Sensor => SENSOR_CLASSES,
            Kind::BinarySensor => BINARY_SENSOR_CLASSES,
            Kind::Switch => SWITCH_CLASSES,
            Kind::Number => NUMBER_CLASSES,
            Kind::Light | Kind::Select => &[],
        }
    }

    /// The name of an entity that has neither a name nor a naming device class.
    fn default_name(self) -> &'static str {
        match self {
            Kind::Sensor => "MQTT Sensor",
            Kind::BinarySensor => "MQTT Binary sensor",
            Kind::Switch => "MQTT Switch",
            Kind::Light => "MQTT JSON Light",
            Kind::Number => "MQTT Number",
            Kind::Select => "MQTT Select",
        }
    }

    /// JSON attributes a device may not set on this kind, beyond the common ones.
    fn reserved_attributes(self) -> &'static [&'static str] {
        match self {
            Kind::Sensor => &["last_reset", "state_class"],
            Kind::BinarySensor | Kind::Switch => &[],
            Kind::Number => &["max", "min", "step"],
            Kind::Select => &["options"],
            Kind::Light => &[
                "brightness", "color_mode", "color_temp_kelvin", "effect", "effect_list", "hs_color",
                "max_color_temp_kelvin", "min_color_temp_kelvin", "rgb_color", "rgbw_color", "rgbww_color",
                "supported_color_modes", "xy_color",
            ],
        }
    }

    fn takes_commands(self) -> bool {
        matches!(self, Kind::Switch | Kind::Light | Kind::Number | Kind::Select)
    }
}


/// Short forms a discovery payload may use for its keys. Each one this
/// table lists is exercised by a scenario; where the field has a visible
/// effect, the oracle confirmed the short form means the long one.
const ABBREVIATIONS: &[(&str, &str)] = &[
    ("avty", "availability"), ("avty_mode", "availability_mode"), ("avty_t", "availability_topic"),
    ("avty_tpl", "availability_template"), ("bri_scl", "brightness_scale"), ("cmd_t", "command_topic"),
    ("def_ent_id", "default_entity_id"), ("dev", "device"), ("dev_cla", "device_class"),
    ("en", "enabled_by_default"), ("ent_cat", "entity_category"), ("ic", "icon"),
    ("json_attr_t", "json_attributes_topic"), ("json_attr_tpl", "json_attributes_template"),
    ("obj_id", "object_id"), ("o", "origin"), ("opt", "optimistic"), ("ops", "options"),
    ("pl_avail", "payload_available"), ("pl_not_avail", "payload_not_available"), ("pl_on", "payload_on"),
    ("pl_off", "payload_off"), ("ret", "retain"), ("stat_cla", "state_class"), ("stat_on", "state_on"),
    ("stat_off", "state_off"), ("stat_t", "state_topic"), ("sup_clrm", "supported_color_modes"), ("t", "topic"),
    ("uniq_id", "unique_id"), ("unit_of_meas", "unit_of_measurement"), ("val_tpl", "value_template"),
    // Lights.
    ("bri_cmd_tpl", "brightness_command_template"), ("bri_cmd_t", "brightness_command_topic"),
    ("bri_stat_t", "brightness_state_topic"), ("bri_val_tpl", "brightness_value_template"),
    ("clr_temp_cmd_tpl", "color_temp_command_template"), ("clrm_stat_t", "color_mode_state_topic"),
    ("clrm_val_tpl", "color_mode_value_template"), ("clr_temp_cmd_t", "color_temp_command_topic"),
    ("clr_temp_k", "color_temp_kelvin"), ("clr_temp_stat_t", "color_temp_state_topic"),
    ("clr_temp_val_tpl", "color_temp_value_template"), ("flsh", "flash"), ("flsh_tlng", "flash_time_long"),
    ("flsh_tsht", "flash_time_short"), ("fx_cmd_tpl", "effect_command_template"),
    ("fx_cmd_t", "effect_command_topic"), ("fx_list", "effect_list"), ("fx_stat_t", "effect_state_topic"),
    ("fx_val_tpl", "effect_value_template"), ("hs_cmd_t", "hs_command_topic"), ("hs_cmd_tpl", "hs_command_template"),
    ("hs_stat_t", "hs_state_topic"), ("hs_val_tpl", "hs_value_template"), ("max_mirs", "max_mireds"),
    ("min_mirs", "min_mireds"), ("max_k", "max_kelvin"), ("min_k", "min_kelvin"), ("on_cmd_type", "on_command_type"),
    ("rgb_cmd_tpl", "rgb_command_template"), ("rgb_cmd_t", "rgb_command_topic"), ("rgb_stat_t", "rgb_state_topic"),
    ("rgb_val_tpl", "rgb_value_template"), ("rgbw_cmd_tpl", "rgbw_command_template"),
    ("rgbw_cmd_t", "rgbw_command_topic"), ("rgbw_stat_t", "rgbw_state_topic"),
    ("rgbw_val_tpl", "rgbw_value_template"), ("rgbww_cmd_tpl", "rgbww_command_template"),
    ("rgbww_cmd_t", "rgbww_command_topic"), ("rgbww_stat_t", "rgbww_state_topic"),
    ("rgbww_val_tpl", "rgbww_value_template"), ("stat_val_tpl", "state_value_template"), ("trns", "transition"),
    ("whit_cmd_t", "white_command_topic"), ("whit_scl", "white_scale"), ("xy_cmd_t", "xy_command_topic"),
    ("xy_cmd_tpl", "xy_command_template"), ("xy_stat_t", "xy_state_topic"), ("xy_val_tpl", "xy_value_template"),
];

const DEVICE_ABBREVIATIONS: &[(&str, &str)] = &[
    ("cu", "configuration_url"), ("cns", "connections"), ("ids", "identifiers"), ("mf", "manufacturer"),
    ("mdl", "model"), ("mdl_id", "model_id"), ("hw", "hw_version"), ("sw", "sw_version"), ("sa", "suggested_area"),
    ("sn", "serial_number"),
];

/// Device details that describe the hardware and change nothing Marge does.
const DEVICE_DETAILS: &[&str] = &[
    "manufacturer", "model", "model_id", "sw_version", "hw_version", "serial_number", "configuration_url",
    "via_device",
];

fn expand(obj: &Map<String, Value>, table: &[(&str, &str)]) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (k, v) in obj {
        let full = table.iter().find(|(short, _)| short == k).map_or(k.as_str(), |(_, full)| full);
        if out.insert(full.to_string(), v.clone()).is_some() {
            return Err(format!("{full} is given twice"));
        }
    }
    Ok(out)
}

/// `~` at the start or end of a topic stands for the payload's base topic.
fn with_base(base: &str, topic: &str) -> String {
    if let Some(head) = topic.strip_suffix('~') {
        format!("{head}{base}")
    } else if let Some(tail) = topic.strip_prefix('~') {
        format!("{base}{tail}")
    } else {
        topic.to_string()
    }
}

/// The payload with abbreviations spelled out and the base topic filled in.
fn normalise(payload: &Value) -> Result<Map<String, Value>, String> {
    let obj = payload.as_object().ok_or("discovery payload is not a JSON object")?;
    let mut obj = expand(obj, ABBREVIATIONS)?;
    if let Some(Value::Array(items)) = obj.get_mut("availability") {
        for item in items.iter_mut() {
            if let Value::Object(o) = item {
                *o = expand(o, ABBREVIATIONS)?;
            }
        }
    }
    if let Some(Value::Object(d)) = obj.get_mut("device") {
        *d = expand(d, DEVICE_ABBREVIATIONS)?;
    }
    if let Some(base) = obj.remove("~") {
        let base = base.as_str().ok_or("~ is not text")?.to_string();
        for (k, v) in obj.iter_mut() {
            if let (true, Value::String(topic)) = (k.ends_with("topic"), v) {
                *topic = with_base(&base, topic);
            }
        }
        if let Some(Value::Array(items)) = obj.get_mut("availability") {
            for item in items {
                if let Some(Value::String(topic)) = item.get_mut("topic") {
                    *topic = with_base(&base, topic);
                }
            }
        }
    }
    Ok(obj)
}

/// The variables a template under discovery key `key` is given: value
/// templates see the payload, command templates the value to send, the
/// entity, and the parts of a colour.
fn template_variables(key: &str) -> Vec<&'static str> {
    if key != "command_template" && !key.ends_with("_command_template") {
        return vec!["value", "value_json"];
    }
    let mut vars = vec!["value", "entity_id", "name"];
    vars.extend_from_slice(match key {
        "rgb_command_template" => &["red", "green", "blue"][..],
        "rgbw_command_template" => &["red", "green", "blue", "white"],
        "rgbww_command_template" => &["red", "green", "blue", "cold_white", "warm_white"],
        "hs_command_template" => &["hue", "sat"],
        "xy_command_template" => &["x", "y"],
        _ => &[],
    });
    vars
}

/// The physical thing an entity belongs to. Entities of one device share
/// its name, and follow it when it is renamed.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

impl Device {
    fn parse(v: &Value) -> Result<Device, String> {
        let obj = v.as_object().ok_or("device is not an object")?;
        for key in obj.keys() {
            match key.as_str() {
                "identifiers" | "name" => {}
                k if DEVICE_DETAILS.contains(&k) => {}
                k => return Err(format!("device {k} is not implemented")),
            }
        }
        let id = match obj.get("identifiers") {
            Some(Value::String(id)) => id.clone(),
            Some(Value::Array(ids)) => match &ids[..] {
                [Value::String(id)] => id.clone(),
                _ => return Err("a device with several identifiers is not implemented".into()),
            },
            _ => return Err("device has no identifiers".into()),
        };
        match obj.get("name") {
            Some(Value::String(name)) if !name.is_empty() => Ok(Device { id, name: name.clone() }),
            _ => Err("a device without a name is not implemented".into()),
        }
    }
}

/// One topic that says whether the device can be reached.
#[derive(Clone, Debug, PartialEq)]
pub struct AvailabilityTopic {
    pub topic: String,
    pub available: String,
    pub not_available: String,
    pub template: Option<String>,
}

/// How several availability topics combine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AvailabilityMode {
    /// Every topic must say available.
    All,
    /// One topic saying available is enough.
    Any,
    /// The topic heard from last decides.
    Latest,
}

/// The part of a discovery payload that only one domain has.
#[derive(Clone, Debug)]
pub enum Domain {
    Sensor(Sensor),
    BinarySensor(Words),
    Switch(Switch),
    Light(Box<Light>),
    Number(Number),
    Select(Select),
}

/// A light's own configuration.
#[derive(Clone, Debug)]
pub struct Light {
    pub config: LightConfig,
    pub commands: Commands,
    /// A basic light's templates, by discovery key.
    pub templates: BTreeMap<String, String>,
}

fn domain_commands(domain: &Domain) -> Option<&Commands> {
    match domain {
        Domain::Switch(s) => Some(&s.commands),
        Domain::Light(l) => Some(&l.commands),
        Domain::Number(n) => Some(&n.commands),
        Domain::Select(s) => Some(&s.commands),
        Domain::Sensor(_) | Domain::BinarySensor(_) => None,
    }
}

/// A validated discovery payload: what every entity has, then its domain's
/// own part.
#[derive(Clone, Debug)]
pub struct Config {
    /// The entity's own name. None means it goes by its device's name.
    pub name: Option<String>,
    pub device: Option<Device>,
    pub unique_id: Option<String>,
    /// The object id the device asks for, in place of one made from the name.
    pub default_object_id: Option<String>,
    /// False means the entity is registered but shows no state.
    pub enabled_by_default: bool,
    pub state_topic: Option<String>,
    pub availability: Vec<AvailabilityTopic>,
    pub availability_mode: AvailabilityMode,
    pub json_attributes_topic: Option<String>,
    pub json_attributes_template: Option<String>,
    pub qos: u8,
    /// Attributes describing what the entity can do. The device's JSON
    /// attributes may replace them.
    pub capabilities: Map<String, Value>,
    /// Attributes nothing replaces.
    pub fixed: Map<String, Value>,
    pub domain: Domain,
}

impl Config {
    pub fn parse(kind: Kind, payload: &Value) -> Result<Config, String> {
        let obj = normalise(payload)?;
        let f = Fields::new(&obj);
        // Accepted, and nothing Marge does depends on them.
        f.ignore(&["origin", "object_id"]);
        let schema = match kind {
            Kind::Light => match f.get("schema") {
                None => Some("basic".to_string()),
                Some(Value::String(s)) => Some(s.to_lowercase()),
                Some(_) => return Err("schema is not text".into()),
            },
            _ => None,
        };
        if let Some(s) = schema.as_deref().filter(|s| !["basic", "json"].contains(s)) {
            return Err(format!("light schema {s} is not implemented"));
        }
        let unique_id = f.text("unique_id")?;
        let state_topic = f.text("state_topic")?;
        if !kind.takes_commands() && state_topic.is_none() {
            return Err("discovery payload has no state_topic".into());
        }

        // A number's device class is lowercased, as on the oracle.
        let device_class = f.text("device_class")?.map(|c| if kind == Kind::Number { c.to_lowercase() } else { c });
        let class_name = match &device_class {
            None => None,
            Some(class) => match kind.classes().iter().find(|(name, _)| name == class) {
                Some((_, lends)) => *lends,
                None => return Err(format!("{class} is not a device class of a {}", kind.domain())),
            },
        };

        // Without a unique id there is nothing to tie the entity to a
        // device, and nothing to remember that it was disabled.
        let device = match f.get("device") {
            Some(d) if unique_id.is_some() => Some(Device::parse(d)?),
            _ => None,
        };
        let enabled_by_default = f.flag("enabled_by_default", true)? || unique_id.is_none();
        let default_name = if schema.as_deref() == Some("basic") { "MQTT LightEntity" } else { kind.default_name() };
        let name = match f.get("name") {
            None => Some(class_name.unwrap_or(default_name).to_string()),
            Some(Value::Null) => None,
            Some(v) => Some(scalar_text(v).ok_or("name is not text")?).filter(|n| !n.is_empty()),
        };
        if name.is_none() && device.is_none() {
            return Err("an entity with no name and no device is not implemented".into());
        }
        for n in name.iter().chain(device.iter().map(|d| &d.name)) {
            slug_refusal(n).map_err(|e| format!("the name {e}"))?;
        }
        // As the oracle: the part after the first dot, whatever the domain,
        // lowercased and slugified; with nothing after a dot, the name of an
        // unnamed device.
        let default_object_id = match f.text("default_entity_id")?.filter(|e| !e.is_empty()) {
            None => None,
            Some(e) => {
                let object = e.split_once('.').map_or("", |(_, o)| o);
                slug_refusal(object).map_err(|why| format!("default_entity_id {why}"))?;
                Some(match slugify(object) {
                    _ if object.is_empty() => "unnamed_device".to_string(),
                    s if s.is_empty() => "unknown".to_string(),
                    s => s,
                })
            }
        };
        match f.text("entity_category")?.as_deref() {
            None | Some("diagnostic") => {}
            Some("config") if kind.takes_commands() => {}
            Some(c) => return Err(format!("entity_category {c} is not valid for a {}", kind.domain())),
        }

        let mut availability: Vec<AvailabilityTopic> = Vec::new();
        match (f.get("availability"), f.text("availability_topic")?) {
            (Some(_), Some(_)) => return Err("availability and availability_topic are both given".into()),
            (Some(list), None) => {
                if let Some(k) =
                    ["payload_available", "payload_not_available", "availability_template"].iter().find(|k| f.has(k))
                {
                    return Err(format!("{k} beside an availability list is not implemented"));
                }
                for item in list.as_array().ok_or("availability is not a list")? {
                    let o = item.as_object().ok_or("an availability entry is not an object")?;
                    let g = Fields::new(o);
                    let topic = g.text("topic")?.ok_or("an availability entry has no topic")?;
                    if availability.iter().any(|a| a.topic == topic) {
                        return Err(format!("availability topic {topic} is listed twice"));
                    }
                    availability.push(AvailabilityTopic {
                        topic,
                        available: g.text("payload_available")?.unwrap_or_else(|| "online".into()),
                        not_available: g.text("payload_not_available")?.unwrap_or_else(|| "offline".into()),
                        template: g.text("value_template")?,
                    });
                    g.finish("availability entry").map_err(|e| format!("availability {e}"))?;
                }
            }
            (None, Some(topic)) => availability.push(AvailabilityTopic {
                topic,
                available: f.text("payload_available")?.unwrap_or_else(|| "online".into()),
                not_available: f.text("payload_not_available")?.unwrap_or_else(|| "offline".into()),
                template: f.text("availability_template")?,
            }),
            // With no topic to apply to, these change nothing.
            (None, None) => f.ignore(&["payload_available", "payload_not_available"]),
        }
        let availability_mode = match f.text("availability_mode")?.as_deref() {
            None | Some("latest") => AvailabilityMode::Latest,
            Some("all") => AvailabilityMode::All,
            Some("any") => AvailabilityMode::Any,
            Some(m) => return Err(format!("availability_mode {m} is not one of all, any, latest")),
        };
        let json_attributes_topic = f.text("json_attributes_topic")?;
        let json_attributes_template = f.text("json_attributes_template")?;
        if json_attributes_template.is_some() && json_attributes_topic.is_none() {
            return Err("json_attributes_template without json_attributes_topic".into());
        }
        let qos = match f.get("qos") {
            None => 0,
            Some(q) => match q.as_u64() {
                Some(q @ 0..=2) => q as u8,
                _ => return Err(format!("qos {q} is not 0, 1 or 2")),
            },
        };

        let mut capabilities = Map::new();
        let mut fixed = Map::new();
        if let Some(class) = &device_class {
            fixed.insert("device_class".into(), json!(class));
        }
        let domain = match kind {
            Kind::Sensor => Domain::Sensor(Sensor::parse(&f, device_class.as_deref(), &mut capabilities, &mut fixed)?),
            Kind::BinarySensor => Domain::BinarySensor(onoff::binary_sensor(&f)?),
            Kind::Switch => Domain::Switch(Switch::parse(&f, state_topic.as_deref())?),
            Kind::Number => Domain::Number(Number::parse(
                &f,
                device_class.as_deref(),
                state_topic.as_deref(),
                &mut capabilities,
                &mut fixed,
            )?),
            Kind::Select => Domain::Select(Select::parse(&f, state_topic.as_deref(), &mut capabilities)?),
            Kind::Light => {
                let commands = Commands::parse(&f, state_topic.as_deref())?;
                let (config, caps, fix) =
                    if schema.as_deref() == Some("basic") { basic_light::parse(&f)? } else { LightConfig::parse(&f)? };
                capabilities.extend(caps);
                fixed.extend(fix);
                let mut templates = BTreeMap::new();
                if let Schema::Basic(basic) = &config.schema {
                    for (_, key) in basic.template_keys() {
                        let source = f.text(&key)?.ok_or_else(|| format!("{key} is not text"))?;
                        templates.insert(key, source);
                    }
                }
                Domain::Light(Box::new(Light { config, commands, templates }))
            }
        };
        if let Some(icon) = f.text("icon")? {
            if !icon.contains(':') {
                return Err(format!("icon {icon:?} is not of the form prefix:name"));
            }
            fixed.insert("icon".into(), json!(icon));
        }
        if domain_commands(&domain).is_some_and(|c| c.optimistic) {
            fixed.insert("assumed_state".into(), Value::Bool(true));
        }

        // Every template must keep to what has been checked against the
        // oracle; `vet` names what it refuses. An availability template
        // with no availability topic is unused, but checked all the same.
        let mut sources: Vec<(String, String)> = Vec::new();
        let lone = f.text("availability_template")?.filter(|_| availability.is_empty());
        sources.extend(lone.map(|t| ("availability_template".to_string(), t)));
        for a in &availability {
            sources.extend(a.template.clone().map(|t| ("availability_template".to_string(), t)));
        }
        sources.extend(json_attributes_template.clone().map(|t| ("json_attributes_template".to_string(), t)));
        match &domain {
            Domain::Sensor(Sensor { value_template: Some(t), .. })
            | Domain::BinarySensor(Words { value_template: Some(t), .. })
            | Domain::Switch(Switch { state: Words { value_template: Some(t), .. }, .. }) => {
                sources.push(("value_template".into(), t.clone()));
            }
            Domain::Number(Number { value_template, command_template, .. })
            | Domain::Select(Select { value_template, command_template, .. }) => {
                sources.extend(value_template.clone().map(|t| ("value_template".to_string(), t)));
                sources.extend(command_template.clone().map(|t| ("command_template".to_string(), t)));
            }
            Domain::Light(l) => sources.extend(l.templates.iter().map(|(k, t)| (k.clone(), t.clone()))),
            _ => {}
        }
        for (k, source) in &sources {
            template::vet(source, &template_variables(k)).map_err(|e| format!("{k}: {e}"))?;
        }
        f.finish(kind.domain())?;

        let config = Config {
            name,
            device,
            unique_id,
            default_object_id,
            enabled_by_default,
            state_topic,
            availability,
            availability_mode,
            json_attributes_topic,
            json_attributes_template,
            qos,
            capabilities,
            fixed,
            domain,
        };
        if config.object_id(config.device.as_ref().map(|d| d.name.as_str())).is_empty() {
            return Err("the name yields no entity id".into());
        }
        Ok(config)
    }

    /// The name shown for the entity: the device's name, then its own.
    /// `device_name` is the device's current name, which another entity's
    /// discovery may have changed since this payload was sent.
    pub fn friendly_name(&self, device_name: Option<&str>) -> String {
        match (device_name, &self.name) {
            (Some(d), Some(n)) => format!("{d} {n}"),
            (Some(d), None) => d.to_string(),
            (None, Some(n)) => n.clone(),
            (None, None) => String::new(),
        }
    }

    /// The object part of the entity id the entity would like.
    pub fn object_id(&self, device_name: Option<&str>) -> String {
        match &self.default_object_id {
            Some(id) => id.clone(),
            None => slugify(&self.friendly_name(device_name)),
        }
    }

    /// Topics the entity must be subscribed to.
    pub fn topics(&self) -> Vec<&str> {
        let mut topics: Vec<&str> = Vec::new();
        let all = self
            .state_topic
            .as_deref()
            .into_iter()
            .chain(self.availability.iter().map(|a| a.topic.as_str()))
            .chain(self.json_attributes_topic.as_deref())
            .chain(self.basic().into_iter().flat_map(|b| b.topics()));
        for t in all {
            if !topics.contains(&t) {
                topics.push(t);
            }
        }
        topics
    }

    /// The entity's templates, each with the suffix that, added to the
    /// entity's key, names it in a [`Templates`] store.
    pub fn templates(&self) -> Vec<(String, &str)> {
        let mut out = Vec::new();
        if let Some(t) = self.value_template() {
            out.push((String::new(), t));
        }
        for (i, a) in self.availability.iter().enumerate() {
            if let Some(t) = &a.template {
                out.push((availability_suffix(i), t.as_str()));
            }
        }
        if let Some(t) = &self.json_attributes_template {
            out.push((ATTRIBUTES_SUFFIX.to_string(), t.as_str()));
        }
        if let Some(t) = self.command_template() {
            out.push((COMMAND_SUFFIX.to_string(), t));
        }
        if let (Some(basic), Domain::Light(l)) = (self.basic(), &self.domain) {
            for (suffix, key) in basic.template_keys() {
                if let Some(t) = l.templates.get(&key) {
                    out.push((suffix, t.as_str()));
                }
            }
        }
        out
    }

    /// The template for the state topic, for the domains that have one.
    fn value_template(&self) -> Option<&str> {
        match &self.domain {
            Domain::Sensor(s) => s.value_template.as_deref(),
            Domain::BinarySensor(w) | Domain::Switch(Switch { state: w, .. }) => w.value_template.as_deref(),
            Domain::Number(n) => n.value_template.as_deref(),
            Domain::Select(s) => s.value_template.as_deref(),
            Domain::Light(_) => None,
        }
    }

    /// The template for a number's or a select's commands.
    fn command_template(&self) -> Option<&str> {
        match &self.domain {
            Domain::Number(n) => n.command_template.as_deref(),
            Domain::Select(s) => s.command_template.as_deref(),
            _ => None,
        }
    }

    /// How the entity sends commands, if it takes any.
    pub fn commands(&self) -> Option<&Commands> {
        domain_commands(&self.domain)
    }

    /// A light's configuration.
    pub fn light(&self) -> Option<&LightConfig> {
        match &self.domain {
            Domain::Light(l) => Some(&l.config),
            _ => None,
        }
    }

    /// A basic-schema light's topics and templates.
    pub fn basic(&self) -> Option<&basic_light::Basic> {
        match &self.light()?.schema {
            Schema::Basic(b) => Some(b),
            Schema::Json => None,
        }
    }
}

const ATTRIBUTES_SUFFIX: &str = "\u{1}attributes";
const COMMAND_SUFFIX: &str = "\u{1}command";

fn availability_suffix(index: usize) -> String {
    format!("\u{1}availability{index}")
}

/// A message to send to the device as the result of a service call.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    /// Each message's topic and payload, in the order they go out.
    pub messages: Vec<(String, String)>,
    pub qos: u8,
    pub retain: bool,
    /// The entity assumed the command worked, so its state should be written.
    pub write_state: bool,
    /// The call failed after sending the messages before the failure, as a
    /// failing command template makes it on the oracle. The text says why.
    pub error: Option<String>,
    /// The entity refused the call before sending anything, as the oracle's
    /// service checks do; the text is the oracle's message.
    pub refused: Option<String>,
}

/// What an optimistic command assumed, held until its messages are out:
/// the parts of the entity's state it sets, each None when it sets none.
#[derive(Clone, Debug)]
pub struct Assumed {
    /// On or off, or a number's or select's value: always set, even to
    /// what it was, so it overrides a command that landed in between.
    value: Option<Option<String>>,
    /// A light's brightness, colour and effect, when the command changed
    /// them. One that sets them to what they were is not told apart from
    /// one that leaves them alone.
    light: Option<Option<LightState>>,
}

impl Assumed {
    /// Split off the light's brightness, colour and effect. The oracle's
    /// basic light sets those as their messages go out, and on or off only
    /// once all have.
    pub fn take_light(&mut self) -> Assumed {
        Assumed { value: None, light: self.light.take() }
    }
}

/// One discovered entity: its configuration plus what the device last said.
#[derive(Clone, Debug)]
pub struct MqttEntity {
    pub kind: Kind,
    pub config: Config,
    /// The name shown; set by whoever knows the device's current name.
    pub friendly_name: String,
    /// What each availability topic last said, in the order configured.
    online: Vec<bool>,
    /// What the availability topic heard from last said.
    latest: bool,
    /// The last accepted value. Kept while the device is unavailable, so the
    /// value reappears when the device comes back.
    value: Option<String>,
    /// Light only: brightness, colour and effect. Remembered while the light is off.
    light: Option<LightState>,
    /// The device's last reading was unusable, for example text from a
    /// numeric sensor. Until a usable one arrives the entity has no state it
    /// could report, so nothing is written while it is available.
    invalid: bool,
    /// The device's JSON attributes, minus the reserved ones.
    extra: Map<String, Value>,
    /// Marge is connected to the broker. Without it nothing is available.
    broker: bool,
}

impl MqttEntity {
    pub fn new(kind: Kind, config: Config) -> Self {
        MqttEntity {
            kind,
            friendly_name: config.friendly_name(config.device.as_ref().map(|d| d.name.as_str())),
            online: vec![false; config.availability.len()],
            latest: false,
            value: None,
            light: config.light().map(LightState::new),
            invalid: false,
            extra: Map::new(),
            broker: true,
            config,
        }
    }

    /// Apply a re-sent discovery payload. The entity keeps its value. What
    /// it knew about availability is only kept if the topics are the same.
    pub fn reconfigure(&mut self, mut config: Config) {
        if let (Some(old), Domain::Light(new)) = (self.config.light(), &mut config.domain) {
            new.config.keep_features(old, &mut config.capabilities, &mut config.fixed);
        }
        // As the oracle's setup does: the light's mode becomes its only
        // mode, or unknown, while the values it last reported are kept.
        if let (Some(c), Some(l)) = (config.light(), &mut self.light) {
            l.mode = c.modes.only();
        }
        if config.availability != self.config.availability {
            self.online = vec![false; config.availability.len()];
            self.latest = false;
        }
        if config.json_attributes_topic.is_none() {
            self.extra.clear();
        }
        self.config = config;
    }

    pub fn set_broker_connected(&mut self, connected: bool) {
        self.broker = connected;
    }

    pub fn broker_connected(&self) -> bool {
        self.broker
    }

    pub fn available(&self) -> bool {
        if !self.broker {
            return false;
        }
        if self.online.is_empty() {
            return true;
        }
        match self.config.availability_mode {
            AvailabilityMode::All => self.online.iter().all(|o| *o),
            AvailabilityMode::Any => self.online.iter().any(|o| *o),
            AvailabilityMode::Latest => self.latest,
        }
    }

    /// False while the entity is available but its last reading was unusable.
    pub fn writable(&self) -> bool {
        if !self.available() {
            return true;
        }
        if let (Some(config), Some(light)) = (self.config.light(), &self.light)
            && !light.valid(config, self.is_on())
        {
            return false;
        }
        !self.invalid
    }

    pub fn state(&self) -> &str {
        if !self.available() {
            "unavailable"
        } else {
            match (&self.config.domain, self.value.as_deref()) {
                // An option no longer offered shows as unknown.
                (Domain::Select(s), Some(v)) if !s.options.iter().any(|o| o == v) => "unknown",
                (_, v) => v.unwrap_or("unknown"),
            }
        }
    }

    fn is_on(&self) -> bool {
        self.value.as_deref() == Some("on")
    }

    /// Later groups win: what the entity can do, then what it is doing, then
    /// what the device says about itself, then what the configuration fixes.
    /// The middle two are only shown while the device can be reached.
    pub fn attributes(&self) -> Map<String, Value> {
        let mut a = self.config.capabilities.clone();
        if self.available() {
            if let (Some(config), Some(light)) = (self.config.light(), &self.light) {
                light.attributes(config, self.is_on(), &mut a);
            }
            for (k, v) in &self.extra {
                a.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in &self.config.fixed {
            a.insert(k.clone(), v.clone());
        }
        a.insert("friendly_name".into(), Value::String(self.friendly_name.clone()));
        a
    }

    /// Feed a message from one of the entity's topics. `template_key` is the
    /// key the entity's templates were stored under. Returns true when the
    /// message was accepted and the entity's state should be written.
    pub fn on_message(&mut self, topic: &str, payload: &str, templates: &Templates, template_key: &str) -> bool {
        let mut accepted = false;
        for i in 0..self.config.availability.len() {
            let a = &self.config.availability[i];
            if !topic_matches(&a.topic, topic) {
                continue;
            }
            // A template that cannot be rendered leaves the payload as it came.
            let said: Cow<str> = match &a.template {
                Some(_) => templates
                    .render_value(&format!("{template_key}{}", availability_suffix(i)), payload)
                    .map_or(Cow::Borrowed(payload), Cow::Owned),
                None => Cow::Borrowed(payload),
            };
            let now = if said == a.available.as_str() {
                true
            } else if said == a.not_available.as_str() {
                false
            } else {
                continue;
            };
            self.online[i] = now;
            self.latest = now;
            accepted = true;
        }
        if self.config.basic().is_some() {
            accepted |= self.on_basic_light(topic, payload, templates, template_key);
        } else if self.config.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic)) {
            accepted |= match self.config.domain {
                Domain::Light(_) => self.on_light_state(payload),
                _ => self.on_value(payload, templates, template_key),
            };
        }
        if self.config.json_attributes_topic.as_deref().is_some_and(|t| topic_matches(t, topic)) {
            accepted |= self.on_attributes(payload, templates, template_key);
        }
        accepted && self.writable()
    }

    /// The device's description of itself: a JSON object, whole. Anything
    /// else is ignored and the previous attributes stay.
    fn on_attributes(&mut self, payload: &str, templates: &Templates, template_key: &str) -> bool {
        let text: Cow<str> = if self.config.json_attributes_template.is_some() {
            match templates.render_value(&format!("{template_key}{ATTRIBUTES_SUFFIX}"), payload) {
                Ok(t) => Cow::Owned(t),
                Err(_) => return false,
            }
        } else {
            Cow::Borrowed(payload)
        };
        let Ok(Value::Object(sent)) = serde_json::from_str::<Value>(&text) else { return false };
        let reserved = self.kind.reserved_attributes();
        self.extra = sent
            .into_iter()
            .filter(|(k, _)| !RESERVED_ATTRIBUTES.contains(&k.as_str()) && !reserved.contains(&k.as_str()))
            .collect();
        true
    }

    fn on_value(&mut self, payload: &str, templates: &Templates, template_key: &str) -> bool {
        // Numbers and selects render without a default: a template that
        // fails leaves the payload as it came.
        let read = match &self.config.domain {
            Domain::Number(_) | Domain::Select(_) => {
                let value: Cow<str> = match self.config.value_template() {
                    Some(_) => templates.render_value(template_key, payload).map_or(Cow::Borrowed(payload), Cow::Owned),
                    None => Cow::Borrowed(payload),
                };
                match &self.config.domain {
                    Domain::Number(n) => n.read(&value),
                    Domain::Select(s) => s.read(&value),
                    _ => None,
                }
            }
            _ => return self.on_word_or_reading(payload, templates, template_key),
        };
        match read {
            Some(v) => {
                self.value = v;
                true
            }
            None => false,
        }
    }

    fn on_word_or_reading(&mut self, payload: &str, templates: &Templates, template_key: &str) -> bool {
        let value: Cow<str> = if self.config.value_template().is_some() {
            match templates.render_value(template_key, payload) {
                Ok(v) => Cow::Owned(v),
                Err(_) => return false,
            }
        } else {
            Cow::Borrowed(payload)
        };
        // The word a template renders for "no value", for every kind of entity.
        if value == "None" {
            self.value = None;
            self.invalid = false;
            return true;
        }
        let words = match &self.config.domain {
            Domain::Sensor(sensor) => {
                match sensor.read(&value) {
                    Read::Nothing => return false,
                    Read::Invalid => {
                        self.invalid = true;
                        return false;
                    }
                    Read::Show(shown) => {
                        self.value = shown;
                        self.invalid = false;
                    }
                }
                return true;
            }
            Domain::BinarySensor(words) | Domain::Switch(Switch { state: words, .. }) => words,
            Domain::Light(_) | Domain::Number(_) | Domain::Select(_) => return false,
        };
        match words.read(&value) {
            Some(word) => {
                self.value = Some(word.into());
                true
            }
            None => false,
        }
    }

    /// A message to a basic light. Each attribute listening on the topic
    /// reads it in turn. One that fails part way, as the oracle's handlers
    /// can, keeps what it had already changed but asks for no write; the
    /// change shows at the next write. True when anything changed.
    fn on_basic_light(&mut self, topic: &str, payload: &str, templates: &Templates, template_key: &str) -> bool {
        let Domain::Light(l) = &self.config.domain else { return false };
        let (config, Some(light)) = (&l.config, &mut self.light) else { return false };
        let Schema::Basic(basic) = &config.schema else { return false };
        let mut changed = false;
        for part in basic.parts_on(topic) {
            let text: Cow<str> = if basic.has_value_template(part) {
                let key = format!("{template_key}{}", basic_light::value_template_suffix(part));
                match templates.render_value(&key, payload) {
                    Ok(t) => Cow::Owned(t),
                    Err(_) => continue,
                }
            } else {
                Cow::Borrowed(payload)
            };
            let before = (self.value.clone(), light.clone());
            if light.on_basic(config, basic, &mut self.value, part, &text).is_err() {
                continue;
            }
            changed |= before != (self.value.clone(), light.clone());
        }
        changed
    }

    fn on_light_state(&mut self, payload: &str) -> bool {
        match (&self.config.domain, &mut self.light) {
            (Domain::Light(l), Some(light)) => light.on_message(&l.config, &mut self.value, payload),
            _ => false,
        }
    }

    /// Handle `turn_on`, `turn_off` or `toggle`, with the call's validated
    /// light arguments. Returns the message for the device, or None when the
    /// entity takes no commands or is unavailable.
    pub fn command(&mut self, service: &str, params: &Params) -> Result<Option<Command>, Crash> {
        self.command_with(service, params, &Templates::default(), "", "")
    }

    /// [`command`](Self::command), with the store holding the entity's
    /// command templates under `template_key`, and the entity id they see.
    pub fn command_with(
        &mut self,
        service: &str,
        params: &Params,
        templates: &Templates,
        template_key: &str,
        entity_id: &str,
    ) -> Result<Option<Command>, Crash> {
        if !self.available() {
            return Ok(None);
        }
        let command = |commands: &Commands, messages: Vec<(String, String)>, write_state: bool, error: Option<String>| {
            Command { messages, qos: self.config.qos, retain: commands.retain, write_state, error, refused: None }
        };
        let is_on = self.is_on();
        let sent = match (&self.config.domain, &mut self.light) {
            (Domain::Sensor(_) | Domain::BinarySensor(_), _) => return Ok(None),
            (Domain::Switch(switch), _) => {
                let on = match service {
                    "turn_on" => true,
                    "turn_off" => false,
                    "toggle" => !is_on,
                    _ => return Ok(None),
                };
                let optimistic = switch.commands.optimistic;
                if optimistic {
                    self.value = Some(if on { "on" } else { "off" }.into());
                }
                let payload = if on { &switch.payload_on } else { &switch.payload_off };
                command(&switch.commands, vec![(switch.commands.topic.clone(), payload.clone())], optimistic, None)
            }
            (Domain::Light(l), Some(light)) => {
                let (config, commands) = (&l.config, &l.commands);
                let (topic, optimistic) = (&commands.topic, commands.optimistic);
                match &config.schema {
                    Schema::Basic(basic) => {
                        let name = json!(self.config.name);
                        let render = |part: Part, value: Value, mut vars: Map<String, Value>| {
                            vars.insert("entity_id".into(), json!(entity_id));
                            vars.insert("name".into(), name.clone());
                            let key = format!("{template_key}{}", basic_light::command_template_suffix(part));
                            templates.render_command(&key, minijinja::Value::from_serialize(&value), vars)
                        };
                        let sent = match service {
                            "turn_on" => light.basic_turn_on(config, basic, &mut self.value, optimistic, params, &render)?,
                            "turn_off" => light.basic_turn_off(basic, &mut self.value, optimistic),
                            "toggle" if is_on => light.basic_turn_off(basic, &mut self.value, optimistic),
                            "toggle" => light.basic_turn_on(config, basic, &mut self.value, optimistic, params, &render)?,
                            _ => return Ok(None),
                        };
                        let messages =
                            sent.messages.into_iter().map(|(t, p)| (t.unwrap_or_else(|| topic.clone()), p)).collect();
                        command(commands, messages, sent.write, sent.error)
                    }
                    Schema::Json => {
                        let payload = match service {
                            "turn_on" => light.turn_on(config, &mut self.value, optimistic, params)?,
                            "turn_off" => light.turn_off(config, &mut self.value, optimistic, params),
                            "toggle" => light.toggle(config, &mut self.value, optimistic, params)?,
                            _ => return Ok(None),
                        };
                        command(commands, vec![(topic.clone(), payload.to_string())], optimistic, None)
                    }
                }
            }
            (Domain::Light(_), None) => return Ok(None),
            (Domain::Number(n), _) => {
                let (Some(value), "set_value") = (params.value, service) else { return Ok(None) };
                let value = match n.set_value(value, entity_id) {
                    Ok(v) => v,
                    Err(message) => return Ok(Some(Command { refused: Some(message), ..command(&n.commands, vec![], false, None) })),
                };
                let payload = match &n.command_template {
                    Some(_) => match value.template_value() {
                        Some(v) => self.render_command(templates, template_key, entity_id, v),
                        None => Err(format!("{entity_id}: a command template for a value beyond 2**127 is not implemented")),
                    },
                    None => Ok(value.payload()),
                };
                let optimistic = n.commands.optimistic;
                match payload {
                    Err(e) => command(&n.commands, vec![], false, Some(e)),
                    Ok(p) => {
                        if optimistic {
                            self.value = Some(value.state());
                        }
                        command(&n.commands, vec![(n.commands.topic.clone(), p)], optimistic, None)
                    }
                }
            }
            (Domain::Select(s), _) => {
                if !service.starts_with("select_") {
                    return Ok(None);
                }
                let option = match s.choose(service, self.value.as_deref(), params.option.as_deref(), params.cycle.unwrap_or(true), entity_id) {
                    Ok(o) => o,
                    Err(message) => return Ok(Some(Command { refused: Some(message), ..command(&s.commands, vec![], false, None) })),
                };
                let payload = match &s.command_template {
                    Some(_) => self.render_command(templates, template_key, entity_id, minijinja::Value::from(option.as_str())),
                    None => Ok(option.clone()),
                };
                let optimistic = s.commands.optimistic;
                match payload {
                    Err(e) => command(&s.commands, vec![], false, Some(e)),
                    Ok(p) => {
                        if optimistic {
                            self.value = Some(option);
                        }
                        command(&s.commands, vec![(s.commands.topic.clone(), p)], optimistic, None)
                    }
                }
            }
        };
        Ok(Some(sent))
    }

    /// [`command_with`](Self::command_with), except that what an optimistic
    /// command assumes is held back: the entity keeps its state, and the
    /// assumed state is returned for [`assume`](Self::assume). The oracle
    /// writes it only after the command's messages have gone out, so another
    /// call in between still sees the state from before.
    pub fn command_held(
        &mut self,
        service: &str,
        params: &Params,
        templates: &Templates,
        template_key: &str,
        entity_id: &str,
    ) -> Result<Option<(Command, Option<Assumed>)>, Crash> {
        let before = (self.value.clone(), self.light.clone());
        let Some(command) = self.command_with(service, params, templates, template_key, entity_id)? else {
            return Ok(None);
        };
        if !command.write_state {
            return Ok(Some((command, None)));
        }
        let value = std::mem::replace(&mut self.value, before.0);
        let light = std::mem::replace(&mut self.light, before.1);
        let after = Assumed {
            value: Some(value),
            light: (light != self.light).then_some(light),
        };
        Ok(Some((command, Some(after))))
    }

    /// Take on what a command assumed, part by part.
    pub fn assume(&mut self, assumed: Assumed) {
        if let Some(value) = assumed.value {
            self.value = value;
        }
        if let Some(light) = assumed.light {
            self.light = light;
        }
    }

    /// Render a number's or a select's command template with `value`.
    fn render_command(&self, templates: &Templates, template_key: &str, entity_id: &str, value: minijinja::Value) -> Result<String, String> {
        let mut vars = Map::new();
        vars.insert("entity_id".into(), json!(entity_id));
        vars.insert("name".into(), json!(self.config.name));
        templates.render_command(&format!("{template_key}{COMMAND_SUFFIX}"), value, vars)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mqtt::sensor::parse_timestamp;
    use crate::number::py_float;

    fn py_round_f(x: f64) -> f64 {
        crate::color::py_round(x) as f64
    }
    use proptest::prelude::*;

    fn binary() -> MqttEntity {
        let cfg = Config::parse(Kind::BinarySensor, &json!({
            "name": "Door", "state_topic": "door", "availability_topic": "door/avail"
        })).unwrap();
        MqttEntity::new(Kind::BinarySensor, cfg)
    }

    #[test]
    fn value_survives_unavailability() {
        let t = Templates::default();
        let mut e = binary();
        assert_eq!(e.state(), "unavailable");
        assert!(e.on_message("door", "ON", &t, "k"));
        assert_eq!(e.state(), "unavailable");
        assert!(e.on_message("door/avail", "online", &t, "k"));
        assert_eq!(e.state(), "on");
    }

    fn sensor(cfg: Value) -> MqttEntity {
        MqttEntity::new(Kind::Sensor, Config::parse(Kind::Sensor, &cfg).unwrap())
    }

    #[test]
    fn unverified_units_are_refused() {
        for (class, unit) in [("speed", "mph"), ("weight", "lb"), ("distance", "ft"), ("pressure", "inHg"),
                              ("temperature", "°R")] {
            let cfg = json!({"name": "S", "state_topic": "s", "device_class": class, "unit_of_measurement": unit});
            assert!(Config::parse(Kind::Sensor, &cfg).is_err(), "{class} {unit}");
        }
        for class in ["enum", "date"] {
            assert!(Config::parse(Kind::Sensor, &json!({"name": "S", "state_topic": "s", "device_class": class})).is_err());
        }
    }

    #[test]
    fn bad_reading_blocks_writes_until_a_good_one() {
        let t = Templates::default();
        let mut e = sensor(json!({"name": "S", "state_topic": "s", "unit_of_measurement": "W",
                                  "availability_topic": "a"}));
        assert!(e.on_message("a", "online", &t, "k"));
        assert!(e.on_message("s", "5", &t, "k"));
        assert!(!e.on_message("s", "abc", &t, "k"));
        assert!(e.on_message("a", "offline", &t, "k"), "going unavailable is still reported");
        assert!(!e.on_message("a", "online", &t, "k"), "nothing valid to report on return");
        assert!(e.on_message("s", "6", &t, "k"));
        assert_eq!(e.state(), "6");
    }

    #[test]
    fn timestamps() {
        let ok = |s: &str| parse_timestamp(s).map(|(t, z)| (t.to_string(), z.map(|z| z.local_minus_utc())));
        assert_eq!(ok("2026-01-02T03:04:05+02:00"), Some(("2026-01-02 03:04:05".into(), Some(7200))));
        assert_eq!(ok("2026-01-02 03:04:05.123456Z"), Some(("2026-01-02 03:04:05.123456".into(), Some(0))));
        assert_eq!(ok("2026-01-02T03:04-0130"), Some(("2026-01-02 03:04:00".into(), Some(-5400))));
        assert_eq!(ok("2026-01-02T03:04:05"), Some(("2026-01-02 03:04:05".into(), None)));
        assert_eq!(ok("2026-01-02"), Some(("2026-01-02 00:00:00".into(), None)));
        for bad in ["", "abc", "2026-13-01T00:00:00Z", "2026-01-02T25:00:00Z", "2026-01-02X03:04:05Z",
                    "2026-01-02T03:04:05+1", "2026-01-02T03:04:05+ab:cd", "2026-01-0"] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }

    fn parse(kind: Kind, cfg: Value) -> Result<Config, String> {
        Config::parse(kind, &cfg)
    }

    /// Names and entity ids as the oracle gave them, case by case.
    #[test]
    fn names_follow_the_oracle() {
        let dev = json!({"identifiers": ["d"], "name": "Garden Station"});
        for (kind, cfg, name, object_id) in [
            (Kind::Sensor, json!({"state_topic": "s", "unique_id": "u"}), "MQTT Sensor", "mqtt_sensor"),
            (Kind::BinarySensor, json!({"state_topic": "s"}), "MQTT Binary sensor", "mqtt_binary_sensor"),
            (Kind::Switch, json!({"command_topic": "c"}), "MQTT Switch", "mqtt_switch"),
            (Kind::Light, json!({"command_topic": "c", "schema": "json", "supported_color_modes": ["onoff"]}),
             "MQTT JSON Light", "mqtt_json_light"),
            (Kind::Sensor, json!({"state_topic": "s", "device_class": "pm25"}), "PM2.5", "pm2_5"),
            (Kind::Sensor, json!({"state_topic": "s", "device_class": "enum", "options": ["a"]}), "MQTT Sensor", "mqtt_sensor"),
            (Kind::BinarySensor, json!({"state_topic": "s", "device_class": "battery_charging"}), "Charging", "charging"),
            (Kind::Switch, json!({"command_topic": "c", "device_class": "outlet"}), "MQTT Switch", "mqtt_switch"),
            (Kind::Sensor, json!({"name": "Cellar", "state_topic": "s", "device_class": "humidity"}), "Cellar", "cellar"),
            (Kind::Sensor, json!({"name": "Temperature", "state_topic": "s", "unique_id": "u", "device": dev}),
             "Garden Station Temperature", "garden_station_temperature"),
            (Kind::Sensor, json!({"state_topic": "s", "unique_id": "u", "device_class": "pressure", "unit_of_measurement": "hPa", "device": dev}),
             "Garden Station Pressure", "garden_station_pressure"),
            (Kind::Sensor, json!({"state_topic": "s", "unique_id": "u", "device": dev}),
             "Garden Station MQTT Sensor", "garden_station_mqtt_sensor"),
            (Kind::Switch, json!({"name": null, "command_topic": "c", "unique_id": "u", "device": dev}),
             "Garden Station", "garden_station"),
            (Kind::BinarySensor, json!({"name": "", "state_topic": "s", "unique_id": "u", "device": dev}),
             "Garden Station", "garden_station"),
            (Kind::Sensor, json!({"name": "Garden Station Power", "state_topic": "s", "unique_id": "u", "device": dev}),
             "Garden Station Garden Station Power", "garden_station_garden_station_power"),
            (Kind::Sensor, json!({"name": "Loose", "state_topic": "s", "device": dev}), "Loose", "loose"),
            (Kind::Sensor, json!({"name": "Wind", "state_topic": "s", "unique_id": "u", "device": dev,
                                  "default_entity_id": "sensor.custom_wind"}), "Garden Station Wind", "custom_wind"),
            (Kind::Sensor, json!({"name": "Rain", "state_topic": "s", "default_entity_id": "light.custom_rain"}), "Rain", "custom_rain"),
            (Kind::Sensor, json!({"name": "Hail", "state_topic": "s", "default_entity_id": "sensor.GL-S-007ZS_1,000"}), "Hail", "gl_s_007zs_1000"),
            (Kind::Sensor, json!({"name": "Mist", "state_topic": "s", "default_entity_id": "no_domain"}), "Mist", "unnamed_device"),
            (Kind::Sensor, json!({"name": "Snow", "state_topic": "s", "default_entity_id": "sensor.---"}), "Snow", "unknown"),
            (Kind::Sensor, json!({"name": "Sleet", "state_topic": "s", "default_entity_id": "switch.a.b"}), "Sleet", "a_b"),
            (Kind::Sensor, json!({"name": "Dew", "state_topic": "s", "default_entity_id": ""}), "Dew", "dew"),
            (Kind::Sensor, json!({"name": "Fog", "state_topic": "s", "unique_id": "u", "object_id": "custom_fog"}), "Fog", "fog"),
        ] {
            let c = parse(kind, cfg.clone()).unwrap_or_else(|e| panic!("{cfg}: {e}"));
            let device = c.device.as_ref().map(|d| d.name.as_str());
            assert_eq!((c.friendly_name(device).as_str(), c.object_id(device).as_str()), (name, object_id), "{cfg}");
        }
    }

    /// Payloads the oracle refuses.
    #[test]
    fn refused_like_the_oracle() {
        for (kind, cfg) in [
            (Kind::Sensor, json!({"name": "S", "state_topic": "s", "device_class": "not_a_class"})),
            (Kind::BinarySensor, json!({"name": "S", "state_topic": "s", "device_class": "temperature"})),
            (Kind::Sensor, json!({"name": "S", "state_topic": "s", "entity_category": "config"})),
            (Kind::Sensor, json!({"name": "S", "state_topic": "s", "availability_topic": "a", "availability": [{"topic": "b"}]})),
        ] {
            assert!(parse(kind, cfg.clone()).is_err(), "{cfg}");
        }
    }

    /// Payloads the oracle accepts in ways Marge does not reproduce yet.
    /// Each is refused, with a reason, rather than handled approximately.
    #[test]
    fn unimplemented_discovery_is_refused_not_guessed() {
        let dev = json!({"identifiers": ["d"], "name": "Dev"});
        for (cfg, why) in [
            (json!({"name": "S", "state_topic": "s", "expire_after": 60}), "expire_after"),
            (json!({"name": "S", "state_topic": "s", "bogus_key": 1}), "bogus_key"),
            (json!({"name": "Küche", "state_topic": "s"}), "ASCII"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"identifiers": ["d"], "name": "Büro"}}), "ASCII"),
            (json!({"name": null, "state_topic": "s", "unique_id": "u"}), "no device"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"identifiers": ["d"]}}), "without a name"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"identifiers": ["a", "b"], "name": "D"}}), "several identifiers"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"ids": ["d"], "name": "D", "sa": "Kitchen"}}), "suggested_area"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"cns": [["mac", "x"]], "name": "D"}}), "connections"),
            (json!({"name": "S", "state_topic": "s", "default_entity_id": "sensor.a&amp;b"}), "HTML entity"),
            (json!({"name": "S", "state_topic": "s", "default_entity_id": "sensor.k\u{fc}che"}), "not ASCII"),
            (json!({"name": "Tom &amp; Jerry", "state_topic": "s"}), "HTML entity"),
            (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a", "encoding": "x"}]}), "encoding"),
            (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a"}], "payload_available": "up"}), "beside"),
            (json!({"name": "S", "state_topic": "s", "json_attributes_template": "{{ value }}"}), "json_attributes_topic"),
            (json!({"name": "S", "state_topic": "s", "options": ["a"]}), "options"),
            (json!({"name": "S", "state_topic": "s", "qos": 3}), "qos"),
            (json!({"name": "S", "state_topic": "s", "qos": "1"}), "qos"),
            (json!({"name": "S", "state_topic": "s", "device_class": "enum", "options": []}), "non-empty"),
            (json!({"name": "S", "state_topic": "s", "device_class": "enum", "options": ["a", 1]}), "non-empty"),
            (json!({"name": "S", "state_topic": "s", "state_class": "sometimes"}), "state_class"),
            (json!({"name": "S", "state_topic": "s", "device_class": "energy", "unit_of_measurement": "MWh"}), "verified"),
            (json!({"name": "S", "state_topic": "s", "device_class": "power", "unit_of_measurement": "kW"}), "verified"),
            (json!({"name": "S", "state_topic": "s", "value_template": "{{ this.state }}"}), "`this`"),
            (json!({"name": "S", "state_topic": "s", "value_template": "{{ entity_id }}"}), "`entity_id`"),
            (json!({"name": "S", "state_topic": "s", "value_template": "{{ value | upper }}"}), "`upper`"),
            (json!({"name": "S", "state_topic": "s", "value_template": "{{ value "}), "value_template"),
            (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a", "value_template": "{{ now() }}"}]}), "calls"),
            (json!({"name": "S", "state_topic": "s", "stat_t": "t"}), "twice"),
            (json!({"name": "!!!", "state_topic": "s"}), "entity id"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": dev, "icon": "nocolon"}), "icon"),
        ] {
            let err = parse(Kind::Sensor, cfg.clone()).expect_err(&cfg.to_string());
            assert!(err.contains(why), "{cfg}: {err}");
        }
        let light = json!({"name": "L", "schema": "json", "command_topic": "c", "supported_color_modes": ["brightness"]});
        for (key, value) in [("brightness_scale", json!(0)), ("brightness_scale", json!(2.5)), ("effect", json!("yes")),
                             ("device_class", json!("outlet")), ("supported_color_modes", json!(["purple"])),
                             ("supported_color_modes", json!(["xy", "xy"])), ("supported_color_modes", json!(["white"])),
                             ("supported_color_modes", json!(["onoff", "xy"])), ("min_kelvin", json!(0)),
                             ("effect_list", json!([1])), ("hs", json!(true))] {
            let mut cfg = light.clone();
            cfg[key] = value;
            assert!(parse(Kind::Light, cfg.clone()).is_err(), "{cfg}");
        }
    }

    /// What each domain accepts, field by field, pinned before the entity
    /// model was split by domain. Each accepted field, added alone (with
    /// any field it needs) to a minimal payload, parses; each field only
    /// another domain accepts is refused.
    #[test]
    fn each_domain_accepts_exactly_its_fields() {
        const COMMON: &[&str] = &[
            "name", "unique_id", "object_id", "default_entity_id", "device", "device_class", "enabled_by_default",
            "entity_category", "icon", "origin", "availability", "availability_mode", "availability_topic",
            "availability_template", "payload_available", "payload_not_available", "json_attributes_topic",
            "json_attributes_template", "qos", "state_topic",
        ];
        const SENSOR: &[&str] = &["value_template", "unit_of_measurement", "state_class", "options"];
        const BINARY: &[&str] = &["value_template", "payload_on", "payload_off"];
        const SWITCH: &[&str] = &[
            "value_template", "command_topic", "payload_on", "payload_off", "state_on", "state_off", "optimistic", "retain",
        ];
        const NUMBER: &[&str] = &[
            "value_template", "command_topic", "command_template", "optimistic", "retain", "min", "max", "step", "mode",
            "payload_reset", "unit_of_measurement",
        ];
        const SELECT: &[&str] = &["value_template", "command_topic", "command_template", "optimistic", "retain", "options"];
        const JSON_LIGHT: &[&str] = &[
            "command_topic", "schema", "supported_color_modes", "brightness", "brightness_scale", "optimistic", "retain",
            "color_temp_kelvin", "min_mireds", "max_mireds", "min_kelvin", "max_kelvin", "effect", "effect_list", "flash",
            "flash_time_short", "flash_time_long", "transition", "white_scale",
        ];
        let mut basic_light: Vec<String> = [
            "command_topic", "schema", "brightness_scale", "color_temp_kelvin", "effect_list", "max_mireds",
            "min_mireds", "max_kelvin", "min_kelvin", "on_command_type", "payload_on", "payload_off", "white_scale",
            "optimistic", "retain",
        ]
        .map(String::from)
        .to_vec();
        for p in ["brightness", "rgb", "rgbw", "rgbww", "color_mode", "color_temp", "effect", "hs", "xy"] {
            basic_light.extend([format!("{p}_state_topic"), format!("{p}_value_template")]);
            if p != "color_mode" {
                basic_light.extend([format!("{p}_command_topic"), format!("{p}_command_template")]);
            }
        }
        basic_light.extend(["state_value_template", "white_command_topic"].map(String::from));
        let basic_light: Vec<&str> = basic_light.iter().map(String::as_str).collect();

        let sample = |field: &str| -> Map<String, Value> {
            let v = match field {
                "name" => json!("N"),
                "unique_id" => json!("u"),
                "object_id" => json!("o"),
                "default_entity_id" => json!("x.chosen"),
                "device" => json!({"identifiers": ["d"], "name": "D"}),
                "enabled_by_default" | "brightness" | "color_temp_kelvin" | "effect" | "flash" | "transition" => json!(true),
                "optimistic" | "retain" => json!(false),
                "entity_category" => json!("diagnostic"),
                "icon" => json!("mdi:x"),
                "origin" => json!({"name": "z"}),
                "availability" => json!([{"topic": "a", "payload_available": "1", "payload_not_available": "0",
                                          "value_template": "{{ value }}"}]),
                "availability_mode" => json!("any"),
                "qos" => json!(1),
                "unit_of_measurement" => json!("W"),
                "state_class" => json!("measurement"),
                "options" => json!(["a"]),
                "supported_color_modes" => json!(["rgb"]),
                "brightness_scale" | "white_scale" => json!(100),
                "min_mireds" => json!(153),
                "max_mireds" => json!(500),
                "min_kelvin" => json!(2000),
                "max_kelvin" => json!(6500),
                "effect_list" => json!(["a"]),
                "flash_time_short" | "flash_time_long" => json!(3),
                "on_command_type" => json!("last"),
                "min" => json!(0),
                "max" => json!(10),
                "step" => json!(0.5),
                "mode" => json!("box"),
                f if f.ends_with("_template") => json!("{{ value }}"),
                f if f.ends_with("topic") => json!(format!("t/{f}")),
                _ => json!("w"),
            };
            let mut m = Map::from_iter([(field.to_string(), v)]);
            let need = |m: &mut Map<String, Value>, k: &str, v: Value| {
                m.entry(k.to_string()).or_insert(v);
            };
            match field {
                "device" | "default_entity_id" => need(&mut m, "unique_id", json!("u")),
                "availability_template" => need(&mut m, "availability_topic", json!("a")),
                "json_attributes_template" => need(&mut m, "json_attributes_topic", json!("j")),
                "options" => need(&mut m, "device_class", json!("enum")),
                "white_command_topic" => need(&mut m, "rgb_command_topic", json!("t/rgb")),
                f if f.ends_with("_command_template") => {
                    need(&mut m, &f.replace("_command_template", "_command_topic"), json!("t/c"))
                }
                f if f.ends_with("_value_template") && f != "state_value_template" => {
                    need(&mut m, &f.replace("_value_template", "_state_topic"), json!("t/s"))
                }
                _ => {}
            }
            m
        };
        let kinds: [(Kind, Value, Vec<&str>); 7] = [
            (Kind::Sensor, json!({"state_topic": "s"}), [COMMON, SENSOR].concat()),
            (Kind::BinarySensor, json!({"state_topic": "s"}), [COMMON, BINARY].concat()),
            (Kind::Switch, json!({"command_topic": "c"}), [COMMON, SWITCH].concat()),
            (Kind::Light, json!({"command_topic": "c", "schema": "json"}), [COMMON, JSON_LIGHT].concat()),
            (Kind::Light, json!({"command_topic": "c"}), [COMMON, &basic_light].concat()),
            (Kind::Number, json!({"command_topic": "c"}), [COMMON, NUMBER].concat()),
            (Kind::Select, json!({"command_topic": "c", "options": ["a"]}), [COMMON, SELECT].concat()),
        ];
        let all: std::collections::BTreeSet<&str> = kinds.iter().flat_map(|(_, _, f)| f.iter().copied()).collect();
        for (kind, base, accepted) in &kinds {
            let with = |field: &str| {
                let mut p = base.as_object().unwrap().clone();
                for (k, v) in sample(field) {
                    if k == "device_class" && *kind != Kind::Sensor {
                        continue;
                    }
                    p.insert(k, v);
                }
                if field == "device_class" {
                    match kind {
                        Kind::Sensor => p.insert(field.into(), json!("humidity")),
                        Kind::BinarySensor => p.insert(field.into(), json!("door")),
                        Kind::Switch => p.insert(field.into(), json!("outlet")),
                        Kind::Number => p.insert(field.into(), json!("power")),
                        // A select has no device classes; Marge refuses the field.
                        Kind::Light | Kind::Select => return None,
                    };
                }
                if field == "schema" && base.get("schema").is_none() {
                    p.insert(field.into(), json!("basic"));
                } else if field == "schema" {
                    p.insert(field.into(), json!("json"));
                }
                if *kind != Kind::Sensor && field == "unit_of_measurement" {
                    p.remove("device_class");
                }
                Some(Value::Object(p))
            };
            for field in accepted {
                let Some(p) = with(field) else { continue };
                assert!(Config::parse(*kind, &p).is_ok(), "{kind:?} should accept {field}: {p} -> {:?}",
                        Config::parse(*kind, &p).err());
            }
            for field in all.iter().filter(|f| !accepted.contains(f)) {
                let Some(p) = with(field) else { continue };
                assert!(Config::parse(*kind, &p).is_err(), "{kind:?} should refuse {field}: {p}");
            }
        }
    }

    /// Readings and calls as the oracle took them in `mqtt_number_select`.
    #[test]
    fn numbers_and_selects_as_on_the_oracle() {
        let t = Templates::default();
        let mut n = MqttEntity::new(Kind::Number, Config::parse(Kind::Number, &json!({
            "name": "Level", "state_topic": "n/1", "command_topic": "n/1/set", "min": -10, "max": 10, "step": 0.5,
        })).unwrap());
        for (payload, want) in [
            ("5", Some("5")), ("2.5", Some("2.5")), (" 7 ", Some("7.0")), ("-3", Some("-3.0")), ("11", None),
            ("abc", None), ("", None), ("None", Some("unknown")), ("nan", Some("nan")), ("\u{663}", Some("3")),
            ("\u{b2}", None), ("1e1", Some("10.0")), ("007", Some("7")), ("1_0", Some("10.0")), ("-10.5", None),
        ] {
            let before = n.state().to_string();
            let accepted = n.on_message("n/1", payload, &t, "k");
            assert_eq!(accepted.then(|| n.state()), want, "{payload:?} after {before}");
        }
        let set = |n: &mut MqttEntity, v: f64| {
            let params = Params { value: Some(v), ..Params::default() };
            n.command_with("set_value", &params, &t, "k", "number.level").unwrap().unwrap()
        };
        assert_eq!(set(&mut n, 4.0).messages, vec![("n/1/set".to_string(), "4".to_string())]);
        assert_eq!(set(&mut n, 2.5).messages, vec![("n/1/set".to_string(), "2.5".to_string())]);
        assert_eq!(set(&mut n, 20.0).refused.as_deref(), Some("Value 20.0 for number.level is outside valid range -10.0 - 10.0"));

        // The message writes the range as Python's str() of a float.
        let mut odd = MqttEntity::new(Kind::Number, Config::parse(Kind::Number, &json!({
            "name": "Odd", "command_topic": "c", "min": 0.30000000000000004, "max": 1})).unwrap());
        assert_eq!(set(&mut odd, 0.1).refused.as_deref(), Some("Value 0.1 for number.level is outside valid range 0.30000000000000004 - 1.0"));

        let reset = Config::parse(Kind::Number, &json!({"name": "R", "state_topic": "n", "command_topic": "c",
            "payload_reset": "RESET", "value_template": "{{ value_json.v }}"})).unwrap();
        let mut templates = Templates::default();
        templates.set("r", reset.value_template().unwrap()).unwrap();
        let mut r = MqttEntity::new(Kind::Number, reset);
        assert!(r.on_message("n", r#"{"v": 3}"#, &templates, "r"));
        assert_eq!(r.state(), "3");
        // The template fails on text that is not JSON; the payload passes through.
        assert!(r.on_message("n", "RESET", &templates, "r"));
        assert_eq!(r.state(), "unknown");
        assert!(!r.on_message("n", r#"{"v": "None"}"#, &templates, "r"));

        let cfg = Config::parse(Kind::Number, &json!({"unique_id": "u", "command_topic": "c", "device_class": "TEMPERATURE_DELTA"})).unwrap();
        assert_eq!((cfg.object_id(None).as_str(), cfg.fixed["device_class"].as_str()), ("temperature_delta", Some("temperature_delta")));

        let mut s = MqttEntity::new(Kind::Select, Config::parse(Kind::Select, &json!({
            "name": "Speed", "state_topic": "s", "command_topic": "s/set", "options": ["low", "medium", "high"],
        })).unwrap());
        for (payload, want) in [("medium", Some("medium")), ("MEDIUM", None), ("NONE", Some("unknown")), ("high", Some("high")), ("  ", None)] {
            assert_eq!(s.on_message("s", payload, &t, "k").then(|| s.state()), want, "{payload:?}");
        }
        let mut m = MqttEntity::new(Kind::Select, Config::parse(Kind::Select, &json!({
            "name": "Mode", "command_topic": "m/set", "options": ["a", "b", "c"],
        })).unwrap());
        for (service, cycle, want) in [
            ("select_next", None, "a"), ("select_next", None, "b"), ("select_last", None, "c"), ("select_next", None, "a"),
            ("select_previous", Some(false), "a"), ("select_first", None, "a"), ("select_previous", None, "c"),
        ] {
            let params = Params { cycle, ..Params::default() };
            let cmd = m.command_with(service, &params, &t, "k", "select.mode").unwrap().unwrap();
            assert_eq!((cmd.messages[0].1.as_str(), m.state()), (want, want), "{service}");
        }
        let mut fresh = MqttEntity::new(Kind::Select, Config::parse(Kind::Select, &json!({
            "name": "Mode", "command_topic": "m/set", "options": ["a", "b", "c"]})).unwrap());
        let cmd = fresh.command_with("select_previous", &Params::default(), &t, "k", "select.mode").unwrap().unwrap();
        assert_eq!(cmd.messages[0].1, "c", "previous with no option is the last");
        let bogus = Params { option: Some("bogus".into()), ..Params::default() };
        let cmd = s.command_with("select_option", &bogus, &t, "k", "select.speed").unwrap().unwrap();
        assert_eq!(cmd.refused.as_deref(), Some("Option bogus is not valid for entity select.speed, valid options are: low, medium, high"));
        // An option the select no longer offers shows as unknown.
        let narrower = Config::parse(Kind::Select, &json!({"name": "Speed", "state_topic": "s", "command_topic": "s/set", "options": ["low"]})).unwrap();
        s.reconfigure(narrower);
        assert_eq!(s.state(), "unknown");
    }

    /// Zigbee2MQTT's own discovery payloads for real device definitions:
    /// how many of those for implemented domains Marge accepts, and why it
    /// refuses the rest. The count may only go up.
    #[test]
    fn zigbee2mqtt_corpus() {
        let corpus: Value = serde_json::from_str(include_str!("../../tests/data/z2m_discovery.json")).unwrap();
        let (mut accepted, mut total) = (0, 0);
        let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
        for item in corpus["discovery"].as_array().unwrap() {
            let topic = item["topic"].as_str().unwrap();
            let Some(kind) = Kind::from_component(topic.split('/').nth(1).unwrap()) else { continue };
            total += 1;
            match Config::parse(kind, &item["payload"]) {
                Ok(_) => accepted += 1,
                Err(e) => *reasons.entry(e.split(':').next().unwrap().to_string()).or_default() += 1,
            }
        }
        let mut by_count: Vec<_> = reasons.into_iter().collect();
        by_count.sort_by_key(|r| std::cmp::Reverse(r.1));
        eprintln!("zigbee2mqtt corpus: {accepted} of {total} accepted");
        for (why, n) in &by_count {
            eprintln!("  {n:4}  {why}");
        }
        assert!(accepted >= Z2M_ACCEPTED, "{accepted} accepted; at least {Z2M_ACCEPTED} were before");
    }

    /// Zigbee2MQTT payloads accepted when the corpus was last measured.
    const Z2M_ACCEPTED: usize = 521;

    /// Mireds win over kelvin when both are given; the kelvin fields are
    /// still accepted, as they were before the fields were read one by one.
    #[test]
    fn mireds_and_kelvin_together() {
        let range = json!({"min_mireds": 200, "max_mireds": 400, "min_kelvin": 1000, "max_kelvin": 9000});
        for (schema, extra) in [("json", json!({"supported_color_modes": ["color_temp"]})),
                                ("basic", json!({"color_temp_command_topic": "t"}))] {
            let mut cfg = json!({"command_topic": "c", "schema": schema});
            cfg.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
            cfg.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let c = parse(Kind::Light, cfg).unwrap();
            let light = c.light().unwrap();
            assert_eq!((light.min_kelvin, light.max_kelvin), (2500, 5000), "{schema}");
        }
    }

    #[test]
    fn abbreviations_and_base_topic() {
        let c = parse(Kind::Switch, json!({
            "~": "base/plug", "name": "P", "uniq_id": "u", "stat_t": "~", "cmd_t": "~/set", "json_attr_t": "attrs/~",
            "pl_on": 1, "pl_off": false, "stat_on": "yes", "ret": true, "opt": true, "avty_mode": "all",
            "avty": [{"t": "~/availability", "pl_avail": "up"}, {"t": "bridge", "val_tpl": "{{ value_json.state }}"}],
            "dev": {"ids": "d", "name": "Dev", "mf": "Acme", "mdl": "T", "sw": "1"},
            "o": {"name": "x"}, "ent_cat": "config", "en": false, "ic": "mdi:plug", "def_ent_id": "switch.p",
        })).unwrap();
        assert_eq!(c.state_topic.as_deref(), Some("base/plug"));
        assert_eq!(c.json_attributes_topic.as_deref(), Some("attrs/base/plug"));
        let Domain::Switch(sw) = &c.domain else { panic!("not a switch") };
        assert_eq!(sw.commands.topic, "base/plug/set");
        assert_eq!((sw.payload_on.as_str(), sw.payload_off.as_str(), sw.state.on.as_str(), sw.state.off.as_str()),
                   ("1", "False", "yes", "False"));
        assert!(sw.commands.retain && sw.commands.optimistic && !c.enabled_by_default);
        assert_eq!(c.availability_mode, AvailabilityMode::All);
        assert_eq!(c.availability, vec![
            AvailabilityTopic { topic: "base/plug/availability".into(), available: "up".into(),
                                not_available: "offline".into(), template: None },
            AvailabilityTopic { topic: "bridge".into(), available: "online".into(), not_available: "offline".into(),
                                template: Some("{{ value_json.state }}".into()) },
        ]);
        assert_eq!(c.device, Some(Device { id: "d".into(), name: "Dev".into() }));
        assert_eq!(c.topics(), ["base/plug", "base/plug/availability", "bridge", "attrs/base/plug"]);
        assert_eq!(c.templates().len(), 1);
        assert_eq!(c.fixed["icon"], json!("mdi:plug"));
    }

    /// The brightness sent to the device and shown for it, on two scales, at
    /// the values where rounding decides. Every row is from the oracle,
    /// which was swept over every value of both scales.
    #[test]
    fn brightness_scale_rounding() {
        let light = |scale: u32| MqttEntity::new(Kind::Light, parse(Kind::Light, json!({
            "name": "L", "schema": "json", "command_topic": "l/set", "state_topic": "l", "brightness_scale": scale,
            "supported_color_modes": ["brightness"]})).unwrap());
        let t = Templates::default();
        for (scale, device, shown) in [(254, 254.0, 255), (254, 253.0, 254), (254, 127.0, 128), (254, 1.0, 1),
                                       (254, 300.0, 255), (254, 2.5, 3), (254, 0.4, 1), (254, -1.0, 1),
                                       (100, 1.0, 3), (100, 10.0, 26), (100, 30.0, 76), (100, 50.0, 128),
                                       (100, 70.0, 178), (100, 90.0, 230), (100, 97.0, 247), (100, 0.6, 2)] {
            let mut e = light(scale);
            e.on_message("l", &json!({"state": "ON", "brightness": device}).to_string(), &t, "k");
            assert_eq!(e.attributes()["brightness"], json!(shown), "scale {scale}, device {device}");
        }
        for (scale, asked, sent) in [(254, 255, Some(254)), (254, 254, Some(253)), (254, 128, Some(127)), (254, 1, Some(1)),
                                     (254, 0, None), (100, 1, Some(1)), (100, 3, Some(1)), (100, 4, Some(2)),
                                     (100, 128, Some(50)), (100, 253, Some(99)), (100, 254, Some(100)), (100, 0, None)] {
            let mut e = light(scale);
            let mut data = Map::new();
            data.insert("brightness".into(), json!(asked));
            let params = crate::light::parse_turn_on(&data).unwrap();
            let msg: Value = serde_json::from_str(&e.command("turn_on", &params).unwrap().unwrap().messages[0].1).unwrap();
            match sent {
                Some(b) => assert_eq!(msg, json!({"state": "ON", "brightness": b}), "scale {scale}, asked {asked}"),
                None => assert_eq!(msg, json!({"state": "OFF"}), "scale {scale}, asked {asked}"),
            }
        }
        let mut e = light(254);
        e.on_message("l", r#"{"state": "ON", "brightness": 10}"#, &t, "k");
        e.on_message("l", r#"{"state": "ON", "brightness": 0}"#, &t, "k");
        assert_eq!(e.attributes()["brightness"], json!(10), "zero is ignored, not shown");
    }

    #[test]
    fn empty_and_none_readings() {
        let t = Templates::default();
        let mut text = sensor(json!({"name": "S", "state_topic": "s"}));
        assert!(text.on_message("s", "", &t, "k"));
        assert_eq!(text.state(), "");
        assert!(text.on_message("s", "None", &t, "k"));
        assert_eq!(text.state(), "unknown");
        assert!(text.on_message("s", "none", &t, "k"));
        assert_eq!(text.state(), "none");
        let mut number = sensor(json!({"name": "S", "state_topic": "s", "unit_of_measurement": "W"}));
        assert!(number.on_message("s", "5", &t, "k"));
        assert!(!number.on_message("s", "", &t, "k"), "an empty reading is no reading");
        assert!(number.writable() && number.state() == "5");
        assert!(number.on_message("s", "None", &t, "k"));
        assert_eq!(number.state(), "unknown");
    }

    #[test]
    fn python_rounding() {
        for (x, want) in [(127.5, 128.0), (2.5, 2.0), (3.5, 4.0), (0.5, 0.0), (1.4, 1.0), (1.6, 2.0)] {
            assert_eq!(py_round_f(x), want, "{x}");
        }
    }

    #[test]
    fn unimplemented_lights_are_rejected_not_guessed() {
        let basic = json!({"name": "L", "command_topic": "l/set"});
        assert!(Config::parse(Kind::Light, &basic).is_ok());
        for cfg in [
            json!({"name": "L", "schema": "template", "command_topic": "l/set"}),
            // A JSON-schema key on a basic light: the oracle drops it silently.
            json!({"name": "L", "command_topic": "l/set", "brightness": true}),
            json!({"name": "L", "command_topic": "l/set", "brightness_command_topic": "b",
                   "brightness_command_template": "{{ this.state }}"}),
            json!({"name": "L", "command_topic": "l/set", "state_topic": "s",
                   "state_value_template": "{{ 'ON' if entity_id else 'OFF' }}"}),
            json!({"name": "L", "command_topic": "l/+"}),
            json!({"name": "L", "command_topic": "l/set", "on_command_type": "sometimes"}),
            json!({"name": "L", "command_topic": "l/set", "white_command_topic": "w"}),
        ] {
            assert!(Config::parse(Kind::Light, &cfg).is_err(), "{cfg}");
        }
    }

    fn basic_light(cfg: Value) -> (MqttEntity, Templates) {
        let config = Config::parse(Kind::Light, &cfg).unwrap();
        let mut t = Templates::default();
        for (suffix, source) in config.templates() {
            t.set(&format!("k{suffix}"), source).unwrap();
        }
        (MqttEntity::new(Kind::Light, config), t)
    }

    /// Each case was seen on the oracle (the mqtt_light_basic scenario).
    #[test]
    fn basic_lights_read_their_topics_as_the_oracle_does() {
        let (mut e, t) = basic_light(json!({"name": "D", "command_topic": "d/set", "state_topic": "d",
            "brightness_state_topic": "d/b", "brightness_command_topic": "d/b/set", "brightness_scale": 100,
            "payload_on": "1", "payload_off": "0"}));
        assert!(e.on_message("d", "1", &t, "k"));
        for (payload, shown, changed) in [("50", 128, true), ("0", 128, false), ("", 128, false), ("150", 255, true),
                                          ("12.5", 32, true), ("abc", 32, false)] {
            assert_eq!(e.on_message("d/b", payload, &t, "k"), changed, "{payload}");
            assert_eq!(e.attributes()["brightness"], json!(shown), "{payload}");
        }
        assert!(!e.on_message("d", "ON", &t, "k"), "only the configured payloads count");
        assert!(e.on_message("d", "None", &t, "k"));
        assert_eq!(e.state(), "unknown");

        // Without a brightness topic, a colour carries the brightness.
        let (mut e, t) = basic_light(json!({"name": "R", "command_topic": "r/set", "state_topic": "r",
            "rgb_state_topic": "r/rgb", "rgb_command_topic": "r/rgb/set"}));
        e.on_message("r", "ON", &t, "k");
        assert!(e.on_message("r/rgb", "100,50,0", &t, "k"));
        assert_eq!(e.attributes()["brightness"], json!(100));
        assert_eq!(e.attributes()["rgb_color"], json!([255, 128, 0]));
        let cmd = e.command("turn_on", &crate::light::parse_turn_on(&json!({"brightness": 128}).as_object().unwrap().clone()).unwrap())
            .unwrap().unwrap();
        assert_eq!(cmd.messages, vec![("r/rgb/set".into(), "128,64,0".into()), ("r/set".into(), "ON".into())]);

        // A handler that fails keeps what it changed but writes nothing: a
        // zero-mired reading has already switched the mode to colour
        // temperature, which the next write shows.
        let (mut e, t) = basic_light(json!({"name": "M", "command_topic": "m/set", "state_topic": "m",
            "hs_state_topic": "m/hs", "hs_command_topic": "m/hs/set", "color_temp_state_topic": "m/ct",
            "color_temp_command_topic": "m/ct/set"}));
        e.on_message("m", "ON", &t, "k");
        e.on_message("m/hs", "30,50", &t, "k");
        assert!(!e.on_message("m/ct", "0", &t, "k"));
        assert_eq!(e.attributes()["color_mode"], json!("color_temp"));
    }

    /// A command template that fails stops the call where it fails: what
    /// went before is sent, the state is not written, and the call fails.
    /// The oracle does the same (seen with `{{ value / 0 }}`, which MiniJinja
    /// does not fail on; an unknown function fails on both).
    #[test]
    fn a_failing_command_template_fails_the_call_part_way() {
        let (mut e, t) = basic_light(json!({"name": "B", "command_topic": "b/set", "on_command_type": "first",
            "brightness_command_topic": "b/bri", "brightness_command_template": "{{ value.no.such.attribute }}"}));
        let p = crate::light::parse_turn_on(&json!({"brightness": 10}).as_object().unwrap().clone()).unwrap();
        let cmd = e.command_with("turn_on", &p, &t, "k", "light.b").unwrap().unwrap();
        assert_eq!(cmd.messages, vec![("b/set".into(), "ON".into())]);
        assert!(cmd.error.is_some());
        assert!(!cmd.write_state);
        let p = crate::light::parse_turn_on(&Map::new()).unwrap();
        let cmd = e.command_with("turn_on", &p, &t, "k", "light.b").unwrap().unwrap();
        assert!(cmd.error.is_none() && cmd.write_state);
    }

    /// Everything on one topic, read through templates, as Tasmota sends it.
    #[test]
    fn one_topic_feeds_every_attribute_that_listens_on_it() {
        let (mut e, t) = basic_light(json!({"name": "T", "command_topic": "c", "state_topic": "s",
            "state_value_template": "{{ value_json.POWER }}", "brightness_state_topic": "s",
            "brightness_value_template": "{{ value_json.Dimmer }}", "brightness_command_topic": "c/d",
            "brightness_scale": 100, "rgb_state_topic": "s", "rgb_value_template": "{{ value_json.Color | join(',') }}",
            "rgb_command_topic": "c/rgb", "rgb_command_template": "{{ red }} {{ green }} {{ blue }} {{ entity_id }}",
            "on_command_type": "brightness"}));
        assert!(e.on_message("s", r#"{"POWER": "ON", "Dimmer": 40, "Color": [255, 128, 0]}"#, &t, "k"));
        assert_eq!(e.attributes()["brightness"], json!(102));
        assert_eq!(e.attributes()["rgb_color"], json!([255, 128, 0]));
        assert!(!e.on_message("s", r#"{"POWER": "ON", "Dimmer": 40, "Color": [255, 128, 0]}"#, &t, "k"));
        assert!(!e.on_message("s", "offline", &t, "k"));
        let p = crate::light::parse_turn_on(&json!({"rgb_color": [10, 20, 30]}).as_object().unwrap().clone()).unwrap();
        let cmd = e.command_with("turn_on", &p, &t, "k", "light.t").unwrap().unwrap();
        assert_eq!(cmd.messages, vec![("c/rgb".into(), "10 20 30 light.t".into()), ("c/d".into(), "40".into())]);
    }

    proptest! {
        /// Whatever a basic light's topics carry, in whatever order, it never
        /// panics, is on, off or unknown, and a state it accepts is one the
        /// oracle could show.
        #[test]
        fn basic_lights_take_any_message(msgs in proptest::collection::vec(
            (proptest::sample::select(vec!["s", "b", "rgb", "rgbw", "hs", "xy", "ct", "fx", "mode"]),
             "ON|OFF|None|[0-9]{1,3}(,[0-9]{1,3}){0,5}|-?[0-9]{1,3}\\.[0-9]|hs|xy|rgb|onoff|brightness|unknown|white|off|nan|inf|"),
            1..40)) {
            let (mut e, t) = basic_light(json!({"name": "L", "command_topic": "c", "state_topic": "s",
                "brightness_state_topic": "b", "brightness_command_topic": "bc", "rgb_state_topic": "rgb",
                "rgb_command_topic": "rgbc", "rgbw_state_topic": "rgbw", "rgbw_command_topic": "rgbwc",
                "hs_state_topic": "hs", "hs_command_topic": "hsc", "xy_state_topic": "xy", "xy_command_topic": "xyc",
                "color_temp_state_topic": "ct", "color_temp_command_topic": "ctc", "effect_state_topic": "fx",
                "effect_command_topic": "fxc", "effect_list": ["a"], "color_mode_state_topic": "mode"}));
            for (topic, payload) in msgs {
                let accepted = e.on_message(topic, &payload, &t, "k");
                prop_assert!(["on", "off", "unknown"].contains(&e.state()));
                if accepted {
                    prop_assert!(e.writable());
                    let a = e.attributes();
                    if let Some(b) = a.get("brightness").and_then(Value::as_i64) {
                        prop_assert!(b <= 255, "{}", b);
                    }
                }
            }
        }

        /// Whatever is asked of a basic light, messages go only to its own
        /// command topics, and the on payload goes first, last or not at all
        /// as its on_command_type says.
        #[test]
        fn basic_commands_go_where_configured(on_type in proptest::sample::select(vec!["first", "last", "brightness"]),
                                              calls in proptest::collection::vec((
                                                  proptest::sample::select(vec!["turn_on", "turn_off", "toggle"]),
                                                  proptest::sample::select(vec![
                                                      json!({}), json!({"brightness": 10}), json!({"hs_color": [1, 2]}),
                                                      json!({"rgb_color": [1, 2, 3]}), json!({"color_temp_kelvin": 3000}),
                                                      json!({"effect": "a"}), json!({"white": 100}), json!({"xy_color": [0.1, 0.2]}),
                                                      json!({"brightness": 0})])), 1..20)) {
            let (mut e, t) = basic_light(json!({"name": "L", "command_topic": "c", "on_command_type": on_type,
                "brightness_command_topic": "bc", "rgb_command_topic": "rgbc", "hs_command_topic": "hsc",
                "color_temp_command_topic": "ctc", "effect_command_topic": "fxc", "effect_list": ["a"],
                "white_command_topic": "wc", "xy_command_topic": "xyc"}));
            for (service, data) in calls {
                let p = crate::light::parse_turn_on(data.as_object().unwrap()).unwrap();
                let was_on = e.state() == "on";
                let Ok(Some(cmd)) = e.command_with(service, &p, &t, "k", "light.l") else { continue };
                prop_assert!(cmd.error.is_none());
                for (topic, _) in &cmd.messages {
                    prop_assert!(["c", "bc", "rgbc", "hsc", "ctc", "fxc", "wc", "xyc"].contains(&topic.as_str()), "{}", topic);
                }
                let on = cmd.messages.iter().position(|m| m == &("c".to_string(), "ON".to_string()));
                let off = service == "turn_off" || (service == "toggle" && was_on) || data == json!({"brightness": 0});
                if off {
                    prop_assert_eq!(&cmd.messages, &vec![("c".to_string(), "OFF".to_string())]);
                } else {
                    match on_type {
                        "first" => prop_assert_eq!(on, Some(0)),
                        "last" => prop_assert_eq!(on, Some(cmd.messages.len() - 1)),
                        _ => prop_assert_eq!(on, None),
                    }
                }
                prop_assert_eq!(e.state(), if off { "off" } else { "on" }, "optimistic, so it follows the call");
            }
        }

        /// Whatever arrives, a binary sensor is only ever in one of four
        /// states, rejected messages change nothing, and it is `unavailable`
        /// exactly when the last availability message said offline.
        #[test]
        fn binary_sensor_state_space(msgs in proptest::collection::vec(
            (any::<bool>(), prop_oneof!["ON", "OFF", "online", "offline", "\\PC{0,6}"]), 0..40)) {
            let t = Templates::default();
            let mut e = binary();
            let mut online = false;
            for (to_state, payload) in msgs {
                let before = e.state().to_string();
                let topic = if to_state { "door" } else { "door/avail" };
                let accepted = e.on_message(topic, &payload, &t, "k");
                if !to_state && payload == "online" { online = true; }
                if !to_state && payload == "offline" { online = false; }
                prop_assert!(["on", "off", "unknown", "unavailable"].contains(&e.state()));
                prop_assert_eq!(e.state() == "unavailable", !online);
                if !accepted { prop_assert_eq!(e.state(), before); }
            }
        }

        /// The timestamp parser never panics, and anything it accepts with
        /// an offset is a real instant.
        #[test]
        fn timestamp_parser_is_total(text in "[0-9T:Z+. -]{0,30}|\\PC{0,20}") {
            if let Some((local, Some(offset))) = parse_timestamp(&text) {
                prop_assert!(local.and_local_timezone(offset).single().is_some());
            }
        }

        /// A numeric sensor's state is always a number the parser accepts,
        /// whatever text the device sends; without conversion it is the
        /// device's own text, unchanged.
        #[test]
        fn numeric_sensor_only_shows_numbers(convert in any::<bool>(),
                                             readings in proptest::collection::vec(
                                                 prop_oneof!["-?[0-9]{1,4}(\\.[0-9]{0,3})?", "\\PC{0,5}", "[0-9e._+-]{0,6}"], 0..30)) {
            let t = Templates::default();
            let unit = if convert { "°F" } else { "°C" };
            let mut e = sensor(json!({"name": "S", "state_topic": "s", "device_class": "temperature",
                                      "unit_of_measurement": unit}));
            for r in readings {
                let before = e.state().to_string();
                let accepted = e.on_message("s", &r, &t, "k");
                if accepted {
                    prop_assert!(py_float(e.state()).is_some_and(f64::is_finite), "{:?} -> {:?}", r, e.state());
                    if !convert { prop_assert_eq!(e.state(), r.as_str()); }
                } else {
                    prop_assert_eq!(e.state(), before);
                }
            }
        }

        /// A light that reports its own state never changes state because of
        /// a command; an optimistic one always ends where the command says.
        /// Either way the command sent to the device is valid JSON with the
        /// requested state, asking for zero brightness means off, and the
        /// brightness sent stays within the device's scale and above zero.
        #[test]
        fn light_commands(optimistic in any::<bool>(), scale in 1..1000u32,
                          calls in proptest::collection::vec(
                              (prop_oneof!["turn_on", "turn_off", "toggle"], proptest::option::of(0.0..=100.0f64)),
                              1..30)) {
            let mut cfg = json!({"name": "L", "schema": "json", "command_topic": "l/set", "brightness_scale": scale,
                                 "supported_color_modes": ["brightness"]});
            if !optimistic {
                cfg["state_topic"] = json!("l");
            }
            let mut e = MqttEntity::new(Kind::Light, Config::parse(Kind::Light, &cfg).unwrap());
            for (service, pct) in calls {
                let before = e.state().to_string();
                let was_on = before == "on";
                let mut data = Map::new();
                if let Some(p) = pct { data.insert("brightness_pct".into(), json!(p)); }
                let params = crate::light::parse_turn_on(&data).unwrap();
                let cmd = e.command(&service, &params).unwrap().unwrap();
                let msg: Value = serde_json::from_str(&cmd.messages[0].1).unwrap();
                let zero = pct.is_some_and(|p| py_round_f(255.0 * p / 100.0) == 0.0);
                // Toggle is turn_off when on and turn_on when off, zero rule included.
                let want_on = match service.as_str() { "turn_on" => !zero, "turn_off" => false, _ => !was_on && !zero };
                prop_assert_eq!(&msg["state"], &json!(if want_on { "ON" } else { "OFF" }));
                let sends_brightness = want_on && pct.is_some();
                match msg.get("brightness") {
                    Some(b) => prop_assert!(sends_brightness && b.as_u64().is_some_and(|b| (1..=scale as u64).contains(&b)), "{}", b),
                    None => prop_assert!(!sends_brightness),
                }
                prop_assert_eq!(cmd.write_state, optimistic);
                if optimistic {
                    prop_assert_eq!(e.state(), if want_on { "on" } else { "off" });
                } else {
                    prop_assert_eq!(e.state(), before);
                }
            }
        }

        /// Whatever brightness a device reports, on whatever scale, the
        /// light shows nothing or a whole number from 1 to 255; full scale
        /// is 255; and a brighter report never shows as dimmer.
        #[test]
        fn reported_brightness_stays_in_range(scale in 1..1000u32, a in -10.0..2000.0f64, b in -10.0..2000.0f64) {
            let shown = |x: f64| {
                let mut e = MqttEntity::new(Kind::Light, Config::parse(Kind::Light, &json!({
                    "name": "L", "schema": "json", "command_topic": "l/set", "state_topic": "l",
                    "brightness_scale": scale, "supported_color_modes": ["brightness"]})).unwrap());
                e.on_message("l", &json!({"state": "ON", "brightness": x}).to_string(), &Templates::default(), "k");
                e.attributes()["brightness"].as_u64()
            };
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            for x in [lo, hi] {
                prop_assert!(shown(x).is_none_or(|v| (1..=255).contains(&v)));
                prop_assert_eq!(shown(x).is_none(), x == 0.0);
            }
            prop_assert_eq!(shown(scale as f64), Some(255));
            if lo > 0.0 { prop_assert!(shown(lo) <= shown(hi)); }
        }

        /// Availability follows the rule for its mode, whatever order the
        /// topics speak in and whatever else they say.
        #[test]
        fn availability_modes(mode in prop_oneof!["all", "any", "latest"],
                              msgs in proptest::collection::vec((0..3usize, prop_oneof!["online", "offline", "\\PC{0,4}"]), 0..40)) {
            let t = Templates::default();
            let mut e = MqttEntity::new(Kind::Sensor, Config::parse(Kind::Sensor, &json!({
                "name": "S", "state_topic": "s", "availability_mode": mode,
                "availability": [{"topic": "a/0"}, {"topic": "a/1"}, {"topic": "a/2"}]})).unwrap());
            let mut said = [false; 3];
            let mut last = false;
            prop_assert!(!e.available());
            for (i, payload) in msgs {
                let before = e.available();
                let accepted = e.on_message(&format!("a/{i}"), &payload, &t, "k");
                match payload.as_str() {
                    "online" => { said[i] = true; last = true; }
                    "offline" => { said[i] = false; last = false; }
                    _ => prop_assert!(!accepted),
                }
                let want = match mode.as_str() {
                    "all" => said.iter().all(|s| *s),
                    "any" => said.iter().any(|s| *s),
                    _ => last,
                };
                prop_assert_eq!(e.available(), want);
                if !accepted { prop_assert_eq!(e.available(), before); }
                prop_assert_eq!(e.state() == "unavailable", !want);
            }
        }

        /// A device cannot use its JSON attributes to change what the
        /// configuration fixes, and what it sends disappears while it is
        /// unavailable and returns with it.
        #[test]
        fn device_attributes_never_override_fixed_ones(
            sent in proptest::collection::btree_map(
                prop_oneof![proptest::sample::select(RESERVED_ATTRIBUTES).prop_map(str::to_string),
                            proptest::sample::select(Kind::Sensor.reserved_attributes()).prop_map(str::to_string),
                            "[a-z_]{1,12}"],
                prop_oneof![Just(json!("X")), Just(json!(1)), Just(json!(null)), Just(json!([1, {"a": 2}]))], 0..12)) {
            let t = Templates::default();
            let mut e = sensor(json!({"name": "S", "state_topic": "s", "device_class": "temperature", "icon": "mdi:x",
                                      "unit_of_measurement": "°C", "state_class": "measurement",
                                      "availability_topic": "a", "json_attributes_topic": "j"}));
            e.on_message("a", "online", &t, "k");
            let bare = e.attributes();
            e.on_message("j", &serde_json::to_string(&sent).unwrap(), &t, "k");
            let with = e.attributes();
            for (k, v) in &bare { prop_assert_eq!(with.get(k), Some(v), "{}", k); }
            for (k, v) in &sent {
                if !bare.contains_key(k) && !RESERVED_ATTRIBUTES.contains(&k.as_str()) && k != "last_reset" {
                    prop_assert_eq!(with.get(k), Some(v), "{}", k);
                }
            }
            prop_assert!(with.keys().all(|k| bare.contains_key(k) || sent.contains_key(k)));
            e.on_message("a", "offline", &t, "k");
            prop_assert_eq!(e.attributes(), bare);
            e.on_message("a", "online", &t, "k");
            prop_assert_eq!(e.attributes(), with);
        }

        /// No discovery payload, however malformed, makes the parser panic;
        /// and one it accepts always yields a usable entity id and name.
        #[test]
        fn parser_is_total(kind in proptest::sample::select(vec![Kind::Sensor, Kind::BinarySensor, Kind::Switch, Kind::Light]),
                           fields in proptest::collection::btree_map(
                               proptest::sample::select(vec!["name", "uniq_id", "unique_id", "stat_t", "state_topic", "cmd_t",
                                   "dev", "device", "dev_cla", "avty", "avty_t", "availability_mode", "~", "schema", "sup_clrm",
                                   "brightness", "bri_scl", "en", "ic", "def_ent_id", "ops", "json_attr_t", "json_attr_tpl",
                                   "pl_on", "ent_cat", "unit_of_meas", "bogus"]),
                               prop_oneof![Just(json!(null)), Just(json!(true)), Just(json!(0)), Just(json!(2.5)), Just(json!("")),
                                   Just(json!("x")), Just(json!("~/t")), Just(json!("json")), Just(json!("temperature")),
                                   Just(json!("sensor.x_1")), Just(json!("Kitchen Lamp")), Just(json!("Küche")), Just(json!("mdi:x")),
                                   Just(json!(["brightness"])), Just(json!([{"t": "~/a"}])), Just(json!([1])), Just(json!({})),
                                   Just(json!({"ids": ["d"], "name": "Dev"})), Just(json!({"ids": "d"}))], 0..10)) {
            let payload = Value::Object(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
            if let Ok(config) = Config::parse(kind, &payload) {
                let device = config.device.as_ref().map(|d| d.name.as_str());
                prop_assert!(!config.friendly_name(device).is_empty());
                let entity_id = format!("{}.{}", kind.domain(), config.object_id(device));
                prop_assert!(crate::valid_entity_id(&entity_id), "{}", entity_id);
                prop_assert!(config.device.is_none() || config.unique_id.is_some());
            }
        }
    }
}

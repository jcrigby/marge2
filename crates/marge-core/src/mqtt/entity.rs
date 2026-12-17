use std::borrow::Cow;

use serde_json::{Map, Value, json};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Utc};

use super::names::{BINARY_SENSOR_CLASSES, SENSOR_CLASSES, SWITCH_CLASSES};
use super::{slugify, topic_matches};
use crate::number::{py_float, py_format_15, py_repr_float};
use crate::template::Templates;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Sensor,
    BinarySensor,
    Switch,
    Light,
}

/// Discovery fields every kind of entity understands.
const COMMON_FIELDS: &[&str] = &[
    "name", "unique_id", "object_id", "default_entity_id", "device", "device_class", "enabled_by_default",
    "entity_category", "icon", "origin", "availability", "availability_mode", "availability_topic",
    "availability_template", "payload_available", "payload_not_available", "json_attributes_topic",
    "json_attributes_template", "qos", "state_topic",
];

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
            _ => None,
        }
    }

    pub fn domain(self) -> &'static str {
        match self {
            Kind::Sensor => "sensor",
            Kind::BinarySensor => "binary_sensor",
            Kind::Switch => "switch",
            Kind::Light => "light",
        }
    }

    /// Discovery fields only this kind understands.
    fn fields(self) -> &'static [&'static str] {
        match self {
            Kind::Sensor => &["value_template", "unit_of_measurement", "state_class", "options"],
            Kind::BinarySensor => &["value_template", "payload_on", "payload_off"],
            Kind::Switch => &[
                "value_template", "command_topic", "payload_on", "payload_off", "state_on", "state_off", "optimistic",
                "retain",
            ],
            Kind::Light => &[
                "command_topic", "schema", "supported_color_modes", "brightness", "brightness_scale", "optimistic",
                "retain",
            ],
        }
    }

    /// The device classes this kind accepts, each with the name it lends.
    fn classes(self) -> &'static [(&'static str, Option<&'static str>)] {
        match self {
            Kind::Sensor => SENSOR_CLASSES,
            Kind::BinarySensor => BINARY_SENSOR_CLASSES,
            Kind::Switch => SWITCH_CLASSES,
            Kind::Light => &[],
        }
    }

    /// The name of an entity that has neither a name nor a naming device class.
    fn default_name(self) -> &'static str {
        match self {
            Kind::Sensor => "MQTT Sensor",
            Kind::BinarySensor => "MQTT Binary sensor",
            Kind::Switch => "MQTT Switch",
            Kind::Light => "MQTT JSON Light",
        }
    }

    /// JSON attributes a device may not set on this kind, beyond the common ones.
    fn reserved_attributes(self) -> &'static [&'static str] {
        match self {
            Kind::Sensor => &["last_reset", "state_class"],
            Kind::BinarySensor | Kind::Switch => &[],
            Kind::Light => &[
                "brightness", "color_mode", "color_temp_kelvin", "effect", "effect_list", "hs_color",
                "max_color_temp_kelvin", "min_color_temp_kelvin", "rgb_color", "rgbw_color", "rgbww_color",
                "supported_color_modes", "xy_color",
            ],
        }
    }

    fn takes_commands(self) -> bool {
        matches!(self, Kind::Switch | Kind::Light)
    }
}

/// Light features every JSON-schema light reports: flash (8) and transition (32).
const JSON_LIGHT_FEATURES: u64 = 40;

/// How a reading in the device's unit becomes the metric unit shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Conversion {
    FahrenheitToCelsius,
    Scale(f64),
}

impl Conversion {
    fn apply(self, x: f64) -> f64 {
        match self {
            Conversion::FahrenheitToCelsius => (x - 32.0) / 1.8,
            Conversion::Scale(k) => x * k,
        }
    }
}

/// Unit handling for the device classes whose unit depends on the unit
/// system. Every row was observed on the oracle; a combination that is not
/// listed is refused, because guessing would silently show wrong numbers.
/// Returns the unit to display and the conversion, if any.
fn unit_rule(device_class: &str, unit: Option<&str>) -> Result<Option<(&'static str, Conversion)>, String> {
    const UNIT_SYSTEM_CLASSES: [&str; 14] = [
        "temperature", "distance", "pressure", "speed", "wind_speed", "weight", "volume", "volume_storage",
        "volume_flow_rate", "gas", "water", "precipitation", "precipitation_intensity", "area",
    ];
    match (device_class, unit) {
        ("temperature", Some("°F")) => Ok(Some(("°C", Conversion::FahrenheitToCelsius))),
        ("distance", Some("mi")) => Ok(Some(("km", Conversion::Scale(1.609344)))),
        ("pressure", Some("psi")) => Ok(Some(("kPa", Conversion::Scale(6.894757)))),
        ("temperature", None | Some("°C" | "K")) | ("distance", Some("km" | "m")) | ("pressure", Some("hPa" | "kPa")) => {
            Ok(None)
        }
        (class, unit) if UNIT_SYSTEM_CLASSES.contains(&class) => Err(format!(
            "device_class {class} with unit {} has not been verified against the oracle",
            unit.unwrap_or("(none)")
        )),
        _ => Ok(None),
    }
}

/// What a sensor's readings must look like.
#[derive(Clone, Debug, PartialEq)]
pub enum Reading {
    /// Anything; shown as sent.
    Text,
    /// A finite number, optionally converted to the metric unit.
    Number(Option<Conversion>),
    /// One of a fixed set of words.
    Enum(Vec<String>),
    /// A date and time with a UTC offset; shown in UTC to the second.
    Timestamp,
}

/// A timestamp reading: `YYYY-MM-DD`, then optionally `T` or a space and
/// `HH:MM[:SS[.fraction]]`, then optionally `Z` or `+HH[:MM]`. Returns the
/// local date-time and the offset, if one was given.
fn parse_timestamp(text: &str) -> Option<(NaiveDateTime, Option<FixedOffset>)> {
    let date = NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()?;
    let rest = &text[10..];
    if rest.is_empty() {
        return Some((date.and_time(NaiveTime::MIN), None));
    }
    let rest = rest.strip_prefix(['T', ' '])?;
    let zone_at = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(zone_at);
    let time = ["%H:%M:%S%.f", "%H:%M"].iter().find_map(|f| NaiveTime::parse_from_str(clock, f).ok())?;
    let offset = match zone {
        "" => None,
        "Z" => Some(FixedOffset::east_opt(0)?),
        z => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let digits = z[1..].replace(':', "");
            if !(digits.len() == 2 || digits.len() == 4) || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let hours: i32 = digits[..2].parse().ok()?;
            let minutes: i32 = digits.get(2..4).filter(|m| !m.is_empty()).map_or(Some(0), |m| m.parse().ok())?;
            Some(FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))?)
        }
    };
    Some((date.and_time(time), offset))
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

/// Text fields accept any scalar; it reads the way Python would print it.
fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) if n.is_f64() => n.as_f64().map(py_repr_float),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

struct Fields<'a>(&'a Map<String, Value>);

impl Fields<'_> {
    fn text(&self, key: &str) -> Result<Option<String>, String> {
        match self.0.get(key) {
            None => Ok(None),
            Some(v) => scalar_text(v).map(Some).ok_or_else(|| format!("{key} is not text")),
        }
    }

    fn flag(&self, key: &str, default: bool) -> Result<bool, String> {
        match self.0.get(key) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("{key} is not true or false")),
        }
    }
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

/// A validated discovery payload.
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
    pub command_topic: Option<String>,
    pub value_template: Option<String>,
    pub availability: Vec<AvailabilityTopic>,
    pub availability_mode: AvailabilityMode,
    pub json_attributes_topic: Option<String>,
    pub json_attributes_template: Option<String>,
    pub payload_on: String,
    pub payload_off: String,
    pub state_on: String,
    pub state_off: String,
    /// No state feedback from the device: a command is assumed to have worked.
    pub optimistic: bool,
    pub retain: bool,
    pub qos: u8,
    /// Light only: the light can be dimmed.
    pub dimmable: bool,
    /// Light only: the device's brightness that means full.
    pub brightness_scale: f64,
    /// Sensor only: what counts as a valid reading.
    pub reading: Reading,
    /// Attributes describing what the entity can do. The device's JSON
    /// attributes may replace them.
    pub capabilities: Map<String, Value>,
    /// Attributes nothing replaces.
    pub fixed: Map<String, Value>,
}

impl Config {
    pub fn parse(kind: Kind, payload: &Value) -> Result<Config, String> {
        let obj = normalise(payload)?;
        if let Some(k) = obj.keys().find(|k| !COMMON_FIELDS.contains(&k.as_str()) && !kind.fields().contains(&k.as_str()))
        {
            return Err(format!("{k} is not implemented for a {}", kind.domain()));
        }
        let f = Fields(&obj);
        let unique_id = f.text("unique_id")?;
        let state_topic = f.text("state_topic")?;
        let command_topic = f.text("command_topic")?;
        if kind.takes_commands() {
            if command_topic.is_none() {
                return Err("discovery payload has no command_topic".into());
            }
        } else if state_topic.is_none() {
            return Err("discovery payload has no state_topic".into());
        }

        let device_class = f.text("device_class")?;
        let class_name = match &device_class {
            None => None,
            Some(class) => match kind.classes().iter().find(|(name, _)| name == class) {
                Some((_, lends)) => *lends,
                None => return Err(format!("{class} is not a device class of a {}", kind.domain())),
            },
        };

        // Without a unique id there is nothing to tie the entity to a
        // device, and nothing to remember that it was disabled.
        let device = match obj.get("device") {
            Some(d) if unique_id.is_some() => Some(Device::parse(d)?),
            _ => None,
        };
        let enabled_by_default = f.flag("enabled_by_default", true)? || unique_id.is_none();
        let name = match obj.get("name") {
            None => Some(class_name.unwrap_or(kind.default_name()).to_string()),
            Some(Value::Null) => None,
            Some(v) => Some(scalar_text(v).ok_or("name is not text")?).filter(|n| !n.is_empty()),
        };
        if name.is_none() && device.is_none() {
            return Err("an entity with no name and no device is not implemented".into());
        }
        if let Some(n) = name.iter().chain(device.iter().map(|d| &d.name)).find(|n| !n.is_ascii()) {
            return Err(format!("the name {n:?} is not ASCII, and transliteration is not implemented"));
        }
        let default_object_id = match f.text("default_entity_id")? {
            None => None,
            Some(e) => match e.split_once('.') {
                Some((_, object)) if !object.is_empty() && slugify(object) == object => Some(object.to_string()),
                _ => return Err(format!("default_entity_id {e:?} is not of a form that was verified")),
            },
        };
        match f.text("entity_category")?.as_deref() {
            None | Some("diagnostic") => {}
            Some("config") if kind.takes_commands() => {}
            Some(c) => return Err(format!("entity_category {c} is not valid for a {}", kind.domain())),
        }

        let mut availability: Vec<AvailabilityTopic> = Vec::new();
        match (obj.get("availability"), f.text("availability_topic")?) {
            (Some(_), Some(_)) => return Err("availability and availability_topic are both given".into()),
            (Some(list), None) => {
                if let Some(k) = ["payload_available", "payload_not_available", "availability_template"]
                    .iter()
                    .find(|k| obj.contains_key(**k))
                {
                    return Err(format!("{k} beside an availability list is not implemented"));
                }
                for item in list.as_array().ok_or("availability is not a list")? {
                    let o = item.as_object().ok_or("an availability entry is not an object")?;
                    const ENTRY: [&str; 4] = ["topic", "payload_available", "payload_not_available", "value_template"];
                    if let Some(k) = o.keys().find(|k| !ENTRY.contains(&k.as_str())) {
                        return Err(format!("availability {k} is not implemented"));
                    }
                    let g = Fields(o);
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
                }
            }
            (None, Some(topic)) => availability.push(AvailabilityTopic {
                topic,
                available: f.text("payload_available")?.unwrap_or_else(|| "online".into()),
                not_available: f.text("payload_not_available")?.unwrap_or_else(|| "offline".into()),
                template: f.text("availability_template")?,
            }),
            (None, None) => {}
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

        let mut capabilities = Map::new();
        let mut fixed = Map::new();
        let mut dimmable = false;
        let mut brightness_scale = 255.0;
        if kind == Kind::Light {
            if f.text("schema")?.as_deref() != Some("json") {
                return Err("only schema: json lights are implemented".into());
            }
            let wants_brightness = f.flag("brightness", false)?;
            // The colour modes decide; the brightness flag only matters without them.
            dimmable = match obj.get("supported_color_modes") {
                None if wants_brightness => true,
                None => return Err("a light with neither supported_color_modes nor brightness is not implemented".into()),
                Some(modes) => {
                    let modes: Vec<&str> = modes
                        .as_array()
                        .ok_or("supported_color_modes is not a list")?
                        .iter()
                        .filter_map(Value::as_str)
                        .collect();
                    match modes[..] {
                        ["onoff"] => false,
                        ["brightness"] => true,
                        _ => return Err(format!("color modes {modes:?} are not implemented")),
                    }
                }
            };
            if let Some(scale) = obj.get("brightness_scale") {
                brightness_scale = match scale.as_u64() {
                    Some(n) if n >= 1 => n as f64,
                    _ => return Err("brightness_scale is not a positive whole number".into()),
                };
            }
            capabilities.insert("supported_color_modes".into(), json!([if dimmable { "brightness" } else { "onoff" }]));
            fixed.insert("supported_features".into(), json!(JSON_LIGHT_FEATURES));
        }

        if let Some(class) = &device_class {
            fixed.insert("device_class".into(), json!(class));
        }
        let mut reading = Reading::Text;
        if kind == Kind::Sensor {
            let unit = f.text("unit_of_measurement")?;
            let state_class = f.text("state_class")?;
            if let Some(u) = &unit {
                fixed.insert("unit_of_measurement".into(), json!(u));
            }
            if let Some(c) = &state_class {
                capabilities.insert("state_class".into(), json!(c));
            }
            if obj.contains_key("options") && device_class.as_deref() != Some("enum") {
                return Err("options on a sensor that is not an enum is not implemented".into());
            }
            reading = match device_class.as_deref() {
                Some("date") => return Err("date sensors are not implemented".into()),
                Some("timestamp") => Reading::Timestamp,
                Some("enum") => {
                    let options = obj.get("options").and_then(Value::as_array).ok_or("enum sensor has no options")?;
                    capabilities.insert("options".into(), json!(options));
                    Reading::Enum(options.iter().filter_map(Value::as_str).map(str::to_string).collect())
                }
                Some(class) => match unit_rule(class, unit.as_deref())? {
                    Some((shown, how)) => {
                        fixed.insert("unit_of_measurement".into(), json!(shown));
                        Reading::Number(Some(how))
                    }
                    None => Reading::Number(None),
                },
                None if unit.is_some() || state_class.is_some() => Reading::Number(None),
                None => Reading::Text,
            };
        }
        if let Some(icon) = f.text("icon")? {
            if !icon.contains(':') {
                return Err(format!("icon {icon:?} is not of the form prefix:name"));
            }
            fixed.insert("icon".into(), json!(icon));
        }
        let optimistic = kind.takes_commands() && (f.flag("optimistic", false)? || state_topic.is_none());
        if optimistic {
            fixed.insert("assumed_state".into(), Value::Bool(true));
        }
        let payload_on = f.text("payload_on")?.unwrap_or_else(|| "ON".into());
        let payload_off = f.text("payload_off")?.unwrap_or_else(|| "OFF".into());
        let config = Config {
            name,
            device,
            unique_id,
            default_object_id,
            enabled_by_default,
            state_topic,
            command_topic,
            value_template: f.text("value_template")?,
            availability,
            availability_mode,
            json_attributes_topic,
            json_attributes_template,
            state_on: f.text("state_on")?.unwrap_or_else(|| payload_on.clone()),
            state_off: f.text("state_off")?.unwrap_or_else(|| payload_off.clone()),
            payload_on,
            payload_off,
            optimistic,
            retain: f.flag("retain", false)?,
            qos: obj.get("qos").and_then(Value::as_u64).filter(|q| *q <= 2).unwrap_or(0) as u8,
            dimmable,
            brightness_scale,
            reading,
            capabilities,
            fixed,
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
            .chain(self.json_attributes_topic.as_deref());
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
        if let Some(t) = &self.value_template {
            out.push((String::new(), t.as_str()));
        }
        for (i, a) in self.availability.iter().enumerate() {
            if let Some(t) = &a.template {
                out.push((availability_suffix(i), t.as_str()));
            }
        }
        if let Some(t) = &self.json_attributes_template {
            out.push((ATTRIBUTES_SUFFIX.to_string(), t.as_str()));
        }
        out
    }
}

const ATTRIBUTES_SUFFIX: &str = "\u{1}attributes";

fn availability_suffix(index: usize) -> String {
    format!("\u{1}availability{index}")
}

/// A message to send to the device as the result of a service call.
#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    pub topic: String,
    pub payload: String,
    pub qos: u8,
    pub retain: bool,
    /// The entity assumed the command worked, so its state should be written.
    pub write_state: bool,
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
    /// Light only. Remembered while the light is off.
    brightness: Option<u8>,
    /// The device's last reading was unusable, for example text from a
    /// numeric sensor. Until a usable one arrives the entity has no state it
    /// could report, so nothing is written while it is available.
    invalid: bool,
    /// The device's JSON attributes, minus the reserved ones.
    extra: Map<String, Value>,
}

/// Python's `round()`: halves go to the even neighbour.
fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r }
}

impl MqttEntity {
    pub fn new(kind: Kind, config: Config) -> Self {
        MqttEntity {
            kind,
            friendly_name: config.friendly_name(config.device.as_ref().map(|d| d.name.as_str())),
            online: vec![false; config.availability.len()],
            latest: false,
            value: None,
            brightness: None,
            invalid: false,
            extra: Map::new(),
            config,
        }
    }

    /// Apply a re-sent discovery payload. The entity keeps its value. What
    /// it knew about availability is only kept if the topics are the same.
    pub fn reconfigure(&mut self, config: Config) {
        if config.availability != self.config.availability {
            self.online = vec![false; config.availability.len()];
            self.latest = false;
        }
        if config.json_attributes_topic.is_none() {
            self.extra.clear();
        }
        self.config = config;
    }

    pub fn available(&self) -> bool {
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
        !(self.available() && self.invalid)
    }

    pub fn state(&self) -> &str {
        if !self.available() {
            "unavailable"
        } else {
            self.value.as_deref().unwrap_or("unknown")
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
            if self.kind == Kind::Light {
                let mode = if self.config.dimmable { "brightness" } else { "onoff" };
                a.insert("color_mode".into(), if self.is_on() { json!(mode) } else { Value::Null });
                if self.config.dimmable {
                    a.insert("brightness".into(), if self.is_on() { json!(self.brightness) } else { Value::Null });
                }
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
        if self.config.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic)) {
            accepted |= match self.kind {
                Kind::Light => self.on_light_state(payload),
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
        let value: Cow<str> = if self.config.value_template.is_some() {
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
        let (on, off) = match self.kind {
            Kind::Sensor => {
                // `Err` means the reading is unusable and nothing can be reported.
                let shown: Result<Option<String>, ()> = match &self.config.reading {
                    Reading::Text => Ok(Some(value.into_owned())),
                    // Nothing at all is "no reading in this message", not a bad one.
                    Reading::Number(_) if value.is_empty() => return false,
                    Reading::Number(conversion) => match py_float(&value).filter(|n| n.is_finite()) {
                        // An unconverted reading is shown exactly as the device wrote it.
                        Some(n) => Ok(Some(conversion.map_or_else(|| value.into_owned(), |c| py_format_15(c.apply(n))))),
                        None => Err(()),
                    },
                    Reading::Enum(options) => {
                        if options.iter().any(|o| *o == value) { Ok(Some(value.into_owned())) } else { Err(()) }
                    }
                    Reading::Timestamp => match parse_timestamp(&value) {
                        // Not a date at all: the sensor's value becomes unknown.
                        None => Ok(None),
                        // A date with no offset cannot be placed in time.
                        Some((_, None)) => Err(()),
                        Some((local, Some(offset))) => match local.and_local_timezone(offset).single() {
                            Some(t) => {
                                let utc: DateTime<Utc> = t.with_timezone(&Utc);
                                Ok(Some(utc.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()))
                            }
                            None => Err(()),
                        },
                    },
                };
                let Ok(shown) = shown else {
                    self.invalid = true;
                    return false;
                };
                self.value = shown;
                self.invalid = false;
                return true;
            }
            Kind::BinarySensor => (&self.config.payload_on, &self.config.payload_off),
            _ => (&self.config.state_on, &self.config.state_off),
        };
        if value == on.as_str() {
            self.value = Some("on".into());
        } else if value == off.as_str() {
            self.value = Some("off".into());
        } else {
            return false;
        }
        true
    }

    /// JSON-schema light state: `{"state": "ON" | "OFF" | null, "brightness": n}`.
    /// A message without a `state` key is ignored entirely. Brightness is on
    /// the device's scale; zero is ignored, and anything else lands in 1-255.
    /// The arithmetic was checked against the oracle for every device value
    /// on two scales, which is why it divides before it multiplies.
    fn on_light_state(&mut self, payload: &str) -> bool {
        let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(payload) else { return false };
        match msg.get("state") {
            Some(Value::String(s)) if s == "ON" => self.value = Some("on".into()),
            Some(Value::String(s)) if s == "OFF" => self.value = Some("off".into()),
            Some(Value::Null) => self.value = None,
            _ => return false,
        }
        if self.config.dimmable {
            match msg.get("brightness") {
                Some(Value::Null) => self.brightness = None,
                Some(v) => {
                    if let Some(b) = v.as_f64().filter(|b| *b != 0.0) {
                        let shown = round_half_even(b / self.config.brightness_scale * 255.0);
                        self.brightness = Some(shown.clamp(1.0, 255.0) as u8);
                    }
                }
                None => {}
            }
        }
        true
    }

    /// Handle `turn_on`, `turn_off` or `toggle`. Returns the message for the
    /// device, or None when the entity takes no commands or is unavailable.
    pub fn command(&mut self, service: &str, data: &Map<String, Value>) -> Option<Command> {
        if !self.kind.takes_commands() || !self.available() {
            return None;
        }
        let mut on = match service {
            "turn_on" => true,
            "turn_off" => false,
            "toggle" => !self.is_on(),
            _ => return None,
        };
        let mut wanted = None;
        if self.kind == Kind::Light && service == "turn_on" {
            wanted = data
                .get("brightness")
                .and_then(Value::as_f64)
                .or_else(|| {
                    data.get("brightness_pct").and_then(Value::as_f64).map(|p| round_half_even(255.0 * p / 100.0))
                })
                .map(|b| b.clamp(0.0, 255.0));
            // Asking for no light at all is asking for the light to be off.
            if wanted == Some(0.0) {
                on = false;
            }
        }
        let payload = match self.kind {
            Kind::Light => {
                let mut msg = Map::new();
                msg.insert("state".into(), json!(if on { "ON" } else { "OFF" }));
                if let (true, true, Some(b)) = (on, self.config.dimmable, wanted) {
                    let scale = self.config.brightness_scale;
                    let sent = round_half_even(b / 255.0 * scale).clamp(1.0, scale);
                    msg.insert("brightness".into(), json!(sent as u64));
                    if self.config.optimistic {
                        self.brightness = Some(b as u8);
                    }
                }
                Value::Object(msg).to_string()
            }
            _ => if on { self.config.payload_on.clone() } else { self.config.payload_off.clone() },
        };
        if self.config.optimistic {
            self.value = Some(if on { "on" } else { "off" }.into());
        }
        Some(Command {
            topic: self.config.command_topic.clone()?,
            payload,
            qos: self.config.qos,
            retain: self.config.retain,
            write_state: self.config.optimistic,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn binary() -> MqttEntity {
        let cfg = Config::parse(Kind::BinarySensor, &json!({
            "name": "Door", "state_topic": "door", "availability_topic": "door/avail"
        })).unwrap();
        MqttEntity::new(Kind::BinarySensor, cfg)
    }

    fn light(optimistic: bool) -> MqttEntity {
        let mut cfg = json!({"name": "L", "schema": "json", "command_topic": "l/set",
                             "supported_color_modes": ["brightness"]});
        if !optimistic {
            cfg["state_topic"] = json!("l");
        }
        MqttEntity::new(Kind::Light, Config::parse(Kind::Light, &cfg).unwrap())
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
            (json!({"name": "S", "state_topic": "s", "default_entity_id": "no_domain"}), "default_entity_id"),
            (json!({"name": "S", "state_topic": "s", "default_entity_id": "sensor.Not A Slug"}), "default_entity_id"),
            (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a", "encoding": "x"}]}), "encoding"),
            (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a"}], "payload_available": "up"}), "beside"),
            (json!({"name": "S", "state_topic": "s", "json_attributes_template": "{{ value }}"}), "json_attributes_topic"),
            (json!({"name": "S", "state_topic": "s", "options": ["a"]}), "options"),
            (json!({"name": "S", "state_topic": "s", "stat_t": "t"}), "twice"),
            (json!({"name": "!!!", "state_topic": "s"}), "entity id"),
            (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": dev, "icon": "nocolon"}), "icon"),
        ] {
            let err = parse(Kind::Sensor, cfg.clone()).expect_err(&cfg.to_string());
            assert!(err.contains(why), "{cfg}: {err}");
        }
        let light = json!({"name": "L", "schema": "json", "command_topic": "c", "supported_color_modes": ["brightness"]});
        for (key, value) in [("brightness_scale", json!(0)), ("brightness_scale", json!(2.5)), ("effect", json!(true)),
                             ("device_class", json!("outlet"))] {
            let mut cfg = light.clone();
            cfg[key] = value;
            assert!(parse(Kind::Light, cfg.clone()).is_err(), "{cfg}");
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
        assert_eq!(c.command_topic.as_deref(), Some("base/plug/set"));
        assert_eq!(c.json_attributes_topic.as_deref(), Some("attrs/base/plug"));
        assert_eq!((c.payload_on.as_str(), c.payload_off.as_str(), c.state_on.as_str(), c.state_off.as_str()),
                   ("1", "False", "yes", "False"));
        assert!(c.retain && c.optimistic && !c.enabled_by_default);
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
            let msg: Value = serde_json::from_str(&e.command("turn_on", &data).unwrap().payload).unwrap();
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
            assert_eq!(round_half_even(x), want, "{x}");
        }
    }

    #[test]
    fn unimplemented_lights_are_rejected_not_guessed() {
        let basic = json!({"name": "L", "command_topic": "l/set"});
        assert!(Config::parse(Kind::Light, &basic).is_err());
        let colour = json!({"name": "L", "schema": "json", "command_topic": "l/set",
                            "supported_color_modes": ["xy", "color_temp"]});
        assert!(Config::parse(Kind::Light, &colour).is_err());
    }

    proptest! {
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
                let cmd = e.command(&service, &data).unwrap();
                let msg: Value = serde_json::from_str(&cmd.payload).unwrap();
                let zero = pct.is_some_and(|p| round_half_even(255.0 * p / 100.0) == 0.0);
                let want_on = match service.as_str() { "turn_on" => !zero, "turn_off" => false, _ => !was_on };
                prop_assert_eq!(&msg["state"], &json!(if want_on { "ON" } else { "OFF" }));
                match msg.get("brightness") {
                    Some(b) => prop_assert!(service == "turn_on" && want_on && pct.is_some()
                                            && b.as_u64().is_some_and(|b| (1..=scale as u64).contains(&b)), "{}", b),
                    None => prop_assert!(!(service == "turn_on" && want_on && pct.is_some())),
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

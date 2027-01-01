use std::borrow::Cow;
use std::collections::VecDeque;

use serde_json::{Map, Value, json};

use super::button::Button;
use super::climate::Climate;
use super::cover::Cover;
use super::fan::Fan;
use super::fields::{Fields, scalar_text};
use super::json_light::Crash;
use super::light_entity::Light;
use super::number_entity::Number;
use super::onoff::{BinarySensor, Commands, Switch};
use super::platform::{Cx, Meta, Moment, Parsing, Platform, Tpl};
use super::select::Select;
use super::sensor::Sensor;
use super::{slugify, topic_matches};
use crate::call::Call;
use crate::template::{self, Templates};

/// The domains of MQTT entity, named by the component of a discovery topic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Sensor,
    BinarySensor,
    Switch,
    Light,
    Number,
    Select,
    Button,
    Fan,
    Cover,
    Climate,
}

/// Each kind with its domain's type: `by_kind!(kind, T => expr)` evaluates
/// `expr` with `T` standing for the type.
macro_rules! by_kind {
    ($kind:expr, $t:ident => $e:expr) => {
        match $kind {
            Kind::Sensor => { type $t = Sensor; $e }
            Kind::BinarySensor => { type $t = BinarySensor; $e }
            Kind::Switch => { type $t = Switch; $e }
            Kind::Light => { type $t = Light; $e }
            Kind::Number => { type $t = Number; $e }
            Kind::Select => { type $t = Select; $e }
            Kind::Button => { type $t = Button; $e }
            Kind::Fan => { type $t = Fan; $e }
            Kind::Cover => { type $t = Cover; $e }
            Kind::Climate => { type $t = Climate; $e }
        }
    };
}

/// The domain's configuration and state, whichever it is:
/// `each!(domain, d => expr)` evaluates `expr` with `d` bound to it.
macro_rules! each {
    ($domain:expr, $d:ident => $e:expr) => {
        match $domain {
            Domain::Sensor($d) => $e,
            Domain::BinarySensor($d) => $e,
            Domain::Switch($d) => $e,
            Domain::Light($d) => $e,
            Domain::Number($d) => $e,
            Domain::Select($d) => $e,
            Domain::Button($d) => $e,
            Domain::Fan($d) => $e,
            Domain::Cover($d) => $e,
            Domain::Climate($d) => $e,
        }
    };
}

const KINDS: [Kind; 10] = [
    Kind::Sensor, Kind::BinarySensor, Kind::Switch, Kind::Light, Kind::Number, Kind::Select,
    Kind::Button, Kind::Fan, Kind::Cover, Kind::Climate,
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
        KINDS.into_iter().find(|k| k.domain() == component)
    }

    fn meta(self) -> &'static Meta {
        by_kind!(self, T => &T::META)
    }

    pub fn domain(self) -> &'static str {
        self.meta().domain
    }
}


/// Short forms a discovery payload may use for its keys. Each one this
/// table lists is exercised by a scenario; where the field has a visible
/// effect, the oracle confirmed the short form means the long one.
const ABBREVIATIONS: &[(&str, &str)] = &[
    ("avty", "availability"), ("avty_mode", "availability_mode"), ("avty_t", "availability_topic"),
    ("avty_tpl", "availability_template"), ("bri_scl", "brightness_scale"), ("cmd_t", "command_topic"),
    ("cmd_tpl", "command_template"),
    ("def_ent_id", "default_entity_id"), ("dev", "device"), ("dev_cla", "device_class"),
    ("e", "encoding"), ("en", "enabled_by_default"), ("ent_cat", "entity_category"),
    ("frc_upd", "force_update"), ("ic", "icon"),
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
    // Template lights.
    ("b_tpl", "blue_template"), ("bri_tpl", "brightness_template"), ("clr_temp_tpl", "color_temp_template"),
    ("cmd_off_tpl", "command_off_template"), ("cmd_on_tpl", "command_on_template"), ("fx_tpl", "effect_template"),
    ("g_tpl", "green_template"), ("r_tpl", "red_template"), ("stat_tpl", "state_template"),
    // Button.
    ("pl_prs", "payload_press"),
    // Fan.
    ("dir_cmd_t", "direction_command_topic"), ("dir_cmd_tpl", "direction_command_template"),
    ("dir_stat_t", "direction_state_topic"), ("dir_val_tpl", "direction_value_template"),
    ("osc_cmd_t", "oscillation_command_topic"), ("osc_cmd_tpl", "oscillation_command_template"),
    ("osc_stat_t", "oscillation_state_topic"), ("osc_val_tpl", "oscillation_value_template"),
    ("pct_cmd_t", "percentage_command_topic"), ("pct_cmd_tpl", "percentage_command_template"),
    ("pct_stat_t", "percentage_state_topic"), ("pct_val_tpl", "percentage_value_template"),
    ("pl_osc_off", "payload_oscillation_off"), ("pl_osc_on", "payload_oscillation_on"),
    ("pl_rst_pct", "payload_reset_percentage"), ("pl_rst_pr_mode", "payload_reset_preset_mode"),
    ("pr_mode_cmd_t", "preset_mode_command_topic"), ("pr_mode_cmd_tpl", "preset_mode_command_template"),
    ("pr_mode_stat_t", "preset_mode_state_topic"), ("pr_mode_val_tpl", "preset_mode_value_template"),
    ("pr_modes", "preset_modes"), ("spd_rng_max", "speed_range_max"), ("spd_rng_min", "speed_range_min"),
    // Cover.
    ("clsd_tilt_pos", "closed_tilt_positions"), ("open_tilt_pos", "open_tilt_position"),
    ("pl_cls", "payload_close"), ("pl_open", "payload_open"), ("pl_stop", "payload_stop"),
    ("pl_stop_tilt", "payload_stop_tilt"), ("pos_clsd", "position_closed"), ("pos_open", "position_open"),
    ("pos_t", "position_topic"), ("pos_tpl", "position_template"), ("set_pos_t", "set_position_topic"),
    ("set_pos_tpl", "set_position_template"), ("stat_clsd", "state_closed"), ("stat_closing", "state_closing"),
    ("stat_open", "state_open"), ("stat_opening", "state_opening"), ("stat_stopped", "state_stopped"),
    ("tilt_clsd_val", "tilt_closed_value"), ("tilt_cmd_t", "tilt_command_topic"),
    ("tilt_cmd_tpl", "tilt_command_template"), ("tilt_end_ang", "tilt_end_angle"),
    ("tilt_opnd_val", "tilt_opened_value"), ("tilt_opt", "tilt_optimistic"),
    ("tilt_status_t", "tilt_status_topic"), ("tilt_status_tpl", "tilt_status_template"),
    ("tilt_strt_ang", "tilt_start_angle"),
    // Climate.
    ("act_t", "action_topic"), ("act_tpl", "action_template"),
    ("curr_hum_t", "current_humidity_topic"), ("curr_hum_tpl", "current_humidity_template"),
    ("curr_temp_t", "current_temperature_topic"), ("curr_temp_tpl", "current_temperature_template"),
    ("fan_mode_cmd_t", "fan_mode_command_topic"), ("fan_mode_cmd_tpl", "fan_mode_command_template"),
    ("fan_mode_stat_t", "fan_mode_state_topic"), ("fan_mode_stat_tpl", "fan_mode_state_template"),
    ("hum_cmd_t", "target_humidity_command_topic"), ("hum_cmd_tpl", "target_humidity_command_template"),
    ("hum_stat_t", "target_humidity_state_topic"), ("hum_state_tpl", "target_humidity_state_template"),
    ("init", "initial"), ("max_hum", "max_humidity"), ("min_hum", "min_humidity"),
    ("mode_cmd_t", "mode_command_topic"), ("mode_cmd_tpl", "mode_command_template"),
    ("mode_stat_t", "mode_state_topic"), ("mode_stat_tpl", "mode_state_template"),
    ("pow_cmd_t", "power_command_topic"), ("pow_cmd_tpl", "power_command_template"),
    ("swing_h_mode_cmd_t", "swing_horizontal_mode_command_topic"),
    ("swing_h_mode_cmd_tpl", "swing_horizontal_mode_command_template"),
    ("swing_h_mode_stat_t", "swing_horizontal_mode_state_topic"),
    ("swing_h_mode_stat_tpl", "swing_horizontal_mode_state_template"),
    ("swing_h_modes", "swing_horizontal_modes"),
    ("swing_mode_cmd_t", "swing_mode_command_topic"), ("swing_mode_cmd_tpl", "swing_mode_command_template"),
    ("swing_mode_stat_t", "swing_mode_state_topic"), ("swing_mode_stat_tpl", "swing_mode_state_template"),
    ("temp_cmd_t", "temperature_command_topic"), ("temp_cmd_tpl", "temperature_command_template"),
    ("temp_hi_cmd_t", "temperature_high_command_topic"), ("temp_hi_cmd_tpl", "temperature_high_command_template"),
    ("temp_hi_stat_t", "temperature_high_state_topic"), ("temp_hi_stat_tpl", "temperature_high_state_template"),
    ("temp_lo_cmd_t", "temperature_low_command_topic"), ("temp_lo_cmd_tpl", "temperature_low_command_template"),
    ("temp_lo_stat_t", "temperature_low_state_topic"), ("temp_lo_stat_tpl", "temperature_low_state_template"),
    ("temp_stat_t", "temperature_state_topic"), ("temp_stat_tpl", "temperature_state_template"),
    ("temp_unit", "temperature_unit"),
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
pub fn normalise_discovery(payload: &Value) -> Result<Map<String, Value>, String> {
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

/// Hash a normalised discovery map independently of object key order into two
/// independent 64-bit hashes in a single traversal, avoiding retaining full
/// JSON trees per entity.
pub fn discovery_fingerprint(obj: &Map<String, Value>) -> (u64, u64) {
    use std::hash::{Hash, Hasher};

    fn feed_map<H1: Hasher, H2: Hasher>(map: &Map<String, Value>, h1: &mut H1, h2: &mut H2) {
        5u8.hash(h1);
        5u8.hash(h2);
        map.len().hash(h1);
        map.len().hash(h2);
        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
        keys.sort_unstable();
        for k in keys {
            k.hash(h1);
            k.hash(h2);
            feed(&map[k], h1, h2);
        }
    }

    fn feed<H1: Hasher, H2: Hasher>(v: &Value, h1: &mut H1, h2: &mut H2) {
        match v {
            Value::Null => {
                0u8.hash(h1);
                0u8.hash(h2);
            }
            Value::Bool(b) => {
                1u8.hash(h1);
                1u8.hash(h2);
                b.hash(h1);
                b.hash(h2);
            }
            Value::Number(n) => {
                2u8.hash(h1);
                2u8.hash(h2);
                let s = n.to_string();
                s.hash(h1);
                s.hash(h2);
            }
            Value::String(s) => {
                3u8.hash(h1);
                3u8.hash(h2);
                s.hash(h1);
                s.hash(h2);
            }
            Value::Array(arr) => {
                4u8.hash(h1);
                4u8.hash(h2);
                arr.len().hash(h1);
                arr.len().hash(h2);
                for item in arr {
                    feed(item, h1, h2);
                }
            }
            Value::Object(map) => feed_map(map, h1, h2),
        }
    }

    let mut h1 = std::hash::DefaultHasher::new();
    0x9e37_79b9_7f4a_7c15_u64.hash(&mut h1);
    let mut h2 = std::hash::DefaultHasher::new();
    0xbf58_476d_1ce4_e5b9_u64.hash(&mut h2);
    feed_map(obj, &mut h1, &mut h2);
    (h1.finish(), h2.finish())
}

/// The variables a template under discovery key `key` is given: value
/// templates see the payload, command templates the value to send, the
/// entity, and the parts of a colour.
fn template_variables(key: &str) -> Vec<&'static str> {
    if key == "command_on_template" {
        return vec![
            "value", "entity_id", "name", "state", "brightness", "color_temp",
            "red", "green", "blue", "hue", "sat", "effect", "flash", "transition",
        ];
    }
    if key == "command_off_template" {
        return vec!["value", "entity_id", "name", "state", "transition"];
    }
    if key == "set_position_template" {
        return vec!["value", "entity_id", "name", "position", "position_open", "position_closed", "tilt_min", "tilt_max"];
    }
    if key == "tilt_command_template" {
        return vec!["value", "entity_id", "name", "tilt_position", "position_open", "position_closed", "tilt_min", "tilt_max"];
    }
    if key == "position_template" || key == "tilt_status_template" {
        return vec!["value", "value_json", "position_open", "position_closed", "tilt_min", "tilt_max"];
    }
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


/// A domain's configuration and state.
#[derive(Clone, Debug)]
pub enum Domain {
    Sensor(Sensor),
    BinarySensor(BinarySensor),
    Switch(Switch),
    Light(Box<Light>),
    Number(Number),
    Select(Select),
    Button(Button),
    Fan(Box<Fan>),
    Cover(Box<Cover>),
    Climate(Box<Climate>),
}

impl Domain {
    pub fn kind(&self) -> Kind {
        match self {
            Domain::Sensor(_) => Kind::Sensor,
            Domain::BinarySensor(_) => Kind::BinarySensor,
            Domain::Switch(_) => Kind::Switch,
            Domain::Light(_) => Kind::Light,
            Domain::Number(_) => Kind::Number,
            Domain::Select(_) => Kind::Select,
            Domain::Button(_) => Kind::Button,
            Domain::Fan(_) => Kind::Fan,
            Domain::Cover(_) => Kind::Cover,
            Domain::Climate(_) => Kind::Climate,
        }
    }

    fn parse(kind: Kind, f: &Fields, p: &mut Parsing) -> Result<Domain, String> {
        Ok(match kind {
            Kind::Sensor => Domain::Sensor(Sensor::parse(f, p)?),
            Kind::BinarySensor => Domain::BinarySensor(BinarySensor::parse(f, p)?),
            Kind::Switch => Domain::Switch(Switch::parse(f, p)?),
            Kind::Light => Domain::Light(Box::new(Light::parse(f, p)?)),
            Kind::Number => Domain::Number(Number::parse(f, p)?),
            Kind::Select => Domain::Select(Select::parse(f, p)?),
            Kind::Button => Domain::Button(Button::parse(f, p)?),
            Kind::Fan => Domain::Fan(Box::new(Fan::parse(f, p)?)),
            Kind::Cover => Domain::Cover(Box::new(Cover::parse(f, p)?)),
            Kind::Climate => Domain::Climate(Box::new(Climate::parse(f, p)?)),
        })
    }

    fn state_topic(&self) -> Option<&str> {
        each!(self, d => d.state_topic())
    }

    fn other_topics(&self) -> Vec<&str> {
        each!(self, d => d.other_topics())
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        each!(self, d => d.templates())
    }

    fn commands(&self) -> Option<&Commands> {
        each!(self, d => d.commands())
    }

    fn assumed_state(&self) -> bool {
        each!(self, d => d.assumed_state())
    }

    /// Take over `old`'s state; nothing is carried between domains.
    fn carry_over(&mut self, old: &Domain, capabilities: &mut Map<String, Value>, fixed: &mut Map<String, Value>) {
        match (self, old) {
            (Domain::Sensor(d), Domain::Sensor(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::BinarySensor(d), Domain::BinarySensor(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Switch(d), Domain::Switch(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Light(d), Domain::Light(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Number(d), Domain::Number(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Select(d), Domain::Select(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Button(d), Domain::Button(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Fan(d), Domain::Fan(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Cover(d), Domain::Cover(o)) => d.carry_over(o, capabilities, fixed),
            (Domain::Climate(d), Domain::Climate(o)) => d.carry_over(o, capabilities, fixed),
            _ => {}
        }
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        each!(self, d => d.on_message(topic, payload, cx))
    }

    fn shown(&self) -> Option<&str> {
        each!(self, d => d.shown())
    }

    fn writable(&self) -> bool {
        each!(self, d => d.writable())
    }

    fn force_update(&self) -> bool {
        each!(self, d => d.force_update())
    }

    fn attributes(&self, a: &mut Map<String, Value>) {
        each!(self, d => d.attributes(a))
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        each!(self, d => d.command(call, cx))
    }

    fn restore(&mut self, state: &str, attributes: &Map<String, Value>) {
        each!(self, d => d.restore(state, attributes))
    }

}

/// What a command may assume of each domain, and how it is held and taken
/// on, from one list: a domain missing from it does not compile.
macro_rules! assumed_parts {
    ($($v:ident: $t:ty),* $(,)?) => {
        /// The part of an entity's state a command may assume, for any domain.
        #[derive(Clone, Debug)]
        enum Held {
            $($v(Box<<$t as Platform>::Assumed>),)*
        }

        impl Domain {
            fn held(&self) -> Held {
                match self {
                    $(Domain::$v(d) => Held::$v(Box::new(d.assumed())),)*
                }
            }

            fn put_held(&mut self, held: Held) {
                match (self, held) {
                    $((Domain::$v(d), Held::$v(h)) => d.set_assumed(*h),)*
                    // An entity's domain never changes: its discovery id names it.
                    _ => {}
                }
            }

            fn take_intermediates(&mut self) -> VecDeque<Held> {
                match self {
                    $(Domain::$v(d) => d.take_intermediates().into_iter().map(|h| Held::$v(Box::new(h))).collect(),)*
                }
            }

            fn take_held(&mut self, now: &Held, was: &Held, moment: Moment) {
                match (self, now, was) {
                    $((Domain::$v(d), Held::$v(n), Held::$v(w)) => d.assume(n, w, moment),)*
                    _ => {}
                }
            }
        }
    };
}

assumed_parts!(
    Sensor: Sensor,
    BinarySensor: BinarySensor,
    Switch: Switch,
    Light: Light,
    Number: Number,
    Select: Select,
    Button: Button,
    Fan: Fan,
    Cover: Cover,
    Climate: Climate,
);

/// A validated discovery payload: what every entity has, then its domain's
/// configuration. Once the entity runs, the domain also holds its state.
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
        Self::parse_normalised(kind, &normalise_discovery(payload)?)
    }

    pub fn parse_normalised(kind: Kind, obj: &Map<String, Value>) -> Result<Config, String> {
        let meta = kind.meta();
        let f = Fields::new(obj);
        // Accepted, and nothing Marge does depends on them.
        f.ignore(&["origin", "object_id"]);
        let default_name = by_kind!(kind, T => T::default_name(&f))?;
        let unique_id = f.text("unique_id")?;
        let state_topic = f.text("state_topic")?;
        if !meta.takes_commands && state_topic.is_none() {
            return Err("discovery payload has no state_topic".into());
        }

        let device_class = f.text("device_class")?.map(|c| if meta.lowercase_class { c.to_lowercase() } else { c });
        let class_name = match &device_class {
            None => None,
            Some(class) => match meta.classes.iter().find(|(name, _)| name == class) {
                Some((_, lends)) => *lends,
                None => return Err(format!("{class} is not a device class of a {}", meta.domain)),
            },
        };

        // Without a unique id there is nothing to tie the entity to a
        // device, and nothing to remember that it was disabled.
        let device = match f.get("device") {
            Some(d) if unique_id.is_some() => Some(Device::parse(d)?),
            _ => None,
        };
        let enabled_by_default = f.flag("enabled_by_default", true)? || unique_id.is_none();
        let name = match f.get("name") {
            None => Some(class_name.unwrap_or(default_name).to_string()),
            Some(Value::Null) => None,
            Some(v) => Some(scalar_text(v).ok_or("name is not text")?).filter(|n| !n.is_empty()),
        };
        if name.is_none() && device.is_none() {
            return Err("an entity with no name and no device is not implemented".into());
        }
        // As the oracle: the part after the first dot, whatever the domain,
        // lowercased and slugified; with nothing after a dot, the name of an
        // unnamed device.
        let default_object_id = match f.text("default_entity_id")?.filter(|e| !e.is_empty()) {
            None => None,
            Some(e) => {
                let object = e.split_once('.').map_or("", |(_, o)| o);
                Some(match slugify(object) {
                    _ if object.is_empty() => "unnamed_device".to_string(),
                    s if s.is_empty() => "unknown".to_string(),
                    s => s,
                })
            }
        };
        match f.text("entity_category")?.as_deref() {
            None | Some("diagnostic") => {}
            Some("config") if meta.takes_commands => {}
            Some(c) => return Err(format!("entity_category {c} is not valid for a {}", meta.domain)),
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
        if let Some(enc) = f.text("encoding")?
            && !(enc.eq_ignore_ascii_case("utf-8") || enc.eq_ignore_ascii_case("utf8") || enc.eq_ignore_ascii_case("utf_8"))
        {
            return Err(format!("encoding {enc:?} is not implemented"));
        }

        let mut capabilities = Map::new();
        let mut fixed = Map::new();
        if let Some(class) = &device_class {
            fixed.insert("device_class".into(), json!(class));
        }
        let mut parsing = Parsing {
            device_class: device_class.as_deref(),
            state_topic,
            capabilities: &mut capabilities,
            fixed: &mut fixed,
        };
        let domain = Domain::parse(kind, &f, &mut parsing)?;
        if let Some(icon) = f.text("icon")? {
            if !icon.contains(':') {
                return Err(format!("icon {icon:?} is not of the form prefix:name"));
            }
            fixed.insert("icon".into(), json!(icon));
        }
        if domain.assumed_state() {
            fixed.insert("assumed_state".into(), Value::Bool(true));
        }

        // Every template must keep to what has been checked against the
        // oracle; `vet` names what it refuses. An availability template
        // with no availability topic is unused, but checked all the same.
        let mut sources: Vec<(Cow<str>, &str)> = Vec::new();
        let lone = f.text("availability_template")?.filter(|_| availability.is_empty());
        sources.extend(lone.as_deref().map(|t| ("availability_template".into(), t)));
        for a in &availability {
            sources.extend(a.template.as_deref().map(|t| ("availability_template".into(), t)));
        }
        sources.extend(json_attributes_template.as_deref().map(|t| ("json_attributes_template".into(), t)));
        sources.extend(domain.templates().into_iter().map(|t| (t.key, t.source)));
        for (k, source) in &sources {
            template::vet(source, &template_variables(k)).map_err(|e| format!("{k}: {e}"))?;
        }
        drop(sources);
        f.finish(meta.domain)?;

        let config = Config {
            name,
            device,
            unique_id,
            default_object_id,
            enabled_by_default,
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
            None => {
                let name = self.friendly_name(device_name);
                match slugify(&name) {
                    s if s.is_empty() && !name.is_empty() => "unknown".to_string(),
                    s => s,
                }
            }
        }
    }

    /// Topics the entity must be subscribed to.
    pub fn topics(&self) -> Vec<&str> {
        let mut topics: Vec<&str> = Vec::new();
        let all = self
            .domain
            .state_topic()
            .into_iter()
            .chain(self.availability.iter().map(|a| a.topic.as_str()))
            .chain(self.json_attributes_topic.as_deref())
            .chain(self.domain.other_topics());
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
        let own = self.domain.templates();
        let (value, others): (Vec<_>, Vec<_>) = own.into_iter().partition(|t| t.suffix.is_empty());
        let mut out: Vec<(String, &str)> = value.into_iter().map(|t| (String::new(), t.source)).collect();
        for (i, a) in self.availability.iter().enumerate() {
            if let Some(t) = &a.template {
                out.push((availability_suffix(i), t.as_str()));
            }
        }
        if let Some(t) = &self.json_attributes_template {
            out.push((ATTRIBUTES_SUFFIX.to_string(), t.as_str()));
        }
        out.extend(others.into_iter().map(|t| (t.suffix.into_owned(), t.source)));
        out
    }

    /// How the entity sends commands, if it takes any.
    pub fn commands(&self) -> Option<&Commands> {
        self.domain.commands()
    }
}

const ATTRIBUTES_SUFFIX: &str = "\u{1}attributes";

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

/// What an optimistic command assumed, held until its messages are out,
/// with what the entity had before it. Each domain says which parts it
/// takes on when (see [`Platform::assume`]).
#[derive(Clone, Debug)]
pub struct Assumed {
    now: Held,
    was: Held,
    /// Intermediate optimistic snapshots to write before `now`.
    intermediates: VecDeque<Held>,
    /// The parts taken as the first message goes out have been.
    first_taken: bool,
}

/// One discovered entity: its configuration and state, plus what every
/// domain keeps alike.
#[derive(Clone, Debug)]
pub struct MqttEntity {
    pub config: Config,
    /// The name shown; set by whoever knows the device's current name.
    pub friendly_name: String,
    /// What each availability topic last said, in the order configured.
    online: Vec<bool>,
    /// What the availability topic heard from last said.
    latest: bool,
    /// The device's JSON attributes, minus the reserved ones.
    extra: Map<String, Value>,
    /// Marge is connected to the broker. Without it nothing is available.
    broker: bool,
}

impl MqttEntity {
    pub fn new(config: Config) -> Self {
        MqttEntity {
            friendly_name: config.friendly_name(config.device.as_ref().map(|d| d.name.as_str())),
            online: vec![false; config.availability.len()],
            latest: false,
            extra: Map::new(),
            broker: true,
            config,
        }
    }

    pub fn kind(&self) -> Kind {
        self.config.domain.kind()
    }

    /// Apply a re-sent discovery payload. The entity keeps its state. What
    /// it knew about availability is only kept if the topics are the same.
    pub fn reconfigure(&mut self, mut config: Config) {
        let Config { domain, capabilities, fixed, .. } = &mut config;
        domain.carry_over(&self.config.domain, capabilities, fixed);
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
        !self.available() || self.config.domain.writable()
    }

    /// True when unchanged state writes should still emit `state_changed`.
    pub fn force_update(&self) -> bool {
        self.config.domain.force_update()
    }

    /// True when any of the four entity-registry fields that HA checks inside
    /// `_async_write_ha_state` (`capabilities`, `original_device_class`,
    /// `supported_features`, `original_name`) differ between the current entity
    /// and a replacement config.
    pub fn registry_metadata_differs(&self, next: &Config) -> bool {
        self.config.capabilities != next.capabilities
            || self.config.fixed.get("device_class") != next.fixed.get("device_class")
            || self.config.fixed.get("supported_features") != next.fixed.get("supported_features")
            || self.config.name != next.name
    }

    pub fn state(&self) -> &str {
        if !self.available() { "unavailable" } else { self.config.domain.shown().unwrap_or("unknown") }
    }

    /// Later groups win: what the entity can do, then what it is doing, then
    /// what the device says about itself, then what the configuration fixes.
    /// The middle two are only shown while the device can be reached.
    pub fn attributes(&self) -> Map<String, Value> {
        let mut a = self.config.capabilities.clone();
        if self.available() {
            self.config.domain.attributes(&mut a);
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
                accepted |= self.force_update();
                continue;
            };
            self.online[i] = now;
            self.latest = now;
            accepted = true;
        }
        let Config { name, qos, domain, .. } = &mut self.config;
        let cx = Cx { templates, key: template_key, entity_id: "", name, qos: *qos, now: "" };
        accepted |= domain.on_message(topic, payload, &cx);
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
                Err(_) => return self.force_update(),
            }
        } else {
            Cow::Borrowed(payload)
        };
        let Ok(Value::Object(sent)) = serde_json::from_str::<Value>(&text) else {
            return self.force_update();
        };
        let reserved = self.kind().meta().reserved;
        self.extra = sent
            .into_iter()
            .filter(|(k, _)| !RESERVED_ATTRIBUTES.contains(&k.as_str()) && !reserved.contains(&k.as_str()))
            .collect();
        true
    }

    /// Carry out a call. Returns the message for the device, or None when
    /// the entity does not take the call or is unavailable.
    pub fn command(&mut self, call: &Call) -> Result<Option<Command>, Crash> {
        self.command_with(call, &Templates::default(), "", "")
    }

    /// [`command`](Self::command), with the store holding the entity's
    /// command templates under `template_key`, and the entity id they see.
    pub fn command_with(
        &mut self,
        call: &Call,
        templates: &Templates,
        template_key: &str,
        entity_id: &str,
    ) -> Result<Option<Command>, Crash> {
        self.command_with_at(call, templates, template_key, entity_id, "")
    }

    /// [`command_with`](Self::command_with), passing the current UTC ISO-8601
    /// timestamp `now` (used by stateless timestamp entities like `button`).
    pub fn command_with_at(
        &mut self,
        call: &Call,
        templates: &Templates,
        template_key: &str,
        entity_id: &str,
        now: &str,
    ) -> Result<Option<Command>, Crash> {
        if !self.available() {
            return Ok(None);
        }
        let Config { name, qos, domain, .. } = &mut self.config;
        domain.command(call, &Cx { templates, key: template_key, entity_id, name, qos: *qos, now })
    }

    /// [`command_with`](Self::command_with), except that what an optimistic
    /// command assumes is held back: the entity keeps its state, and the
    /// assumed state is returned for [`assume`](Self::assume). The oracle
    /// writes it only after the command's messages have gone out, so another
    /// call in between still sees the state from before.
    pub fn command_held(
        &mut self,
        call: &Call,
        templates: &Templates,
        template_key: &str,
        entity_id: &str,
    ) -> Result<Option<(Command, Option<Assumed>)>, Crash> {
        self.command_held_at(call, templates, template_key, entity_id, "")
    }

    /// [`command_held`](Self::command_held), passing the current UTC ISO-8601
    /// timestamp `now`.
    pub fn command_held_at(
        &mut self,
        call: &Call,
        templates: &Templates,
        template_key: &str,
        entity_id: &str,
        now_ts: &str,
    ) -> Result<Option<(Command, Option<Assumed>)>, Crash> {
        let was = self.config.domain.held();
        let Some(command) = self.command_with_at(call, templates, template_key, entity_id, now_ts)? else {
            return Ok(None);
        };
        let intermediates = self.config.domain.take_intermediates();
        if !command.write_state {
            return Ok(Some((command, None)));
        }
        let now = self.config.domain.held();
        self.config.domain.put_held(was.clone());
        Ok(Some((command, Some(Assumed { now, was, intermediates, first_taken: false }))))
    }

    /// Take on what the entity showed before a restart: its state and
    /// attributes as saved then. Only what the entity assumes, rather than
    /// hears from its device, is taken; the oracle does this each time the
    /// entity is set up, from the states saved when it last stopped.
    pub fn restore(&mut self, state: &str, attributes: &Map<String, Value>) {
        self.config.domain.restore(state, attributes);
    }

    /// The domain takes commands, so its state is worth saving.
    pub fn takes_commands(&self) -> bool {
        self.kind().meta().takes_commands
    }

    /// What the entity registry keeps to show for the entity after a
    /// restart, until its discovery arrives again: unavailable, with these
    /// attributes.
    pub fn registry_attributes(&self) -> Map<String, Value> {
        let mut a = Map::new();
        a.insert("restored".into(), Value::Bool(true));
        a.extend(self.config.capabilities.clone());
        for key in ["device_class", "icon"] {
            if let Some(v) = self.config.fixed.get(key) {
                a.insert(key.into(), v.clone());
            }
        }
        if !self.friendly_name.is_empty() {
            a.insert("friendly_name".into(), Value::String(self.friendly_name.clone()));
        }
        a.insert("supported_features".into(), self.config.fixed.get("supported_features").cloned().unwrap_or(json!(0)));
        if let Some(v) = self.config.fixed.get("unit_of_measurement") {
            a.insert("unit_of_measurement".into(), v.clone());
        }
        a
    }

    /// Take on what a command assumed as its first message goes out. Only
    /// the first call does anything.
    pub fn assume_sent(&mut self, assumed: &mut Assumed) {
        if !std::mem::replace(&mut assumed.first_taken, true) {
            self.config.domain.take_held(&assumed.now, &assumed.was, Moment::FirstSent);
        }
    }

    /// Apply the next intermediate optimistic snapshot, if any. Returns true
    /// when a snapshot was applied and should be written as a state change.
    pub fn apply_intermediate(&mut self, assumed: &mut Assumed) -> bool {
        if let Some(step) = assumed.intermediates.pop_front() {
            self.config.domain.take_held(&step, &assumed.was, Moment::AllSent);
            true
        } else {
            false
        }
    }

    /// Take on what a command assumed, once all its messages are out.
    pub fn assume(&mut self, mut assumed: Assumed) {
        self.assume_sent(&mut assumed);
        self.config.domain.take_held(&assumed.now, &assumed.was, Moment::AllSent);
    }
}

#[cfg(test)]
#[path = "entity_tests.rs"]
mod tests;

use serde_json::{Map, Value, json};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Utc};

use crate::number::{py_float, py_format_15};
use crate::template::Templates;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Sensor,
    BinarySensor,
    Switch,
    Light,
}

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

    /// Discovery fields copied into the entity's attributes when present.
    fn attribute_fields(self) -> &'static [&'static str] {
        match self {
            Kind::Sensor => &["device_class", "state_class", "unit_of_measurement"],
            Kind::BinarySensor | Kind::Switch => &["device_class"],
            Kind::Light => &["supported_color_modes"],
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

/// A validated discovery payload.
#[derive(Clone, Debug)]
pub struct Config {
    pub name: String,
    pub state_topic: Option<String>,
    pub command_topic: Option<String>,
    pub value_template: Option<String>,
    pub availability_topic: Option<String>,
    pub payload_available: String,
    pub payload_not_available: String,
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
    /// Sensor only: what counts as a valid reading.
    pub reading: Reading,
    /// Attributes that do not depend on the entity's state.
    pub attributes: Map<String, Value>,
}

impl Config {
    pub fn parse(kind: Kind, payload: &Value) -> Result<Config, String> {
        let obj = payload.as_object().ok_or("discovery payload is not a JSON object")?;
        let text = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
        let flag = |k: &str| obj.get(k).and_then(Value::as_bool).unwrap_or(false);
        let name = text("name").ok_or("discovery payload has no name")?;
        let state_topic = text("state_topic");
        let command_topic = text("command_topic");
        if kind.takes_commands() {
            if command_topic.is_none() {
                return Err("discovery payload has no command_topic".into());
            }
        } else if state_topic.is_none() {
            return Err("discovery payload has no state_topic".into());
        }

        let mut dimmable = false;
        if kind == Kind::Light {
            if text("schema").as_deref() != Some("json") {
                return Err("only schema: json lights are implemented".into());
            }
            let modes: Vec<&str> = obj
                .get("supported_color_modes")
                .and_then(Value::as_array)
                .ok_or("light has no supported_color_modes")?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            match modes[..] {
                ["onoff"] => {}
                ["brightness"] => dimmable = true,
                _ => return Err(format!("color modes {modes:?} are not implemented")),
            }
        }

        let mut attributes = Map::new();
        for field in kind.attribute_fields() {
            if let Some(v) = obj.get(*field).filter(|v| !v.is_null()) {
                attributes.insert((*field).to_string(), v.clone());
            }
        }
        let mut reading = Reading::Text;
        if kind == Kind::Sensor {
            let device_class = text("device_class");
            let unit = text("unit_of_measurement");
            reading = match device_class.as_deref() {
                Some("date") => return Err("date sensors are not implemented".into()),
                Some("timestamp") => Reading::Timestamp,
                Some("enum") => {
                    let options = obj.get("options").and_then(Value::as_array).ok_or("enum sensor has no options")?;
                    attributes.insert("options".into(), json!(options));
                    Reading::Enum(options.iter().filter_map(Value::as_str).map(str::to_string).collect())
                }
                Some(class) => match unit_rule(class, unit.as_deref())? {
                    Some((shown, how)) => {
                        attributes.insert("unit_of_measurement".into(), json!(shown));
                        Reading::Number(Some(how))
                    }
                    None => Reading::Number(None),
                },
                None if unit.is_some() || text("state_class").is_some() => Reading::Number(None),
                None => Reading::Text,
            };
        }
        if kind == Kind::Light {
            attributes.insert("supported_features".into(), json!(JSON_LIGHT_FEATURES));
        }
        attributes.insert("friendly_name".into(), Value::String(name.clone()));
        let optimistic = kind.takes_commands() && (flag("optimistic") || state_topic.is_none());
        if optimistic {
            attributes.insert("assumed_state".into(), Value::Bool(true));
        }
        let payload_on = text("payload_on").unwrap_or_else(|| "ON".into());
        let payload_off = text("payload_off").unwrap_or_else(|| "OFF".into());
        Ok(Config {
            name,
            state_topic,
            command_topic,
            value_template: text("value_template"),
            availability_topic: text("availability_topic"),
            payload_available: text("payload_available").unwrap_or_else(|| "online".into()),
            payload_not_available: text("payload_not_available").unwrap_or_else(|| "offline".into()),
            state_on: text("state_on").unwrap_or_else(|| payload_on.clone()),
            state_off: text("state_off").unwrap_or_else(|| payload_off.clone()),
            payload_on,
            payload_off,
            optimistic,
            retain: flag("retain"),
            qos: obj.get("qos").and_then(Value::as_u64).filter(|q| *q <= 2).unwrap_or(0) as u8,
            dimmable,
            reading,
            attributes,
        })
    }

    /// Topics the entity must be subscribed to.
    pub fn topics(&self) -> Vec<&str> {
        let mut t: Vec<&str> = self.state_topic.as_deref().into_iter().collect();
        if let Some(a) = self.availability_topic.as_deref() {
            if !t.contains(&a) {
                t.push(a);
            }
        }
        t
    }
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
    available: bool,
    /// The last accepted value. Kept while the device is unavailable, so the
    /// value reappears when the device comes back.
    value: Option<String>,
    /// Light only. Remembered while the light is off.
    brightness: Option<u8>,
    /// The device's last reading was unusable, for example text from a
    /// numeric sensor. Until a usable one arrives the entity has no state it
    /// could report, so nothing is written while it is available.
    invalid: bool,
}

/// Python's `round()`: halves go to the even neighbour.
fn round_half_even(x: f64) -> f64 {
    let r = x.round();
    if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r }
}

impl MqttEntity {
    pub fn new(kind: Kind, config: Config) -> Self {
        let available = config.availability_topic.is_none();
        MqttEntity { kind, config, available, value: None, brightness: None, invalid: false }
    }

    /// Apply a re-sent discovery payload. The entity keeps its value.
    pub fn reconfigure(&mut self, config: Config) {
        if config.availability_topic != self.config.availability_topic {
            self.available = config.availability_topic.is_none();
        }
        self.config = config;
    }

    /// False while the entity is available but its last reading was unusable.
    pub fn writable(&self) -> bool {
        !(self.available && self.invalid)
    }

    pub fn state(&self) -> &str {
        if !self.available {
            "unavailable"
        } else {
            self.value.as_deref().unwrap_or("unknown")
        }
    }

    fn is_on(&self) -> bool {
        self.value.as_deref() == Some("on")
    }

    pub fn attributes(&self) -> Map<String, Value> {
        let mut a = self.config.attributes.clone();
        if self.kind == Kind::Light && self.available {
            let mode = if self.config.dimmable { "brightness" } else { "onoff" };
            a.insert("color_mode".into(), if self.is_on() { json!(mode) } else { Value::Null });
            if self.config.dimmable {
                a.insert("brightness".into(), if self.is_on() { json!(self.brightness) } else { Value::Null });
            }
        }
        a
    }

    /// Feed a message from one of the entity's topics. Returns true when the
    /// message was accepted and the entity's state should be written.
    pub fn on_message(&mut self, topic: &str, payload: &str, templates: &Templates, template_key: &str) -> bool {
        let mut accepted = false;
        if self.config.availability_topic.as_deref() == Some(topic) {
            if payload == self.config.payload_available {
                self.available = true;
                accepted = true;
            } else if payload == self.config.payload_not_available {
                self.available = false;
                accepted = true;
            }
        }
        if self.config.state_topic.as_deref() == Some(topic) {
            accepted |= match self.kind {
                Kind::Light => self.on_light_state(payload),
                _ => self.on_value(payload, templates, template_key),
            };
        }
        accepted && self.writable()
    }

    fn on_value(&mut self, payload: &str, templates: &Templates, template_key: &str) -> bool {
        let value = if self.config.value_template.is_some() {
            match templates.render_value(template_key, payload) {
                // A template that renders nothing means "no reading in this message".
                Ok(v) if v.trim().is_empty() => return false,
                Ok(v) => v,
                Err(_) => return false,
            }
        } else {
            payload.to_string()
        };
        let (on, off) = match self.kind {
            Kind::Sensor => {
                // `Err` means the reading is unusable and nothing can be reported.
                let shown: Result<Option<String>, ()> = match &self.config.reading {
                    Reading::Text => Ok(Some(value)),
                    Reading::Number(conversion) => match py_float(&value).filter(|n| n.is_finite()) {
                        // An unconverted reading is shown exactly as the device wrote it.
                        Some(n) => Ok(Some(conversion.map_or(value, |c| py_format_15(c.apply(n))))),
                        None => Err(()),
                    },
                    Reading::Enum(options) => if options.contains(&value) { Ok(Some(value)) } else { Err(()) },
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
        if value == *on {
            self.value = Some("on".into());
        } else if value == *off {
            self.value = Some("off".into());
        } else {
            return false;
        }
        true
    }

    /// JSON-schema light state: `{"state": "ON" | "OFF" | null, "brightness": 0-255}`.
    /// A message without a `state` key is ignored entirely.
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
                    if let Some(b) = v.as_f64() {
                        self.brightness = Some(b.clamp(0.0, 255.0) as u8);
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
        if !self.kind.takes_commands() || !self.available {
            return None;
        }
        let on = match service {
            "turn_on" => true,
            "turn_off" => false,
            "toggle" => !self.is_on(),
            _ => return None,
        };
        let payload = match self.kind {
            Kind::Light => {
                let mut msg = Map::new();
                msg.insert("state".into(), json!(if on { "ON" } else { "OFF" }));
                if on && self.config.dimmable {
                    let wanted = data.get("brightness").and_then(Value::as_f64).or_else(|| {
                        data.get("brightness_pct").and_then(Value::as_f64).map(|p| round_half_even(255.0 * p / 100.0))
                    });
                    if let Some(b) = wanted {
                        let b = b.clamp(0.0, 255.0) as u8;
                        msg.insert("brightness".into(), json!(b));
                        if self.config.optimistic {
                            self.brightness = Some(b);
                        }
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
        /// requested state, and brightness stays within 0-255.
        #[test]
        fn light_commands(optimistic in any::<bool>(),
                          calls in proptest::collection::vec(
                              (prop_oneof!["turn_on", "turn_off", "toggle"], proptest::option::of(-50.0..400.0f64)),
                              1..30)) {
            let mut e = light(optimistic);
            for (service, pct) in calls {
                let before = e.state().to_string();
                let was_on = before == "on";
                let mut data = Map::new();
                if let Some(p) = pct { data.insert("brightness_pct".into(), json!(p)); }
                let cmd = e.command(&service, &data).unwrap();
                let msg: Value = serde_json::from_str(&cmd.payload).unwrap();
                let want_on = match service.as_str() { "turn_on" => true, "turn_off" => false, _ => !was_on };
                prop_assert_eq!(&msg["state"], &json!(if want_on { "ON" } else { "OFF" }));
                if let Some(b) = msg.get("brightness") {
                    prop_assert!(want_on && b.as_u64().is_some_and(|b| b <= 255));
                }
                prop_assert_eq!(cmd.write_state, optimistic);
                if optimistic {
                    prop_assert_eq!(e.state(), if want_on { "on" } else { "off" });
                } else {
                    prop_assert_eq!(e.state(), before);
                }
            }
        }
    }
}

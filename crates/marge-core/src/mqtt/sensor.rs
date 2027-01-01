//! Sensors: a reading, checked and shown the way the oracle shows it.

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use serde_json::{Map, Value, json};

use super::fields::Fields;
use super::names::SENSOR_CLASSES;
use super::platform::{Cx, Meta, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::number::{py_float, py_format_15};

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
        // Classes the unit system does not touch, shown as sent.
        ("power", Some("W")) | ("humidity" | "battery", None | Some("%")) | ("pm25", None) => Ok(None),
        ("energy", Some("kWh")) | ("voltage", Some("mV")) | ("duration", Some("s")) | ("illuminance", Some("lx")) => Ok(None),
        // The metric system keeps atmospheric pressure in hPa.
        ("atmospheric_pressure", Some("hPa")) => Ok(None),
        (class, unit) => Err(format!(
            "device_class {class} with unit {} has not been verified against the oracle{}",
            unit.unwrap_or("(none)"),
            if UNIT_SYSTEM_CLASSES.contains(&class) { " (its unit depends on the unit system)" } else { "" }
        )),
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
    /// A date (`YYYY-MM-DD`) or datetime, shown as `YYYY-MM-DD`.
    Date,
    /// A date and time with a UTC offset; shown in UTC to the second.
    Timestamp,
}

/// A sensor: its configuration and its reading.
#[derive(Clone, Debug)]
pub struct Sensor {
    pub state_topic: String,
    pub value_template: Option<String>,
    pub reading: Reading,
    pub force_update: bool,
    /// The value shown; None is unknown.
    value: Option<String>,
    /// The device's last reading was unusable, for example text from a
    /// numeric sensor. Until a usable one arrives the sensor has no state it
    /// could report, so nothing is written while it is available.
    invalid: bool,
}

/// What a sensor makes of a reading.
pub enum Read {
    /// Nothing in this message: ignore it.
    Nothing,
    /// The reading is unusable, and the sensor has no state to report.
    Invalid,
    /// The value to show; None is unknown.
    Show(Option<String>),
}

impl Platform for Sensor {
    const META: Meta = Meta {
        domain: "sensor",
        default_name: "MQTT Sensor",
        classes: SENSOR_CLASSES,
        lowercase_class: false,
        reserved: &["last_reset", "state_class"],
        takes_commands: false,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Sensor, String> {
        let state_topic = p.state_topic.take().ok_or("discovery payload has no state_topic")?;
        let (device_class, capabilities, fixed) = (p.device_class, &mut *p.capabilities, &mut *p.fixed);
        let unit = f.text("unit_of_measurement")?;
        let state_class = f.text("state_class")?;
        if let Some(u) = &unit {
            fixed.insert("unit_of_measurement".into(), json!(u));
        }
        if let Some(c) = &state_class
            && !["measurement", "measurement_angle", "total", "total_increasing"].contains(&c.as_str())
        {
            return Err(format!("state_class {c} is not one of measurement, measurement_angle, total, total_increasing"));
        }
        if let Some(c) = &state_class {
            capabilities.insert("state_class".into(), json!(c));
        }
        let options = f.get("options");
        if options.is_some() && device_class != Some("enum") {
            return Err("options on a sensor that is not an enum is not implemented".into());
        }
        let reading = match device_class {
            Some("date") => Reading::Date,
            Some("timestamp") => Reading::Timestamp,
            Some("enum") => {
                let options = options.and_then(Value::as_array).ok_or("enum sensor has no options")?;
                if options.is_empty() || !options.iter().all(Value::is_string) {
                    return Err("enum options other than a non-empty list of text are not implemented".into());
                }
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
        Ok(Sensor {
            state_topic,
            value_template: f.text("value_template")?,
            reading,
            force_update: f.flag("force_update", false)?,
            value: None,
            invalid: false,
        })
    }

    fn state_topic(&self) -> Option<&str> {
        Some(&self.state_topic)
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        Tpl::value(&self.value_template).into_iter().collect()
    }

    fn carry_over(&mut self, old: &Sensor, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.value = old.value.clone();
        self.invalid = old.invalid;
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        if !topic_matches(&self.state_topic, topic) {
            return false;
        }
        let Some(value) = cx.read(self.value_template.is_some(), "", payload) else {
            return self.force_update;
        };
        // The word a template renders for "no value".
        if value == "None" {
            self.value = None;
            self.invalid = false;
            return true;
        }
        match self.read(&value) {
            Read::Nothing => self.force_update,
            Read::Invalid => {
                self.invalid = true;
                false
            }
            Read::Show(shown) => {
                self.value = shown;
                self.invalid = false;
                true
            }
        }
    }

    fn shown(&self) -> Option<&str> {
        self.value.as_deref()
    }

    fn writable(&self) -> bool {
        !self.invalid
    }

    fn force_update(&self) -> bool {
        self.force_update
    }

    type Assumed = ();

    fn assumed(&self) {}

    fn set_assumed(&mut self, _: ()) {}
}

impl Sensor {

    /// Check a reading, after any template, and give the value to show.
    pub fn read(&self, value: &str) -> Read {
        match &self.reading {
            Reading::Text => Read::Show(Some(value.to_string())),
            // Nothing at all is "no reading in this message", not a bad one.
            Reading::Number(_) if value.is_empty() => Read::Nothing,
            Reading::Number(conversion) => match py_float(value).filter(|n| n.is_finite()) {
                // An unconverted reading is shown exactly as the device wrote it.
                Some(n) => Read::Show(Some(conversion.map_or_else(|| value.to_string(), |c| py_format_15(c.apply(n))))),
                None => Read::Invalid,
            },
            Reading::Enum(options) => {
                if options.iter().any(|o| o == value) { Read::Show(Some(value.to_string())) } else { Read::Nothing }
            }
            Reading::Date => match parse_timestamp(value) {
                Some((local, _)) => Read::Show(Some(local.date().format("%Y-%m-%d").to_string())),
                None => Read::Show(None),
            },
            Reading::Timestamp => match parse_timestamp(value) {
                // Not a date at all: the sensor's value becomes unknown.
                None => Read::Show(None),
                // A date with no offset cannot be placed in time.
                Some((_, None)) => Read::Invalid,
                Some((local, Some(offset))) => match local.and_local_timezone(offset).single() {
                    Some(t) => {
                        let utc: DateTime<Utc> = t.with_timezone(&Utc);
                        Read::Show(Some(utc.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()))
                    }
                    None => Read::Invalid,
                },
            },
        }
    }
}

/// A timestamp reading: `YYYY-MM-DD`, then optionally `T` or a space and
/// `HH:MM[:SS[.fraction]]`, then optionally `Z` or `+HH[:MM]`. Returns the
/// local date-time and the offset, if one was given.
pub(crate) fn parse_timestamp(text: &str) -> Option<(NaiveDateTime, Option<FixedOffset>)> {
    let date = NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()?;
    let rest = &text[10..];
    if rest.is_empty() {
        return Some((date.and_time(NaiveTime::MIN), None));
    }
    let rest = rest.strip_prefix(['T', 't', ' '])?;
    let zone_at = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(zone_at);
    let time = ["%H:%M:%S%.f", "%H:%M"].iter().find_map(|f| NaiveTime::parse_from_str(clock, f).ok())?;
    let offset = match zone {
        "" => None,
        "Z" | "z" => Some(FixedOffset::east_opt(0)?),
        z => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let body = &z[1..];
            let (h_str, m_str) = match body.split_once(':') {
                Some((h, m)) if h.len() == 2 && m.len() == 2 => (h, Some(m)),
                None if body.len() == 2 => (body, None),
                None if body.len() == 4 => (&body[..2], Some(&body[2..4])),
                _ => return None,
            };
            if !h_str.bytes().all(|b| b.is_ascii_digit())
                || m_str.is_some_and(|m| !m.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            let hours: i32 = h_str.parse().ok()?;
            let minutes: i32 = m_str.map_or(Some(0), |m| m.parse().ok())?;
            if hours >= 24 || minutes >= 60 {
                return None;
            }
            Some(FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))?)
        }
    };
    Some((date.and_time(time), offset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn date_sensor_parses_dates_and_datetimes() {
        let s = Sensor {
            state_topic: "t".into(),
            value_template: None,
            reading: Reading::Date,
            force_update: false,
            value: None,
            invalid: false,
        };
        assert!(matches!(s.read("2026-12-24"), Read::Show(Some(ref d)) if d == "2026-12-24"));
        assert!(matches!(s.read("2026-12-25T10:00:00+00:00"), Read::Show(Some(ref d)) if d == "2026-12-25"));
        assert!(matches!(s.read("2026-12-25t10:00:00z"), Read::Show(Some(ref d)) if d == "2026-12-25"));
        assert!(matches!(s.read("2026-01-02 03:04:05"), Read::Show(Some(ref d)) if d == "2026-01-02"));
        assert!(matches!(s.read("2026-12-24T10:00:00+00:60"), Read::Show(None)));
        assert!(matches!(s.read("2026-12-24T10:00:00+05::30"), Read::Show(None)));
        assert!(matches!(s.read("not-a-date"), Read::Show(None)));
        assert!(matches!(s.read(""), Read::Show(None)));
    }

    proptest! {
        #[test]
        fn date_sensor_is_total_and_iso_formatted(raw in "\\PC{0,32}") {
            let s = Sensor {
                state_topic: "t".into(),
                value_template: None,
                reading: Reading::Date,
                force_update: false,
                value: None,
                invalid: false,
            };
            if let Read::Show(Some(d)) = s.read(&raw) {
                prop_assert_eq!(d.len(), 10);
                prop_assert!(NaiveDate::parse_from_str(&d, "%Y-%m-%d").is_ok());
            }
        }
    }
}

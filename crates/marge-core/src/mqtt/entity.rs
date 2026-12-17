use serde_json::{Map, Value};

use crate::template::Templates;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Sensor,
    BinarySensor,
}

impl Kind {
    pub fn from_component(component: &str) -> Option<Kind> {
        match component {
            "sensor" => Some(Kind::Sensor),
            "binary_sensor" => Some(Kind::BinarySensor),
            _ => None,
        }
    }

    pub fn domain(self) -> &'static str {
        match self {
            Kind::Sensor => "sensor",
            Kind::BinarySensor => "binary_sensor",
        }
    }

    /// Discovery fields copied into the entity's attributes when present.
    fn attribute_fields(self) -> &'static [&'static str] {
        match self {
            Kind::Sensor => &["device_class", "state_class", "unit_of_measurement"],
            Kind::BinarySensor => &["device_class"],
        }
    }
}

/// A validated discovery payload.
#[derive(Clone, Debug)]
pub struct Config {
    pub name: String,
    pub state_topic: String,
    pub value_template: Option<String>,
    pub availability_topic: Option<String>,
    pub payload_available: String,
    pub payload_not_available: String,
    pub payload_on: String,
    pub payload_off: String,
    pub attributes: Map<String, Value>,
}

impl Config {
    pub fn parse(kind: Kind, payload: &Value) -> Result<Config, String> {
        let obj = payload.as_object().ok_or("discovery payload is not a JSON object")?;
        let text = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
        let name = text("name").ok_or("discovery payload has no name")?;
        let state_topic = text("state_topic").ok_or("discovery payload has no state_topic")?;
        let mut attributes = Map::new();
        for field in kind.attribute_fields() {
            if let Some(v) = obj.get(*field).filter(|v| !v.is_null()) {
                attributes.insert((*field).to_string(), v.clone());
            }
        }
        attributes.insert("friendly_name".into(), Value::String(name.clone()));
        Ok(Config {
            name,
            state_topic,
            value_template: text("value_template"),
            availability_topic: text("availability_topic"),
            payload_available: text("payload_available").unwrap_or_else(|| "online".into()),
            payload_not_available: text("payload_not_available").unwrap_or_else(|| "offline".into()),
            payload_on: text("payload_on").unwrap_or_else(|| "ON".into()),
            payload_off: text("payload_off").unwrap_or_else(|| "OFF".into()),
            attributes,
        })
    }

    /// Topics the entity must be subscribed to.
    pub fn topics(&self) -> Vec<&str> {
        let mut t = vec![self.state_topic.as_str()];
        if let Some(a) = self.availability_topic.as_deref() {
            if a != self.state_topic {
                t.push(a);
            }
        }
        t
    }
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
}

impl MqttEntity {
    pub fn new(kind: Kind, config: Config) -> Self {
        let available = config.availability_topic.is_none();
        MqttEntity { kind, config, available, value: None }
    }

    /// Apply a re-sent discovery payload. The entity keeps its value.
    pub fn reconfigure(&mut self, config: Config) {
        if config.availability_topic != self.config.availability_topic {
            self.available = config.availability_topic.is_none();
        }
        self.config = config;
    }

    pub fn state(&self) -> &str {
        if !self.available {
            "unavailable"
        } else {
            self.value.as_deref().unwrap_or("unknown")
        }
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
        if self.config.state_topic == topic {
            let value = if self.config.value_template.is_some() {
                match templates.render_value(template_key, payload) {
                    // A template that renders nothing means "no reading in this message".
                    Ok(v) if v.trim().is_empty() => None,
                    Ok(v) => Some(v),
                    Err(_) => None,
                }
            } else {
                Some(payload.to_string())
            };
            if let Some(value) = value {
                match self.kind {
                    Kind::Sensor => {
                        self.value = Some(value);
                        accepted = true;
                    }
                    Kind::BinarySensor => {
                        if value == self.config.payload_on {
                            self.value = Some("on".into());
                            accepted = true;
                        } else if value == self.config.payload_off {
                            self.value = Some("off".into());
                            accepted = true;
                        }
                    }
                }
            }
        }
        accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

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
    }
}

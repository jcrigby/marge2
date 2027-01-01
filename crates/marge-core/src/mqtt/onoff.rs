//! Binary sensors and switches: a state that is on or off, read from two
//! configured words.

use serde_json::{Map, Value};

use super::entity::Command;
use super::fields::Fields;
use super::json_light::Crash;
use super::names::{BINARY_SENSOR_CLASSES, SWITCH_CLASSES};
use super::platform::{Cx, Meta, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::call::Call;

/// The words a device uses for on and off in its state messages.
#[derive(Clone, Debug)]
pub struct Words {
    pub value_template: Option<String>,
    pub on: String,
    pub off: String,
}

impl Words {
    /// "on" or "off" for a state message, after any template; None for
    /// anything else, which is ignored.
    pub fn read(&self, value: &str) -> Option<&'static str> {
        if value == self.on {
            Some("on")
        } else if value == self.off {
            Some("off")
        } else {
            None
        }
    }

    /// Read a state message into `value`, as binary sensors and switches
    /// do. True when it was accepted.
    fn on_message(&self, value: &mut Option<String>, payload: &str, cx: &Cx) -> bool {
        let Some(said) = cx.read(self.value_template.is_some(), "", payload) else { return false };
        // The word a template renders for "no value".
        if said == "None" {
            *value = None;
            return true;
        }
        match self.read(&said) {
            Some(word) => {
                *value = Some(word.into());
                true
            }
            None => false,
        }
    }
}

/// How an entity that takes commands sends them.
#[derive(Clone, Debug)]
pub struct Commands {
    pub topic: String,
    /// No state feedback from the device: a command is assumed to have worked.
    pub optimistic: bool,
    pub retain: bool,
}

impl Commands {
    /// Read the command fields. Without a state topic the entity can only
    /// be optimistic.
    pub(super) fn parse(f: &Fields, state_topic: Option<&str>) -> Result<Commands, String> {
        let topic = f.text("command_topic")?.ok_or("discovery payload has no command_topic")?;
        Ok(Commands {
            topic,
            optimistic: f.flag("optimistic", false)? || state_topic.is_none(),
            retain: f.flag("retain", false)?,
        })
    }
}

/// A binary sensor: on or off, as the device says.
#[derive(Clone, Debug)]
pub struct BinarySensor {
    pub state_topic: String,
    /// The payloads are its state words.
    pub words: Words,
    pub force_update: bool,
    value: Option<String>,
}

impl Platform for BinarySensor {
    const META: Meta = Meta {
        domain: "binary_sensor",
        default_name: "MQTT Binary sensor",
        classes: BINARY_SENSOR_CLASSES,
        lowercase_class: false,
        reserved: &[],
        takes_commands: false,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<BinarySensor, String> {
        let state_topic = p.state_topic.take().ok_or("discovery payload has no state_topic")?;
        let words = Words {
            value_template: f.text("value_template")?,
            on: f.text("payload_on")?.unwrap_or_else(|| "ON".into()),
            off: f.text("payload_off")?.unwrap_or_else(|| "OFF".into()),
        };
        Ok(BinarySensor {
            state_topic,
            words,
            force_update: f.flag("force_update", false)?,
            value: None,
        })
    }

    fn state_topic(&self) -> Option<&str> {
        Some(&self.state_topic)
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        Tpl::value(&self.words.value_template).into_iter().collect()
    }

    fn carry_over(&mut self, old: &BinarySensor, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.value = old.value.clone();
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        if !topic_matches(&self.state_topic, topic) {
            return false;
        }
        let Some(said) = cx.read(self.words.value_template.is_some(), "", payload) else {
            return self.force_update;
        };
        if said == "None" {
            self.value = None;
            return true;
        }
        match self.words.read(&said) {
            Some(word) => {
                self.value = Some(word.into());
                true
            }
            None => self.force_update,
        }
    }

    fn shown(&self) -> Option<&str> {
        self.value.as_deref()
    }

    fn force_update(&self) -> bool {
        self.force_update
    }

    type Assumed = ();

    fn assumed(&self) {}

    fn set_assumed(&mut self, _: ()) {}
}

/// A switch: on or off, and told to turn on or off.
#[derive(Clone, Debug)]
pub struct Switch {
    pub state_topic: Option<String>,
    pub state: Words,
    pub commands: Commands,
    pub payload_on: String,
    pub payload_off: String,
    value: Option<String>,
}

impl Platform for Switch {
    const META: Meta = Meta {
        domain: "switch",
        default_name: "MQTT Switch",
        classes: SWITCH_CLASSES,
        lowercase_class: false,
        reserved: &[],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Switch, String> {
        let state_topic = p.state_topic.take();
        let commands = Commands::parse(f, state_topic.as_deref())?;
        let payload_on = f.text("payload_on")?.unwrap_or_else(|| "ON".into());
        let payload_off = f.text("payload_off")?.unwrap_or_else(|| "OFF".into());
        let state = Words {
            value_template: f.text("value_template")?,
            on: f.text("state_on")?.unwrap_or_else(|| payload_on.clone()),
            off: f.text("state_off")?.unwrap_or_else(|| payload_off.clone()),
        };
        Ok(Switch { state_topic, state, commands, payload_on, payload_off, value: None })
    }

    fn state_topic(&self) -> Option<&str> {
        self.state_topic.as_deref()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        Tpl::value(&self.state.value_template).into_iter().collect()
    }

    fn commands(&self) -> Option<&Commands> {
        Some(&self.commands)
    }

    fn carry_over(&mut self, old: &Switch, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.value = old.value.clone();
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic)) && self.state.on_message(&mut self.value, payload, cx)
    }

    fn shown(&self) -> Option<&str> {
        self.value.as_deref()
    }

    fn restore(&mut self, state: &str, _: &Map<String, Value>) {
        if self.commands.optimistic {
            self.value = Some(if state == "on" { "on" } else { "off" }.into());
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        let on = match call {
            Call::TurnOn(_) => true,
            Call::TurnOff(_) => false,
            Call::Toggle(_) => self.value.as_deref() != Some("on"),
            _ => return Ok(None),
        };
        let optimistic = self.commands.optimistic;
        if optimistic {
            self.value = Some(if on { "on" } else { "off" }.into());
        }
        let payload = if on { &self.payload_on } else { &self.payload_off };
        Ok(Some(cx.send(&self.commands, vec![(self.commands.topic.clone(), payload.clone())], optimistic, None)))
    }

    type Assumed = Option<String>;

    fn assumed(&self) -> Option<String> {
        self.value.clone()
    }

    fn set_assumed(&mut self, assumed: Option<String>) {
        self.value = assumed;
    }
}

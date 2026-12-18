//! Binary sensors and switches: a state that is on or off, read from two
//! configured words.

use super::fields::Fields;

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

/// A binary sensor's own configuration: the payloads are its state words.
pub(super) fn binary_sensor(f: &Fields) -> Result<Words, String> {
    Ok(Words {
        value_template: f.text("value_template")?,
        on: f.text("payload_on")?.unwrap_or_else(|| "ON".into()),
        off: f.text("payload_off")?.unwrap_or_else(|| "OFF".into()),
    })
}

/// A switch's own configuration.
#[derive(Clone, Debug)]
pub struct Switch {
    pub state: Words,
    pub commands: Commands,
    pub payload_on: String,
    pub payload_off: String,
}

impl Switch {
    pub(super) fn parse(f: &Fields, state_topic: Option<&str>) -> Result<Switch, String> {
        let commands = Commands::parse(f, state_topic)?;
        let payload_on = f.text("payload_on")?.unwrap_or_else(|| "ON".into());
        let payload_off = f.text("payload_off")?.unwrap_or_else(|| "OFF".into());
        let state = Words {
            value_template: f.text("value_template")?,
            on: f.text("state_on")?.unwrap_or_else(|| payload_on.clone()),
            off: f.text("state_off")?.unwrap_or_else(|| payload_off.clone()),
        };
        Ok(Switch { state, commands, payload_on, payload_off })
    }
}

//! What each domain of MQTT entity provides. The entity itself
//! ([`MqttEntity`](super::MqttEntity)) holds what every domain shares: its
//! name, its availability, the device's JSON attributes. Everything else,
//! configuration and state alike, belongs to the domain's own type, which
//! implements [`Platform`].

use std::borrow::Cow;

use serde_json::{Map, Value, json};

use super::entity::Command;
use super::fields::Fields;
use super::json_light::Crash;
use super::onoff::Commands;
use crate::call::Call;
use crate::template::Templates;

/// What is known of a domain before its payload is read.
pub struct Meta {
    /// The domain, as in entity ids and discovery topics.
    pub domain: &'static str,
    /// The name of an entity that has neither a name nor a naming device class.
    pub default_name: &'static str,
    /// The device classes the domain accepts, each with the name it lends.
    pub classes: &'static [(&'static str, Option<&'static str>)],
    /// The device class is lowercased before it is checked, as a number's is.
    pub lowercase_class: bool,
    /// JSON attributes a device may not set, beyond the common ones.
    pub reserved: &'static [&'static str],
    /// The entity can be told to do something, so it may be a config entity
    /// and need not have a state topic.
    pub takes_commands: bool,
}

/// What a domain's payload is read with, and what it adds to.
pub struct Parsing<'a> {
    pub device_class: Option<&'a str>,
    pub state_topic: Option<String>,
    /// Attributes describing what the entity can do. The device's JSON
    /// attributes may replace them.
    pub capabilities: &'a mut Map<String, Value>,
    /// Attributes nothing replaces.
    pub fixed: &'a mut Map<String, Value>,
}

/// One of a domain's templates.
pub struct Tpl<'a> {
    /// The discovery key it was given under, which says what it may use.
    pub key: Cow<'a, str>,
    /// What, added to the entity's key, names it in a [`Templates`] store.
    /// Empty for the template of the state topic.
    pub suffix: Cow<'a, str>,
    pub source: &'a str,
}

/// The suffix of a number's or a select's command template.
pub const COMMAND_SUFFIX: &str = "\u{1}command";

impl<'a> Tpl<'a> {
    /// The template for the state topic.
    pub fn value(source: &'a Option<String>) -> Option<Tpl<'a>> {
        source.as_deref().map(|source| Tpl { key: "value_template".into(), suffix: "".into(), source })
    }

    /// The template for a number's or a select's commands.
    pub fn command(source: &'a Option<String>) -> Option<Tpl<'a>> {
        source.as_deref().map(|source| Tpl { key: "command_template".into(), suffix: COMMAND_SUFFIX.into(), source })
    }
}

/// What a domain needs from its entity to read a message or carry out a call.
pub struct Cx<'a> {
    pub templates: &'a Templates,
    /// The key the entity's templates are stored under.
    pub key: &'a str,
    pub entity_id: &'a str,
    /// The entity's own name, which command templates see.
    pub name: &'a Option<String>,
    pub qos: u8,
    /// Current UTC ISO-8601 timestamp (used by `button.press`), supplied by the caller.
    pub now: &'a str,
}

impl Cx<'_> {
    /// Apply the template stored under `suffix`, if `template` says there
    /// is one. None when it cannot be rendered.
    pub fn read<'p>(&self, template: bool, suffix: &str, payload: &'p str) -> Option<Cow<'p, str>> {
        if !template {
            return Some(Cow::Borrowed(payload));
        }
        self.templates.render_value(&format!("{}{suffix}", self.key), payload).ok().map(Cow::Owned)
    }

    /// [`read`](Self::read) with extra template variables (e.g. cover `config_attributes`).
    pub fn read_with<'p>(&self, template: bool, suffix: &str, payload: &'p str, extra: Map<String, Value>) -> Option<Cow<'p, str>> {
        if !template {
            return Some(Cow::Borrowed(payload));
        }
        self.templates
            .render_value_with(&format!("{}{suffix}", self.key), payload, extra)
            .ok()
            .map(Cow::Owned)
    }

    /// [`read`](Self::read), except that a template that cannot be rendered
    /// leaves the payload as it came.
    pub fn read_or_keep<'p>(&self, template: bool, suffix: &str, payload: &'p str) -> Cow<'p, str> {
        self.read(template, suffix, payload).unwrap_or(Cow::Borrowed(payload))
    }

    /// Render the command template stored under `suffix` with `value`, the
    /// extra `vars`, and the entity's id and name.
    pub fn render_command(&self, suffix: &str, value: minijinja::Value, mut vars: Map<String, Value>) -> Result<String, String> {
        vars.insert("entity_id".into(), json!(self.entity_id));
        vars.insert("name".into(), json!(self.name));
        self.templates.render_command(&format!("{}{suffix}", self.key), value, vars)
    }

    /// A command sending `messages` with explicit `retain`.
    pub fn send_raw(&self, retain: bool, messages: Vec<(String, String)>, write_state: bool, error: Option<String>) -> Command {
        Command { messages, qos: self.qos, retain, write_state, error, refused: None }
    }

    /// A command refused before anything is sent, with the oracle's message.
    pub fn refuse_raw(&self, message: String) -> Command {
        Command { refused: Some(message), ..self.send_raw(false, vec![], false, None) }
    }

    /// A command sending `messages` the way `commands` says.
    pub fn send(&self, commands: &Commands, messages: Vec<(String, String)>, write_state: bool, error: Option<String>) -> Command {
        self.send_raw(commands.retain, messages, write_state, error)
    }

    /// A command refused before anything is sent, with the oracle's message.
    pub fn refuse(&self, commands: &Commands, message: String) -> Command {
        Command { refused: Some(message), ..self.send(commands, vec![], false, None) }
    }
}

/// When a part of what an optimistic command assumed is taken on. The
/// oracle writes the state only once all the command's messages are out,
/// but a basic light takes on its brightness and colour sooner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// As the command's first message goes out, or once all are when it
    /// sends none.
    FirstSent,
    /// Once all its messages are out, after [`FirstSent`](Self::FirstSent).
    AllSent,
}

/// A domain's configuration and state.
pub trait Platform: Sized {
    const META: Meta;

    /// The part of the state a command may assume without hearing from the
    /// device: on or off, a value, a light's brightness and colour. `()`
    /// for a domain that takes no commands.
    type Assumed: Clone + std::fmt::Debug + Send + Sync + 'static;

    /// The name of an unnamed entity, which may depend on its payload.
    fn default_name(_f: &Fields) -> Result<&'static str, String> {
        Ok(Self::META.default_name)
    }

    /// Read the domain's fields, adding its attributes to `p`.
    fn parse(f: &Fields, p: &mut Parsing) -> Result<Self, String>;

    /// The topic the device reports the entity's state on.
    fn state_topic(&self) -> Option<&str>;

    /// Other topics the domain reads.
    fn other_topics(&self) -> Vec<&str> {
        vec![]
    }

    /// The domain's templates, the state topic's first.
    fn templates(&self) -> Vec<Tpl<'_>>;

    /// How the entity sends commands, if it takes any.
    fn commands(&self) -> Option<&Commands> {
        None
    }

    /// Whether the entity advertises `assumed_state: true`.
    fn assumed_state(&self) -> bool {
        self.commands().is_some_and(|c| c.optimistic)
    }

    /// Take over the state of the entity a re-sent discovery payload replaces.
    fn carry_over(&mut self, old: &Self, capabilities: &mut Map<String, Value>, fixed: &mut Map<String, Value>);

    /// Read a message on `topic`, which may be none of the domain's. True
    /// when it changed the state and the state should be written.
    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool;

    /// The state shown while the entity is available; None is unknown.
    fn shown(&self) -> Option<&str>;

    /// False when the last reading left nothing that could be shown.
    fn writable(&self) -> bool {
        true
    }

    /// Whether unchanged state writes still fire `state_changed`.
    fn force_update(&self) -> bool {
        false
    }

    /// Add what the entity is doing to its attributes, while it is available.
    fn attributes(&self, _a: &mut Map<String, Value>) {}

    /// Carry out `call`. None when the domain does not take it.
    fn command(&mut self, _call: &Call, _cx: &Cx) -> Result<Option<Command>, Crash> {
        Ok(None)
    }

    /// Take on what the entity showed before a restart, `state` and its
    /// `attributes` as saved then, where the oracle does: for the parts the
    /// entity assumes rather than hears from its device.
    fn restore(&mut self, _state: &str, _attributes: &Map<String, Value>) {}

    /// The part of the state a command may assume, as it is now.
    fn assumed(&self) -> Self::Assumed;

    /// Set the part of the state a command may assume, all of it.
    fn set_assumed(&mut self, assumed: Self::Assumed);

    /// Intermediate optimistic snapshots queued during a compound command
    /// (such as `fan.turn_on` with percentage/preset or `climate.set_temperature`
    /// with `hvac_mode`), written in order before the final assumed state.
    fn take_intermediates(&mut self) -> Vec<Self::Assumed> {
        vec![]
    }

    /// Take on what a command assumed, `now`, as far as the domain does at
    /// `moment`; `was` is what the entity had before the command. By
    /// default all of it once the messages are out, even what did not
    /// change, so that it overrides a command that landed in between.
    fn assume(&mut self, now: &Self::Assumed, _was: &Self::Assumed, moment: Moment) {
        if moment == Moment::AllSent {
            self.set_assumed(now.clone());
        }
    }
}

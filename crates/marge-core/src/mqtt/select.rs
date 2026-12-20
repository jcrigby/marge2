//! Selects: one of a fixed list of options, which can be chosen.

use serde_json::{Map, Value, json};

use super::entity::Command;
use super::fields::Fields;
use super::json_light::Crash;
use super::onoff::Commands;
use super::platform::{COMMAND_SUFFIX, Cx, Meta, Parsing, Platform, Tpl};
use super::topic_matches;
use crate::call::Call;
use crate::number::py_is_space;

/// A select: its options and the one chosen.
#[derive(Clone, Debug)]
pub struct Select {
    pub state_topic: Option<String>,
    pub value_template: Option<String>,
    pub command_template: Option<String>,
    pub commands: Commands,
    pub options: Vec<String>,
    value: Option<String>,
}

impl Platform for Select {
    const META: Meta = Meta {
        domain: "select",
        default_name: "MQTT Select",
        classes: &[],
        lowercase_class: false,
        reserved: &["options"],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Select, String> {
        let state_topic = p.state_topic.take();
        let commands = Commands::parse(f, state_topic.as_deref())?;
        let options: Vec<String> = match f.get("options") {
            None => return Err("a select has no options".into()),
            Some(Value::Array(items)) if !items.is_empty() => items
                .iter()
                .map(|o| o.as_str().map(str::to_string))
                .collect::<Option<_>>()
                .ok_or("select options other than text are not implemented")?,
            Some(_) => return Err("select options other than a non-empty list are not implemented".into()),
        };
        p.capabilities.insert("options".into(), json!(options));
        Ok(Select {
            state_topic,
            value_template: f.text("value_template")?,
            command_template: f.text("command_template")?,
            commands,
            options,
            value: None,
        })
    }

    fn state_topic(&self) -> Option<&str> {
        self.state_topic.as_deref()
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        Tpl::value(&self.value_template).into_iter().chain(Tpl::command(&self.command_template)).collect()
    }

    fn commands(&self) -> Option<&Commands> {
        Some(&self.commands)
    }

    fn carry_over(&mut self, old: &Select, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.value = old.value.clone();
    }

    fn on_message(&mut self, topic: &str, payload: &str, cx: &Cx) -> bool {
        if !self.state_topic.as_deref().is_some_and(|t| topic_matches(t, topic)) {
            return false;
        }
        // Rendered without a default: a template that fails leaves the
        // payload as it came.
        match self.read(&cx.read_or_keep(self.value_template.is_some(), "", payload)) {
            Some(v) => {
                self.value = v;
                true
            }
            None => false,
        }
    }

    /// An option no longer offered shows as unknown.
    fn shown(&self) -> Option<&str> {
        self.value.as_deref().filter(|v| self.options.iter().any(|o| o == v))
    }

    /// Whatever the state was, even unknown: an option not offered shows
    /// as unknown.
    fn restore(&mut self, state: &str, _: &Map<String, Value>) {
        if self.commands.optimistic {
            self.value = Some(state.to_string());
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        let option = match self.choose(call, self.value.as_deref(), cx.entity_id) {
            None => return Ok(None),
            Some(Ok(o)) => o,
            Some(Err(message)) => return Ok(Some(cx.refuse(&self.commands, message))),
        };
        let payload = match &self.command_template {
            Some(_) => cx.render_command(COMMAND_SUFFIX, minijinja::Value::from(option.as_str()), Map::new()),
            None => Ok(option.clone()),
        };
        let optimistic = self.commands.optimistic;
        Ok(Some(match payload {
            Err(e) => cx.send(&self.commands, vec![], false, Some(e)),
            Ok(p) => {
                if optimistic {
                    self.value = Some(option);
                }
                cx.send(&self.commands, vec![(self.commands.topic.clone(), p)], optimistic, None)
            }
        }))
    }

    type Assumed = Option<String>;

    fn assumed(&self) -> Option<String> {
        self.value.clone()
    }

    fn set_assumed(&mut self, assumed: Option<String>) {
        self.value = assumed;
    }
}

impl Select {
    /// What a state message, after any template, does: None to ignore it,
    /// Some(None) to clear the option, Some(Some(option)) to choose one.
    pub fn read(&self, payload: &str) -> Option<Option<String>> {
        if payload.chars().all(py_is_space) {
            return None;
        }
        if payload.to_lowercase() == "none" {
            return Some(None);
        }
        self.options.iter().any(|o| o == payload).then(|| Some(payload.to_string()))
    }

    /// The option `call` chooses, given the current one; or the oracle's
    /// message when the call names an option that is not offered. None for
    /// a call that is not a select's.
    pub fn choose(&self, call: &Call, current: Option<&str>, entity_id: &str) -> Option<Result<String, String>> {
        let n = self.options.len();
        let index = |i: usize| self.options[i].clone();
        let offset = |by: isize, cycle: bool| {
            let at = current.and_then(|c| self.options.iter().position(|o| o == c)).unwrap_or(0) as isize + by;
            if cycle { at.rem_euclid(n as isize) as usize } else { at.clamp(0, n as isize - 1) as usize }
        };
        Some(Ok(match call {
            Call::SelectFirst => index(0),
            Call::SelectLast => index(n - 1),
            Call::SelectNext { .. } if current.is_none() => index(0),
            Call::SelectPrevious { .. } if current.is_none() => index(n - 1),
            Call::SelectNext { cycle } => index(offset(1, *cycle)),
            Call::SelectPrevious { cycle } => index(offset(-1, *cycle)),
            Call::SelectOption(option) => {
                if !self.options.iter().any(|o| o == option) {
                    return Some(Err(format!(
                        "Option {option} is not valid for entity {entity_id}, valid options are: {}",
                        self.options.join(", ")
                    )));
                }
                option.clone()
            }
            _ => return None,
        }))
    }
}

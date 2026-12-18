//! Selects: one of a fixed list of options, which can be chosen.

use serde_json::{Map, Value, json};

use super::fields::Fields;
use super::onoff::Commands;
use crate::number::py_is_space;

/// A select's own configuration.
#[derive(Clone, Debug)]
pub struct Select {
    pub value_template: Option<String>,
    pub command_template: Option<String>,
    pub commands: Commands,
    pub options: Vec<String>,
}

impl Select {
    pub(super) fn parse(f: &Fields, state_topic: Option<&str>, capabilities: &mut Map<String, Value>) -> Result<Select, String> {
        let commands = Commands::parse(f, state_topic)?;
        let options: Vec<String> = match f.get("options") {
            None => return Err("a select has no options".into()),
            Some(Value::Array(items)) if !items.is_empty() => items
                .iter()
                .map(|o| o.as_str().map(str::to_string))
                .collect::<Option<_>>()
                .ok_or("select options other than text are not implemented")?,
            Some(_) => return Err("select options other than a non-empty list are not implemented".into()),
        };
        capabilities.insert("options".into(), json!(options));
        Ok(Select {
            value_template: f.text("value_template")?,
            command_template: f.text("command_template")?,
            commands,
            options,
        })
    }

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

    /// The option a select service chooses, given the current one; or the
    /// oracle's message when the call names an option that is not offered.
    pub fn choose(&self, service: &str, current: Option<&str>, option: Option<&str>, cycle: bool, entity_id: &str) -> Result<String, String> {
        let n = self.options.len();
        let index = |i: usize| self.options[i].clone();
        let offset = |by: isize| {
            let at = current.and_then(|c| self.options.iter().position(|o| o == c)).unwrap_or(0) as isize + by;
            if cycle { at.rem_euclid(n as isize) as usize } else { at.clamp(0, n as isize - 1) as usize }
        };
        Ok(match service {
            "select_first" => index(0),
            "select_last" => index(n - 1),
            "select_next" if current.is_none() => index(0),
            "select_previous" if current.is_none() => index(n - 1),
            "select_next" => index(offset(1)),
            "select_previous" => index(offset(-1)),
            _ => {
                let option = option.unwrap_or_default();
                if !self.options.iter().any(|o| o == option) {
                    return Err(format!(
                        "Option {option} is not valid for entity {entity_id}, valid options are: {}",
                        self.options.join(", ")
                    ));
                }
                option.to_string()
            }
        })
    }
}

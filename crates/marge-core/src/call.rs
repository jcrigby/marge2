//! What a service call asks an entity to do, once its data has passed the
//! service's checks.

use crate::light::Params;

/// One validated service call, as the entity it reaches sees it.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// `turn_on`, with a light's arguments; a switch's are empty.
    TurnOn(Params),
    /// `turn_off`, with a light's arguments; a switch's are empty.
    TurnOff(Params),
    /// `toggle`: a light's arguments are those of `turn_on`.
    Toggle(Params),
    /// `number.set_value`: a finite float.
    SetValue(f64),
    /// `select.select_option`: the option, as text.
    SelectOption(String),
    SelectFirst,
    SelectLast,
    /// `select.select_next`: past the last option, back to the first.
    SelectNext { cycle: bool },
    /// `select.select_previous`: before the first option, on to the last.
    SelectPrevious { cycle: bool },
    /// `mqtt.publish`, which is to no entity.
    Publish { topic: String, payload: String, qos: u8, retain: bool },
}

impl Call {
    /// The service's name in its domain.
    pub fn service(&self) -> &'static str {
        match self {
            Call::TurnOn(_) => "turn_on",
            Call::TurnOff(_) => "turn_off",
            Call::Toggle(_) => "toggle",
            Call::SetValue(_) => "set_value",
            Call::SelectOption(_) => "select_option",
            Call::SelectFirst => "select_first",
            Call::SelectLast => "select_last",
            Call::SelectNext { .. } => "select_next",
            Call::SelectPrevious { .. } => "select_previous",
            Call::Publish { .. } => "publish",
        }
    }
}

#[cfg(test)]
impl Call {
    /// `turn_on`, `turn_off` or `toggle` by name, for tests that pick one.
    pub(crate) fn named(service: &str, params: Params) -> Call {
        match service {
            "turn_on" => Call::TurnOn(params),
            "turn_off" => Call::TurnOff(params),
            "toggle" => Call::Toggle(params),
            other => panic!("{other} is not turn_on, turn_off or toggle"),
        }
    }
}

//! Automations: when a trigger fires and the conditions hold, run the actions.
//!
//! This module only decides; it performs no service calls and writes no
//! state. Anything in a config that is not implemented is a parse error, so
//! an automation either behaves like the oracle's or does not load.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveTime, TimeDelta, Timelike, Utc};
use serde_json::{Map, Value, json};

use crate::state::{Event, EventData, State, called_ids, entity_ids, py_eq};
use crate::template::home::{self, Cause};
use crate::template::{is_template, literal, vet_in_automation_with, vet_in_script};
use crate::zone::Zone;

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    /// An entity's state, or one attribute of it, changed; removal counts,
    /// as no state. With `from` or `to`, attribute-only changes do not count.
    /// An attribute trigger takes neither `from` nor `to` for now. With
    /// `hold` (`for:`), the change starts the automation only if the
    /// entity keeps it that long (see [`Hold`]).
    State {
        entity_ids: Vec<String>,
        from: Option<Vec<String>>,
        to: Option<Vec<String>>,
        attribute: Option<String>,
        hold: Option<Duration>,
    },
    Event { event_type: String },
    /// The clock reached one of these times.
    Time { at: Vec<TimeOfDay> },
}

const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// A time of day, in the home's time zone, at which a time trigger starts
/// its automation, and the days it does so.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeOfDay {
    time: NaiveTime,
    /// From Monday.
    days: [bool; 7],
}

impl TimeOfDay {
    /// The next time clocks in `zone` show this time of day, on any day;
    /// the second `now` is in counts whole. On the day they go forward past
    /// it, it does not come; on the day they go back over it, it comes twice.
    pub fn next(&self, now: DateTime<Utc>, zone: &Zone) -> DateTime<Utc> {
        let second = now.with_nanosecond(0).unwrap_or(now);
        let today = zone.shown(second).date();
        // From the day before, as clocks can go back over midnight; for more
        // than a day or two only where a zone has skipped whole days.
        (-1..=7)
            .filter_map(|ahead| today.checked_add_signed(TimeDelta::days(ahead)))
            .flat_map(|date| zone.times(date.and_time(self.time)))
            .flatten()
            .find(|at| *at >= second)
            .unwrap_or(second + TimeDelta::days(1))
    }

    /// Whether the automation starts on the day it is in `zone` at `now`.
    /// Read when the timer rings, as on the oracle: a late ring is judged
    /// by the day it is.
    pub fn on_day(&self, now: DateTime<Utc>, zone: &Zone) -> bool {
        self.days[zone.shown(now).weekday().num_days_from_monday() as usize]
    }
}

/// What a state trigger with `for:` waits on after a matching change:
/// the entity must keep showing the value it changed to or, with `from`
/// alone, must not go back to the value it left. Any change to the entity
/// that breaks this, its removal included, cancels the wait.
#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    pub entity_id: String,
    pub attribute: Option<String>,
    /// Keep away from this value, rather than keep it.
    pub away: bool,
    pub value: Option<Value>,
    pub period: Duration,
}

impl Hold {
    /// Whether the entity, now `state` (None once removed), still holds.
    pub fn holds(&self, state: Option<&State>) -> bool {
        let Some(state) = state else { return false };
        let now = value_of(state, self.attribute.as_deref());
        let same = match (&now, &self.value) {
            (None, None) => true,
            (Some(a), Some(b)) => py_eq(a, b),
            _ => false,
        };
        same != self.away
    }
}

/// The trigger's view of a state: its state, or one attribute of it,
/// where absent and null are both none.
fn value_of(state: &State, attribute: Option<&str>) -> Option<Value> {
    match attribute {
        None => Some(Value::String(state.state.clone())),
        Some(name) => state.attributes.get(name).filter(|v| !v.is_null()).cloned(),
    }
}

/// A trigger that matched an event: its description, and what it waits
/// on first, if it has `for:`.
#[derive(Clone, Debug, PartialEq)]
pub struct Fired {
    /// Its place among the triggers.
    pub index: usize,
    pub source: String,
    pub hold: Option<Hold>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    /// Every listed entity is in one of the listed states.
    State { entity_ids: Vec<String>, states: Vec<String> },
    /// The template prints `true`, in any case.
    Template(String),
}

/// Variables declared in a `variables:` mapping, in insertion order.
pub type Variables = Map<String, Value>;

/// What a trigger is called in `trigger`, plus any trigger-level `variables:`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Named {
    pub id: Option<String>,
    pub alias: Option<String>,
    pub variables: Variables,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServiceAction {
    pub domain: String,
    pub service: String,
    /// `data` with `target` folded in, the way the call is announced on the bus.
    pub data: Map<String, Value>,
    /// The entities it is for, where a template names them.
    pub target: Option<Value>,
    /// Whether anything in it is a template.
    pub templated: bool,
    /// The text templates printed for values in `data` that it stood for a
    /// list or mapping. Where a service takes text, it takes this.
    pub printed: Map<String, Value>,
}

/// A sequence of actions shared across runs without cloning.
pub type Sequence = Arc<[Action]>;

/// Deepest nesting of `if` / `choose` / `repeat` sequences accepted at load time.
const MAX_ACTION_DEPTH: usize = 64;

/// One branch of a `choose` action.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub conditions: Vec<Condition>,
    pub sequence: Sequence,
}

/// How a `repeat` action determines its iterations.
#[derive(Clone, Debug, PartialEq)]
pub enum RepeatKind {
    /// Fixed whole number or template evaluating to an integer.
    Count(Value),
    /// List of values (which may contain templates) or a template evaluating to a list.
    ForEach(Value),
    /// Conditions checked before each iteration.
    While(Vec<Condition>),
    /// Conditions checked after each iteration.
    Until(Vec<Condition>),
}

/// A `repeat` action block.
#[derive(Clone, Debug, PartialEq)]
pub struct Repeat {
    pub kind: RepeatKind,
    pub sequence: Sequence,
}

/// One step of an automation's run.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Call(Box<ServiceAction>),
    /// Wait this long before the next action.
    Delay(Duration),
    /// Wait until one of the triggers fires.
    WaitForTrigger(Wait),
    /// Check a condition; if it does not hold, end the current sequence.
    Condition(Condition),
    /// Run `then` if every condition holds, else `otherwise` if present.
    If {
        conditions: Vec<Condition>,
        then: Sequence,
        otherwise: Option<Sequence>,
    },
    /// Run the first choice whose conditions all hold, else `default` if present.
    Choose {
        choices: Vec<Choice>,
        default: Option<Sequence>,
    },
    /// Set or update run-level variables sequentially.
    Variables(Variables),
    /// Repeat a sequence by count, for_each, while, or until.
    Repeat(Box<Repeat>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Wait {
    pub triggers: Vec<Trigger>,
    /// The longest to wait; None for ever.
    pub timeout: Option<Duration>,
    /// Whether the run goes on when that has passed, rather than ends.
    pub continue_on_timeout: bool,
}

#[derive(Clone, Debug)]
pub struct Automation {
    pub id: Option<String>,
    pub alias: String,
    pub mode: String,
    /// Runs allowed at once, queued ones included. The oracle keeps it for
    /// every mode and uses it in `queued` and `parallel`.
    pub max: u32,
    /// Whether a run refused for `mode` or `max` is logged.
    pub log_refused_runs: bool,
    /// On or off at start, whatever it was when Marge stopped. None keeps
    /// what it was, or on.
    pub initial_state: Option<bool>,
    pub triggers: Vec<Trigger>,
    /// The triggers' ids, aliases, and trigger-level variables.
    pub names: Vec<Named>,
    /// Automation-level `variables:`, evaluated before conditions.
    pub variables: Variables,
    pub conditions: Vec<Condition>,
    pub actions: Sequence,
    /// Whether a variable, condition, or action is a template, which may read
    /// `trigger`.
    pub templated: bool,
    /// The configuration as written, but for `service`. An automation without an id is told
    /// apart from others at a reload by its alias and this, as the oracle
    /// tells them apart.
    pub raw: Value,
}

/// A string or a list of strings.
fn strings(v: &Value) -> Option<Vec<String>> {
    match v {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string)).collect(),
        _ => None,
    }
}

pub(crate) fn only_keys(obj: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), String> {
    match obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(format!("{what}: option `{k}` is not implemented")),
        None => Ok(()),
    }
}

/// The items under `key`; one item stands for a list of it.
pub(crate) fn list<'a>(obj: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    match obj.get(key) {
        None | Some(Value::Null) => &[],
        Some(Value::Array(a)) => a,
        Some(one) => std::slice::from_ref(one),
    }
}

/// Give `old`, the name a key had in earlier releases and may still have,
/// its present one. Both at once are refused, as on the oracle.
fn rename(obj: &mut Map<String, Value>, old: &str, new: &str) -> Result<(), String> {
    if !obj.contains_key(old) {
        return Ok(());
    }
    if obj.contains_key(new) {
        return Err(format!("both `{old}` and `{new}` are given"));
    }
    if let Some(v) = obj.remove(old) {
        obj.insert(new.to_string(), v);
    }
    Ok(())
}

/// Normalize `service` -> `action` recursively across a sequence value.
fn normalize_actions(v: &mut Value, depth: usize) {
    if depth > MAX_ACTION_DEPTH {
        return;
    }
    let actions: &mut [Value] = match v {
        Value::Array(several) => several,
        one => std::slice::from_mut(one),
    };
    for action in actions.iter_mut().filter_map(Value::as_object_mut) {
        // Parsing refuses an action that has both.
        let _ = rename(action, "service", "action");
        for key in ["then", "else", "default"] {
            if let Some(sub) = action.get_mut(key) {
                normalize_actions(sub, depth + 1);
            }
        }
        if let Some(choose) = action.get_mut("choose") {
            let choices: &mut [Value] = match choose {
                Value::Array(several) => several,
                one => std::slice::from_mut(one),
            };
            for choice in choices.iter_mut().filter_map(Value::as_object_mut) {
                if let Some(seq) = choice.get_mut("sequence") {
                    normalize_actions(seq, depth + 1);
                }
            }
        }
        if let Some(repeat) = action.get_mut("repeat").and_then(Value::as_object_mut)
            && let Some(seq) = repeat.get_mut("sequence")
        {
            normalize_actions(seq, depth + 1);
        }
    }
}

/// The configuration two loads are compared by. The oracle renames an
/// action's `service` in the very mapping it compares, so that spelling
/// makes no difference to a reload; the others do.
pub(crate) fn compared(v: &Value) -> Value {
    let mut v = v.clone();
    for key in ["action", "actions", "sequence"] {
        if let Some(sub) = v.get_mut(key) {
            normalize_actions(sub, 0);
        }
    }
    v
}

fn conditions_templated(conditions: &[Condition]) -> bool {
    conditions.iter().any(|c| matches!(c, Condition::Template(_)))
}

pub(crate) fn actions_templated(actions: &[Action]) -> bool {
    actions.iter().any(|a| match a {
        Action::Call(c) => c.templated,
        Action::Delay(_) | Action::WaitForTrigger(_) => false,
        Action::Condition(c) => matches!(c, Condition::Template(_)),
        Action::If { conditions, then, otherwise } => {
            conditions_templated(conditions)
                || actions_templated(then)
                || otherwise.as_deref().is_some_and(actions_templated)
        }
        Action::Choose { choices, default } => {
            choices.iter().any(|c| conditions_templated(&c.conditions) || actions_templated(&c.sequence))
                || default.as_deref().is_some_and(actions_templated)
        }
        Action::Variables(vars) => vars.values().any(has_template),
        Action::Repeat(rep) => {
            let head = match &rep.kind {
                RepeatKind::Count(v) | RepeatKind::ForEach(v) => has_template(v),
                RepeatKind::While(c) | RepeatKind::Until(c) => conditions_templated(c),
            };
            head || actions_templated(&rep.sequence)
        }
    })
}

pub(crate) fn visit_sequence_calls(actions: &[Action], f: &mut impl FnMut(&ServiceAction) -> Result<(), String>) -> Result<(), String> {
    for action in actions {
        match action {
            Action::Call(call) => f(call)?,
            Action::Delay(_) | Action::WaitForTrigger(_) | Action::Condition(_) | Action::Variables(_) => {}
            Action::If { then, otherwise, .. } => {
                visit_sequence_calls(then, f)?;
                if let Some(else_seq) = otherwise {
                    visit_sequence_calls(else_seq, f)?;
                }
            }
            Action::Choose { choices, default } => {
                for choice in choices {
                    visit_sequence_calls(&choice.sequence, f)?;
                }
                if let Some(default_seq) = default {
                    visit_sequence_calls(default_seq, f)?;
                }
            }
            Action::Repeat(rep) => visit_sequence_calls(&rep.sequence, f)?,
        }
    }
    Ok(())
}

/// Approximate heap size of a JSON value, for bounding run-variable memory.
pub fn value_bytes(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => 16,
        Value::String(s) => 24 + s.len(),
        Value::Array(a) => 24 + a.iter().map(value_bytes).sum::<usize>(),
        Value::Object(m) => 24 + m.iter().map(|(k, v)| 24 + k.len() + value_bytes(v)).sum::<usize>(),
    }
}

/// Recursively render every template string in `v` into a typed JSON value
/// (as HA's `render_complex(..., parse_result=True)` does), failing loudly if
/// the cumulative size exceeds `budget`.
pub fn render_value(
    v: &Value,
    budget: &mut usize,
    render: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Result<Value, String> {
    let charge = |size: usize, budget: &mut usize| -> Result<(), String> {
        if size > *budget {
            return Err("rendered value exceeds memory limit".into());
        }
        *budget -= size;
        Ok(())
    };
    match v {
        Value::String(s) if is_template(s) => {
            let text = render(s)?;
            let val = literal::value(&text)?;
            charge(value_bytes(&val), budget)?;
            Ok(val)
        }
        Value::Array(a) => {
            charge(24, budget)?;
            let mut items = Vec::with_capacity(a.len());
            for x in a {
                items.push(render_value(x, budget, render)?);
            }
            Ok(Value::Array(items))
        }
        Value::Object(m) => {
            charge(24, budget)?;
            let mut out = Map::with_capacity(m.len());
            for (k, val) in m {
                charge(24 + k.len(), budget)?;
                let rendered = render_value(val, budget, render)?;
                out.insert(k.clone(), rendered);
            }
            Ok(Value::Object(out))
        }
        other => {
            charge(value_bytes(other), budget)?;
            Ok(other.clone())
        }
    }
}

/// Whether every condition in `conditions` holds. `render` gives a template's
/// text, or None where it fails, which holds for nothing.
pub fn conditions_hold(
    conditions: &[Condition],
    state_of: &dyn Fn(&str) -> Option<String>,
    render: &mut dyn FnMut(&str) -> Option<String>,
) -> bool {
    conditions.iter().all(|c| match c {
        Condition::Template(source) => render(source).is_some_and(|text| text.to_lowercase() == "true"),
        Condition::State { entity_ids, states } => {
            entity_ids.iter().all(|e| state_of(e).is_some_and(|s| states.contains(&s)))
        }
    })
}

impl Automation {
    pub fn parse(v: &Value) -> Result<Automation, String> {
        let mut obj = v.as_object().ok_or("automation is not a mapping")?.clone();
        for (old, new) in [("trigger", "triggers"), ("condition", "conditions"), ("action", "actions")] {
            rename(&mut obj, old, new)?;
        }
        let obj = &obj;
        only_keys(
            obj,
            &[
                "id",
                "alias",
                "description",
                "initial_state",
                "mode",
                "max",
                "max_exceeded",
                "variables",
                "triggers",
                "conditions",
                "actions",
            ],
            "automation",
        )?;
        let alias = obj.get("alias").and_then(Value::as_str).ok_or("automation has no alias")?.to_string();
        // The oracle's schema takes only text, and leaves out an automation
        // with any other id (`automation_ids`).
        let id = match obj.get("id") {
            None => None,
            Some(Value::String(id)) => Some(id.clone()),
            Some(other) => return Err(format!("automation `{alias}`: id must be text, not {other}")),
        };
        let triggers = list(obj, "triggers").iter().map(parse_named_trigger).collect::<Result<Vec<_>, _>>()?;
        let (names, triggers): (Vec<Named>, Vec<Trigger>) = triggers.into_iter().unzip();
        let mut allowed = AllowedVars::known(vec!["trigger".to_string()]);
        for named in &names {
            for k in named.variables.keys() {
                allowed.push(k);
            }
        }
        let variables = match obj.get("variables") {
            None => Variables::new(),
            Some(v) => parse_variables(v, &mut allowed)?,
        };
        let conditions = list(obj, "conditions")
            .iter()
            .map(|c| parse_condition_with(c, &allowed))
            .collect::<Result<Vec<_>, _>>()?;
        let actions = parse_sequence(list(obj, "actions"), 0, &mut allowed)?;
        let templated = names.iter().any(|n| n.variables.values().any(has_template))
            || variables.values().any(has_template)
            || conditions_templated(&conditions)
            || actions_templated(&actions);
        Ok(Automation {
            raw: compared(v),
            id,
            alias,
            mode: parse_mode(obj.get("mode"))?,
            max: parse_max(obj.get("max"))?,
            log_refused_runs: parse_max_exceeded(obj.get("max_exceeded"))?,
            initial_state: match obj.get("initial_state") {
                None => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(v) => return Err(format!("initial_state {v} other than true or false is not implemented")),
            },
            triggers,
            names,
            variables,
            conditions,
            actions,
            templated,
        })
    }

    /// Visit every service call in this automation, including nested branches.
    pub fn visit_calls(&self, f: &mut impl FnMut(&ServiceAction) -> Result<(), String>) -> Result<(), String> {
        visit_sequence_calls(&self.actions, f)
    }

    /// The times of day that start this automation, with their triggers'
    /// places.
    pub fn times(&self) -> Vec<(usize, TimeOfDay)> {
        times(&self.triggers)
    }

    /// The triggers `event` fires, in the order configured, each described
    /// the way the `automation_triggered` event reports it. Each one starts
    /// a run of its own, as on the oracle.
    pub fn triggered_by(&self, event: &Event) -> Vec<Fired> {
        triggered_by(&self.triggers, event)
    }

    /// `trigger` as the templates see it, for the trigger at `index`; None
    /// if there are no templates to.
    pub fn trigger(&self, index: usize, source: &str, cause: &Cause) -> Option<minijinja::Value> {
        let named = self.names.get(index).filter(|_| self.templated)?;
        Some(home::trigger(index, named.id.as_deref(), named.alias.as_deref(), source, cause))
    }

    /// `trigger` for one that `event` fired.
    pub fn trigger_of(&self, fired: &Fired, event: &Event) -> Option<minijinja::Value> {
        let cause = match (self.triggers.get(fired.index)?, &event.data) {
            (Trigger::State { attribute, .. }, EventData::StateChanged { entity_id, old_state, new_state }) => Cause::State {
                entity_id,
                from: old_state.as_ref(),
                to: new_state.as_ref(),
                hold: fired.hold.as_ref().map(|h| h.period),
                attribute: attribute.as_deref(),
            },
            _ => Cause::Event(event),
        };
        self.trigger(fired.index, &fired.source, &cause)
    }

    /// Whether every condition holds. `render` gives a template's text, or
    /// None where it fails, which holds for nothing.
    pub fn conditions_hold(
        &self, state_of: &dyn Fn(&str) -> Option<String>, render: &mut dyn FnMut(&str) -> Option<String>,
    ) -> bool {
        conditions_hold(&self.conditions, state_of, render)
    }
}

/// The times of day among `triggers`, with their triggers' places.
pub fn times(triggers: &[Trigger]) -> Vec<(usize, TimeOfDay)> {
    let of = |t: &Trigger| if let Trigger::Time { at } = t { at.clone() } else { Vec::new() };
    triggers.iter().enumerate().flat_map(|(i, t)| of(t).into_iter().map(move |at| (i, at))).collect()
}

/// Which of `triggers` the event fires, in order.
pub fn triggered_by(triggers: &[Trigger], event: &Event) -> Vec<Fired> {
    triggers.iter().enumerate().filter_map(|(index, t)| match (t, &event.data) {
        (
            Trigger::State { entity_ids, from, to, attribute, hold },
            EventData::StateChanged { entity_id, old_state, new_state },
        ) => {
            if !entity_ids.contains(entity_id) {
                return None;
            }
            let source = format!("state of {entity_id}");
            let fired = |new: Option<Value>, away: Option<Value>| Fired {
                index,
                source: source.clone(),
                hold: hold.map(|period| Hold {
                    entity_id: entity_id.clone(),
                    attribute: attribute.clone(),
                    away: away.is_some(),
                    value: away.or(new),
                    period,
                }),
            };
            let value = |s: &Option<std::sync::Arc<State>>| s.as_ref().and_then(|s| value_of(s, attribute.as_deref()));
            let (old, new) = (value(old_state), value(new_state));
            if attribute.is_some() {
                // The oracle's `attributes.get(name)`: absent, null and
                // a removed entity are all None.
                let same = match (&old, &new) {
                    (None, None) => true,
                    (Some(a), Some(b)) => py_eq(a, b),
                    _ => false,
                };
                return (!same).then(|| fired(new, None));
            }
            let (old_s, new_s) = (old.as_ref().and_then(Value::as_str), new.as_ref().and_then(Value::as_str));
            if from.is_some() || to.is_some() {
                if old_s == new_s {
                    return None;
                }
                if from.as_ref().is_some_and(|f| !old_s.is_some_and(|o| f.iter().any(|x| x == o))) {
                    return None;
                }
                if to.as_ref().is_some_and(|t| !new_s.is_some_and(|n| t.iter().any(|x| x == n))) {
                    return None;
                }
            }
            // With `from` alone the wait is to stay away from it.
            let away = (from.is_some() && to.is_none()).then(|| old.clone()).flatten();
            Some(fired(new, away))
        }
        (Trigger::Event { event_type }, _) if *event_type == event.event_type => {
            Some(Fired { index, source: format!("event '{event_type}'"), hold: None })
        }
        _ => None,
    }).collect()
}

/// `H:M` or `H:M:S`, in digits.
fn parse_time_of_day(v: &Value) -> Result<NaiveTime, String> {
    let bad = || format!("time trigger `at` {v} is not implemented: give \"HH:MM\" or \"HH:MM:SS\", in quotes");
    let parts: Option<Vec<u32>> = v
        .as_str()
        .ok_or_else(bad)?
        .split(':')
        .map(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten())
        .collect();
    match parts.as_deref() {
        Some(&[h, m]) => NaiveTime::from_hms_opt(h, m, 0),
        Some(&[h, m, s]) => NaiveTime::from_hms_opt(h, m, s),
        _ => None,
    }
    .ok_or_else(bad)
}

fn parse_trigger(v: &Value) -> Result<Trigger, String> {
    let mut obj = v.as_object().ok_or("trigger is not a mapping")?.clone();
    rename(&mut obj, "platform", "trigger")?;
    let obj = &obj;
    match obj.get("trigger").and_then(Value::as_str) {
        Some("state") => {
            only_keys(obj, &["trigger", "entity_id", "from", "to", "attribute", "for"], "state trigger")?;
            let entity_ids = entity_ids(obj.get("entity_id").ok_or("state trigger has no entity_id")?).map_err(|e| format!("state trigger: {e}"))?;
            let opt = |k: &str| match obj.get(k) {
                None => Ok(None),
                Some(v) => strings(v).map(Some).ok_or(format!("state trigger `{k}` must be a string or list")),
            };
            let attribute = match obj.get("attribute") {
                None => None,
                Some(Value::String(a)) => Some(a.clone()),
                Some(a) => return Err(format!("state trigger `attribute` {a} is not text")),
            };
            let (from, to) = (opt("from")?, opt("to")?);
            if attribute.is_some() && (from.is_some() || to.is_some()) {
                return Err("state trigger: `attribute` with `from` or `to` is not implemented".into());
            }
            // A period of zero holds nothing, as on the oracle.
            let hold = match obj.get("for") {
                None => None,
                Some(v) => Some(parse_period(v).map_err(|e| format!("state trigger `for`: {e}"))?).filter(|d| !d.is_zero()),
            };
            Ok(Trigger::State { entity_ids, from, to, attribute, hold })
        }
        Some("event") => {
            only_keys(obj, &["trigger", "event_type"], "event trigger")?;
            let event_type = obj.get("event_type").and_then(Value::as_str).ok_or("event trigger has no event_type")?;
            Ok(Trigger::Event { event_type: event_type.to_string() })
        }
        Some("time") => {
            only_keys(obj, &["trigger", "at", "weekday"], "time trigger")?;
            let mut days = [true; 7];
            if let Some(v) = obj.get("weekday") {
                let named = strings(v).ok_or("time trigger `weekday` must be a string or list")?;
                if let Some(other) = named.iter().find(|d| !WEEKDAYS.contains(&d.as_str())) {
                    return Err(format!("time trigger `weekday` {other:?} is not one of mon to sun"));
                }
                days = WEEKDAYS.map(|d| named.iter().any(|n| n == d));
            }
            let at = match obj.get("at") {
                None => return Err("time trigger has no `at`".into()),
                Some(Value::Array(times)) => times.iter().map(parse_time_of_day).collect::<Result<_, _>>()?,
                Some(v) => vec![parse_time_of_day(v)?],
            };
            Ok(Trigger::Time { at: at.into_iter().map(|time| TimeOfDay { time, days }).collect() })
        }
        Some(other) => Err(format!("trigger `{other}` is not implemented")),
        None => Err("trigger has no `trigger` key".into()),
    }
}

pub(crate) fn parse_mode(v: Option<&Value>) -> Result<String, String> {
    match v {
        None => Ok("single".to_string()),
        Some(Value::String(m)) if ["single", "restart", "queued", "parallel"].contains(&m.as_str()) => Ok(m.clone()),
        Some(m) => Err(format!("mode {m} is not one of single, restart, queued, parallel")),
    }
}

pub(crate) fn parse_max(v: Option<&Value>) -> Result<u32, String> {
    match v {
        None => Ok(10),
        // The oracle's `vol.Coerce(int)`, then at least 2. Text and
        // fractions coerce there; Marge leaves them out.
        Some(Value::Number(n)) => match n.as_u64() {
            Some(m) if m >= 2 => u32::try_from(m).map_err(|_| format!("max {m} is beyond what Marge supports")),
            None if n.is_f64() => Err(format!("max {n}, a fraction, is not implemented")),
            _ => Err(format!("max {n} is not at least 2")),
        },
        Some(m) => Err(format!("max {m} other than a whole number is not implemented")),
    }
}

pub(crate) fn parse_max_exceeded(v: Option<&Value>) -> Result<bool, String> {
    match v {
        None => Ok(true),
        Some(Value::String(level)) => match level.to_uppercase().as_str() {
            "SILENT" => Ok(false),
            "CRITICAL" | "FATAL" | "ERROR" | "WARN" | "WARNING" | "INFO" | "DEBUG" | "NOTSET" => Ok(true),
            _ => Err(format!("max_exceeded {level} is not a log level or SILENT")),
        },
        Some(m) => Err(format!("max_exceeded {m} is not a log level or SILENT")),
    }
}

/// Variables allowed when vetting templates during parsing: an explicit list
/// for automations, or open (call-time variables allowed) for scripts.
pub(crate) enum AllowedVars {
    Known(Vec<String>),
    Script { in_repeat: bool },
}

impl AllowedVars {
    pub(crate) fn known(vars: Vec<String>) -> Self {
        AllowedVars::Known(vars)
    }

    pub(crate) fn script() -> Self {
        AllowedVars::Script { in_repeat: false }
    }

    pub(crate) fn push(&mut self, name: &str) {
        if let AllowedVars::Known(vars) = self
            && !vars.iter().any(|existing| existing == name)
        {
            vars.push(name.to_string());
        }
    }

    fn has_repeat(&self) -> bool {
        match self {
            AllowedVars::Known(vars) => vars.iter().any(|s| s == "repeat"),
            AllowedVars::Script { in_repeat } => *in_repeat,
        }
    }

    fn enter_repeat(&mut self) {
        match self {
            AllowedVars::Known(vars) => {
                if !vars.iter().any(|s| s == "repeat") {
                    vars.push("repeat".to_string());
                }
            }
            AllowedVars::Script { in_repeat } => *in_repeat = true,
        }
    }

    fn leave_repeat(&mut self) {
        match self {
            AllowedVars::Known(vars) => vars.retain(|s| s != "repeat"),
            AllowedVars::Script { in_repeat } => *in_repeat = false,
        }
    }

    fn vet(&self, source: &str) -> Result<(), String> {
        match self {
            AllowedVars::Known(vars) => {
                let refs: Vec<&str> = vars.iter().map(String::as_str).collect();
                vet_in_automation_with(source, &refs)
            }
            AllowedVars::Script { in_repeat } => vet_in_script(source, *in_repeat),
        }
    }
}

fn valid_var_name(k: &str) -> bool {
    const RESERVED: [&str; 11] = ["true", "false", "none", "and", "or", "not", "in", "is", "states", "repeat", "this"];
    let mut chars = k.chars();
    let Some(first) = chars.next() else { return false };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !RESERVED.contains(&k.to_ascii_lowercase().as_str())
}

pub(crate) fn parse_variables(v: &Value, allowed: &mut AllowedVars) -> Result<Variables, String> {
    let obj = v.as_object().ok_or("variables must be a mapping")?;
    for (k, val) in obj {
        if !valid_var_name(k) {
            return Err(format!("variable name `{k}` is not implemented"));
        }
        vet_all_with(val, allowed).map_err(|e| format!("variable `{k}`: {e}"))?;
        allowed.push(k);
    }
    Ok(obj.clone())
}

/// A trigger, with its id, alias, and trigger-level variables.
fn parse_named_trigger(v: &Value) -> Result<(Named, Trigger), String> {
    let Some(obj) = v.as_object() else { return parse_trigger(v).map(|t| (Named::default(), t)) };
    let mut obj = obj.clone();
    let mut text = |key: &str| match obj.remove(key) {
        None => Ok(None),
        Some(Value::String(s)) if !is_template(&s) => Ok(Some(s)),
        Some(other) => Err(format!("trigger: {key} {other} other than plain text is not implemented")),
    };
    let (id, alias) = (text("id")?, text("alias")?);
    let variables = match obj.remove("variables") {
        None => Variables::new(),
        Some(v) => parse_variables(&v, &mut AllowedVars::known(vec!["trigger".to_string()]))?,
    };
    let named = Named { id, alias, variables };
    Ok((named, parse_trigger(&Value::Object(obj))?))
}

fn parse_condition_with(v: &Value, allowed: &AllowedVars) -> Result<Condition, String> {
    // A template by itself.
    if let Value::String(source) = v
        && is_template(source)
    {
        return parse_template_condition(source, allowed);
    }
    let obj = v.as_object().ok_or("condition is not a mapping")?;
    match obj.get("condition").and_then(Value::as_str) {
        Some("state") => {
            only_keys(obj, &["condition", "entity_id", "state"], "state condition")?;
            let ids = obj.get("entity_id").ok_or("state condition has no entity_id")?;
            let states = obj.get("state").and_then(strings).ok_or("state condition has no state")?;
            // The oracle compares with that entity's state, not this text.
            const HELPERS: [&str; 5] = ["input_select.", "input_text.", "input_number.", "input_boolean.", "input_datetime."];
            if let Some(helper) = states.iter().find(|s| HELPERS.iter().any(|h| s.starts_with(h))) {
                return Err(format!("state condition: comparing with the state of {helper} is not implemented"));
            }
            Ok(Condition::State { entity_ids: entity_ids(ids).map_err(|e| format!("state condition: {e}"))?, states })
        }
        Some("template") => {
            only_keys(obj, &["condition", "value_template"], "template condition")?;
            let source = obj.get("value_template").and_then(Value::as_str);
            parse_template_condition(source.ok_or("template condition has no value_template that is text")?, allowed)
        }
        Some(other) => Err(format!("condition `{other}` is not implemented")),
        None => Err("condition has no `condition` key".into()),
    }
}

fn parse_template_condition(source: &str, allowed: &AllowedVars) -> Result<Condition, String> {
    allowed.vet(source).map_err(|e| format!("template condition: {e}"))?;
    Ok(Condition::Template(source.to_string()))
}

/// Check every template in a value against `allowed` variable names. One in a
/// key is not implemented.
fn vet_all_with(v: &Value, allowed: &AllowedVars) -> Result<(), String> {
    match v {
        Value::String(s) if is_template(s) => allowed.vet(s),
        Value::Array(a) => a.iter().try_for_each(|x| vet_all_with(x, allowed)),
        Value::Object(m) => match m.keys().find(|k| is_template(k)) {
            Some(k) => Err(format!("a template in the key `{k}` is not implemented")),
            None => m.values().try_for_each(|x| vet_all_with(x, allowed)),
        },
        _ => Ok(()),
    }
}

/// Whether any text in `v` would be read as a template.
pub fn has_template(v: &Value) -> bool {
    match v {
        Value::String(s) => is_template(s),
        Value::Array(a) => a.iter().any(has_template),
        Value::Object(m) => m.values().any(has_template),
        _ => false,
    }
}

fn parse_wait(obj: &Map<String, Value>) -> Result<Wait, String> {
    only_keys(obj, &["wait_for_trigger", "timeout", "continue_on_timeout"], "the action")?;
    let triggers = match &obj["wait_for_trigger"] {
        Value::Array(several) => several.iter().map(parse_trigger).collect::<Result<Vec<_>, _>>()?,
        one => vec![parse_trigger(one)?],
    };
    if triggers.is_empty() {
        return Err("no triggers".into());
    }
    Ok(Wait {
        triggers,
        timeout: obj.get("timeout").map(parse_period).transpose().map_err(|e| format!("timeout: {e}"))?,
        continue_on_timeout: match obj.get("continue_on_timeout") {
            None => true,
            Some(Value::Bool(b)) => *b,
            Some(v) => return Err(format!("continue_on_timeout {v} other than true or false is not implemented")),
        },
    })
}

pub(crate) fn parse_sequence(items: &[Value], depth: usize, allowed: &mut AllowedVars) -> Result<Sequence, String> {
    if depth > MAX_ACTION_DEPTH {
        return Err(format!("actions nested deeper than {MAX_ACTION_DEPTH} are not implemented"));
    }
    let actions = items.iter().map(|v| parse_action_at(v, depth, allowed)).collect::<Result<Vec<_>, _>>()?;
    Ok(Arc::from(actions))
}

fn parse_if(obj: &Map<String, Value>, depth: usize, allowed: &mut AllowedVars) -> Result<Action, String> {
    only_keys(obj, &["if", "then", "else"], "if")?;
    if !obj.contains_key("then") {
        return Err("if: missing `then`".into());
    }
    let conditions = list(obj, "if").iter().map(|c| parse_condition_with(c, allowed)).collect::<Result<Vec<_>, _>>()?;
    let then = parse_sequence(list(obj, "then"), depth + 1, allowed)?;
    let otherwise = obj.contains_key("else").then(|| parse_sequence(list(obj, "else"), depth + 1, allowed)).transpose()?;
    Ok(Action::If { conditions, then, otherwise })
}

fn parse_choose(obj: &Map<String, Value>, depth: usize, allowed: &mut AllowedVars) -> Result<Action, String> {
    only_keys(obj, &["choose", "default"], "choose")?;
    let mut choices = Vec::new();
    for item in list(obj, "choose") {
        let choice = item.as_object().ok_or("choose option is not a mapping")?;
        only_keys(choice, &["conditions", "sequence"], "choose option")?;
        if !choice.contains_key("conditions") {
            return Err("choose option has no `conditions`".into());
        }
        if !choice.contains_key("sequence") {
            return Err("choose option has no `sequence`".into());
        }
        let conditions = list(choice, "conditions").iter().map(|c| parse_condition_with(c, allowed)).collect::<Result<Vec<_>, _>>()?;
        let sequence = parse_sequence(list(choice, "sequence"), depth + 1, allowed)?;
        choices.push(Choice { conditions, sequence });
    }
    let default = obj.contains_key("default").then(|| parse_sequence(list(obj, "default"), depth + 1, allowed)).transpose()?;
    Ok(Action::Choose { choices, default })
}

fn parse_repeat(obj: &Map<String, Value>, depth: usize, allowed: &mut AllowedVars) -> Result<Action, String> {
    only_keys(obj, &["repeat"], "repeat")?;
    let rep = obj["repeat"].as_object().ok_or("repeat is not a mapping")?;
    only_keys(rep, &["count", "for_each", "while", "until", "sequence"], "repeat")?;
    if !rep.contains_key("sequence") {
        return Err("repeat: missing `sequence`".into());
    }
    let modes = ["count", "for_each", "while", "until"].iter().filter(|k| rep.contains_key(**k)).count();
    if modes != 1 {
        return Err("repeat must have exactly one of `count`, `for_each`, `while`, or `until`".into());
    }
    let had_repeat = allowed.has_repeat();
    let (kind, sequence) = if let Some(count) = rep.get("count") {
        match count {
            Value::Number(n) if n.as_i64().is_some() => {}
            Value::String(s) if is_template(s) => vet_all_with(count, allowed).map_err(|e| format!("repeat count: {e}"))?,
            other => return Err(format!("repeat count {other} other than a whole number or template is not implemented")),
        }
        if !had_repeat {
            allowed.enter_repeat();
        }
        let seq = parse_sequence(list(rep, "sequence"), depth + 1, allowed)?;
        (RepeatKind::Count(count.clone()), seq)
    } else if let Some(for_each) = rep.get("for_each") {
        match for_each {
            Value::Array(_) => vet_all_with(for_each, allowed).map_err(|e| format!("repeat for_each: {e}"))?,
            Value::String(s) if is_template(s) => vet_all_with(for_each, allowed).map_err(|e| format!("repeat for_each: {e}"))?,
            other => return Err(format!("repeat for_each {other} other than a list or template is not implemented")),
        }
        if !had_repeat {
            allowed.enter_repeat();
        }
        let seq = parse_sequence(list(rep, "sequence"), depth + 1, allowed)?;
        (RepeatKind::ForEach(for_each.clone()), seq)
    } else if rep.contains_key("while") {
        if !had_repeat {
            allowed.enter_repeat();
        }
        let conds = list(rep, "while").iter().map(|c| parse_condition_with(c, allowed)).collect::<Result<Vec<_>, _>>()?;
        let seq = parse_sequence(list(rep, "sequence"), depth + 1, allowed)?;
        (RepeatKind::While(conds), seq)
    } else {
        if !had_repeat {
            allowed.enter_repeat();
        }
        let seq = parse_sequence(list(rep, "sequence"), depth + 1, allowed)?;
        let conds = list(rep, "until").iter().map(|c| parse_condition_with(c, allowed)).collect::<Result<Vec<_>, _>>()?;
        (RepeatKind::Until(conds), seq)
    };
    if !had_repeat {
        allowed.leave_repeat();
    }
    Ok(Action::Repeat(Box::new(Repeat { kind, sequence })))
}

#[cfg(test)]
fn parse_action(v: &Value) -> Result<Action, String> {
    parse_action_at(v, 0, &mut AllowedVars::known(vec!["trigger".to_string()]))
}

fn parse_action_at(v: &Value, depth: usize, allowed: &mut AllowedVars) -> Result<Action, String> {
    let obj = v.as_object().ok_or("action is not a mapping")?;
    if let Some(delay) = obj.get("delay") {
        only_keys(obj, &["delay"], "delay")?;
        return parse_period(delay).map(Action::Delay).map_err(|e| format!("delay: {e}"));
    }
    if obj.contains_key("wait_for_trigger") {
        return parse_wait(obj).map(Action::WaitForTrigger).map_err(|e| format!("wait_for_trigger: {e}"));
    }
    if obj.contains_key("if") {
        return parse_if(obj, depth, allowed);
    }
    if obj.contains_key("choose") {
        return parse_choose(obj, depth, allowed);
    }
    if obj.contains_key("repeat") {
        return parse_repeat(obj, depth, allowed);
    }
    if obj.contains_key("variables") {
        only_keys(obj, &["variables"], "variables")?;
        return parse_variables(&obj["variables"], allowed).map(Action::Variables);
    }
    if obj.contains_key("condition") {
        return parse_condition_with(v, allowed).map(Action::Condition);
    }
    parse_call(obj, allowed).map(|call| Action::Call(Box::new(call)))
}

/// A period (a delay, or a trigger's `for:`) as the oracle reads a fixed one: seconds, `H:M` or `H:M:S`, or
/// a mapping of days, hours, minutes, seconds and milliseconds; never
/// negative, and to the microsecond. Templates, and spellings the oracle
/// would read in ways not checked against it (signs, exponents, numbers
/// as text inside a mapping, true and false), are refused.
pub fn parse_period(v: &Value) -> Result<Duration, String> {
    let bad = || format!("period {v} is not implemented: give seconds, H:M:S or a mapping of days to milliseconds");
    let seconds = match v {
        Value::Number(n) => n.as_f64().ok_or_else(bad)?,
        Value::String(s) if has_template(v) => return Err(format!("period {s:?} with a template in it is not implemented")),
        Value::String(s) if s.contains(':') => {
            let parts: Vec<&str> = s.split(':').collect();
            let whole = |p: &str| (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse::<f64>().ok()).flatten();
            match parts[..] {
                [h, m] => whole(h).ok_or_else(bad)? * 3600.0 + whole(m).ok_or_else(bad)? * 60.0,
                [h, m, sec] => whole(h).ok_or_else(bad)? * 3600.0 + whole(m).ok_or_else(bad)? * 60.0 + decimal(sec).ok_or_else(bad)?,
                _ => return Err(bad()),
            }
        }
        Value::String(s) => decimal(s).ok_or_else(bad)?,
        Value::Object(m) if !m.is_empty() => {
            let mut total = 0.0;
            for (k, n) in m {
                let unit = match k.as_str() {
                    "days" => 86400.0,
                    "hours" => 3600.0,
                    "minutes" => 60.0,
                    "seconds" => 1.0,
                    "milliseconds" => 0.001,
                    _ => return Err(format!("period `{k}` is not implemented")),
                };
                total += n.as_f64().filter(|_| n.is_number()).ok_or_else(bad)? * unit;
            }
            total
        }
        _ => return Err(bad()),
    };
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!("period {v} is negative or not a number"));
    }
    let micros = (seconds * 1e6).round_ties_even();
    if micros > 1e15 {
        return Err(format!("period {v} is too long"));
    }
    Ok(Duration::from_micros(micros as u64))
}

/// Digits with an optional fraction, as `12` or `1.5`.
fn decimal(s: &str) -> Option<f64> {
    let (whole, fraction) = s.split_once('.').unwrap_or((s, "0"));
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (digits(whole) && digits(fraction)).then(|| s.parse().ok()).flatten()
}

fn parse_call(obj: &Map<String, Value>, allowed: &AllowedVars) -> Result<ServiceAction, String> {
    let mut obj = obj.clone();
    rename(&mut obj, "service", "action")?;
    only_keys(&obj, &["action", "target", "data", "data_template", "entity_id"], "action")?;
    let name = obj.get("action").and_then(Value::as_str).ok_or("action has no `action` key")?.to_lowercase();
    let (domain, service) = name.split_once('.').ok_or(format!("action `{name}` is not domain.service"))?;
    // The oracle renders one in the action's name; which service it would
    // be, and so whether Marge has it, is not known until then. It takes
    // none in an `entity_id` beside the action.
    if let Some(at) = ["action", "entity_id"].iter().find(|k| obj.get(**k).is_some_and(has_template)) {
        return Err(format!("action `{at}` with a template in it is not implemented"));
    }
    let mut templated = false;
    for key in ["data", "data_template", "target"] {
        if let Some(v) = obj.get(key) {
            vet_all_with(v, allowed).map_err(|e| format!("action {name}: {key}: {e}"))?;
            templated |= has_template(v);
        }
    }
    let mut data = Map::new();
    // `data_template` is from when `data` took no templates; it wins.
    for key in ["data", "data_template"] {
        match obj.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::Object(m)) => data.extend(m.clone()),
            Some(_) => return Err(format!("action `{key}` must be a mapping")),
        }
    }
    let mut target = match obj.get("target") {
        None => Map::new(),
        Some(target) => target.as_object().ok_or("action `target` must be a mapping")?.clone(),
    };
    if let Some(k) = target.keys().find(|k| *k != "entity_id") {
        return Err(format!("action target `{k}` is not implemented"));
    }
    // An `entity_id` beside the action wins over the target's.
    if let Some(ids) = obj.get("entity_id") {
        target.insert("entity_id".into(), ids.clone());
    }
    let mut rendered_target = None;
    if let Some(ids) = target.get("entity_id").filter(|ids| has_template(ids)) {
        rendered_target = Some(ids.clone());
    } else if let Some(ids) = target.get("entity_id") {
        data.insert("entity_id".into(), target_ids(ids).map_err(|e| format!("action {name}: {e}"))?);
    }
    Ok(ServiceAction {
        domain: domain.to_string(),
        service: service.to_string(),
        data,
        target: rendered_target,
        templated,
        printed: Map::new(),
    })
}

/// The entities a target names, as they go into the call: `all` and `none`
/// as words, ids as a list.
fn target_ids(ids: &Value) -> Result<Value, String> {
    let named = called_ids(ids)?;
    let word = ids.as_str().map(str::to_lowercase).filter(|w| w == "all" || w == "none");
    Ok(word.map_or(json!(named), Value::String))
}

impl ServiceAction {
    /// The call with its templates rendered: the target first, then the
    /// data, as on the oracle.
    pub fn rendered(mut self, render: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<ServiceAction, String> {
        fn value(v: &mut Value, render: &mut dyn FnMut(&str) -> Result<String, String>) -> Result<Option<String>, String> {
            match v {
                Value::String(s) if is_template(s) => {
                    let text = render(s)?;
                    *v = literal::value(&text)?;
                    return Ok(Some(text));
                }
                Value::Array(a) => a.iter_mut().try_for_each(|x| value(x, render).map(drop))?,
                Value::Object(m) => m.values_mut().try_for_each(|x| value(x, render).map(drop))?,
                _ => {}
            }
            Ok(None)
        }
        let target = match self.target.take() {
            None => None,
            Some(mut ids) => {
                value(&mut ids, render)?;
                Some(target_ids(&ids)?)
            }
        };
        for (k, v) in self.data.iter_mut() {
            if let Some(text) = value(v, render)?
                && (v.is_array() || v.is_object())
            {
                self.printed.insert(k.clone(), Value::String(text));
            }
        }
        if let Some(ids) = target {
            self.data.insert("entity_id".into(), ids);
        }
        self.templated = false;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Context, StateMachine};
    use chrono::TimeZone;
    use proptest::prelude::*;

    fn automation(trigger: Value) -> Automation {
        Automation::parse(&json!({"alias": "A", "triggers": [trigger], "actions": []})).unwrap()
    }

    /// Every next time computed by the oracle's own function agrees, in
    /// zones whose clocks change by an hour, by half of one, at midnight,
    /// or by a day.
    #[test]
    fn next_times_as_on_the_oracle() {
        let v: Value = serde_json::from_str(include_str!("../tests/data/time_vectors.json")).unwrap();
        assert_eq!(v["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
        let rows = v["next"].as_array().unwrap();
        let mut wrong = Vec::new();
        for row in rows {
            let zone = Zone::named(row[0].as_str().unwrap()).unwrap();
            let [now, second, want] = [1, 2, 3].map(|i| row[i].as_i64().unwrap());
            let of_day = TimeOfDay { time: NaiveTime::from_num_seconds_from_midnight_opt(second as u32, 0).unwrap(), days: [true; 7] };
            let got = of_day.next(DateTime::from_timestamp(now, 0).unwrap(), &zone).timestamp();
            if got != want {
                wrong.push(format!("{} at {now}, {}: oracle {want}, Marge {got}", zone.name(), of_day.time));
            }
        }
        assert!(wrong.is_empty(), "{} of {} differ:\n{}", wrong.len(), rows.len(), wrong[..wrong.len().min(40)].join("\n"));
        assert_eq!(rows.len(), 12_144);
    }

    proptest! {
        /// The next time shows the time of day asked for and is not before
        /// the present second; in UTC it is within a day, so none is skipped.
        #[test]
        fn the_next_time_of_day_is_the_first(
            now in 0i64..4_000_000_000_000, h in 0u32..24, m in 0u32..60, s in 0u32..60,
            zone in proptest::sample::select(jiff_tzdb::available().collect::<Vec<_>>()),
        ) {
            let a = automation(json!({"trigger": "time", "at": format!("{h}:{m:02}:{s:02}")}));
            let now = Utc.timestamp_millis_opt(now).unwrap();
            let zone = Zone::named(zone).unwrap();
            let next = a.times()[0].1.next(now, &zone);
            let shown = zone.shown(next);
            prop_assert_eq!((shown.hour(), shown.minute(), shown.second(), shown.nanosecond()), (h, m, s, 0));
            prop_assert!(next.timestamp() >= now.timestamp());
            prop_assert!(a.times()[0].1.next(now, &Zone::utc()).timestamp() - 86_400 < now.timestamp());
        }
    }

    #[test]
    fn a_time_within_the_present_second_is_now_not_tomorrow() {
        let a = automation(json!({"trigger": "time", "at": "12:00"}));
        let noon = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();
        assert_eq!(a.times()[0].1.next(noon + TimeDelta::milliseconds(900), &Zone::utc()), noon);
        assert_eq!(a.times()[0].1.next(noon + TimeDelta::seconds(1), &Zone::utc()), noon + TimeDelta::days(1));
    }

    #[test]
    fn unimplemented_options_do_not_load() {
        for bad in [
            json!({"alias": "A", "triggers": [{"trigger": "time"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": 37800}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "12"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "24:00"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "12:00:60"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "12::00"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": ["12:00", "noon"]}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "input_datetime.wake"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": {"entity_id": "sensor.next"}}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "{{ '12:00' }}"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "time", "at": "12:00", "weekday": "monday"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "state", "entity_id": "a.b", "for": "{{ 5 }}"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "state", "entity_id": "a.b", "for": -5}]}),
            json!({"alias": "A", "conditions": [{"condition": "template", "value_template": "{{ this.state }}"}]}),
            json!({"alias": "A", "conditions": [{"condition": "template", "value_template": true}]}),
            json!({"alias": "A", "conditions": [{"condition": "template"}]}),
            json!({"alias": "A", "triggers": [{"trigger": "event", "event_type": "e", "id": 5}]}),
            json!({"alias": "A", "actions": [{"action": "light.{{ 'turn_on' }}"}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "data": {"{{ 'a' }}": 1}}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "target": "{{ {} }}"}]}),
            json!({"alias": "A", "actions": [{"delay": "{{ 5 }}"}]}),
            json!({"alias": "A", "actions": [{"delay": "-00:00:05"}]}),
            json!({"alias": "A", "actions": [{"delay": -5}]}),
            json!({"alias": "A", "actions": [{"delay": "1e3"}]}),
            json!({"alias": "A", "actions": [{"delay": true}]}),
            json!({"alias": "A", "actions": [{"delay": {}}]}),
            json!({"alias": "A", "actions": [{"delay": {"weeks": 1}}]}),
            json!({"alias": "A", "actions": [{"delay": {"seconds": "5"}}]}),
            json!({"alias": "A", "actions": [{"delay": 5, "alias": "wait"}]}),
            json!({"triggers": []}),
            json!({"alias": "A", "mode": "sometimes"}),
            json!({"alias": "A", "mode": 1}),
            json!({"alias": "A", "mode": "queued", "max": 1}),
            json!({"alias": "A", "mode": "queued", "max": -3}),
            json!({"alias": "A", "mode": "queued", "max": 2.5}),
            json!({"alias": "A", "mode": "queued", "max_exceeded": "LOUD"}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "target": {"area_id": "kitchen"}}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "target": {"device_id": ["d"]}}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "target": {"entity_id": "{{ x }}"}}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "data": {"brightness": "{{ x }}"}}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "data": {"a": ["{% if 1 %}"]}}]}),
        ] {
            assert!(Automation::parse(&bad).is_err(), "{bad}");
        }
    }

    /// What the older spellings come to is recorded (`automation_spellings`);
    /// these are left out there as here.
    #[test]
    fn a_key_given_in_both_spellings_is_refused() {
        let event = json!({"trigger": "event", "event_type": "e"});
        for bad in [
            json!({"alias": "A", "trigger": event, "triggers": event, "actions": []}),
            json!({"alias": "A", "triggers": [], "condition": [], "conditions": [], "actions": []}),
            json!({"alias": "A", "triggers": [], "action": [], "actions": []}),
            json!({"alias": "A", "triggers": [{"trigger": "event", "platform": "event", "event_type": "e"}]}),
            json!({"alias": "A", "actions": [{"action": "light.turn_on", "service": "light.turn_on"}]}),
            json!({"alias": "A", "actions": [{"service": "light.turn_on", "data_template": {"brightness": "{{ wait.x }}"}}]}),
            json!({"alias": "A", "actions": [{"service": "light.turn_on", "entity_id": "{{ x }}"}]}),
            json!({"alias": "A", "actions": [{"service": "light.turn_on", "entity_id": "light"}]}),
            json!({"alias": "A", "actions": [{"service": "light.turn_on", "target": {"entity_id": ["all"]}}]}),
            json!({"alias": "A", "triggers": [{"trigger": "state", "entity_id": "all"}]}),
            json!({"alias": "A", "conditions": ["true"]}),
            json!({"alias": "A", "conditions": {"condition": "state", "entity_id": "a.b", "state": "input_text.c"}}),
        ] {
            assert!(Automation::parse(&bad).is_err(), "{bad}");
        }
    }

    proptest! {
        /// However an automation is spelled, it is the same automation.
        #[test]
        fn the_older_spelling_means_the_same(
            old in proptest::array::uniform7(any::<bool>()), capitals in any::<bool>(),
        ) {
            let id = |s: &str| json!(if capitals { s.to_uppercase() } else { s.to_string() });
            let one = |bare: bool, v: Value| if bare { v } else { json!([v]) };
            let name = |old: bool, was: &'static str, now: &'static str| if old { was } else { now };
            let trigger = json!({name(old[0], "platform", "trigger"): "state", "entity_id": id("switch.a"), "to": "on"});
            let condition = json!({"condition": "state", "entity_id": id("switch.b"), "state": "on"});
            let mut action = json!({name(old[1], "service", "action"): "light.turn_on", name(old[2], "data_template", "data"): {"brightness": 3}});
            if old[3] { action["entity_id"] = id("light.c") } else { action["target"] = json!({"entity_id": id("light.c")}) }
            let spelled = Automation::parse(&json!({
                "alias": "A",
                name(old[4], "trigger", "triggers"): one(old[5], trigger),
                name(old[4], "condition", "conditions"): one(old[6], condition),
                name(old[4], "action", "actions"): one(old[5], action),
            })).unwrap();
            let plain = Automation::parse(&json!({
                "alias": "A",
                "triggers": [{"trigger": "state", "entity_id": ["switch.a"], "to": "on"}],
                "conditions": [{"condition": "state", "entity_id": ["switch.b"], "state": "on"}],
                "actions": [{"action": "light.turn_on", "target": {"entity_id": ["light.c"]}, "data": {"brightness": 3}}],
            })).unwrap();
            prop_assert_eq!(spelled.triggers, plain.triggers);
            prop_assert_eq!(spelled.conditions, plain.conditions);
            prop_assert_eq!(spelled.actions, plain.actions);
        }
    }

    #[test]
    fn a_wait_loads_whole_or_not_at_all() {
        let event = json!({"trigger": "event", "event_type": "e"});
        let wait = |v: Value| parse_action(&v);
        let Ok(Action::WaitForTrigger(w)) = wait(json!({"wait_for_trigger": event, "timeout": "00:01:00"})) else { panic!() };
        assert_eq!((w.triggers.len(), w.timeout, w.continue_on_timeout), (1, Some(Duration::from_secs(60)), true));
        for refused in [
            json!({"wait_for_trigger": []}),
            json!({"wait_for_trigger": [{"trigger": "sun", "event": "sunset"}]}),
            json!({"wait_for_trigger": event, "timeout": "{{ 5 }}"}),
            json!({"wait_for_trigger": event, "continue_on_timeout": "no"}),
            json!({"wait_for_trigger": event, "enabled": false}),
        ] {
            assert!(wait(refused.clone()).is_err(), "{refused}");
        }
    }

    #[test]
    fn the_four_modes_load() {
        for mode in ["single", "restart", "queued", "parallel"] {
            assert_eq!(Automation::parse(&json!({"alias": "A", "mode": mode})).unwrap().mode, mode);
        }
        assert_eq!(Automation::parse(&json!({"alias": "A"})).unwrap().mode, "single");
    }

    #[test]
    fn max_defaults_to_ten() {
        assert_eq!(Automation::parse(&json!({"alias": "A", "mode": "parallel"})).unwrap().max, 10);
        let a = Automation::parse(&json!({"alias": "A", "mode": "queued", "max": 2, "max_exceeded": "silent"})).unwrap();
        assert_eq!((a.max, a.log_refused_runs), (2, false));
    }

    #[test]
    fn target_is_folded_into_data_as_a_list() {
        let a = Automation::parse(&json!({"alias": "A", "actions": [
            {"action": "switch.turn_on", "target": {"entity_id": "switch.x"}, "data": {"n": 1}}]})).unwrap();
        let Action::Call(call) = &a.actions[0] else { panic!("not a call") };
        assert_eq!(Value::Object(call.data.clone()), json!({"n": 1, "entity_id": ["switch.x"]}));
    }

    /// Each case: the trigger, the attributes before (None: no entity) and
    /// after (None: removed), and whether it fires, as on the oracle.
    #[test]
    fn removal_and_attribute_triggers() {
        let t0 = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let bare = json!({"trigger": "state", "entity_id": "sensor.x"});
        let from = json!({"trigger": "state", "entity_id": "sensor.x", "from": "5"});
        let to = json!({"trigger": "state", "entity_id": "sensor.x", "to": "5"});
        let attr = json!({"trigger": "state", "entity_id": "sensor.x", "attribute": "a"});
        let cases = [
            (&bare, Some(json!({})), None, true),
            (&from, Some(json!({})), None, true),
            (&to, Some(json!({})), None, false),
            (&attr, Some(json!({"a": 1})), None, true),
            (&attr, Some(json!({"a": null})), None, false),
            (&attr, Some(json!({})), Some(json!({"a": null})), false),
            (&attr, Some(json!({"a": 1})), Some(json!({"a": 1.0, "b": 2})), false),
            (&attr, Some(json!({"a": 1})), Some(json!({"a": 2})), true),
            (&attr, None, Some(json!({"a": 1})), true),
            (&attr, None, Some(json!({})), false),
        ];
        for (trigger, before, after, fires) in cases {
            let mut sm = StateMachine::default();
            let obj = |v: &Value| v.as_object().unwrap().clone();
            if let Some(b) = &before {
                sm.set("sensor.x", "5", obj(b), Context::new("c", None), t0).unwrap();
            }
            let event = match &after {
                Some(a) => sm.set("sensor.x", "6", obj(a), Context::new("c", None), t0).unwrap().into_event().unwrap(),
                None => sm.remove("sensor.x", Context::new("c", None), t0).unwrap(),
            };
            assert_eq!(automation(trigger.clone()).triggered_by(&event).is_empty(), !fires, "{trigger} {before:?} {after:?}");
        }
        let both = json!({"trigger": "state", "entity_id": "sensor.x", "attribute": "a", "to": "1"});
        assert!(Automation::parse(&json!({"alias": "A", "triggers": [both]})).is_err());
    }

    proptest! {
        /// A state trigger with `to` fires exactly when the entity enters
        /// that state from a different one; with `from` too, only from there.
        #[test]
        fn state_trigger_fires_on_transitions_only(
            old in proptest::option::of("[ab]"), new in "[ab]", attr in 0..2u8, with_from in any::<bool>()) {
            let mut trig = json!({"trigger": "state", "entity_id": "sensor.x", "to": "a"});
            if with_from { trig["from"] = json!("b"); }
            let auto = automation(trig);
            let mut sm = StateMachine::default();
            let t0 = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
            if let Some(o) = &old {
                sm.set("sensor.x", o, Map::new(), Context::new("c", None), t0).unwrap();
            }
            let mut attrs = Map::new();
            attrs.insert("n".into(), json!(attr));
            let out = sm.set("sensor.x", &new, attrs, Context::new("c", None), t0).unwrap();
            if let Some(event) = out.into_event() {
                let entered = new == "a" && old.as_deref() != Some("a");
                let from_ok = !with_from || old.as_deref() == Some("b");
                prop_assert_eq!(auto.triggered_by(&event).is_empty(), !(entered && from_ok));
            }
        }
    }

    #[test]
    fn delays_read_as_the_oracle_reads_them() {
        let read = |v: Value| parse_period(&v).unwrap();
        assert_eq!(read(json!("00:00:30")), Duration::from_secs(30));
        assert_eq!(read(json!("1:02")), Duration::from_secs(3720));
        assert_eq!(read(json!("0:0:1.5")), Duration::from_millis(1500));
        assert_eq!(read(json!(10)), Duration::from_secs(10));
        assert_eq!(read(json!("2.25")), Duration::from_millis(2250));
        assert_eq!(read(json!(0)), Duration::ZERO);
        assert_eq!(read(json!({"seconds": 5, "milliseconds": 500})), Duration::from_millis(5500));
        assert_eq!(read(json!({"days": 1, "minutes": 1})), Duration::from_secs(86460));
    }

    proptest! {
        /// The three spellings of one period agree.
        #[test]
        fn a_period_spelt_three_ways_is_one_delay(h in 0u32..48, m in 0u32..120, ms in 0u32..60_000) {
            let seconds = f64::from(ms) / 1000.0;
            let text = parse_period(&json!(format!("{h}:{m:02}:{seconds}"))).unwrap();
            let number = parse_period(&json!(f64::from(h) * 3600.0 + f64::from(m) * 60.0 + seconds)).unwrap();
            let mapping = parse_period(&json!({"hours": h, "minutes": m, "milliseconds": ms})).unwrap();
            let expected = Duration::from_millis(u64::from(h) * 3_600_000 + u64::from(m) * 60_000 + u64::from(ms));
            prop_assert_eq!(text, expected);
            prop_assert_eq!(number, expected);
            prop_assert_eq!(mapping, expected);
        }
    }

    /// `for: 0` holds nothing, as on the oracle, where a zero period is
    /// false: the automation starts at once.
    #[test]
    fn a_zero_period_holds_nothing() {
        let hold = |period: Value| match &automation(json!({"trigger": "state", "entity_id": "a.b", "for": period})).triggers[0] {
            Trigger::State { hold, .. } => *hold,
            _ => unreachable!(),
        };
        assert_eq!(hold(json!(0)), None);
        assert_eq!(hold(json!("00:00:00")), None);
        assert_eq!(hold(json!(5)), Some(Duration::from_secs(5)));
    }

    #[test]
    fn branching_actions_validate_and_normalize_recursively() {
        for bad in [
            json!({"if": [], "else": []}),
            json!({"if": [], "then": [], "alias": "a"}),
            json!({"if": [], "then": [], "enabled": false}),
            json!({"choose": [{"conditions": []}]}),
            json!({"choose": [{"sequence": []}]}),
            json!({"choose": [{"conditions": [], "sequence": [], "alias": "c"}]}),
            json!({"choose": [], "alias": "c"}),
            json!({"choose": "not_a_mapping"}),
            json!({"condition": "state", "entity_id": "switch.a", "state": "on", "alias": "c"}),
            json!({"if": [], "then": [{"action": "light.turn_on", "service": "light.turn_on"}]}),
        ] {
            assert!(parse_action(&bad).is_err(), "{bad}");
        }
        // Nesting beyond MAX_ACTION_DEPTH is refused.
        let mut deep = json!({"action": "switch.turn_on", "target": {"entity_id": "switch.a"}});
        for _ in 0..=MAX_ACTION_DEPTH {
            deep = json!({"if": [], "then": [deep]});
        }
        assert!(parse_action(&deep).is_err());

        // `service` -> `action` is normalized inside nested branches, and
        // `visit_calls` reaches every branch, and `templated` sees nested templates.
        let old = Automation::parse(&json!({
            "alias": "A",
            "actions": [{
                "if": "{{ true }}",
                "then": {"service": "switch.turn_on", "target": {"entity_id": "switch.a"}},
                "else": {
                    "choose": [{"conditions": [], "sequence": {"service": "switch.turn_off", "target": {"entity_id": "switch.b"}}}],
                    "default": {"service": "switch.toggle", "target": {"entity_id": "switch.c"}}
                }
            }]
        })).unwrap();
        let modern = Automation::parse(&json!({
            "alias": "A",
            "actions": [{
                "if": "{{ true }}",
                "then": {"action": "switch.turn_on", "target": {"entity_id": "switch.a"}},
                "else": {
                    "choose": [{"conditions": [], "sequence": {"action": "switch.turn_off", "target": {"entity_id": "switch.b"}}}],
                    "default": {"action": "switch.toggle", "target": {"entity_id": "switch.c"}}
                }
            }]
        })).unwrap();
        assert_eq!(old.raw, modern.raw);
        assert!(old.templated);
        let mut seen = Vec::new();
        old.visit_calls(&mut |c| {
            seen.push(format!("{}.{}", c.domain, c.service));
            Ok(())
        }).unwrap();
        assert_eq!(seen, ["switch.turn_on", "switch.turn_off", "switch.toggle"]);
    }

    #[test]
    fn variables_and_repeat_validate_and_scope_loudly() {
        for bad in [
            // Invalid variable names & non-mapping variables
            json!({"alias": "A", "variables": "x"}),
            json!({"alias": "A", "variables": {"_secret": 1}}),
            json!({"alias": "A", "variables": {"states": 1}}),
            json!({"alias": "A", "variables": {"repeat": 1}}),
            json!({"alias": "A", "variables": {"this": 1}}),
            json!({"alias": "A", "variables": {"true": 1}}),
            json!({"alias": "A", "variables": {"foo-bar": 1}}),
            json!({"alias": "A", "variables": {"123": 1}}),
            json!({"alias": "A", "variables": {"{{ 'a' }}": 1}}),
            json!({"alias": "A", "variables": {"b": "{{ a }}", "a": 1}}),
            json!({"alias": "A", "actions": [{"variables": {"x": 1}, "alias": "v"}]}),
            // Repeat schema errors and unimplemented options
            json!({"alias": "A", "actions": [{"repeat": "bad"}]}),
            json!({"alias": "A", "actions": [{"repeat": {"count": 2}}]}),
            json!({"alias": "A", "actions": [{"repeat": {"sequence": []}}]}),
            json!({"alias": "A", "actions": [{"repeat": {"count": 2, "while": [], "sequence": []}}]}),
            json!({"alias": "A", "actions": [{"repeat": {"count": 2.5, "sequence": []}}]}),
            json!({"alias": "A", "actions": [{"repeat": {"count": true, "sequence": []}}]}),
            json!({"alias": "A", "actions": [{"repeat": {"for_each": 42, "sequence": []}}]}),
            json!({"alias": "A", "actions": [{"repeat": {"count": 2, "sequence": []}, "alias": "r"}]}),
            // `repeat` must not leak outside the repeat block or into count/for_each
            json!({"alias": "A", "actions": [{"repeat": {"count": "{{ repeat.index }}", "sequence": []}}]}),
            json!({"alias": "A", "actions": [
                {"repeat": {"count": 1, "sequence": []}},
                {"action": "mqtt.publish", "data": {"topic": "t", "payload": "{{ repeat.index }}"}}
            ]}),
        ] {
            assert!(Automation::parse(&bad).is_err(), "{bad}");
        }
        // `service` -> `action` is normalized inside repeat.sequence, and `visit_calls` finds nested calls.
        let old = Automation::parse(&json!({
            "alias": "A",
            "variables": {"n": 2},
            "actions": [{
                "repeat": {
                    "count": "{{ n }}",
                    "sequence": {"service": "switch.toggle", "target": {"entity_id": "switch.a"}}
                }
            }]
        })).unwrap();
        let modern = Automation::parse(&json!({
            "alias": "A",
            "variables": {"n": 2},
            "actions": [{
                "repeat": {
                    "count": "{{ n }}",
                    "sequence": {"action": "switch.toggle", "target": {"entity_id": "switch.a"}}
                }
            }]
        })).unwrap();
        assert_eq!(old.raw, modern.raw);
        assert!(old.templated);
        let mut seen = Vec::new();
        old.visit_calls(&mut |c| {
            seen.push(format!("{}.{}", c.domain, c.service));
            Ok(())
        }).unwrap();
        assert_eq!(seen, ["switch.toggle"]);
    }
}

//! What an automation's template may read of the home: entities' states,
//! the time, and `trigger`, the event that started the run.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Timelike, Utc};
use minijinja::value::{Object, ObjectRepr, Value, ValueKind};
use minijinja::{Environment, Error, ErrorKind};

use super::py::{self, Clock, Record, Tuple};
use crate::zone::Zone;
use crate::{Event, EventData, State};

/// Where a template's functions look things up.
pub trait Home: Send + Sync {
    fn state(&self, entity_id: &str) -> Option<Arc<State>>;
    fn now(&self) -> DateTime<Utc>;
    fn zone(&self) -> Zone;
}

/// The functions a template may call, and how many arguments each takes.
pub(super) const FUNCTIONS: [(&str, usize); 7] =
    [("states", 1), ("is_state", 2), ("state_attr", 2), ("is_state_attr", 3), ("has_value", 1), ("now", 0), ("as_timestamp", 1)];

/// The name the home goes by in a render. No template can read it.
pub(super) const HOME: &str = "_home";

/// The home as a value, for the functions to find.
pub(super) struct Reader(pub Arc<dyn Home>);

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the home")
    }
}

impl Object for Reader {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }
}

fn fail(why: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidOperation, why.into())
}

type Render<'a> = minijinja::State<'a, 'a>;

fn home(render: &Render) -> Result<Arc<dyn Home>, Error> {
    let found = render.lookup(HOME).ok_or_else(|| fail("no home to read"))?;
    found.downcast_object_ref::<Reader>().map(|r| r.0.clone()).ok_or_else(|| fail("no home to read"))
}

/// The state of the entity a template names, in any case as on the oracle.
fn find(render: &Render, id: &Value) -> Result<Option<Arc<State>>, Error> {
    let id = id.as_str().ok_or_else(|| fail("an entity id must be text"))?;
    Ok(home(render)?.state(&id.to_lowercase()))
}

pub(super) fn register(env: &mut Environment) {
    // `states.light.lamp`; None where there is none.
    env.add_function("_state", |r: &Render, id: Value| Ok::<_, Error>(find(r, &id)?.map_or(Value::from(()), |s| state(&s))));
    env.add_function("_states", |r: &Render, id: Value| {
        Ok::<_, Error>(find(r, &id)?.map_or(Value::from("unknown"), |s| Value::from(s.state.as_str())))
    });
    env.add_function("_is_state", |r: &Render, id: Value, wanted: Value| {
        let Some(s) = find(r, &id)? else { return Ok(false) };
        let any = wanted.kind() == ValueKind::Seq && !py::is_tuple(&wanted);
        Ok::<_, Error>(match wanted.as_str() {
            Some(w) => w == s.state,
            None => any && wanted.try_iter()?.any(|w| w.as_str() == Some(&s.state)),
        })
    });
    env.add_function("_state_attr", |r: &Render, id: Value, name: Value| {
        let Some(s) = find(r, &id)? else { return Ok(Value::from(())) };
        let name = name.as_str().ok_or_else(|| fail("an attribute's name other than text is not implemented"))?;
        Ok::<_, Error>(attribute(&s, name).unwrap_or(Value::from(())))
    });
    env.add_function("_is_state_attr", |r: &Render, id: Value, name: Value, wanted: Value| {
        let Some(s) = find(r, &id)? else { return Ok(Value::from(false)) };
        let name = name.as_str().ok_or_else(|| fail("an attribute's name other than text is not implemented"))?;
        match attribute(&s, name) {
            Some(v) => py::eq(&v, wanted),
            None => Ok(Value::from(false)),
        }
    });
    env.add_function("_has_value", |r: &Render, id: Value| {
        Ok::<_, Error>(find(r, &id)?.is_some_and(|s| !matches!(s.state.as_str(), "unknown" | "unavailable")))
    });
    env.add_function("_now", |r: &Render| {
        let home = home(r)?;
        Ok::<_, Error>(moment(home.now(), &home.zone()))
    });
    env.add_function("_as_timestamp", |v: Value| match v.downcast_object_ref::<Record>().and_then(|r| r.clock.as_ref()) {
        Some(clock) => Ok(Value::from(clock.at.timestamp_micros() as f64 / 1e6)),
        None => Err(fail("as_timestamp of anything but a time is not implemented")),
    });
}

/// A Python `datetime` in `zone`.
fn moment(at: DateTime<Utc>, zone: &Zone) -> Value {
    let shown = zone.shown(at);
    let fields = vec![
        ("year", Value::from(shown.year())),
        ("month", Value::from(shown.month())),
        ("day", Value::from(shown.day())),
        ("hour", Value::from(shown.hour())),
        ("minute", Value::from(shown.minute())),
        ("second", Value::from(shown.second())),
        ("microsecond", Value::from(shown.nanosecond() / 1000)),
    ];
    Value::from_object(Record { kind: "datetime", fields, text: None, clock: Some(Clock { at, shown }) })
}

/// The colours of a light, which the oracle keeps as tuples.
const TUPLES: [&str; 5] = ["hs_color", "rgb_color", "xy_color", "rgbw_color", "rgbww_color"];

fn attribute(s: &State, name: &str) -> Option<Value> {
    s.attributes.get(name).map(|v| attribute_value(s, name, v))
}

/// An attribute as the type it has on the oracle.
fn attribute_value(s: &State, name: &str, v: &serde_json::Value) -> Value {
    match v {
        serde_json::Value::Array(items) if s.entity_id.starts_with("light.") && TUPLES.contains(&name) => {
            Value::from_object(Tuple(items.iter().map(Value::from_serialize).collect()))
        }
        serde_json::Value::String(at) if s.entity_id.starts_with("automation.") && name == "last_triggered" => {
            DateTime::parse_from_rfc3339(at).map_or_else(|_| Value::from(at.as_str()), |at| moment(at.to_utc(), &Zone::utc()))
        }
        v => Value::from_serialize(v),
    }
}

pub(crate) fn state_value(s: &State) -> Value {
    state(s)
}

fn state(s: &State) -> Value {
    let (domain, object_id) = s.entity_id.split_once('.').unwrap_or((&s.entity_id, ""));
    let name = attribute(s, "friendly_name").filter(Value::is_true).unwrap_or_else(|| Value::from(object_id.replace('_', " ")));
    let utc = Zone::utc();
    let fields = vec![
        ("entity_id", Value::from(s.entity_id.as_str())),
        ("state", Value::from(s.state.as_str())),
        ("domain", Value::from(domain)),
        ("object_id", Value::from(object_id)),
        ("name", name),
        ("attributes", s.attributes.iter().map(|(k, v)| (Value::from(k.as_str()), attribute_value(s, k, v))).collect()),
        ("last_changed", moment(s.last_changed, &utc)),
        ("last_reported", moment(s.last_reported, &utc)),
        ("last_updated", moment(s.last_updated, &utc)),
    ];
    Value::from_object(Record { kind: "state", fields, text: None, clock: None })
}

fn maybe(s: Option<&Arc<State>>) -> Value {
    s.map_or(Value::from(()), |s| state(s))
}

/// Python's `str(timedelta)`.
fn period(d: Duration) -> Value {
    let (s, micros) = (d.as_secs(), d.subsec_micros());
    let mut text = match s / 86_400 {
        0 => String::new(),
        1 => "1 day, ".into(),
        days => format!("{days} days, "),
    };
    text += &format!("{}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60);
    if micros > 0 {
        text += &format!(".{micros:06}");
    }
    Value::from_object(Record { kind: "timedelta", fields: Vec::new(), text: Some(text), clock: None })
}

/// What fired a trigger.
pub enum Cause<'a> {
    State {
        entity_id: &'a str,
        from: Option<&'a Arc<State>>,
        to: Option<&'a Arc<State>>,
        hold: Option<Duration>,
        attribute: Option<&'a str>,
    },
    NumericState {
        entity_id: &'a str,
        from: Option<&'a Arc<State>>,
        to: Option<&'a Arc<State>>,
        above: Option<Value>,
        below: Option<Value>,
        hold: Option<Duration>,
    },
    Event(&'a Event),
    Time { at: DateTime<Utc>, zone: &'a Zone },
    TimePattern { at: DateTime<Utc>, zone: &'a Zone },
}

/// The variable `trigger`: what the trigger at `index`, with its `id` and
/// `alias` if it has them, fired for. The recording
/// `automation_trigger_variable` has these keys, in this order.
pub fn trigger(index: usize, id: Option<&str>, alias: Option<&str>, source: &str, cause: &Cause) -> Value {
    let index = index.to_string();
    let mut all = vec![
        ("id", Value::from(id.unwrap_or(&index))),
        ("idx", Value::from(index.as_str())),
        ("alias", Value::from(alias)),
    ];
    let description = ("description", Value::from(source));
    match cause {
        Cause::State { entity_id, from, to, hold, attribute } => all.extend([
            ("platform", Value::from("state")),
            ("entity_id", Value::from(*entity_id)),
            ("from_state", maybe(*from)),
            ("to_state", maybe(*to)),
            ("for", hold.map_or(Value::from(()), period)),
            ("attribute", Value::from(*attribute)),
            description,
        ]),
        Cause::NumericState { entity_id, from, to, above, below, hold } => all.extend([
            ("platform", Value::from("numeric_state")),
            ("entity_id", Value::from(*entity_id)),
            ("below", below.clone().unwrap_or_else(|| Value::from(()))),
            ("above", above.clone().unwrap_or_else(|| Value::from(()))),
            ("from_state", maybe(*from)),
            ("to_state", maybe(*to)),
            ("for", hold.map_or(Value::from(()), period)),
            description,
        ]),
        Cause::Event(event) => {
            let data = match &event.data {
                EventData::Custom(v) => Value::from_serialize(v),
                EventData::StateChanged { entity_id, old_state, new_state } => [
                    ("entity_id", Value::from(entity_id.as_str())),
                    ("old_state", maybe(old_state.as_ref())),
                    ("new_state", maybe(new_state.as_ref())),
                ]
                .into_iter()
                .collect(),
            };
            let fields = vec![("event_type", Value::from(event.event_type.as_str())), ("data", data)];
            let event = Value::from_object(Record { kind: "event", fields, text: None, clock: None });
            all.extend([("platform", Value::from("event")), ("event", event), description]);
        }
        Cause::Time { at, zone } => all.extend([
            ("platform", Value::from("time")),
            ("now", moment(*at, zone)),
            description,
            ("entity_id", Value::from(())),
        ]),
        Cause::TimePattern { at, zone } => all.extend([
            ("platform", Value::from("time_pattern")),
            ("now", moment(*at, zone)),
            description,
        ]),
    }
    all.into_iter().collect()
}

/// `trigger` in a run started by a call to `automation.trigger`.
pub fn called() -> Value {
    [("platform", Value::from(()))].into_iter().collect()
}

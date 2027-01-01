use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

pub const MAX_STATE_LENGTH: usize = 255;

/// Why something happened. Changes that share a cause share a context, and a
/// change caused by another change names it as `parent_id`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Context {
    pub id: String,
    pub parent_id: Option<String>,
    pub user_id: Option<String>,
}

impl Context {
    /// A context with the given id and no parent. Ids for running code come
    /// from [`crate::clock::ContextIds`]; tests may use any string.
    pub fn new(id: impl Into<String>, user_id: Option<String>) -> Self {
        Context { id: id.into(), parent_id: None, user_id }
    }
}

/// Timestamps on the wire: UTC, microseconds, explicit offset.
pub fn format_ts(t: &DateTime<Utc>) -> String {
    // Several times as fast as a format string, and every state has three.
    t.to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

fn ts<S: serde::Serializer>(t: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&format_ts(t))
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct State {
    pub entity_id: String,
    pub state: String,
    pub attributes: Map<String, Value>,
    #[serde(serialize_with = "ts")]
    pub last_changed: DateTime<Utc>,
    #[serde(serialize_with = "ts")]
    pub last_reported: DateTime<Utc>,
    #[serde(serialize_with = "ts")]
    pub last_updated: DateTime<Utc>,
    pub context: Context,
}

/// What an event carries. State changes hold the states themselves and are
/// only turned into JSON if somebody is listening.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum EventData {
    StateChanged { entity_id: String, old_state: Option<Arc<State>>, new_state: Option<Arc<State>> },
    Custom(Value),
}

#[derive(Clone, Debug, Serialize)]
pub struct Event {
    pub event_type: String,
    pub data: EventData,
    pub origin: &'static str,
    #[serde(serialize_with = "ts")]
    pub time_fired: DateTime<Utc>,
    pub context: Context,
}

#[derive(Debug, PartialEq)]
pub enum SetError {
    InvalidEntityId,
    InvalidState,
}

#[derive(Debug)]
pub enum SetOutcome {
    /// The entity did not exist before.
    Created(Arc<State>, Event),
    /// State or attributes differ from what was stored.
    Updated(Arc<State>, Event),
    /// Identical state and attributes: nothing is stored and no event fires.
    Unchanged(Arc<State>),
}

impl SetOutcome {
    pub fn state(&self) -> &Arc<State> {
        match self {
            SetOutcome::Created(s, _) | SetOutcome::Updated(s, _) | SetOutcome::Unchanged(s) => s,
        }
    }

    pub fn into_event(self) -> Option<Event> {
        match self {
            SetOutcome::Created(_, e) | SetOutcome::Updated(_, e) => Some(e),
            SetOutcome::Unchanged(_) => None,
        }
    }
}

/// `domain.object_id`: lowercase letters, digits and underscores, with no
/// leading or trailing underscore in either part and no double underscore.
pub fn valid_entity_id(id: &str) -> bool {
    let Some((domain, object)) = id.split_once('.') else { return false };
    let part_ok = |p: &str| {
        !p.is_empty()
            && !p.starts_with('_')
            && !p.ends_with('_')
            && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    part_ok(domain) && part_ok(object) && !id.contains("__")
}

/// The entity ids a configuration or a call names, as the oracle reads
/// them: in lower case, and several in one text with commas between.
pub fn entity_ids(v: &Value) -> Result<Vec<String>, String> {
    let named: Vec<&str> = match v {
        Value::String(s) => s.split(',').map(str::trim).collect(),
        Value::Array(a) => a
            .iter()
            .map(|id| id.as_str().ok_or_else(|| format!("{id} is not an entity id")))
            .collect::<Result<_, _>>()?,
        _ => return Err(format!("{v} is neither an entity id nor a list of them")),
    };
    named
        .into_iter()
        .map(|id| {
            let lower = id.to_lowercase();
            if valid_entity_id(&lower) { Ok(lower) } else { Err(format!("{id:?} is not an entity id")) }
        })
        .collect()
}

/// The entities a service call names: as [`entity_ids`], or the word `all`,
/// which stays as it is, or `none`.
pub fn called_ids(v: &Value) -> Result<Vec<String>, String> {
    match v.as_str().map(str::to_lowercase).as_deref() {
        Some("all") => Ok(vec!["all".into()]),
        Some("none") => Ok(Vec::new()),
        _ => entity_ids(v),
    }
}

#[derive(Default)]
pub struct StateMachine {
    states: HashMap<String, Arc<State>>,
}

impl StateMachine {
    pub fn get(&self, entity_id: &str) -> Option<Arc<State>> {
        self.states.get(entity_id).cloned()
    }

    pub fn all(&self) -> Vec<Arc<State>> {
        self.states.values().cloned().collect()
    }

    pub fn set(
        &mut self,
        entity_id: &str,
        state: &str,
        attributes: Map<String, Value>,
        context: Context,
        now: DateTime<Utc>,
    ) -> Result<SetOutcome, SetError> {
        self.set_with_force(entity_id, state, attributes, context, now, false)
    }

    /// Write an entity's state, optionally forcing a `state_changed` event and
    /// advancing `last_changed` even when the state and attributes are unchanged.
    pub fn set_with_force(
        &mut self,
        entity_id: &str,
        state: &str,
        attributes: Map<String, Value>,
        context: Context,
        now: DateTime<Utc>,
        force_update: bool,
    ) -> Result<SetOutcome, SetError> {
        if !valid_entity_id(entity_id) {
            return Err(SetError::InvalidEntityId);
        }
        if state.chars().count() > MAX_STATE_LENGTH {
            return Err(SetError::InvalidState);
        }
        let old = self.states.get(entity_id).cloned();
        let same_state = !force_update && old.as_ref().is_some_and(|o| o.state == state);
        // Attributes are compared as the oracle compares its dicts, and
        // equal ones keep the form they were first written in.
        let mut attributes = attributes;
        if let Some(o) = &old
            && py_eq_map(&o.attributes, &attributes)
        {
            if same_state {
                return Ok(SetOutcome::Unchanged(o.clone()));
            }
            attributes = o.attributes.clone();
        }
        let new = Arc::new(State {
            entity_id: entity_id.to_string(),
            state: state.to_string(),
            attributes,
            last_changed: match &old {
                Some(o) if same_state => o.last_changed,
                _ => now,
            },
            last_reported: now,
            last_updated: now,
            context: context.clone(),
        });
        self.states.insert(entity_id.to_string(), new.clone());
        let event = Event {
            event_type: "state_changed".into(),
            data: EventData::StateChanged {
                entity_id: entity_id.to_string(),
                old_state: old.clone(),
                new_state: Some(new.clone()),
            },
            origin: "LOCAL",
            time_fired: now,
            context,
        };
        Ok(if old.is_some() { SetOutcome::Updated(new, event) } else { SetOutcome::Created(new, event) })
    }

    /// Removing an entity fires `state_changed` with a null `new_state`.
    pub fn remove(&mut self, entity_id: &str, context: Context, now: DateTime<Utc>) -> Option<Event> {
        let old = self.states.remove(entity_id)?;
        Some(Event {
            event_type: "state_changed".into(),
            data: EventData::StateChanged { entity_id: entity_id.to_string(), old_state: Some(old), new_state: None },
            origin: "LOCAL",
            time_fired: now,
            context,
        })
    }
}

/// Python's `==` on two JSON-decoded values: numbers and booleans compare by
/// value (`1 == 1.0 == True`), dicts ignore key order, lists compare in order.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| py_eq(x, y)),
        (Value::Object(x), Value::Object(y)) => py_eq_map(x, y),
        _ => match (py_number(a), py_number(b)) {
            (Some(x), Some(y)) => x.eq(&y),
            _ => false,
        },
    }
}

pub fn py_eq_map(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| py_eq(v, w)))
}

#[derive(Clone, Copy)]
enum PyNumber {
    Int(i128),
    Float(f64),
}

impl PyNumber {
    /// Exact comparison, as Python compares an int with a float.
    fn eq(&self, other: &PyNumber) -> bool {
        match (*self, *other) {
            (PyNumber::Int(x), PyNumber::Int(y)) => x == y,
            (PyNumber::Float(x), PyNumber::Float(y)) => x == y,
            (PyNumber::Int(i), PyNumber::Float(f)) | (PyNumber::Float(f), PyNumber::Int(i)) => {
                // `as` saturates, beyond the reach of any JSON integer.
                f.is_finite() && f.fract() == 0.0 && f as i128 == i
            }
        }
    }
}

fn py_number(v: &Value) -> Option<PyNumber> {
    match v {
        Value::Bool(b) => Some(PyNumber::Int(i128::from(*b))),
        Value::Number(n) => Some(match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => PyNumber::Int(i128::from(i)),
            (None, Some(u)) => PyNumber::Int(i128::from(u)),
            _ => PyNumber::Float(n.as_f64()?),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn entity_id_rules() {
        for ok in ["sensor.a", "light.living_room_2", "a1.b2"] {
            assert!(valid_entity_id(ok), "{ok}");
        }
        for bad in ["", "sensor", "Sensor.a", "sensor.A", "sensor._a", "sensor.a_", "_s.a", "s_.a", "sensor.a__b",
                    "sensor.a.b", "sensor.", ".a", "sensor.a b"] {
            assert!(!valid_entity_id(bad), "{bad}");
        }
    }

    #[derive(Clone, Debug)]
    enum Op {
        Set { entity: usize, state: String, attr: u8 },
        Remove { entity: usize },
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            4 => (0..3usize, "[a-c]{0,2}", 0..3u8).prop_map(|(entity, state, attr)| Op::Set { entity, state, attr }),
            1 => (0..3usize).prop_map(|entity| Op::Remove { entity }),
        ]
    }

    proptest! {
        /// Six digits of a second and the offset, whatever the time.
        #[test]
        fn a_time_is_written_with_microseconds_and_offset(us in 0i64..4_000_000_000_000_000) {
            let t = DateTime::from_timestamp_micros(us).unwrap();
            prop_assert_eq!(format_ts(&t), t.format("%Y-%m-%dT%H:%M:%S%.6f+00:00").to_string());
        }
    }

    proptest! {
        /// Over any sequence of sets and removes:
        ///  - an event fires exactly when the stored state or attributes change
        ///  - the event's new_state is what a read returns afterwards
        ///  - last_changed moves only when the state string changes
        ///  - last_changed <= last_updated == last_reported on every write
        ///  - repeating a set is a no-op
        #[test]
        fn state_machine_invariants(ops in proptest::collection::vec(op(), 1..60)) {
            let ids = ["sensor.a", "sensor.b", "light.c"];
            let mut sm = StateMachine::default();
            let mut clock = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
            for o in ops {
                clock += chrono::Duration::microseconds(1);
                match o {
                    Op::Set { entity, state, attr } => {
                        let id = ids[entity];
                        let mut attrs = Map::new();
                        attrs.insert("n".into(), json!(attr));
                        let before = sm.get(id);
                        let out = sm.set(id, &state, attrs.clone(), Context::new("c", None), clock).unwrap();
                        let after = sm.get(id).unwrap();
                        prop_assert_eq!(out.state(), &after);
                        let differs = before.as_ref().is_none_or(|b| b.state != state || b.attributes != attrs);
                        match (&out, &before) {
                            (SetOutcome::Created(..), None) => {}
                            (SetOutcome::Updated(..), Some(_)) => prop_assert!(differs),
                            (SetOutcome::Unchanged(s), Some(b)) => { prop_assert!(!differs); prop_assert_eq!(s, b); }
                            other => prop_assert!(false, "outcome does not fit prior state: {:?}", other),
                        }
                        prop_assert!(after.last_changed <= after.last_updated);
                        prop_assert_eq!(after.last_updated, after.last_reported);
                        if let Some(b) = &before {
                            if b.state == state {
                                prop_assert_eq!(after.last_changed, b.last_changed);
                            } else {
                                prop_assert_eq!(after.last_changed, clock);
                            }
                        }
                        if let Some(e) = out.into_event() {
                            let EventData::StateChanged { old_state, new_state, .. } = e.data else {
                                panic!("a set must emit a state change");
                            };
                            prop_assert_eq!(new_state.as_ref(), Some(&after));
                            prop_assert_eq!(old_state, before.clone());
                        }
                        clock += chrono::Duration::microseconds(1);
                        let again = sm.set(id, &state, attrs, Context::new("c", None), clock).unwrap();
                        prop_assert!(matches!(again, SetOutcome::Unchanged(_)));
                        prop_assert_eq!(sm.get(id).unwrap(), after);
                    }
                    Op::Remove { entity } => {
                        let id = ids[entity];
                        let existed = sm.get(id).is_some();
                        let ev = sm.remove(id, Context::new("c", None), clock);
                        prop_assert_eq!(ev.is_some(), existed);
                        prop_assert!(sm.get(id).is_none());
                    }
                }
            }
        }

        /// With `force_update`, every write emits `state_changed`, advances
        /// `last_changed == last_updated == last_reported == now`, and keeps
        /// Python-equal attributes in their original form.
        #[test]
        fn forced_writes_always_emit_and_advance_last_changed(ops in proptest::collection::vec(op(), 1..40)) {
            let ids = ["sensor.a", "sensor.b", "light.c"];
            let mut sm = StateMachine::default();
            let mut clock = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
            for o in ops {
                clock += chrono::Duration::microseconds(1);
                match o {
                    Op::Set { entity, state, attr } => {
                        let id = ids[entity];
                        let mut attrs = Map::new();
                        attrs.insert("n".into(), json!(attr));
                        let before = sm.get(id);
                        let out = sm.set_with_force(id, &state, attrs.clone(), Context::new("c", None), clock, true).unwrap();
                        let after = sm.get(id).unwrap();
                        prop_assert_eq!(out.state(), &after);
                        match (&out, &before) {
                            (SetOutcome::Created(..), None) | (SetOutcome::Updated(..), Some(_)) => {}
                            other => prop_assert!(false, "forced write must create or update: {:?}", other),
                        }
                        prop_assert_eq!(after.last_changed, clock);
                        prop_assert_eq!(after.last_updated, clock);
                        prop_assert_eq!(after.last_reported, clock);
                        let ev = out.into_event().expect("forced write must emit state_changed");
                        let EventData::StateChanged { old_state, new_state, .. } = ev.data else {
                            panic!("expected state_changed");
                        };
                        prop_assert_eq!(old_state, before);
                        prop_assert_eq!(new_state.as_ref(), Some(&after));
                    }
                    Op::Remove { entity } => {
                        let id = ids[entity];
                        let _ = sm.remove(id, Context::new("c", None), clock);
                    }
                }
            }
        }
    }

    #[test]
    fn attributes_compare_as_python_dicts() {
        use serde_json::json;
        let same = [
            (json!(1), json!(1.0)),
            (json!(true), json!(1)),
            (json!(false), json!(0.0)),
            (json!(-0.0), json!(0)),
            (json!(1_u64 << 63), json!(9223372036854775808.0)),
            (json!({"a": [1, {"b": 2}], "c": null}), json!({"c": null, "a": [1.0, {"b": 2.0}]})),
        ];
        let different = [
            (json!(1), json!(1.5)),
            (json!(1.5), json!(1.25)),
            (json!("1"), json!(1)),
            (json!(null), json!(false)),
            (json!(9007199254740993_i64), json!(9007199254740992.0)),
            (json!(u64::MAX), json!(18446744073709551616.0)),
            (json!([1, 2]), json!([2, 1])),
            (json!([1]), json!([1, 1])),
            (json!({"a": 1}), json!({"a": 1, "b": 1})),
            (json!({"a": 1}), json!({"b": 1})),
            (json!([]), json!({})),
            (json!(""), json!(null)),
        ];
        for (a, b) in same {
            assert!(py_eq(&a, &b) && py_eq(&b, &a), "{a} == {b}");
        }
        for (a, b) in different {
            assert!(!py_eq(&a, &b) && !py_eq(&b, &a), "{a} != {b}");
        }
    }
}

//! Automations' templates against the oracle's own renders
//! (`automation_template_vectors.py`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use proptest::prelude::*;
use serde_json::Value;

use super::home::{Cause, Home, called, trigger};
use super::{Templates, literal, vet_in_automation};
use crate::zone::Zone;
use crate::{Context, Event, EventData, State};

struct Fake(HashMap<String, Arc<State>>);

impl Home for Fake {
    fn state(&self, entity_id: &str) -> Option<Arc<State>> {
        self.0.get(entity_id).cloned()
    }
    fn now(&self) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH
    }
    fn zone(&self) -> Zone {
        Zone::utc()
    }
}

fn vectors() -> Value {
    let v: Value = serde_json::from_str(include_str!("../../tests/data/automation_template_vectors.json")).unwrap();
    assert_eq!(v["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
    v
}

fn home(v: &Value) -> Fake {
    Fake(v["states"].as_object().unwrap().iter().map(|(id, s)| {
        let at = DateTime::UNIX_EPOCH;
        (id.clone(), Arc::new(State {
            entity_id: id.clone(),
            state: s[0].as_str().unwrap().into(),
            attributes: s[1].as_object().unwrap().clone(),
            last_changed: at,
            last_reported: at,
            last_updated: at,
            context: Context::new("c", None),
        }))
    }).collect())
}

/// The triggers the vectors were rendered with.
fn triggers(v: &Value, home: &Fake) -> HashMap<String, minijinja::Value> {
    let state = |id| home.0.get(id);
    let cause = Cause::State { entity_id: "light.lamp", from: state("light.lamp"), to: state("sensor.count"), hold: None, attribute: None };
    let changed = trigger(0, None, None, "state of light.lamp", &cause);
    let hold = Some(Duration::from_millis(93_603_500));
    let cause = Cause::State { entity_id: "sensor.temp", from: state("sensor.temp"), to: None, hold, attribute: Some("flag") };
    let removed = trigger(1, Some("given"), Some("Named"), "state of sensor.temp", &cause);
    let zone = Zone::named(v["zone"].as_str().unwrap()).unwrap();
    let at = DateTime::from_timestamp_micros((v["at"].as_f64().unwrap() * 1e6).round() as i64).unwrap();
    let time = trigger(0, None, None, "time", &Cause::Time { at, zone: &zone });
    let mut all = HashMap::from([("state".into(), changed), ("removed".into(), removed), ("time".into(), time), ("called".into(), called())]);
    for (i, data) in v["data"].as_array().unwrap().iter().enumerate() {
        let event = Event {
            event_type: "ping".into(),
            data: EventData::Custom(data.clone()),
            origin: "LOCAL",
            time_fired: at,
            context: Context::new("c", None),
        };
        all.insert(format!("event{i}"), trigger(0, None, None, "event 'ping'", &Cause::Event(&event)));
    }
    all
}

/// How many vectors `vet` admits, and how many of those Marge refuses at
/// render where the oracle renders.
const CHECKED: usize = 12_175;
/// The refusals order lists and mappings with `<`.
const REFUSED: usize = 18;
const LITERALS_REFUSED: usize = 22;

#[test]
fn templates_in_automations_render_as_on_the_oracle() {
    let v = vectors();
    let home = home(&v);
    let triggers = triggers(&v, &home);
    let home: Arc<dyn Home> = Arc::new(home);
    let mut templates = Templates::for_automations();
    let (mut checked, mut refused, mut wrong, mut unread) = (0, Vec::new(), Vec::new(), Vec::new());
    for row in v["templates"].as_array().unwrap() {
        let (source, with, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap(), row[2].as_str());
        if let Err(e) = vet_in_automation(source) {
            unread.push(format!("{source}: {e}"));
            continue;
        }
        checked += 1;
        // The oracle printed a Python object; Marge must refuse.
        let want = want.filter(|w| *w != "PYTHON");
        match templates.render_in_automation(source, home.clone(), triggers[with].clone()) {
            Err(e) if e.contains("not implemented") && want.is_some() => refused.push(format!("{source} with {with}: {want:?}, {e}")),
            got if got.as_deref().ok() == want => {}
            got => wrong.push(format!("{source} with {with}: oracle {want:?}, Marge {got:?}")),
        }
    }
    let some = |v: &[String]| v.iter().take(60).cloned().collect::<Vec<_>>().join("\n");
    assert!(wrong.is_empty(), "{} of {checked} differ:\n{}", wrong.len(), some(&wrong));
    assert_eq!((checked, refused.len()), (CHECKED, REFUSED), "not read:\n{}\nrefused:\n{}", some(&unread), some(&refused));
}

#[test]
fn printed_text_becomes_the_value_it_does_on_the_oracle() {
    let v = vectors();
    let (mut wrong, mut refused) = (Vec::new(), Vec::new());
    let rows = v["literals"].as_array().unwrap();
    for row in rows {
        let (text, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap());
        let want: Option<Value> = (want != "PYTHON").then(|| serde_json::from_str(want).unwrap());
        match (literal::value(text), want) {
            (Ok(got), Some(want)) if got == want => {}
            (Err(_), None) => {}
            (Err(e), Some(_)) => refused.push(format!("{text:?}: {e}")),
            (got, want) => wrong.push(format!("{text:?}: oracle {want:?}, Marge {got:?}")),
        }
    }
    assert!(wrong.is_empty(), "{} of {} differ:\n{}", wrong.len(), rows.len(), wrong.join("\n"));
    // Escapes, prefixes and numbers no template prints, and comments.
    assert_eq!(refused.len(), LITERALS_REFUSED, "refused:\n{}", refused.join("\n"));
}

proptest! {
    /// Any text is read or refused, without a panic; what is no list, mapping, number
    /// or constant stays as it is.
    #[test]
    fn reading_a_result_is_total(text in "\\PC{0,30}|[\\[\\](){}'\",:0-9a-zTrueNon .+-]{0,30}") {
        if let Ok(Value::String(kept)) = literal::value(&text) {
            prop_assert_eq!(kept, text);
        }
    }

    /// What Marge prints of a value without fractions reads back as that value.
    #[test]
    fn a_printed_value_reads_back(items in proptest::collection::vec(prop_oneof![
        any::<i64>().prop_map(Value::from), "[^\\x00-\\x1f\\x7f-\\u{ffff}]{0,8}".prop_map(Value::from), any::<bool>().prop_map(Value::from), Just(Value::Null),
    ], 0..6)) {
        let list = Value::from(items);
        let mut text = String::new();
        super::py_str(&minijinja::Value::from_serialize(&list), &mut text, true);
        prop_assert_eq!(literal::value(&text), Ok(list));
    }
}

//! The automation task: the core's engine (`marge_core::engine`) on the hub.
//!
//! The engine does no I/O; this is its host. States, events, time and ids
//! come from the hub, and calls to entities are round trips to the MQTT
//! task. The task takes an event or a service call, then plays the
//! engine's loop until its runs have finished, taking service calls that
//! arrive in between, as the oracle's loop would, so runs that trigger
//! each other for ever can still be turned off.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use marge_core::automation::{Action, Automation, ServiceAction};
use marge_core::engine::{Command, Engine, Host, Registered};
use marge_core::{Context, Event, State};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Change, Hub};
use crate::mqtt::{Begun, Outcome, Step};
use crate::services::{self, Prepared, ServiceError};

pub type Reply = oneshot::Sender<Result<Vec<Arc<State>>, ServiceError>>;

/// A call to one of the `automation.*` services.
pub type Cmd = Command<Reply>;

/// What the automation task is sent.
pub enum Msg {
    /// A call to `automation.turn_on`, `turn_off`, `toggle` or `trigger`.
    Call(Cmd),
    /// Marge is stopping: stop every run, answer every call waiting on one,
    /// and end. The reply says it is done.
    Stop(oneshot::Sender<()>),
}

/// The file the automations' entity registry is kept in.
pub const REGISTRY_FILE: &str = "automation_registry";

/// Write the automations' registry if it changed since `saved`, off the
/// runtime's threads. A failed write is logged by the storage, and tried
/// again after the next call.
async fn save_registry(engine: &Engine<HubHost>, saved: &mut Vec<Registered>) {
    let now = engine.registered();
    if now == *saved {
        return;
    }
    let Some(storage) = engine.host().hub.storage.clone() else { return };
    let entries = now.clone();
    if let Ok(Ok(())) = tokio::task::spawn_blocking(move || storage.save(REGISTRY_FILE, &entries)).await {
        *saved = now;
    }
}

/// Read `automations.yaml` from the config directory. A file that is
/// missing, cannot be read, or is not a list is an error, as the oracle's
/// `automation: !include automations.yaml` makes it; an empty file is no
/// automations. Entries that use anything unimplemented are reported and
/// left out.
pub fn read(config_dir: &Path) -> Result<Vec<Automation>, String> {
    let path = config_dir.join("automations.yaml");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| {
        tracing::error!(path = %path.display(), error = %e, "automations cannot be read");
        format!("Failed to load configuration: Unable to read file {}", path.display())
    })?;
    let entries = match yaml::read(&text) {
        Ok(yaml::Document::List(a)) => a,
        Ok(yaml::Document::Empty) => Vec::new(),
        Ok(yaml::Document::Other) => {
            return Err(format!("Failed to load configuration: {}: expected a list of automations", path.display()));
        }
        Err(e) => return Err(format!("Failed to load configuration: {}: not valid YAML: {e}", path.display())),
    };
    Ok(entries
        .iter()
        .filter_map(|v| match v.as_ref().map_err(String::clone).and_then(Automation::parse).and_then(|a| {
            for action in &a.actions {
                if let Action::Call(call) = action {
                    services::check_for_automation(&call.domain, &call.service, &call.data)?;
                }
            }
            Ok(a)
        }) {
            Ok(a) => Some(a),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "automation not loaded");
                None
            }
        })
        .collect())
}

/// Carry out an `automation.*` call. A reload reads the configuration
/// again first; if the file cannot be used the call fails and the
/// automations stay as they were.
async fn command(engine: &mut Engine<HubHost>, cmd: Cmd, config_dir: Option<&Path>) {
    if cmd.service != "reload" {
        return engine.command(cmd).await;
    }
    let Some(dir) = config_dir.map(Path::to_path_buf) else {
        let _ = cmd.reply.send(Err(ServiceError::Failed("MARGE_CONFIG_DIR is not set, so there is nothing to reload".into())));
        return;
    };
    // Reading blocks on the disk; the engine waits for it, as the oracle's
    // automations wait for their configuration.
    tracing::info!("reading automations to reload them");
    match tokio::task::spawn_blocking(move || read(&dir)).await {
        Ok(Ok(automations)) => engine.reload(automations, cmd.context, cmd.reply).await,
        Ok(Err(e)) => {
            tracing::error!("{e}; automations not reloaded");
            let _ = cmd.reply.send(Err(ServiceError::Failed(e)));
        }
        Err(_) => {
            let _ = cmd.reply.send(Err(ServiceError::Internal));
        }
    }
}

/// The engine's way to the hub.
struct HubHost {
    hub: Arc<Hub>,
    feed: mpsc::Receiver<Arc<Event>>,
}

impl Host for HubHost {
    type Call = Prepared;
    type Outcome = Outcome;
    type Reply = Reply;

    fn now(&self) -> DateTime<Utc> {
        self.hub.now()
    }

    fn monotonic(&self) -> Duration {
        self.hub.monotonic()
    }

    fn context(&self) -> Context {
        self.hub.context(None)
    }

    fn random(&self) -> u128 {
        self.hub.random()
    }

    fn state_of(&self, entity_id: &str) -> Option<String> {
        self.hub.get(entity_id).map(|s| s.state.clone())
    }

    fn write(&mut self, entity_id: &str, state: &str, attributes: Map<String, Value>, context: Context) -> Option<Arc<State>> {
        match self.hub.set(entity_id, state, attributes, context) {
            Ok((state, Change::Created | Change::Updated)) => Some(state),
            _ => None,
        }
    }

    fn fire(&mut self, event: Event) {
        self.hub.fire(event);
    }

    fn next_event(&mut self) -> Option<Arc<Event>> {
        self.feed.try_recv().ok()
    }

    fn log(&mut self, message: String) {
        tracing::warn!(target: "marge::automation", "{message}");
    }

    fn saved(&self, entity_id: &str) -> Option<(String, Map<String, Value>)> {
        self.hub.restore.last(entity_id).map(|s| (s.state, s.attributes))
    }

    fn track(&mut self, entity_id: &str) {
        self.hub.restore.track(entity_id);
    }

    fn untrack(&mut self, entity_id: &str) {
        self.hub.restore.untrack(entity_id);
    }

    fn remove(&mut self, entity_id: &str, context: Context) {
        self.hub.remove(entity_id, context);
    }

    fn answer(&mut self, reply: Reply, changed: Result<Vec<Arc<State>>, String>) {
        let _ = reply.send(changed.map_err(ServiceError::Failed));
    }

    fn prepare(&mut self, action: ServiceAction, context: Context) -> Result<Prepared, String> {
        // `load` refused automation services, which would re-enter this task.
        services::prepare(&self.hub, &action.domain, &action.service, action.data, context).map_err(|e| format!("{e:?}"))
    }

    fn begin(&mut self, call: &Prepared, hold_several: bool) -> impl Future<Output = Result<Begun, String>> + Send {
        let hub = self.hub.clone();
        async move { services::begin(&hub, call, hold_several).await.map_err(|e| format!("{e:?}")) }
    }

    fn resume(&mut self, token: u64) -> impl Future<Output = Step> + Send {
        let hub = self.hub.clone();
        async move { services::resume(&hub, token).await }
    }

    fn cancel(&mut self, token: u64) -> impl Future<Output = ()> + Send {
        let hub = self.hub.clone();
        async move { services::cancel(&hub, token).await }
    }
}

/// Create the automation entities, then start reacting. The entities exist
/// when this returns.
/// `registered` is the automations' entity registry as saved.
pub fn spawn(
    hub: Arc<Hub>,
    automations: Vec<Automation>,
    registered: Vec<Registered>,
    config_dir: Option<std::path::PathBuf>,
) -> tokio::task::JoinHandle<()> {
    let feed = hub.take_event_feed().expect("the automation task is started once");
    let (tx, mut rx) = mpsc::channel::<Msg>(crate::hub::MAILBOX);
    let _ = hub.automation.set(tx);
    let mut saved = registered.clone();
    let mut engine = Engine::with_registry(HubHost { hub, feed }, automations, registered);
    tokio::spawn(async move {
        save_registry(&engine, &mut saved).await;
        enum Next {
            Event(Arc<Event>),
            Msg(Msg),
            Time,
        }
        loop {
            // Timers ring by the hub's monotonic clock; when the harness's
            // test clock moves it forward, `clock_moved` cuts the sleep short.
            let hub = engine.host().hub.clone();
            let due = engine.next_due().map(|at| at.saturating_sub(engine.host().hub.monotonic()));
            let next = tokio::select! {
                event = engine.host_mut().feed.recv() => match event {
                    Some(event) => Next::Event(event),
                    None => return,
                },
                Some(msg) = rx.recv() => Next::Msg(msg),
                _ = tokio::time::sleep(due.unwrap_or_default()), if due.is_some() => Next::Time,
                _ = hub.clock_moved.notified() => Next::Time,
            };
            let mut stop = match next {
                Next::Time => {
                    tracing::debug!("woken by the clock: a delay may have ended");
                    None
                }
                Next::Event(event) => {
                    engine.on_event(&event).await;
                    None
                }
                Next::Msg(Msg::Call(cmd)) => {
                    command(&mut engine, cmd, config_dir.as_deref()).await;
                    save_registry(&engine, &mut saved).await;
                    None
                }
                Next::Msg(Msg::Stop(done)) => Some(done),
            };
            while stop.is_none() && engine.iterate().await {
                // Iterations can follow each other without the task ever
                // waiting; let the other tasks run, which matters on a
                // board with one core.
                tokio::task::yield_now().await;
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        Msg::Call(cmd) => {
                            command(&mut engine, cmd, config_dir.as_deref()).await;
                            save_registry(&engine, &mut saved).await;
                        }
                        Msg::Stop(done) => {
                            stop = Some(done);
                            break;
                        }
                    }
                }
            }
            if let Some(done) = stop {
                engine.stop_all().await;
                save_registry(&engine, &mut saved).await;
                let _ = done.send(());
                return;
            }
        }
    })
}


/// Reading `automations.yaml` an entry at a time. A number beyond 64 bits
/// would stop the YAML parser for the whole file; here it fails only the
/// automation it is in, as the oracle refuses only that one. So do what
/// JSON cannot hold as the oracle holds it: NaN and infinities, and
/// mapping keys that are not text.
mod yaml {
    use std::cell::Cell;
    use std::fmt;

    use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
    use serde_json::{Map, Number, Value};

    pub enum Document {
        Empty,
        List(Vec<Result<Value, String>>),
        Other,
    }

    pub fn read(text: &str) -> Result<Document, serde_yaml_ng::Error> {
        Top.deserialize(serde_yaml_ng::Deserializer::from_str(text))
    }

    struct Top;

    impl<'de> DeserializeSeed<'de> for Top {
        type Value = Document;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Document, D::Error> {
            d.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for Top {
        type Value = Document;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list of automations")
        }
        fn visit_unit<E>(self) -> Result<Document, E> {
            Ok(Document::Empty)
        }
        fn visit_none<E>(self) -> Result<Document, E> {
            Ok(Document::Empty)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Document, A::Error> {
            let mut entries = Vec::new();
            loop {
                let unheld = Cell::new(None);
                let Some(v) = seq.next_element_seed(Json(&unheld))? else { break };
                entries.push(match unheld.get() {
                    Some(what) => Err(format!("{what} is not implemented")),
                    None => Ok(v),
                });
            }
            Ok(Document::List(entries))
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Document, A::Error> {
            let ignored = Cell::new(None);
            while map.next_entry_seed(Json(&ignored), Json(&ignored))?.is_some() {}
            Ok(Document::Other)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Document, E> {
            Ok(Document::Other)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Document, E> {
            Ok(Document::Other)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Document, E> {
            Ok(Document::Other)
        }
        fn visit_i128<E>(self, _: i128) -> Result<Document, E> {
            Ok(Document::Other)
        }
        fn visit_u128<E>(self, _: u128) -> Result<Document, E> {
            Ok(Document::Other)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Document, E> {
            Ok(Document::Other)
        }
        fn visit_str<E>(self, _: &str) -> Result<Document, E> {
            Ok(Document::Other)
        }
    }

    /// A JSON value; what JSON cannot hold is noted, not fatal.
    #[derive(Clone, Copy)]
    struct Json<'a>(&'a Cell<Option<&'static str>>);

    impl<'de> DeserializeSeed<'de> for Json<'_> {
        type Value = Value;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
            d.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for Json<'_> {
        type Value = Value;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("any YAML value")
        }
        fn visit_unit<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_none<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
            d.deserialize_any(self)
        }
        fn visit_bool<E>(self, b: bool) -> Result<Value, E> {
            Ok(Value::Bool(b))
        }
        fn visit_i64<E>(self, n: i64) -> Result<Value, E> {
            Ok(Value::from(n))
        }
        fn visit_u64<E>(self, n: u64) -> Result<Value, E> {
            Ok(Value::from(n))
        }
        fn visit_i128<E>(self, n: i128) -> Result<Value, E> {
            Ok(i64::try_from(n).map(Value::from).unwrap_or_else(|_| self.unheld("a whole number beyond 64 bits")))
        }
        fn visit_u128<E>(self, n: u128) -> Result<Value, E> {
            Ok(u64::try_from(n).map(Value::from).unwrap_or_else(|_| self.unheld("a whole number beyond 64 bits")))
        }
        fn visit_f64<E>(self, n: f64) -> Result<Value, E> {
            Ok(Number::from_f64(n).map(Value::Number).unwrap_or_else(|| self.unheld("NaN or an infinity")))
        }
        fn visit_str<E>(self, s: &str) -> Result<Value, E> {
            Ok(Value::String(s.into()))
        }
        fn visit_string<E>(self, s: String) -> Result<Value, E> {
            Ok(Value::String(s))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            let mut out = Vec::new();
            while let Some(v) = seq.next_element_seed(self)? {
                out.push(v);
            }
            Ok(Value::Array(out))
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut out = Map::new();
            while let Some(k) = map.next_key_seed(self)? {
                let key = match k {
                    Value::String(s) => s,
                    _ => {
                        self.unheld("a mapping key that is not text");
                        String::new()
                    }
                };
                out.insert(key, map.next_value_seed(self)?);
            }
            Ok(Value::Object(out))
        }
    }

    impl Json<'_> {
        fn unheld(self, what: &'static str) -> Value {
            self.0.set(Some(what));
            Value::Null
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn entries(text: &str) -> Vec<Result<Value, String>> {
            match read(text).unwrap() {
                Document::List(e) => e,
                _ => panic!("not a list"),
            }
        }

        #[test]
        fn a_number_beyond_64_bits_fails_only_its_entry() {
            let e = entries("- delay: 99999999999999999999\n- delay: 5\n- n: -99999999999999999999\n");
            assert!(e[0].is_err());
            assert_eq!(e[1], Ok(serde_json::json!({"delay": 5})));
            assert!(e[2].is_err());
        }

        #[test]
        fn documents_read_as_before() {
            assert!(matches!(read("").unwrap(), Document::Empty));
            assert!(matches!(read("~").unwrap(), Document::Empty));
            assert!(matches!(read("a: 1").unwrap(), Document::Other));
            assert!(matches!(read("5").unwrap(), Document::Other));
            assert!(read("- [").is_err());
            let e = entries("- {alias: A, on: 1, x: [1.5, true, null, 'y']}\n- {2: z}\n- {x: .nan}\n- {x: -.inf}\n");
            assert_eq!(e[0], Ok(serde_json::json!({"alias": "A", "on": 1, "x": [1.5, true, null, "y"]})));
            assert!(e[1..].iter().all(Result::is_err));
        }
    }
}

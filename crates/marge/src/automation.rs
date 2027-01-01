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
use marge_core::automation::{Automation, ServiceAction};
use marge_core::engine::{Command, Engine, Host, Registered};
use marge_core::template::home::Home;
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
    Call(Box<Cmd>),
    /// Marge is stopping: stop every run, answer every call waiting on one,
    /// and end. The reply says it is done.
    Stop(oneshot::Sender<()>),
}

/// The file the automations' entity registry is kept in.
pub const REGISTRY_FILE: &str = "automation_registry";

/// Start writing the automations' registry off the event loop if it changed
/// since `saved` (or a previous write failed). Uses `Storage::prepare` so
/// out-of-order background writes drop stale snapshots, and never stalls the
/// automation task's event loop on disk `fsync`.
fn save_registry_bg(
    engine: &Engine<HubHost>,
    saved: &mut Vec<Registered>,
    retry: &Arc<std::sync::atomic::AtomicBool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let retry_needed = retry.load(std::sync::atomic::Ordering::SeqCst);
    let now = engine.registered();
    if !retry_needed && now == *saved {
        return None;
    }
    let storage = engine.host().hub.storage.clone()?;
    let prepared = storage.prepare(REGISTRY_FILE, &now).ok()?;
    retry.store(false, std::sync::atomic::Ordering::SeqCst);
    *saved = now;
    let retry = Arc::clone(retry);
    Some(tokio::task::spawn_blocking(move || {
        if storage.write(prepared).is_err() {
            retry.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }))
}

/// Flush the automations' registry synchronously (off the async runtime threads)
/// during clean shutdown so no change is lost before exit.
async fn flush_registry(
    engine: &Engine<HubHost>,
    saved: &mut Vec<Registered>,
    retry: &Arc<std::sync::atomic::AtomicBool>,
) {
    let retry_needed = retry.swap(false, std::sync::atomic::Ordering::SeqCst);
    let now = engine.registered();
    if !retry_needed && now == *saved {
        return;
    }
    let Some(storage) = engine.host().hub.storage.clone() else { return };
    let Ok(prepared) = storage.prepare(REGISTRY_FILE, &now) else { return };
    if let Ok(Ok(())) = tokio::task::spawn_blocking(move || storage.write(prepared)).await {
        *saved = now;
    } else {
        retry.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How large `automations.yaml` may be. Reading takes some twenty times the
/// file's size in memory; an installation with a thousand automations is
/// well under one MiB.
const LARGEST_FILE: u64 = 4 << 20;

/// Read `scripts.yaml` from the config directory. A file that is missing,
/// cannot be read, or is not a mapping is an error, as the oracle's
/// `script: !include scripts.yaml` makes it; an empty file is no scripts.
/// Entries that use anything unimplemented are reported and left out.
pub fn read_scripts(config_dir: &Path) -> Result<Vec<marge_core::script::Script>, String> {
    let path = config_dir.join("scripts.yaml");
    let text = std::fs::metadata(&path)
        .and_then(|m| if m.len() > LARGEST_FILE { Err(std::io::Error::other("larger than 4 MiB")) } else { Ok(()) })
        .and_then(|()| std::fs::read_to_string(&path))
        .map_err(|e| {
            tracing::error!(path = %path.display(), error = %e, "scripts cannot be read");
            format!("Failed to load configuration: Unable to read file {}", path.display())
        })?;
    let entries = match marge_core::yaml::read_mapping(&text) {
        Ok(marge_core::yaml::MappingDocument::Mapping(m)) => m,
        Ok(marge_core::yaml::MappingDocument::Empty) => Vec::new(),
        Ok(marge_core::yaml::MappingDocument::Other) => {
            return Err(format!("Failed to load configuration: {}: expected a mapping of scripts", path.display()));
        }
        Err(e) => return Err(format!("Failed to load configuration: {}: not valid YAML: {e}", path.display())),
    };
    let mut parsed: Vec<marge_core::script::Script> = entries
        .into_iter()
        .filter_map(|(key, v)| match v.and_then(|val| marge_core::script::Script::parse(&key, &val)) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(path = %path.display(), script = %key, error = %e, "script not loaded");
                None
            }
        })
        .collect();
    // Validate action calls to a fixed point so scripts can call each other in
    // any order while rejecting calls to scripts that failed to load.
    loop {
        let known: std::collections::HashSet<String> = parsed.iter().map(|s| s.object_id.clone()).collect();
        let before = parsed.len();
        parsed.retain(|s| match s.visit_calls(&mut |c| services::check_for_automation(c, &known)) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(path = %path.display(), script = %s.object_id, error = %e, "script not loaded");
                false
            }
        });
        if parsed.len() == before {
            break;
        }
    }
    Ok(parsed)
}

/// Read `automations.yaml` from the config directory. A file that is
/// missing, cannot be read, or is not a list is an error, as the oracle's
/// `automation: !include automations.yaml` makes it; an empty file is no
/// automations. Entries that use anything unimplemented are reported and
/// left out.
pub fn read(config_dir: &Path, known_scripts: &std::collections::HashSet<String>) -> Result<Vec<Automation>, String> {
    let path = config_dir.join("automations.yaml");
    let text = std::fs::metadata(&path)
        .and_then(|m| if m.len() > LARGEST_FILE { Err(std::io::Error::other("larger than 4 MiB")) } else { Ok(()) })
        .and_then(|()| std::fs::read_to_string(&path))
        .map_err(|e| {
        tracing::error!(path = %path.display(), error = %e, "automations cannot be read");
        format!("Failed to load configuration: Unable to read file {}", path.display())
    })?;
    let entries = match marge_core::yaml::read(&text) {
        Ok(marge_core::yaml::Document::List(a)) => a,
        Ok(marge_core::yaml::Document::Empty) => Vec::new(),
        Ok(marge_core::yaml::Document::Other) => {
            return Err(format!("Failed to load configuration: {}: expected a list of automations", path.display()));
        }
        Err(e) => return Err(format!("Failed to load configuration: {}: not valid YAML: {e}", path.display())),
    };
    Ok(entries
        .iter()
        .enumerate()
        .filter_map(|(at, v)| match v.as_ref().map_err(String::clone).and_then(Automation::parse).and_then(|a| {
            a.visit_calls(&mut |c| services::check_for_automation(c, known_scripts))?;
            Ok(a)
        }) {
            Ok(a) => Some(a),
            Err(e) => {
                // Counted from 1, for looking it up in the file.
                let alias = v.as_ref().ok().and_then(|v| v["alias"].as_str());
                tracing::warn!(path = %path.display(), entry = at + 1, alias, error = %e, "automation not loaded");
                None
            }
        })
        .collect())
}

/// Carry out an `automation.*` or `script.*` call. A reload reads the
/// configuration again first; if the file cannot be used the call fails and
/// the entities stay as they were.
async fn command(engine: &mut Engine<HubHost>, cmd: Cmd, config_dir: Option<&Path>) {
    if cmd.service != "reload" {
        return engine.command(cmd).await;
    }
    let Some(dir) = config_dir.map(Path::to_path_buf) else {
        let _ = cmd.reply.send(Err(ServiceError::Failed("MARGE_CONFIG_DIR is not set, so there is nothing to reload".into())));
        return;
    };
    if cmd.domain == "script" {
        tracing::info!("reading scripts to reload them");
        match tokio::task::spawn_blocking(move || read_scripts(&dir)).await {
            Ok(Ok(scripts)) => {
                engine.reload_scripts(scripts).await;
                let names = engine.script_names();
                engine.host().hub.set_scripts(names);
                let _ = cmd.reply.send(Ok(Vec::new()));
            }
            Ok(Err(e)) => {
                tracing::error!("{e}; scripts not reloaded");
                let _ = cmd.reply.send(Err(ServiceError::Failed(e)));
            }
            Err(_) => {
                let _ = cmd.reply.send(Err(ServiceError::Internal));
            }
        }
        return;
    }
    // Reading blocks on the disk; the engine waits for it, as the oracle's
    // automations wait for their configuration.
    tracing::info!("reading automations to reload them");
    let known_scripts: std::collections::HashSet<String> = engine.script_names().into_iter().collect();
    match tokio::task::spawn_blocking(move || read(&dir, &known_scripts)).await {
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

    fn time_zone(&self) -> marge_core::zone::Zone {
        self.hub.time_zone.clone()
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

    fn home(&self) -> Arc<dyn Home> {
        self.hub.clone()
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

    fn prepare(&mut self, action: ServiceAction, context: Context) -> Result<marge_core::engine::PreparedCall<Prepared>, String> {
        services::prepare(&self.hub, &action.domain, &action.service, action.data, &action.printed, context).map_err(|e| format!("{e:?}"))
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

/// Create the automation and script entities, then start reacting. The entities
/// exist when this returns.
/// `registered` is the automations' entity registry as saved.
pub fn spawn(
    hub: Arc<Hub>,
    automations: Vec<Automation>,
    scripts: Vec<marge_core::script::Script>,
    registered: Vec<Registered>,
    config_dir: Option<std::path::PathBuf>,
) -> tokio::task::JoinHandle<()> {
    let feed = hub.take_event_feed().expect("the automation task is started once");
    let (tx, mut rx) = mpsc::channel::<Msg>(crate::hub::MAILBOX);
    let _ = hub.automation.set(tx);
    let mut saved = registered.clone();
    let retry = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut engine = Engine::with_registry_and_scripts(HubHost { hub: hub.clone(), feed }, automations, scripts, registered);
    hub.set_scripts(engine.script_names());
    tokio::spawn(async move {
        let mut pending_saves: Vec<tokio::task::JoinHandle<()>> = save_registry_bg(&engine, &mut saved, &retry).into_iter().collect();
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
                    command(&mut engine, *cmd, config_dir.as_deref()).await;
                    pending_saves.retain(|h| !h.is_finished());
                    if let Some(h) = save_registry_bg(&engine, &mut saved, &retry) {
                        pending_saves.push(h);
                    }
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
                            command(&mut engine, *cmd, config_dir.as_deref()).await;
                            pending_saves.retain(|h| !h.is_finished());
                            if let Some(h) = save_registry_bg(&engine, &mut saved, &retry) {
                                pending_saves.push(h);
                            }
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
                for h in pending_saves.drain(..) {
                    let _ = h.await;
                }
                flush_registry(&engine, &mut saved, &retry).await;
                let _ = done.send(());
                return;
            }
        }
    })
}

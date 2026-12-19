//! Runs automations: watches the bus, checks conditions, calls services.
//!
//! Runs go on alongside each other as they do on the oracle, where each is
//! a task on one asyncio event loop. Marge plays that loop's iterations
//! through, for the steps where its order shows:
//!
//! - A run starts within the iteration its trigger fires in, and goes on
//!   until a call hands the MQTT client a message.
//! - The client writes every message handed to it at the end of the next
//!   iteration. A call waiting on one goes on in the iteration after: it
//!   hands over its next message, or, once all are out, writes the state it
//!   assumed. A state written reaches the triggers at once, and a run they
//!   start runs within that iteration.
//! - Its run goes on two iterations after the call finished, or four when
//!   the call reached several entities, which the oracle gathers; their
//!   parts also start an iteration late.
//! - A call that hands over nothing does not wait: its run goes straight on.
//! - A queued run goes on the iteration after the run before it ends.
//!
//! - A restarting run goes on, and announces itself, only once the runs it
//!   stops have ended: [`RESTART_WAIT`] iterations later.
//!
//! The scenarios `automation_modes` and `automation_runs_interleaved` pin
//! these rules.
//!
//! The loop is played only while runs are in flight: nothing outside waits,
//! as the MQTT task answers every step at once.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use marge_core::automation::Automation;
use marge_core::{Context, Event, EventData, State, format_ts, valid_entity_id};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Change, Hub};
use crate::mqtt::{Begun, Outcome, Step};
use crate::services::{self, ServiceError};

/// A call to one of the `automation.*` services.
pub struct Cmd {
    pub service: String,
    pub entity_ids: Vec<String>,
    pub data: Map<String, Value>,
    pub context: Context,
    /// Receives the states the call changed.
    pub reply: oneshot::Sender<Result<Vec<Arc<State>>, ServiceError>>,
}

struct Runtime {
    entity_id: String,
    automation: Automation,
    enabled: bool,
    last_triggered: Option<DateTime<Utc>>,
    /// Its runs, oldest first, queued ones included.
    runs: Vec<u64>,
    /// The context of the latest trigger or call, and when. The oracle's
    /// entity writes its state in it for a while, whichever run writes.
    /// The context of the last run or command, and when it was set, by
    /// the hub's monotonic clock.
    context: Option<(Context, Duration)>,
}

/// Iterations a restarting run waits, after the one it started in, for the
/// runs it stops: on the oracle the stop signal, the stopped run's waiting,
/// the cancelling of its call, its end, and three futures in turn before
/// the restarting run goes on, nine iterations in. Recorded in
/// `automation_runs_interleaved`, which 8 and 9 both match; 8 is the count.
const RESTART_WAIT: u8 = 8;

/// How long a context stays the one an automation's writes carry.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

/// Read `automations.yaml` from the config directory. Entries that use
/// anything unimplemented are reported and left out.
pub fn load(config_dir: &Path) -> Vec<Automation> {
    let path = config_dir.join("automations.yaml");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            eprintln!("{}: cannot be read, so no automations are loaded: {e}", path.display());
            return Vec::new();
        }
    };
    let entries = match serde_yaml_ng::from_str::<Value>(&text) {
        Ok(Value::Array(a)) => a,
        Ok(Value::Null) => Vec::new(),
        Ok(_) => {
            eprintln!("{}: expected a list of automations", path.display());
            Vec::new()
        }
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            Vec::new()
        }
    };
    entries
        .iter()
        .filter_map(|v| match Automation::parse(v).and_then(|a| {
            for action in &a.actions {
                services::check_for_automation(&action.domain, &action.service, &action.data)?;
            }
            Ok(a)
        }) {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("{}: automation not loaded: {e}", path.display());
                None
            }
        })
        .collect()
}

/// Create the automation entities, then start reacting. The entities exist
/// when this returns.
pub fn spawn(hub: Arc<Hub>, automations: Vec<Automation>) -> tokio::task::JoinHandle<()> {
    let mut feed = hub.take_event_feed().expect("the automation task is started once");
    let (tx, mut rx) = mpsc::channel::<Cmd>(crate::hub::MAILBOX);
    let _ = hub.automation.set(tx);
    let mut engine = Engine {
        hub,
        runtimes: Vec::new(),
        runs: HashMap::new(),
        next_id: 0,
        next: VecDeque::new(),
        unwritten: Vec::new(),
        waiters: HashMap::new(),
    };
    for automation in automations {
        let base = format!("automation.{}", marge_core::mqtt::slugify(&automation.alias));
        if !valid_entity_id(&base) {
            eprintln!("automation `{}`: alias yields no entity id; not loaded", automation.alias);
            continue;
        }
        let taken = |c: &str| engine.runtimes.iter().any(|r| r.entity_id == c);
        let entity_id =
            if taken(&base) { (2..).map(|n| format!("{base}_{n}")).find(|c| !taken(c)).unwrap() } else { base };
        // As on the oracle: on or off as when Marge stopped, unless the
        // configuration says which, and on by default; the last run's time
        // is kept either way.
        let saved = engine.hub.restore.last(&entity_id);
        let enabled = automation.initial_state.or(saved.as_ref().map(|s| s.state == "on")).unwrap_or(true);
        let last_triggered = saved
            .as_ref()
            .and_then(|s| s.attributes.get("last_triggered")?.as_str().map(str::to_string))
            .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
            .map(|t| t.with_timezone(&Utc));
        engine.hub.restore.track(&entity_id);
        engine.runtimes.push(Runtime { entity_id, automation, enabled, last_triggered, runs: Vec::new(), context: None });
        engine.write_state(engine.runtimes.len() - 1);
    }
    tokio::spawn(async move {
        loop {
            tokio::select! {
                event = feed.recv() => match event {
                    Some(event) => engine.on_event(&event).await,
                    None => return,
                },
                Some(cmd) = rx.recv() => engine.on_service(cmd).await,
            }
            engine.settle(&mut feed).await;
        }
    })
}

struct Run {
    /// Index of its automation.
    rt: usize,
    context: Context,
    /// The next action to take.
    next: usize,
    /// Tokens of the current call's parts still in flight.
    parts: Vec<u64>,
    /// The current call reaches several entities, which the oracle gathers.
    gathered: bool,
    /// A gathered call announced but not yet sent to its entities.
    prepared: Option<services::Prepared>,
    /// How the current call has gone so far.
    outcome: Option<Outcome>,
    /// The `automation.trigger` call waiting for this run.
    waiter: Option<u64>,
    /// A `queued` run waiting for the ones before it.
    queued: bool,
    /// A restarting run not yet announced, with its trigger's description.
    unannounced: Option<Option<String>>,
}

/// One thing an iteration of the oracle's event loop does.
enum Item {
    /// The client writes the messages handed to it.
    Write,
    /// A call's part saw its message go out, with the run and token.
    Written(u64, u64),
    /// The run goes on after this many more iterations.
    Wake(u64, u8),
}

/// An `automation.trigger` call, answered once its runs have finished.
struct Waiter {
    left: usize,
    reply: oneshot::Sender<Result<Vec<Arc<State>>, ServiceError>>,
}

struct Engine {
    hub: Arc<Hub>,
    runtimes: Vec<Runtime>,
    runs: HashMap<u64, Run>,
    /// Source of run and waiter ids.
    next_id: u64,
    /// What the next iteration of the loop does, in order.
    next: VecDeque<Item>,
    /// Calls' parts whose latest message the client has not written yet,
    /// with their runs, in the order handed over.
    unwritten: Vec<(u64, u64)>,
    waiters: HashMap<u64, Waiter>,
}

impl Engine {
    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    async fn on_event(&mut self, event: &Event) {
        // Cheap exit for the common case: our own bookkeeping and events nothing listens for.
        if matches!(&event.data, EventData::StateChanged { entity_id, .. } if entity_id.starts_with("automation.")) {
            return;
        }
        for i in 0..self.runtimes.len() {
            if !self.runtimes[i].enabled {
                continue;
            }
            for source in self.runtimes[i].automation.triggered_by(event) {
                if self.conditions_hold(i) {
                    self.start(i, Some(source), &event.context, None).await;
                }
            }
        }
    }

    /// Play the loop's iterations until every run has finished.
    async fn settle(&mut self, feed: &mut mpsc::Receiver<Arc<Event>>) {
        loop {
            self.take_events(feed).await;
            let mut now = std::mem::take(&mut self.next);
            // The socket is ready for writing; that comes after the work queued.
            if !self.unwritten.is_empty() {
                now.push_back(Item::Write);
            }
            if now.is_empty() {
                return;
            }
            for item in now {
                match item {
                    Item::Write => {
                        for (id, token) in std::mem::take(&mut self.unwritten) {
                            self.next.push_back(Item::Written(id, token));
                        }
                    }
                    Item::Wake(id, 0) => self.advance(id).await,
                    Item::Wake(id, n) => self.next.push_back(Item::Wake(id, n - 1)),
                    Item::Written(id, token) => {
                        if !self.runs.contains_key(&id) {
                            continue;
                        }
                        match services::resume(&self.hub, token).await {
                            Step::More => self.unwritten.push((id, token)),
                            Step::Done(part) => {
                                if let Some(run) = self.runs.get_mut(&id) {
                                    run.parts.retain(|t| *t != token);
                                    run.outcome.get_or_insert_default().merge(part);
                                    if run.parts.is_empty() {
                                        self.next.push_back(Item::Wake(id, if run.gathered { 3 } else { 1 }));
                                    }
                                }
                            }
                        }
                    }
                }
                self.take_events(feed).await;
            }
        }
    }

    /// Events already fired, the states just written among them, reach the
    /// triggers before anything else goes on.
    async fn take_events(&mut self, feed: &mut mpsc::Receiver<Arc<Event>>) {
        while let Ok(event) = feed.try_recv() {
            self.on_event(&event).await;
        }
    }

    fn conditions_hold(&self, i: usize) -> bool {
        let hub = &self.hub;
        self.runtimes[i].automation.conditions_hold(&|entity_id| hub.get(entity_id).map(|s| s.state.clone()))
    }

    /// Start a run, if the automation's mode allows another, the way the
    /// oracle's script does.
    async fn start(&mut self, i: usize, source: Option<String>, cause: &Context, waiter: Option<u64>) {
        let context = Context { parent_id: Some(cause.id.clone()), ..self.hub.context(None) };
        // Set before the mode is consulted, so even a refused run's context
        // is the one the next write carries.
        self.runtimes[i].context = Some((context.clone(), self.hub.monotonic()));
        let rt = &self.runtimes[i];
        let busy = !rt.runs.is_empty();
        let mode = rt.automation.mode.clone();
        if busy {
            let refused = match mode.as_str() {
                "single" => Some("Already running"),
                "restart" => None,
                _ if rt.runs.len() >= rt.automation.max as usize => Some("Maximum number of runs exceeded"),
                _ => None,
            };
            if let Some(why) = refused {
                if rt.automation.log_refused_runs {
                    eprintln!("{}: {why}", rt.automation.alias);
                }
                self.release(waiter);
                return;
            }
        }
        let id = self.new_id();
        let queued = busy && mode == "queued";
        self.runs.insert(id, Run { rt: i, context: context.clone(), next: 0, parts: Vec::new(), gathered: false, prepared: None, outcome: None, waiter, queued, unannounced: None });
        self.runtimes[i].runs.push(id);
        if busy && mode == "restart" {
            // The new run is counted first, as on the oracle, so the
            // automation never shows as idle in between.
            for other in self.runtimes[i].runs.clone() {
                if other != id {
                    self.stop(other).await;
                }
            }
        }

        if busy && mode == "restart" {
            // A restarting run waits for the others to stop, and only then
            // announces itself.
            if let Some(run) = self.runs.get_mut(&id) {
                run.unannounced = Some(source);
            }
            self.next.push_back(Item::Wake(id, RESTART_WAIT));
            return;
        }
        self.announce(id, source);
        if !queued {
            self.advance(id).await;
        }
    }

    /// Fire `automation_triggered` for the run and show it started.
    fn announce(&mut self, id: u64, source: Option<String>) {
        let Some(run) = self.runs.get(&id) else { return };
        let (i, context) = (run.rt, run.context.clone());
        let now = self.hub.now();
        let rt = &mut self.runtimes[i];
        let mut data = Map::new();
        data.insert("name".into(), json!(rt.automation.alias));
        data.insert("entity_id".into(), json!(rt.entity_id));
        if let Some(source) = source {
            data.insert("source".into(), json!(source));
        }
        if let Some(item) = &rt.automation.id {
            data.insert("item_id".into(), json!(item));
        }
        data.insert("run_id".into(), json!(format!("{:032x}", self.hub.random())));
        self.hub.fire(Event {
            event_type: "automation_triggered".into(),
            data: EventData::Custom(Value::Object(data)),
            origin: "LOCAL",
            time_fired: now,
            context,
        });
        rt.last_triggered = Some(now);
        self.write_state(i);
    }

    /// Take the run's next actions until one sends a message, or finish the
    /// run. A failed call ends the run.
    async fn advance(&mut self, id: u64) {
        loop {
            if !self.step(id).await {
                return;
            }
        }
    }

    /// Take the run's next action. Returns whether the run goes straight on,
    /// as it does after a call that sent nothing.
    async fn step(&mut self, id: u64) -> bool {
        let Some(run) = self.runs.get_mut(&id) else { return false };
        if let Some(source) = run.unannounced.take() {
            self.announce(id, source);
        }
        let Some(run) = self.runs.get_mut(&id) else { return false };
        let i = run.rt;
        if let Some(outcome) = run.outcome.take()
            && let Err(e) = outcome.into_result()
        {
            let action = &self.runtimes[i].automation.actions[run.next - 1];
            eprintln!("{}: action {}.{} failed, so the run ends: {e:?}", self.runtimes[i].automation.alias, action.domain, action.service);
            self.finish(id);
            return false;
        }
        let (call, held) = match run.prepared.take() {
            Some(call) => (call, true),
            None => {
                let Some(action) = self.runtimes[i].automation.actions.get(run.next).cloned() else {
                    self.finish(id);
                    return false;
                };
                run.next += 1;
                let context = run.context.clone();
                // `load` refused automation services, which would re-enter this task.
                match services::prepare(&self.hub, &action.domain, &action.service, action.data, context) {
                    Err(e) => {
                        let alias = &self.runtimes[i].automation.alias;
                        eprintln!("{alias}: action {}.{} failed, so the run ends: {e:?}", action.domain, action.service);
                        self.finish(id);
                        return false;
                    }
                    Ok(call) => (call, false),
                }
            }
        };
        let index = run.next - 1;
        match services::begin(&self.hub, &call, !held).await {
            Err(e) => {
                let action = &self.runtimes[i].automation.actions[index];
                eprintln!("{}: action {}.{} failed, so the run ends: {e:?}", self.runtimes[i].automation.alias, action.domain, action.service);
                self.finish(id);
                false
            }
            Ok(Begun { held: true, .. }) => {
                if let Some(run) = self.runs.get_mut(&id) {
                    run.prepared = Some(call);
                    self.next.push_back(Item::Wake(id, 0));
                }
                false
            }
            Ok(Begun { tokens, outcome, several, .. }) => {
                let Some(run) = self.runs.get_mut(&id) else { return false };
                run.outcome = Some(outcome);
                run.gathered = several;
                // Nothing sent, nothing to wait for: the run goes straight on.
                let waits = !tokens.is_empty();
                for token in tokens {
                    run.parts.push(token);
                    self.unwritten.push((id, token));
                }
                !waits
            }
        }
    }

    /// The run has ended: it no longer counts, and a queued one may go.
    fn finish(&mut self, id: u64) {
        let Some(run) = self.runs.remove(&id) else { return };
        let rt = &mut self.runtimes[run.rt];
        rt.runs.retain(|r| *r != id);
        let next = rt.runs.first().copied();
        self.write_state(run.rt);
        self.release(run.waiter);
        if let Some(next) = next
            && let Some(queued) = self.runs.get_mut(&next)
            && std::mem::take(&mut queued.queued)
        {
            self.next.push_back(Item::Wake(next, 0));
        }
    }

    /// End a run where it is: nothing more is sent, and what its calls in
    /// flight assumed is not written. Writes no state.
    async fn stop(&mut self, id: u64) {
        let Some(run) = self.runs.remove(&id) else { return };
        self.runtimes[run.rt].runs.retain(|r| *r != id);
        for token in run.parts {
            services::cancel(&self.hub, token).await;
        }
        self.release(run.waiter);
    }

    fn release(&mut self, waiter: Option<u64>) {
        let Some(w) = waiter else { return };
        if let Some(entry) = self.waiters.get_mut(&w) {
            entry.left -= 1;
            if entry.left == 0
                && let Some(entry) = self.waiters.remove(&w)
            {
                let _ = entry.reply.send(Ok(Vec::new()));
            }
        }
    }

    async fn on_service(&mut self, cmd: Cmd) {
        let all = cmd.entity_ids.iter().any(|e| e == "all");
        let targets: Vec<usize> =
            (0..self.runtimes.len()).filter(|&i| all || cmd.entity_ids.contains(&self.runtimes[i].entity_id)).collect();
        if cmd.service == "trigger" {
            // A manual trigger runs even when the automation is off, and
            // skips the conditions unless told otherwise. The call returns
            // once its runs have finished. The waiter counts itself until
            // every run is started, so none can answer it early.
            let skip = cmd.data.get("skip_condition").and_then(Value::as_bool).unwrap_or(true);
            let w = self.new_id();
            self.waiters.insert(w, Waiter { left: 1, reply: cmd.reply });
            for i in targets {
                if skip || self.conditions_hold(i) {
                    if let Some(entry) = self.waiters.get_mut(&w) {
                        entry.left += 1;
                    }
                    self.start(i, None, &cmd.context, Some(w)).await;
                }
            }
            self.release(Some(w));
            return;
        }
        let mut changed = Vec::new();
        for i in targets {
            let enabled = self.runtimes[i].enabled;
            let enable = match cmd.service.as_str() {
                "turn_on" => true,
                "turn_off" => false,
                "toggle" => !enabled,
                _ => continue,
            };
            if !enable && enabled && cmd.data.get("stop_actions").and_then(Value::as_bool).unwrap_or(true) {
                for id in self.runtimes[i].runs.clone() {
                    self.stop(id).await;
                }
            }
            self.runtimes[i].enabled = enable;
            self.runtimes[i].context = Some((cmd.context.clone(), self.hub.monotonic()));
            if let Some(state) = self.write_state(i) {
                changed.push(state);
            }
        }
        let _ = cmd.reply.send(Ok(changed));
    }

    /// Returns the stored state if this write changed it.
    fn write_state(&self, i: usize) -> Option<Arc<State>> {
        let rt = &self.runtimes[i];
        let context = match &rt.context {
            Some((context, at)) if self.hub.monotonic().saturating_sub(*at) < CONTEXT_RECENT => context.clone(),
            _ => self.hub.context(None),
        };
        let mut attrs = Map::new();
        if let Some(id) = &rt.automation.id {
            attrs.insert("id".into(), json!(id));
        }
        attrs.insert("last_triggered".into(), json!(rt.last_triggered.as_ref().map(format_ts)));
        attrs.insert("mode".into(), json!(rt.automation.mode));
        attrs.insert("current".into(), json!(rt.runs.len()));
        if matches!(rt.automation.mode.as_str(), "queued" | "parallel") {
            attrs.insert("max".into(), json!(rt.automation.max));
        }
        attrs.insert("friendly_name".into(), json!(rt.automation.alias));
        match self.hub.set(&rt.entity_id, if rt.enabled { "on" } else { "off" }, attrs, context) {
            Ok((state, Change::Created | Change::Updated)) => Some(state),
            _ => None,
        }
    }
}

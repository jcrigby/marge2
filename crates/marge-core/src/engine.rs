//! The automation engine: watches events, checks conditions, runs actions.
//!
//! Runs go on alongside each other as they do on the oracle, where each is
//! a task on one asyncio event loop. The engine plays that loop's
//! iterations through, one per [`Engine::iterate`], for the steps where its
//! order shows:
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
//! - A restarting run goes on, and announces itself, only once the runs it
//!   stops have ended: [`RESTART_WAIT`] iterations later.
//!
//! - A run goes on two iterations after its delay or wait ended; one whose
//!   wait another run's write ended goes on before that run.
//!
//! `docs/scheduling.md` gives each rule's cause and the scenario that holds
//! it, and `scripts/schedule-mutants.py` checks that they do.
//!
//! Everything outside goes through a [`Host`]: states, events, time, ids,
//! and the calls to entities, which on the oracle and in Marge's shell are
//! round trips to the MQTT client. The engine does no I/O of its own, so
//! a fake host drives it in tests. Between iterations the shell may hand
//! it service calls, so runs that trigger each other for ever can still be
//! turned off.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use serde_json::{Map, Value, json};

use crate::automation::{
    Action, Automation, Condition, Fired, Hold, HoldKind, NumericStateSpec, RepeatKind, Sequence, ServiceAction,
    Step as ActionStep, TimeOfDay, TimePattern, Trigger, Wait, check_numeric_state, eval_conditions_full, render_value,
    time_patterns, times, triggered_by, value_bytes,
};
use crate::script::{Script, py_timedelta};
use crate::template::Templates;
use crate::template::home::{self, Cause, Home};
use crate::zone::Zone;
use crate::{Context, Event, EventData, State, format_ts, valid_entity_id};

/// What the first half of a call to entities did.
#[derive(Debug, Default)]
pub struct Begun<O> {
    /// Parts in flight, each waiting on a message the client has been
    /// handed.
    pub tokens: Vec<u64>,
    /// How the parts that finished at once went.
    pub outcome: O,
    /// The call reaches several entities, which the oracle gathers.
    pub several: bool,
    /// Held as asked: nothing was done.
    pub held: bool,
}

/// How a part in flight went on after its message was written.
#[derive(Debug)]
pub enum Step<O> {
    /// Another message went out; the part is not finished.
    More,
    /// The part is finished; this is how it went.
    Done(O),
}

/// How a call's parts went, merged as they finish.
pub trait Outcome: Default + Send {
    fn merge(&mut self, part: Self);
    /// Why the call failed, if it did.
    fn failure(self) -> Option<String>;
}

/// What [`Host::prepare`] produced for an action call.
pub enum PreparedCall<C> {
    /// A call to an external domain (e.g. MQTT entity), carried out via
    /// [`Host::begin`], [`Host::resume`], and [`Host::cancel`].
    External(C),
    /// A call handled directly inside the engine (`automation.*`, and later `script.*`).
    Internal(Box<InternalCall>),
}

/// An in-engine service call (already validated and announced via `call_service`).
pub struct InternalCall {
    pub domain: String,
    pub service: String,
    pub entity_ids: Vec<String>,
    pub data: Map<String, Value>,
    pub context: Context,
}

/// Everything the engine reaches outside itself.
pub trait Host: Send {
    /// A call checked and announced, ready to begin.
    type Call: Send;
    type Outcome: Outcome;
    /// Where the answer to an `automation.trigger` call goes.
    type Reply: Send;

    fn now(&self) -> DateTime<Utc>;
    /// The home's time zone, in which times of day are given.
    fn time_zone(&self) -> Zone;
    /// Time since an arbitrary start, for how long ago something happened.
    fn monotonic(&self) -> Duration;
    /// A new context with no parent.
    fn context(&self) -> Context;
    /// 128 bits for ids the oracle makes at random.
    fn random(&self) -> u128;
    fn state_of(&self, entity_id: &str) -> Option<String>;
    /// What templates read the home through.
    fn home(&self) -> Arc<dyn Home>;
    /// Write a state; the stored state if this changed it.
    fn write(&mut self, entity_id: &str, state: &str, attributes: Map<String, Value>, context: Context) -> Option<Arc<State>>;
    fn fire(&mut self, event: Event);
    /// An event fired and not yet seen by the engine, if any.
    fn next_event(&mut self) -> Option<Arc<Event>>;
    fn log(&mut self, message: String);
    /// The state saved for an entity before a restart, with its attributes.
    fn saved(&self, entity_id: &str) -> Option<(String, Map<String, Value>)>;
    /// Save this entity's state from now on.
    fn track(&mut self, entity_id: &str);
    /// Stop saving this entity's state.
    fn untrack(&mut self, entity_id: &str);
    /// Remove a state.
    fn remove(&mut self, entity_id: &str, context: Context);
    fn answer(&mut self, reply: Self::Reply, changed: Result<Vec<Arc<State>>, String>);

    /// The first half of a call: check it and fire `call_service`.
    fn prepare(&mut self, action: ServiceAction, context: Context) -> Result<PreparedCall<Self::Call>, String>;
    /// The second half: the entities decide and hand over their first
    /// messages. With `hold_several`, a call reaching several entities does
    /// nothing yet and says so; it is begun again an iteration later.
    fn begin(&mut self, call: &Self::Call, hold_several: bool) -> impl Future<Output = Result<Begun<Self::Outcome>, String>> + Send;
    /// A part's message was written: it goes on.
    fn resume(&mut self, token: u64) -> impl Future<Output = Step<Self::Outcome>> + Send;
    /// A part is abandoned: nothing more is sent, and what it assumed is
    /// not written.
    fn cancel(&mut self, token: u64) -> impl Future<Output = ()> + Send;
}

/// A call to one of the `automation.*` or `script.*` services.
pub struct Command<R> {
    pub domain: String,
    pub service: String,
    pub entity_ids: Vec<String>,
    pub data: Map<String, Value>,
    pub context: Context,
    /// Receives the states the call changed.
    pub reply: R,
}

/// Iterations a restarting run waits, after the one it started in, for the
/// runs it stops: on the oracle the stop signal, the stopped run's waiting,
/// the cancelling of its call, its end, and three futures in turn before
/// the restarting run goes on, nine iterations in. Recorded in
/// `automation_runs_interleaved` and `automation_restart_wait`, which 8 and
/// 9 both match, and 6, 7, 10 and 11 do not: runs move on alternate
/// iterations, so the count shows only to within a pair. 8 is the count.
pub const RESTART_WAIT: u8 = 8;

/// Events one iteration takes at most. Far above what any recorded
/// scenario fires in one iteration, so it never reorders those; it only
/// bounds an automation that keeps triggering itself.
pub const EVENTS_PER_ITERATION: usize = 1024;

/// How deep starts may nest. On the oracle a trigger's callback runs
/// inside the write that fires it, and the run it starts takes its first
/// steps before the run that wrote goes on; Marge takes the events a start
/// fired before the run's first step. A run that triggers itself so would
/// recurse without end: past this depth a start leaves its events to the
/// loop that is taking them, and the iteration's budget bounds the work.
pub const NESTED_STARTS: usize = 8;

/// How often the wall clock is compared with the monotonic one while a timer
/// waits, as nothing tells of its being set.
const CLOCK_CHECK: Duration = Duration::from_secs(60);

/// How far the wall clock may be set forward and the times it passed still
/// start their automations. Past that the clock was wrong rather than
/// late, as on a board without a battery at its start, and what it passed
/// is left for the next day. cron draws the same line.
const MADE_UP_FOR: TimeDelta = TimeDelta::hours(3);

/// How long a context stays the one an automation's writes carry.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

/// Maximum iterations allowed across all `repeat` loops in a single run,
/// matching Home Assistant's 10,000-iteration loop guard.
const MAX_REPEAT_ITERATIONS: usize = 10_000;

/// Maximum approximate byte size of a run's variables (or a single rendered
/// `for_each` list), preventing template array amplification OOMs.
const MAX_RUN_VARS_BYTES: usize = 2 << 20;

/// Maximum synchronous steps one `advance` turn may take before yielding back
/// to the event loop, so `automation.turn_off` and `SIGTERM` always preempt.
const MAX_STEPS_PER_TURN: usize = 256;

/// Maximum nesting depth for in-engine calls (e.g. an automation calling
/// `automation.trigger` on another automation or itself).
const MAX_CALL_DEPTH: usize = 64;

/// Global cap on concurrent active/queued runs across all automations and
/// scripts, bounding worst-case memory and scheduling work.
const MAX_ACTIVE_RUNS: usize = 1024;

/// Global cap on total variable storage across all active runs, preventing
/// parallel runs with large caller-supplied variables from exhausting memory.
const MAX_TOTAL_RUN_VARS_BYTES: usize = 32 << 20;

/// Coerce a JSON value to bool following Home Assistant's `cv.boolean`.
fn coerced_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|n| n != 0.0),
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" | "enable" => Some(true),
            "0" | "false" | "no" | "off" | "disable" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// What the entity registry keeps for an automation with an id, across a
/// restart: the entity id it was given, and its alias, which is what an
/// automation no longer configured shows as its name.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Registered {
    pub id: String,
    pub entity_id: String,
    pub alias: String,
}

enum RuntimeKind {
    Automation(Automation),
    Script(Script),
}

struct Runtime {
    entity_id: String,
    kind: RuntimeKind,
    enabled: bool,
    last_triggered: Option<DateTime<Utc>>,
    /// For scripts: description of the last executed action, cleared when idle.
    last_action: Option<String>,
    /// Its runs, oldest first, queued ones included.
    runs: Vec<u64>,
    /// The context of the latest trigger or call, and when, by the host's
    /// monotonic clock. The oracle's entity writes its state in it for a
    /// while, whichever run writes.
    context: Option<(Context, Duration)>,
    /// Removed by a reload. It stays in place, so that the indices runs
    /// hold stay valid, and remembers what an automation or script created in
    /// its place takes back: on or off and its last run, and, with an id, its
    /// entity id, as the oracle's entity registry keeps it.
    gone: bool,
    /// `(trigger_index, entity_id)` pairs for `numeric_state` triggers currently
    /// armed (last observed outside `(above, below)` and ready to fire on crossing).
    armed: HashSet<(usize, String)>,
}

impl Runtime {
    fn is_automation(&self) -> bool {
        matches!(self.kind, RuntimeKind::Automation(_))
    }

    fn is_script(&self) -> bool {
        matches!(self.kind, RuntimeKind::Script(_))
    }

    fn automation(&self) -> Option<&Automation> {
        match &self.kind {
            RuntimeKind::Automation(a) => Some(a),
            RuntimeKind::Script(_) => None,
        }
    }

    fn script(&self) -> Option<&Script> {
        match &self.kind {
            RuntimeKind::Script(s) => Some(s),
            RuntimeKind::Automation(_) => None,
        }
    }

    fn alias(&self) -> &str {
        match &self.kind {
            RuntimeKind::Automation(a) => &a.alias,
            RuntimeKind::Script(s) => &s.alias,
        }
    }

    fn mode(&self) -> &str {
        match &self.kind {
            RuntimeKind::Automation(a) => &a.mode,
            RuntimeKind::Script(s) => &s.mode,
        }
    }

    fn max(&self) -> u32 {
        match &self.kind {
            RuntimeKind::Automation(a) => a.max,
            RuntimeKind::Script(s) => s.max,
        }
    }

    fn log_refused_runs(&self) -> bool {
        match &self.kind {
            RuntimeKind::Automation(a) => a.log_refused_runs,
            RuntimeKind::Script(s) => s.log_refused_runs,
        }
    }

    fn actions(&self) -> &Sequence {
        match &self.kind {
            RuntimeKind::Automation(a) => &a.actions,
            RuntimeKind::Script(s) => &s.sequence,
        }
    }

    fn variables(&self) -> &Map<String, Value> {
        match &self.kind {
            RuntimeKind::Automation(a) => &a.variables,
            RuntimeKind::Script(s) => &s.variables,
        }
    }
}

/// The variable `trigger`, where the automation has templates to read it.
type TriggerVar = Option<minijinja::Value>;

enum LoopState {
    Count { next_index: usize, total: usize },
    ForEach { next_index: usize, items: Vec<Value> },
    While { next_index: usize, conditions: Vec<Condition> },
    Until { next_index: usize, conditions: Vec<Condition>, started: bool },
}

enum FrameKind {
    Sequence { actions: Sequence, next: usize },
    Repeat { state: LoopState, body: Sequence, current_var: Option<minijinja::Value> },
}

/// One active sequence or repeat block on a run's execution stack.
struct Frame {
    kind: FrameKind,
    /// Whether execution suspended while this frame was on the stack. On the
    /// oracle, each branch or repeat iteration runs in an eager asyncio task:
    /// finishing synchronously costs 0 iterations, while finishing after
    /// suspending wakes the parent frame on the next iteration (`Wake(id, 0)`).
    suspended: bool,
}

struct Run<C, O> {
    trigger: TriggerVar,
    /// Run-level variables (trigger-level, automation-level, script call-data,
    /// and `variables:` actions).
    vars: Map<String, Value>,
    /// Total repeat iterations executed across all loops in this run.
    repeat_steps: usize,
    /// Index of its automation or script runtime.
    rt: usize,
    context: Context,
    /// Stack of active action sequences and repeat frames; bottom is the runtime's actions.
    frames: Vec<Frame>,
    /// Name of the most recently started action, for error logging.
    current_action: Option<String>,
    /// Tokens of the current call's parts still in flight.
    parts: Vec<u64>,
    /// The current call reaches several entities, which the oracle gathers.
    gathered: bool,
    /// A gathered call announced but not yet sent to its entities.
    prepared: Option<C>,
    /// How the current call has gone so far.
    outcome: Option<O>,
    /// The `automation.trigger` or `script.<id>` call waiting for this run to finish.
    waiter: Option<u64>,
    /// For `script.turn_on` on a busy `mode: restart` script: released once the
    /// restarting run announces its state change after `RESTART_WAIT`.
    announce_waiter: Option<u64>,
    /// The internal call waiter this run is currently suspended on (e.g. an
    /// `automation.trigger` or `script.<id>` call made by this run).
    waiting_on: Option<u64>,
    /// Nesting depth of in-engine calls that started this run.
    call_depth: usize,
    /// Synchronous (`wait=True`) call stack of runtime indices leading to this run
    /// (including `self.rt`), used to detect disallowed `queued`/`restart` script recursion.
    call_stack: Vec<usize>,
    /// Approximate byte size of `vars`, for enforcing `MAX_TOTAL_RUN_VARS_BYTES`.
    vars_bytes: usize,
    /// A `queued` run waiting for the ones before it.
    queued: bool,
    /// What it is waiting for, if it is at a wait.
    waiting: Option<Waits>,
    /// A restarting run not yet announced, with its trigger's description.
    unannounced: Option<Option<String>>,
}

impl<C, O> Run<C, O> {
    /// Innermost active `repeat` variable on the frame stack, if any.
    fn repeat_var(&self) -> Option<minijinja::Value> {
        self.frames.iter().rev().find_map(|f| match &f.kind {
            FrameKind::Repeat { current_var, .. } => current_var.clone(),
            FrameKind::Sequence { .. } => None,
        })
    }
}

fn build_repeat_var(index: usize, total: Option<usize>, item: Option<&Value>) -> minijinja::Value {
    let mut map = Map::new();
    map.insert("first".into(), json!(index == 1));
    map.insert("index".into(), json!(index));
    if let Some(count) = total {
        map.insert("last".into(), json!(index == count));
    }
    if let Some(item) = item
        && !item.is_null()
    {
        map.insert("item".into(), item.clone());
    }
    minijinja::Value::from_serialize(&map)
}

fn vars_bytes(vars: &Map<String, Value>) -> usize {
    vars.iter().map(|(k, v)| 24 + k.len() + value_bytes(v)).sum()
}

/// A run at a `wait_for_trigger`.
struct Waits {
    triggers: Vec<Trigger>,
    continue_on_timeout: bool,
    /// A trigger fired or the time ran out, and the run is about to go on.
    over: bool,
    /// The time ran out. It counts even if a trigger fired just before, as
    /// long as the run has not gone on.
    timed_out: bool,
    /// Armed `(trigger_index, entity_id)` pairs for `numeric_state` wait triggers.
    armed: HashSet<(usize, String)>,
}

/// Whose trigger a timer is for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Owner {
    /// The automation at this index, which it starts.
    Automation(usize),
    /// The run with this id, whose wait it ends.
    Run(u64),
}

/// One thing an iteration of the oracle's event loop does.
#[derive(Debug, PartialEq)]
enum Item {
    /// The client writes the messages handed to it.
    Write,
    /// A call's part saw its message go out, with the run and token.
    Written(u64, u64),
    /// The run goes on after this many more iterations.
    Wake(u64, u8),
}

/// A wall-clock trigger schedule (`time` or `time_pattern`).
#[derive(Clone, Copy, Debug)]
enum Schedule {
    TimeOfDay(TimeOfDay),
    TimePattern(TimePattern),
}

impl Schedule {
    fn next(&self, now: DateTime<Utc>, zone: &Zone) -> DateTime<Utc> {
        match self {
            Schedule::TimeOfDay(t) => t.next(now, zone),
            Schedule::TimePattern(p) => p.next(now, zone),
        }
    }

    fn on_day(&self, now: DateTime<Utc>, zone: &Zone) -> bool {
        match self {
            Schedule::TimeOfDay(t) => t.on_day(now, zone),
            Schedule::TimePattern(_) => true,
        }
    }
}

/// What a timer does when it rings.
enum Due {
    /// The run's delay has ended, or the longest it waits for a trigger.
    Run(u64),
    /// A trigger's `for:` has passed with the entity holding: the
    /// automation starts, in the context of the change that began it, or
    /// the wait ends.
    Hold(Box<Waiting>),
    /// The clock shows, or is about to show, a `time` or `time_pattern` trigger's time.
    Time { owner: Owner, trigger_index: usize, schedule: Schedule, at: DateTime<Utc> },
}

struct Waiting {
    owner: Owner,
    trigger_index: usize,
    hold: Hold,
    source: String,
    context: Context,
    trigger: TriggerVar,
}

/// Who is waiting for a waiter's runs to finish.
enum WaiterTarget<R> {
    /// An external caller (REST / WebSocket) waiting for `automation.trigger`.
    External(R),
    /// Another run waiting for an internal `automation.trigger` call to finish.
    Run(u64),
}

/// An `automation.trigger` or `script.*` call waiting on runs to finish or announce.
struct Waiter<R> {
    left: usize,
    /// Child runs started under this waiter, so stopping a waiting parent run
    /// cancels its active child runs too.
    children: Vec<u64>,
    /// State changes collected for an external caller (e.g. `script.turn_on` announce).
    changed: Vec<Arc<State>>,
    target: WaiterTarget<R>,
}

pub struct Engine<H: Host> {
    host: H,
    runtimes: Vec<Runtime>,
    runs: HashMap<u64, Run<H::Call, H::Outcome>>,
    /// Source of run and waiter ids.
    next_id: u64,
    /// What the next iteration of the loop does, in order.
    next: VecDeque<Item>,
    /// Calls' parts whose latest message the client has not written yet,
    /// with their runs, in the order handed over.
    unwritten: Vec<(u64, u64)>,
    waiters: HashMap<u64, Waiter<H::Reply>>,
    /// Runs waiting for a trigger, in the order they began to: after the
    /// automations, events reach them in this order.
    waits: Vec<u64>,
    /// Events the current iteration may still take.
    budget: usize,
    /// Synchronous steps taken across all runs during the current iteration,
    /// bounded by `MAX_STEPS_PER_TURN` so `turn_off` and `SIGTERM` preempt.
    turn_steps: usize,
    /// How many starts are under way inside one another.
    depth: usize,
    /// Automation entities created at start whose creation has not reached
    /// the triggers yet. On the oracle triggers are attached once every
    /// automation exists, so those creations trigger nothing.
    unheard: HashSet<String>,
    /// Timers by when they ring, on the host's monotonic clock, then by
    /// the order they were set; what each does is in `due`. One cancelled
    /// or whose run has ended is left here, to be dropped.
    timers: BinaryHeap<Reverse<(Duration, u64)>>,
    due: HashMap<u64, Due>,
    /// The wall clock's reading when the monotonic one was at zero, as of
    /// when the time triggers' timers were last known to agree with it.
    origin: DateTime<Utc>,
    /// The automations' templates, compiled as they are first used; None
    /// until one is, as most homes' automations have none.
    templates: Option<Templates>,
}

/// Render an automation's template with `trigger`, run `vars`, staged `overlay`,
/// and optional local `repeat`.
fn render_with(
    templates: &mut Option<Templates>,
    source: &str,
    home: Arc<dyn Home>,
    trigger: &TriggerVar,
    vars: &Map<String, Value>,
    overlay: &Map<String, Value>,
    repeat: Option<&minijinja::Value>,
) -> Result<String, String> {
    let templates = templates.get_or_insert_with(Templates::for_automations);
    templates.render_in_automation_with(source, home, trigger.clone().unwrap_or_else(home::called), vars, overlay, repeat)
}

impl<H: Host> Engine<H> {
    /// Create the automation entities: on or off as when Marge stopped,
    /// unless the configuration says which, and on by default; the last
    /// run's time is kept either way. An alias that yields no entity id is
    /// reported and left out.
    pub fn new(host: H, automations: Vec<Automation>) -> Self {
        Self::with_registry(host, automations, Vec::new())
    }

    /// As [`new`](Self::new), with what the entity registry kept from
    /// before a restart: an automation with a registered id takes back its
    /// entity id, whatever its alias now yields, and one registered and no
    /// longer configured shows as unavailable, keeping its entity id from
    /// others, as on the oracle (`restart_config_changed`).
    pub fn with_registry(host: H, automations: Vec<Automation>, registered: Vec<Registered>) -> Self {
        Self::with_registry_and_scripts(host, automations, Vec::new(), registered)
    }

    /// Create both automation and script entities, restoring registered
    /// automation entity ids and saved `last_triggered` / enabled states.
    pub fn with_registry_and_scripts(
        host: H,
        automations: Vec<Automation>,
        scripts: Vec<Script>,
        registered: Vec<Registered>,
    ) -> Self {
        let mut engine = Engine {
            origin: host.now() - host.monotonic(),
            host,
            runtimes: Vec::new(),
            runs: HashMap::new(),
            next_id: 0,
            next: VecDeque::new(),
            unwritten: Vec::new(),
            waiters: HashMap::new(),
            waits: Vec::new(),
            budget: EVENTS_PER_ITERATION,
            turn_steps: 0,
            depth: 0,
            unheard: HashSet::new(),
            timers: BinaryHeap::new(),
            due: HashMap::new(),
            templates: None,
        };
        // Registered automations are where a reload leaves removed ones.
        for r in registered {
            let config = json!({"id": r.id, "alias": r.alias, "triggers": [], "actions": []});
            let Ok(automation) = Automation::parse(&config) else { continue };
            // What an automation created in its place takes back: what was
            // saved when Marge stopped.
            let (was_on, last_triggered) = engine.saved(&r.entity_id);
            engine.runtimes.push(Runtime {
                entity_id: r.entity_id,
                kind: RuntimeKind::Automation(automation),
                enabled: was_on.unwrap_or(true),
                last_triggered,
                last_action: None,
                runs: Vec::new(),
                context: None,
                gone: true,
                armed: HashSet::new(),
            });
        }
        let kept = engine.runtimes.len();
        for automation in automations {
            engine.add(automation);
        }
        for script in scripts {
            engine.add_script(script);
        }
        for i in 0..engine.runtimes.len() {
            let rt = &engine.runtimes[i];
            let written = if !rt.gone {
                engine.write_state(i)
            } else if i < kept
                && let Some(auto) = rt.automation()
                && !engine.runtimes.iter().any(|o| !o.gone && o.automation().is_some_and(|a| a.id == auto.id))
            {
                engine.show_unavailable(i)
            } else {
                None
            };
            if written.is_some() {
                engine.unheard.insert(engine.runtimes[i].entity_id.clone());
            }
        }
        engine
    }

    /// The `object_id`s of all currently loaded scripts.
    pub fn script_names(&self) -> Vec<String> {
        self.runtimes
            .iter()
            .filter(|rt| !rt.gone)
            .filter_map(|rt| rt.script().map(|s| s.object_id.clone()))
            .collect()
    }

    /// Add a script runtime without writing its state yet.
    fn add_script(&mut self, script: Script) -> Option<usize> {
        let entity_id = format!("script.{}", script.object_id);
        if self.runtimes.iter().any(|r| !r.gone && r.entity_id == entity_id) {
            self.host.log(format!("script `{}`: already loaded; skipping duplicate", script.object_id));
            return None;
        }
        let before = self.runtimes.iter().rev().find(|r| r.gone && r.entity_id == entity_id);
        let last_triggered = match before {
            Some(r) => r.last_triggered,
            None => self.saved(&entity_id).1,
        };
        self.host.track(&entity_id);
        self.runtimes.push(Runtime {
            entity_id,
            kind: RuntimeKind::Script(script),
            enabled: false,
            last_triggered,
            last_action: None,
            runs: Vec::new(),
            context: None,
            gone: false,
            armed: HashSet::new(),
        });
        Some(self.runtimes.len() - 1)
    }

    /// Give an automation its entity id and its runtime, without writing
    /// its state. None when its alias yields no entity id, or when another
    /// automation has its id: as on the oracle, the first keeps it and the
    /// others are not loaded (`automation_ids`).
    fn add(&mut self, automation: Automation) -> Option<usize> {
        let base = format!("automation.{}", crate::mqtt::slugify(&automation.alias));
        if !valid_entity_id(&base) {
            self.host.log(format!("automation `{}`: alias yields no entity id; not loaded", automation.alias));
            return None;
        }
        let runtimes = &self.runtimes;
        if let Some(id) = &automation.id
            && let Some(first) = runtimes.iter().find(|r| !r.gone && r.automation().is_some_and(|a| a.id.as_ref() == Some(id)))
        {
            let message = format!(
                "automation `{}`: id {id:?} is already {}'s; not loaded",
                automation.alias, first.entity_id
            );
            self.host.log(message);
            return None;
        }
        // One removed by a reload gets its entity id back if it has an id,
        // and keeps it from others meanwhile, as the registry does.
        let returning = automation.id.as_ref().and_then(|id| {
            runtimes
                .iter()
                .rev()
                .find(|r| r.gone && r.automation().is_some_and(|a| a.id.as_ref() == Some(id)))
                .map(|r| r.entity_id.clone())
        });
        let taken = |c: &str| {
            runtimes.iter().any(|r| r.entity_id == c && (!r.gone || r.automation().is_some_and(|a| a.id.is_some())))
        };
        let entity_id = match returning {
            Some(entity_id) => entity_id,
            None if taken(&base) => (2..).map(|n| format!("{base}_{n}")).find(|c| !taken(c)).expect("unbounded"),
            None => base,
        };
        // What the entity showed when a reload removed it, or else when
        // Marge last stopped.
        let before = runtimes.iter().rev().find(|r| r.gone && r.entity_id == entity_id);
        let (was_on, last_triggered) = match before {
            Some(r) => (Some(r.enabled), r.last_triggered),
            None => self.saved(&entity_id),
        };
        let enabled = automation.initial_state.or(was_on).unwrap_or(true);
        self.host.track(&entity_id);
        self.runtimes.push(Runtime {
            entity_id,
            kind: RuntimeKind::Automation(automation),
            enabled,
            last_triggered,
            last_action: None,
            runs: Vec::new(),
            context: None,
            gone: false,
            armed: HashSet::new(),
        });
        let i = self.runtimes.len() - 1;
        if enabled {
            self.set_times(i);
            self.arm_numeric_triggers(i);
        }
        Some(i)
    }

    /// `automation.reload`: take `automations` as the configuration. As on
    /// the oracle, each automation is matched by its id, or, without one,
    /// by its alias and whole configuration. One that matches is left as it
    /// is, runs and all. The others are removed (their runs stopped; with
    /// an id, the entity shows as unavailable, as the registry keeps it;
    /// without, its state goes) and those configured are created afresh.
    /// Then `automation_reloaded` is fired in the call's context. Every
    /// write has a context of its own, so the call reports no change.
    pub async fn reload(&mut self, automations: Vec<Automation>, context: Context, reply: H::Reply) {
        self.templates = None;
        let mut by_id: HashMap<String, usize> = HashMap::new();
        let mut without_id: Vec<usize> = Vec::new();
        for (c, a) in automations.iter().enumerate() {
            match &a.id {
                // A later automation with the same id takes the earlier's place.
                Some(id) => {
                    by_id.insert(id.clone(), c);
                }
                None => without_id.push(c),
            }
        }
        let same = |a: &Automation, b: &Automation| a.alias == b.alias && a.raw == b.raw;
        let mut matched = vec![false; automations.len()];
        let mut removed = Vec::new();
        for (i, rt) in self.runtimes.iter().enumerate() {
            if rt.gone {
                continue;
            }
            let Some(auto) = rt.automation() else { continue };
            let found = match &auto.id {
                Some(id) => by_id.remove(id).filter(|&c| same(auto, &automations[c])),
                None => without_id.iter().copied().find(|&c| !matched[c] && same(auto, &automations[c])),
            };
            match found {
                Some(c) => matched[c] = true,
                None => removed.push(i),
            }
        }
        for i in removed {
            self.remove(i).await;
        }
        self.forget_superseded();
        for (automation, matched) in automations.into_iter().zip(matched) {
            if !matched && let Some(i) = self.add(automation) {
                self.write_state(i);
            }
        }
        let now = self.host.now();
        self.host.fire(Event {
            event_type: "automation_reloaded".into(),
            data: EventData::Custom(Value::Object(Map::new())),
            origin: "LOCAL",
            time_fired: now,
            context,
        });
        self.host.answer(reply, Ok(Vec::new()));
    }

    /// `script.reload`: keep unchanged scripts (with their active runs),
    /// mark removed/changed scripts as `unavailable`, and add new/changed ones
    /// inheriting `last_triggered`. Fires no reload event, matching the oracle.
    /// Caller updates its script service registry before answering the HTTP/WS call.
    pub async fn reload_scripts(&mut self, scripts: Vec<Script>) {
        self.templates = None;
        let mut by_key: HashMap<String, usize> = HashMap::new();
        for (c, s) in scripts.iter().enumerate() {
            by_key.insert(s.object_id.clone(), c);
        }
        let same = |a: &Script, b: &Script| a.alias == b.alias && a.raw == b.raw;
        let mut matched = vec![false; scripts.len()];
        let mut removed = Vec::new();
        for (i, rt) in self.runtimes.iter().enumerate() {
            if rt.gone {
                continue;
            }
            let Some(script) = rt.script() else { continue };
            match by_key.remove(&script.object_id).filter(|&c| same(script, &scripts[c])) {
                Some(c) => matched[c] = true,
                None => removed.push(i),
            }
        }
        for i in removed {
            self.remove(i).await;
        }
        self.forget_superseded();
        for (script, matched) in scripts.into_iter().zip(matched) {
            if !matched && let Some(i) = self.add_script(script) {
                self.write_state(i);
            }
        }
    }

    /// Take an automation out at a reload: see [`reload`](Self::reload).
    /// Drop removed automations whose entity a later one has taken over:
    /// what they remember has been handed on.
    fn forget_superseded(&mut self) {
        let mut later = HashSet::new();
        let mut keep: Vec<bool> = Vec::with_capacity(self.runtimes.len());
        for rt in self.runtimes.iter().rev() {
            keep.push(later.insert(rt.entity_id.clone()) || !rt.gone);
        }
        keep.reverse();
        // Where each one moves to. One dropped has no runs and no timers.
        let moved: Vec<usize> = keep.iter().scan(0, |n, k| Some(std::mem::replace(n, *n + usize::from(*k)))).collect();
        let mut kept = keep.iter();
        self.runtimes.retain(|_| *kept.next().unwrap_or(&true));
        for run in self.runs.values_mut() {
            run.rt = moved[run.rt];
            run.call_stack.retain_mut(|idx| {
                if keep.get(*idx).copied().unwrap_or(false) {
                    *idx = moved[*idx];
                    true
                } else {
                    false
                }
            });
        }
        for due in self.due.values_mut() {
            let owner = match due {
                Due::Hold(w) => &mut w.owner,
                Due::Time { owner, .. } => owner,
                Due::Run(_) => continue,
            };
            if let Owner::Automation(i) = owner {
                *i = moved[*i];
            }
        }
    }

    async fn remove(&mut self, i: usize) {
        for id in self.runtimes[i].runs.clone() {
            self.stop_inner(id, true, &[i]).await;
        }
        self.drop_timers(i);
        let rt = &mut self.runtimes[i];
        rt.gone = true;
        rt.last_action = None;
        rt.armed.clear();
        let show_unavailable = match &mut rt.kind {
            RuntimeKind::Automation(auto) => {
                // Its id and alias are all that is asked of it from now on.
                auto.triggers = Vec::new();
                auto.variables = Map::new();
                auto.conditions = Vec::new();
                auto.actions = Arc::from([]);
                auto.raw = Value::Null;
                auto.id.is_some()
            }
            RuntimeKind::Script(script) => {
                script.variables = Map::new();
                script.sequence = Arc::from([]);
                script.raw = Value::Null;
                true
            }
        };
        let entity_id = rt.entity_id.clone();
        self.host.untrack(&entity_id);
        if show_unavailable {
            self.show_unavailable(i);
        } else {
            // The context it last ran or was called in, however long
            // ago, unless a later write has forgotten it.
            let context = self.runtimes[i].context.take().map_or_else(|| self.host.context(), |(context, _)| context);
            self.host.remove(&entity_id, context);
        }
    }

    /// Whether the automation was on, and when it last ran, when Marge stopped.
    fn saved(&self, entity_id: &str) -> (Option<bool>, Option<DateTime<Utc>>) {
        let saved = self.host.saved(entity_id);
        let last_triggered = saved
            .as_ref()
            .and_then(|(_, attrs)| attrs.get("last_triggered")?.as_str().map(str::to_string))
            .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
            .map(|t| t.with_timezone(&Utc));
        (saved.map(|(s, _)| s == "on"), last_triggered)
    }

    /// Show a removed automation (with id) or script as its registry entry: unavailable.
    fn show_unavailable(&mut self, i: usize) -> Option<Arc<State>> {
        let rt = &self.runtimes[i];
        let mut attrs = Map::new();
        attrs.insert("friendly_name".into(), json!(rt.alias()));
        if let Some(auto) = rt.automation() {
            attrs.insert("id".into(), json!(auto.id));
        }
        attrs.insert("restored".into(), json!(true));
        attrs.insert("supported_features".into(), json!(0));
        let entity_id = rt.entity_id.clone();
        let context = self.host.context();
        self.host.write(&entity_id, "unavailable", attrs, context)
    }

    /// The automations the entity registry keeps: each id with the entity
    /// id it holds, from its latest runtime. That is the live one when
    /// there is one: an id is not loaded twice, and a removed automation's
    /// runtime is never revived, only followed by a new one.
    pub fn registered(&self) -> Vec<Registered> {
        let mut out: Vec<Registered> = Vec::new();
        for rt in self.runtimes.iter().rev() {
            let Some(auto) = rt.automation() else { continue };
            let Some(id) = &auto.id else { continue };
            if !out.iter().any(|r| &r.id == id) {
                out.push(Registered { id: id.clone(), entity_id: rt.entity_id.clone(), alias: auto.alias.clone() });
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    /// Runs in flight, queued ones included.
    pub fn running(&self) -> usize {
        self.runs.len()
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// An event reaches the triggers; runs it starts go as far as they can
    /// within this iteration.
    pub async fn on_event(&mut self, event: &Event) {
        if let EventData::StateChanged { entity_id, old_state: None, .. } = &event.data
            && self.unheard.remove(entity_id)
        {
            return;
        }
        // A change that breaks a trigger's `for:` cancels its wait; the
        // waits it begins are set below.
        if let EventData::StateChanged { entity_id, new_state, .. } = &event.data
            && !self.due.is_empty()
        {
            let home = self.host.home();
            let templates = &mut self.templates;
            let empty = Map::new();
            self.due.retain(|_, d| match d {
                Due::Hold(w) if w.hold.entity_id == *entity_id => match &w.hold.kind {
                    HoldKind::State { .. } => w.hold.holds_state(new_state.as_deref()),
                    HoldKind::Numeric { spec } => check_numeric_state(
                        spec,
                        new_state.as_deref(),
                        &|eid| home.state(eid),
                        &mut |src, st| {
                            let t = templates.get_or_insert_with(Templates::for_automations);
                            t.render_state_template(src, home.clone(), st, None, &empty, None)
                        },
                    )
                    .unwrap_or(false),
                },
                Due::Hold(_) | Due::Run(_) | Due::Time { .. } => true,
            });
        }
        // A wait begun by what the event starts does not see the event.
        let waits = self.waits.clone();
        for i in 0..self.runtimes.len() {
            if self.runtimes[i].gone || !self.runtimes[i].enabled {
                continue;
            }
            let Some(auto) = self.runtimes[i].automation() else { continue };
            let mut fired = auto.triggered_by(event);
            if let EventData::StateChanged { entity_id, new_state: Some(to_s), .. } = &event.data {
                let numeric_specs: Vec<(usize, NumericStateSpec, Option<Duration>)> = auto
                    .triggers
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, t)| match t {
                        Trigger::NumericState { spec, hold } if spec.entity_ids.contains(entity_id) => {
                            Some((idx, spec.clone(), *hold))
                        }
                        _ => None,
                    })
                    .collect();
                if !numeric_specs.is_empty() {
                    let mut extra = self.eval_numeric_for_automation(i, entity_id, to_s, &numeric_specs);
                    if !extra.is_empty() {
                        fired.append(&mut extra);
                        fired.sort_by_key(|f| f.index);
                    }
                }
            }
            let Some(auto) = self.runtimes[i].automation() else { continue };
            let fired_list: Vec<_> = fired
                .into_iter()
                .map(|f| {
                    let trigger = auto.trigger_of(&f, event);
                    (f, trigger)
                })
                .collect();
            for (Fired { index, source, hold }, trigger) in fired_list {
                if let Some(hold) = hold {
                    let at = self.host.monotonic().saturating_add(hold.period);
                    self.set_timer(at, Due::Hold(Box::new(Waiting { owner: Owner::Automation(i), trigger_index: index, hold, source, context: event.context.clone(), trigger })));
                } else if let Ok(vars) = self.prepare_run_vars(i, Some(index), &trigger)
                    && self.conditions_hold(i, &trigger, &vars)
                {
                    self.start(i, Some(source), Some(&event.context), None, trigger, vars).await;
                }
            }
        }
        for id in waits {
            let Some(waiting) = self.runs.get(&id).and_then(|r| r.waiting.as_ref()) else { continue };
            let mut fired = triggered_by(&waiting.triggers, event);
            if let EventData::StateChanged { entity_id, new_state: Some(to_s), .. } = &event.data {
                let numeric_specs: Vec<(usize, NumericStateSpec, Option<Duration>)> = waiting
                    .triggers
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, t)| match t {
                        Trigger::NumericState { spec, hold } if spec.entity_ids.contains(entity_id) => {
                            Some((idx, spec.clone(), *hold))
                        }
                        _ => None,
                    })
                    .collect();
                if !numeric_specs.is_empty() {
                    let mut extra = self.eval_numeric_for_wait(id, entity_id, to_s, &numeric_specs);
                    if !extra.is_empty() {
                        fired.append(&mut extra);
                        fired.sort_by_key(|f| f.index);
                    }
                }
            }
            for Fired { source, hold, .. } in fired {
                if let Some(hold) = hold {
                    let at = self.host.monotonic().saturating_add(hold.period);
                    self.set_timer(at, Due::Hold(Box::new(Waiting { owner: Owner::Run(id), trigger_index: 0, hold, source, context: event.context.clone(), trigger: None })));
                } else {
                    self.end_wait(id, false);
                }
            }
        }
    }

    /// Evaluate `numeric_state` triggers at attach/enable time, arming each
    /// `(trigger_index, entity_id)` currently outside `(above, below)`.
    fn arm_numeric_triggers(&mut self, i: usize) {
        self.runtimes[i].armed.clear();
        let Some(auto) = self.runtimes[i].automation() else { return };
        let specs: Vec<(usize, NumericStateSpec)> = auto
            .triggers
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| match t {
                Trigger::NumericState { spec, .. } => Some((idx, spec.clone())),
                _ => None,
            })
            .collect();
        if specs.is_empty() {
            return;
        }
        let home = self.host.home();
        let empty = Map::new();
        let alias = self.runtimes[i].alias().to_string();
        let mut armed = HashSet::new();
        let mut logs = Vec::new();
        for (idx, spec) in specs {
            for entity_id in &spec.entity_ids {
                let st = home.state(entity_id);
                let templates = &mut self.templates;
                match check_numeric_state(&spec, st.as_deref(), &|eid| home.state(eid), &mut |src, state| {
                    let t = templates.get_or_insert_with(Templates::for_automations);
                    t.render_state_template(src, home.clone(), state, None, &empty, None)
                }) {
                    Ok(false) => {
                        armed.insert((idx, entity_id.clone()));
                    }
                    Ok(true) => {}
                    Err(e) => logs.push(format!("{alias}: numeric_state trigger init ({entity_id}): {e}")),
                }
            }
        }
        self.runtimes[i].armed = armed;
        for msg in logs {
            self.host.log(msg);
        }
    }

    fn eval_numeric_for_automation(
        &mut self,
        i: usize,
        entity_id: &str,
        to_s: &State,
        specs: &[(usize, NumericStateSpec, Option<Duration>)],
    ) -> Vec<Fired> {
        let home = self.host.home();
        let empty = Map::new();
        let alias = self.runtimes[i].alias().to_string();
        let mut out = Vec::new();
        let mut logs = Vec::new();
        for (idx, spec, hold) in specs {
            let templates = &mut self.templates;
            match check_numeric_state(spec, Some(to_s), &|eid| home.state(eid), &mut |src, state| {
                let t = templates.get_or_insert_with(Templates::for_automations);
                t.render_state_template(src, home.clone(), state, None, &empty, None)
            }) {
                Err(e) => logs.push(format!("{alias}: numeric_state trigger ({entity_id}): {e}")),
                Ok(false) => {
                    self.runtimes[i].armed.insert((*idx, entity_id.to_string()));
                }
                Ok(true) => {
                    if self.runtimes[i].armed.remove(&(*idx, entity_id.to_string())) {
                        out.push(Fired {
                            index: *idx,
                            source: format!("numeric state of {entity_id}"),
                            hold: hold.map(|period| Hold {
                                entity_id: entity_id.to_string(),
                                kind: HoldKind::Numeric { spec: spec.clone() },
                                period,
                            }),
                        });
                    }
                }
            }
        }
        for msg in logs {
            self.host.log(msg);
        }
        out
    }

    fn eval_numeric_for_wait(
        &mut self,
        id: u64,
        entity_id: &str,
        to_s: &State,
        specs: &[(usize, NumericStateSpec, Option<Duration>)],
    ) -> Vec<Fired> {
        let home = self.host.home();
        let empty = Map::new();
        let mut out = Vec::new();
        for (idx, spec, hold) in specs {
            let templates = &mut self.templates;
            match check_numeric_state(spec, Some(to_s), &|eid| home.state(eid), &mut |src, state| {
                let t = templates.get_or_insert_with(Templates::for_automations);
                t.render_state_template(src, home.clone(), state, None, &empty, None)
            }) {
                Err(_) => {}
                Ok(false) => {
                    if let Some(w) = self.runs.get_mut(&id).and_then(|r| r.waiting.as_mut()) {
                        w.armed.insert((*idx, entity_id.to_string()));
                    }
                }
                Ok(true) => {
                    if let Some(w) = self.runs.get_mut(&id).and_then(|r| r.waiting.as_mut())
                        && w.armed.remove(&(*idx, entity_id.to_string()))
                    {
                        out.push(Fired {
                            index: *idx,
                            source: format!("numeric state of {entity_id}"),
                            hold: hold.map(|period| Hold {
                                entity_id: entity_id.to_string(),
                                kind: HoldKind::Numeric { spec: spec.clone() },
                                period,
                            }),
                        });
                    }
                }
            }
        }
        out
    }

    /// Play one iteration of the loop. Returns whether another is due:
    /// false once every run has finished or waits on nothing the engine
    /// plays.
    pub async fn iterate(&mut self) -> bool {
        self.budget = EVENTS_PER_ITERATION;
        self.turn_steps = 0;
        self.ring_due_timers().await;
        self.take_events().await;
        let mut now = std::mem::take(&mut self.next);
        // The socket is ready for writing; that comes after the work queued.
        if !self.unwritten.is_empty() {
            now.push_back(Item::Write);
        }
        if now.is_empty() {
            return self.budget == 0;
        }
        for item in now {
            match item {
                Item::Write => {
                    for (id, token) in std::mem::take(&mut self.unwritten) {
                        self.next.push_back(Item::Written(id, token));
                    }
                }
                Item::Wake(id, 0) => {
                    if self.turn_steps >= MAX_STEPS_PER_TURN {
                        if self.runs.contains_key(&id) {
                            self.next.push_back(Item::Wake(id, 0));
                        }
                    } else {
                        self.advance(id).await;
                    }
                }
                Item::Wake(id, n) => self.next.push_back(Item::Wake(id, n - 1)),
                Item::Written(id, token) => {
                    if !self.runs.contains_key(&id) {
                        continue;
                    }
                    match self.host.resume(token).await {
                        Step::More => self.unwritten.push((id, token)),
                        Step::Done(part) => {
                            // The state it wrote reaches the triggers first:
                            // a wait that ends goes on before this run.
                            self.take_events().await;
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
            self.take_events().await;
        }
        true
    }

    fn set_timer(&mut self, at: Duration, what: Due) {
        let timer = self.new_id();
        self.due.insert(timer, what);
        self.timers.push(Reverse((at, timer)));
        // Entries of timers dropped before their time are cleared once they
        // are the greater part.
        if self.timers.len() > 2 * self.due.len() + 64 {
            let due = &self.due;
            self.timers.retain(|Reverse((_, timer))| due.contains_key(timer));
        }
    }

    /// Set the timers of an automation's `time` and `time_pattern` triggers.
    fn set_times(&mut self, i: usize) {
        if let Some(auto) = self.runtimes[i].automation() {
            let list = auto.times();
            let patterns = auto.time_patterns();
            self.watch_times(Owner::Automation(i), list);
            self.watch_time_patterns(Owner::Automation(i), patterns);
        }
    }

    fn watch_times(&mut self, owner: Owner, times: Vec<(usize, TimeOfDay)>) {
        for (idx, of_day) in times {
            let schedule = Schedule::TimeOfDay(of_day);
            let at = schedule.next(self.host.now(), &self.host.time_zone());
            self.set_time(owner, idx, schedule, at);
        }
    }

    fn watch_time_patterns(&mut self, owner: Owner, patterns: Vec<(usize, TimePattern)>) {
        for (idx, pattern) in patterns {
            let schedule = Schedule::TimePattern(pattern);
            let at = schedule.next(self.host.now(), &self.host.time_zone());
            self.set_time(owner, idx, schedule, at);
        }
    }

    /// Begin a `wait_for_trigger`: whether the run goes straight on.
    async fn begin_wait(&mut self, id: u64, wait: Wait) -> bool {
        let Wait { triggers, timeout, continue_on_timeout } = wait;
        if timeout.is_some_and(|t| t.is_zero()) {
            if !continue_on_timeout {
                self.finish(id);
            }
            return continue_on_timeout;
        }
        // What the run did until now reached the triggers as it did it, on
        // the oracle; the wait must not see it.
        if self.depth < NESTED_STARTS {
            self.depth += 1;
            Box::pin(self.take_events()).await;
            self.depth -= 1;
        }
        // That may have ended the run.
        if !self.runs.contains_key(&id) {
            return false;
        }
        let mut armed = HashSet::new();
        {
            let home = self.host.home();
            let empty = Map::new();
            for (idx, t) in triggers.iter().enumerate() {
                if let Trigger::NumericState { spec, .. } = t {
                    for entity_id in &spec.entity_ids {
                        let st = home.state(entity_id);
                        let templates = &mut self.templates;
                        if let Ok(false) = check_numeric_state(spec, st.as_deref(), &|eid| home.state(eid), &mut |src, state| {
                            let t = templates.get_or_insert_with(Templates::for_automations);
                            t.render_state_template(src, home.clone(), state, None, &empty, None)
                        }) {
                            armed.insert((idx, entity_id.clone()));
                        }
                    }
                }
            }
        }
        let times = times(&triggers);
        let patterns = time_patterns(&triggers);
        let Some(run) = self.runs.get_mut(&id) else { return false };
        run.waiting = Some(Waits { triggers, continue_on_timeout, over: false, timed_out: false, armed });
        self.waits.push(id);
        if let Some(timeout) = timeout {
            let at = self.host.monotonic().saturating_add(timeout);
            self.set_timer(at, Due::Run(id));
        }
        self.watch_times(Owner::Run(id), times);
        self.watch_time_patterns(Owner::Run(id), patterns);
        false
    }

    /// A trigger fired, or the time ran out, for a waiting run: it goes on
    /// two iterations after, as from a delay. One that happened before this
    /// iteration's items are taken up happened in the one before.
    fn end_wait(&mut self, id: u64, timed_out: bool) {
        let Some(waiting) = self.runs.get_mut(&id).and_then(|r| r.waiting.as_mut()) else { return };
        waiting.timed_out |= timed_out;
        if !std::mem::replace(&mut waiting.over, true) {
            self.next.push_back(Item::Wake(id, 1));
        }
    }

    /// The run no longer waits: drop its triggers and their timers.
    fn leave_wait(&mut self, id: u64) {
        self.waits.retain(|w| *w != id);
        self.due.retain(|_, d| match d {
            Due::Run(run) => *run != id,
            Due::Hold(w) => w.owner != Owner::Run(id),
            Due::Time { owner, .. } => *owner != Owner::Run(id),
        });
    }

    fn set_time(&mut self, owner: Owner, trigger_index: usize, schedule: Schedule, at: DateTime<Utc>) {
        let wait = (at - self.host.now()).to_std().unwrap_or_default();
        self.set_timer(self.host.monotonic().saturating_add(wait), Due::Time { owner, trigger_index, schedule, at });
    }

    /// Ring the timers that are due, in the order they fall due. On the
    /// oracle a delay's timer ends its run's wait, and the run goes on two
    /// turns of its loop later, once the wait has seen it, which is the
    /// iteration after this one (see `end_wait`); a `for:` that
    /// has passed starts its automation at once, if the conditions hold.
    async fn ring_due_timers(&mut self) {
        self.follow_the_wall_clock();
        let now = self.host.monotonic();
        while let Some(Reverse((at, timer))) = self.timers.peek().copied()
            && at <= now
        {
            self.timers.pop();
            match self.due.remove(&timer) {
                // A run stopped meanwhile is gone, and its wake does nothing.
                Some(Due::Run(id)) if self.waits.contains(&id) => self.end_wait(id, true),
                Some(Due::Run(id)) => self.next.push_back(Item::Wake(id, 1)),
                Some(Due::Hold(w)) => match w.owner {
                    Owner::Run(id) => self.end_wait(id, false),
                    Owner::Automation(i) => {
                        if let Ok(vars) = self.prepare_run_vars(i, Some(w.trigger_index), &w.trigger)
                            && self.conditions_hold(i, &w.trigger, &vars)
                        {
                            self.start(i, Some(w.source), Some(&w.context), None, w.trigger, vars).await;
                        }
                    }
                },
                Some(Due::Time { owner, trigger_index, schedule, at }) => {
                    // The wall clock may have been set back meanwhile.
                    let (shown, zone) = (self.host.now(), self.host.time_zone());
                    if shown < at {
                        self.set_time(owner, trigger_index, schedule, at);
                        continue;
                    }
                    // However many times passed at once, one start.
                    let next_from = shown.with_nanosecond(0).unwrap_or(shown) + TimeDelta::seconds(1);
                    self.set_time(owner, trigger_index, schedule, schedule.next(next_from, &zone));
                    if !schedule.on_day(shown, &zone) {
                        continue;
                    }
                    match owner {
                        Owner::Run(id) => self.end_wait(id, false),
                        Owner::Automation(i) => {
                            let Some(auto) = self.runtimes[i].automation() else { continue };
                            let (source, cause) = match schedule {
                                Schedule::TimeOfDay(_) => ("time", Cause::Time { at: shown, zone: &zone }),
                                Schedule::TimePattern(_) => ("time pattern", Cause::TimePattern { at: shown, zone: &zone }),
                            };
                            let trigger = auto.trigger(trigger_index, source, &cause);
                            if let Ok(vars) = self.prepare_run_vars(i, Some(trigger_index), &trigger)
                                && self.conditions_hold(i, &trigger, &vars)
                            {
                                self.start(i, Some(source.into()), None, None, trigger, vars).await;
                            }
                        }
                    }
                }
                None => {}
            }
        }
    }

    /// Set the time triggers' timers again if the wall clock was set
    /// forward: they wait by the monotonic clock, which did not move. The
    /// oracle does not, and is late by as much. One set back is seen when a
    /// timer rings early.
    fn follow_the_wall_clock(&mut self) {
        let now = self.host.now();
        let origin = now - self.host.monotonic();
        let moved = origin - self.origin;
        if moved.abs() < TimeDelta::seconds(1) {
            return; // the two are read one after the other, and drift
        }
        self.origin = origin;
        if moved < TimeDelta::zero() {
            return;
        }
        let mut times: Vec<_> = self.due.iter().filter_map(|(timer, d)| match d {
            Due::Time { owner, trigger_index, schedule, at } => Some((*at, *timer, *owner, *trigger_index, *schedule)),
            _ => None,
        }).collect();
        times.sort_unstable_by_key(|(at, timer, ..)| (*at, *timer));
        for (at, timer, owner, trigger_index, schedule) in times {
            self.due.remove(&timer);
            let passed = at <= now && moved > MADE_UP_FOR;
            let at = if passed { schedule.next(now, &self.host.time_zone()) } else { at };
            self.set_time(owner, trigger_index, schedule, at);
        }
    }

    /// When to call [`Engine::iterate`] next if nothing else happens, by the
    /// host's monotonic clock.
    pub fn next_due(&mut self) -> Option<Duration> {
        let timer = self.next_timer()?;
        Some(timer.min(self.host.monotonic() + CLOCK_CHECK))
    }

    fn next_timer(&mut self) -> Option<Duration> {
        while let Some(Reverse((at, timer))) = self.timers.peek().copied() {
            match self.due.get(&timer) {
                Some(Due::Run(id)) if !self.runs.contains_key(id) => {}
                Some(_) => return Some(at),
                None => {}
            }
            self.timers.pop();
            self.due.remove(&timer);
        }
        None
    }

    /// Cancel the `for:` waits of automation `i`, whose triggers are
    /// detached: turned off, or removed by a reload.
    fn drop_timers(&mut self, i: usize) {
        self.due.retain(|_, d| match d {
            Due::Hold(w) => w.owner != Owner::Automation(i),
            Due::Time { owner, .. } => *owner != Owner::Automation(i),
            Due::Run(_) => true,
        });
    }

    /// Play iterations until every run has finished.
    pub async fn settle(&mut self) {
        while self.iterate().await {}
    }

    /// Events already fired, the states just written among them, reach the
    /// triggers before anything else goes on.
    /// Handle the events fired so far, as many as the iteration's budget
    /// allows; the rest wait for the next iteration. Without the bound, an automation
    /// whose run fires the event that triggers it (`automation_triggered`,
    /// with no actions) would keep one iteration going for ever, and
    /// nothing, not even a stop, could get in.
    async fn take_events(&mut self) {
        while self.budget > 0
            && let Some(event) = self.host.next_event()
        {
            self.budget -= 1;
            self.on_event(&event).await;
        }
    }

    fn prepare_run_vars(
        &mut self,
        i: usize,
        trigger_index: Option<usize>,
        trigger: &TriggerVar,
    ) -> Result<Map<String, Value>, ()> {
        let trig_vars = trigger_index
            .and_then(|ti| self.runtimes[i].automation().and_then(|a| a.names.get(ti)))
            .map(|n| n.variables.clone())
            .unwrap_or_default();
        let auto_vars = self.runtimes[i].variables().clone();
        if trig_vars.is_empty() && auto_vars.is_empty() {
            return Ok(Map::new());
        }
        let empty = Map::new();
        let mut vars = Map::new();
        let mut budget = MAX_RUN_VARS_BYTES;
        for (k, val) in trig_vars {
            // `trigger` is already present in run variables and cannot be overwritten here.
            if k == "trigger" {
                continue;
            }
            let (host, templates) = (&self.host, &mut self.templates);
            match render_value(&val, &mut budget, &mut |s| render_with(templates, s, host.home(), trigger, &vars, &empty, None)) {
                Ok(v) => {
                    vars.insert(k, v);
                }
                Err(e) => {
                    let alias = self.runtimes[i].alias().to_string();
                    self.host.log(format!("{alias}: error rendering trigger variables: {e}"));
                    return Err(());
                }
            }
        }
        for (k, val) in auto_vars {
            // Trigger-level variables and `trigger` take precedence over automation-level variables.
            if k == "trigger" || vars.contains_key(&k) {
                continue;
            }
            let (host, templates) = (&self.host, &mut self.templates);
            match render_value(&val, &mut budget, &mut |s| render_with(templates, s, host.home(), trigger, &vars, &empty, None)) {
                Ok(v) => {
                    vars.insert(k, v);
                }
                Err(e) => {
                    let alias = self.runtimes[i].alias().to_string();
                    self.host.log(format!("{alias}: error rendering variables: {e}"));
                    return Err(());
                }
            }
        }
        Ok(vars)
    }

    /// Build initial run variables for a script: caller-provided variables take
    /// precedence over config-level `variables:`, all bounded by `MAX_RUN_VARS_BYTES`.
    fn prepare_script_vars(&mut self, i: usize, passed: &Map<String, Value>) -> Result<Map<String, Value>, ()> {
        let passed_size = vars_bytes(passed);
        if passed_size > MAX_RUN_VARS_BYTES {
            let alias = self.runtimes[i].alias().to_string();
            self.host.log(format!("{alias}: passed variables exceed memory limit"));
            return Err(());
        }
        let mut vars = passed.clone();
        let config_vars = self.runtimes[i].variables().clone();
        if config_vars.is_empty() {
            return Ok(vars);
        }
        let empty = Map::new();
        let trigger = None;
        let mut budget = MAX_RUN_VARS_BYTES - passed_size;
        for (k, val) in config_vars {
            if vars.contains_key(&k) {
                continue;
            }
            let (host, templates) = (&self.host, &mut self.templates);
            match render_value(&val, &mut budget, &mut |s| render_with(templates, s, host.home(), &trigger, &vars, &empty, None)) {
                Ok(v) => {
                    vars.insert(k, v);
                }
                Err(e) => {
                    let alias = self.runtimes[i].alias().to_string();
                    self.host.log(format!("{alias}: error rendering variables: {e}"));
                    return Err(());
                }
            }
        }
        Ok(vars)
    }

    fn eval_conditions_checked(
        &mut self,
        i: usize,
        conditions: &[Condition],
        trigger: &TriggerVar,
        vars: &Map<String, Value>,
        repeat: Option<&minijinja::Value>,
    ) -> Result<bool, ()> {
        let empty = Map::new();
        let home = self.host.home();
        let trigger_id = trigger.as_ref().and_then(|t| t.get_attr("id").ok()).and_then(|v| v.as_str().map(str::to_string));
        let alias = self.runtimes[i].alias().to_string();
        let templates = &mut self.templates;
        let res = eval_conditions_full(
            conditions,
            &|entity_id| home.state(entity_id),
            trigger_id.as_deref(),
            &mut |source, state| match state {
                None => render_with(templates, source, home.clone(), trigger, vars, &empty, repeat),
                Some(st) => {
                    let t = templates.get_or_insert_with(Templates::for_automations);
                    t.render_state_template(source, home.clone(), st, trigger.as_ref(), vars, repeat)
                }
            },
        );
        match res {
            Ok(holds) => Ok(holds),
            Err(e) => {
                self.host.log(format!("{alias}: a condition failed, so it does not hold: {e}"));
                Err(())
            }
        }
    }

    /// Evaluate conditions in the context of run `id` without cloning `run.vars`.
    fn eval_run_conditions(&mut self, id: u64, conditions: &[Condition], repeat: Option<&minijinja::Value>) -> Result<bool, ()> {
        let Some(run) = self.runs.get(&id) else { return Ok(false) };
        let empty = Map::new();
        let home = self.host.home();
        let trigger_id =
            run.trigger.as_ref().and_then(|t| t.get_attr("id").ok()).and_then(|v| v.as_str().map(str::to_string));
        let alias = self.runtimes[run.rt].alias().to_string();
        let templates = &mut self.templates;
        let res = eval_conditions_full(
            conditions,
            &|entity_id| home.state(entity_id),
            trigger_id.as_deref(),
            &mut |source, state| match state {
                None => render_with(templates, source, home.clone(), &run.trigger, &run.vars, &empty, repeat),
                Some(st) => {
                    let t = templates.get_or_insert_with(Templates::for_automations);
                    t.render_state_template(source, home.clone(), st, run.trigger.as_ref(), &run.vars, repeat)
                }
            },
        );
        match res {
            Ok(holds) => Ok(holds),
            Err(e) => {
                self.host.log(format!("{alias}: a condition failed, so it does not hold: {e}"));
                Err(())
            }
        }
    }

    fn conditions_hold(&mut self, i: usize, trigger: &TriggerVar, vars: &Map<String, Value>) -> bool {
        let Some(auto) = self.runtimes[i].automation() else { return true };
        let conditions = auto.conditions.clone();
        self.eval_conditions_checked(i, &conditions, trigger, vars, None).unwrap_or(false)
    }

    fn mark_suspended(&mut self, id: u64) {
        if let Some(run) = self.runs.get_mut(&id) {
            for frame in &mut run.frames {
                frame.suspended = true;
            }
        }
    }

    /// Exit the current sequence or repeat frame. Returns whether the parent
    /// continues in the same iteration (false if the run ended or must wake
    /// next turn).
    fn pop_frame(&mut self, id: u64) -> bool {
        let Some(run) = self.runs.get_mut(&id) else { return false };
        let Some(finished) = run.frames.pop() else {
            self.finish(id);
            return false;
        };
        if run.frames.is_empty() {
            self.finish(id);
            return false;
        }
        if matches!(finished.kind, FrameKind::Repeat { .. }) {
            return true;
        }
        if finished.suspended {
            self.next.push_back(Item::Wake(id, 0));
            return false;
        }
        true
    }

    /// Advance a `FrameKind::Repeat` frame at the top of `run.frames`.
    fn step_repeat(&mut self, id: u64) -> bool {
        let Some(run) = self.runs.get_mut(&id) else { return false };
        run.current_action = Some("repeat".into());
        let Some(Frame { kind: FrameKind::Repeat { state, body, current_var }, .. }) = run.frames.last_mut() else {
            return false;
        };
        let body = Arc::clone(body);
        match state {
            LoopState::Count { next_index, total } => {
                let idx = *next_index;
                let total = *total;
                if idx > total {
                    return self.pop_frame(id);
                }
                if run.repeat_steps >= MAX_REPEAT_ITERATIONS {
                    self.failed(id, "repeat exceeded maximum iterations");
                    return false;
                }
                run.repeat_steps += 1;
                *next_index += 1;
                *current_var = Some(build_repeat_var(idx, Some(total), None));
                run.frames.push(Frame { kind: FrameKind::Sequence { actions: body, next: 0 }, suspended: false });
                true
            }
            LoopState::ForEach { next_index, items } => {
                let idx = *next_index;
                let total = items.len();
                if idx > total {
                    return self.pop_frame(id);
                }
                if run.repeat_steps >= MAX_REPEAT_ITERATIONS {
                    self.failed(id, "repeat exceeded maximum iterations");
                    return false;
                }
                run.repeat_steps += 1;
                let item = items[idx - 1].clone();
                *next_index += 1;
                *current_var = Some(build_repeat_var(idx, Some(total), Some(&item)));
                run.frames.push(Frame { kind: FrameKind::Sequence { actions: body, next: 0 }, suspended: false });
                true
            }
            LoopState::While { next_index, conditions } => {
                let idx = *next_index;
                if idx > MAX_REPEAT_ITERATIONS || run.repeat_steps >= MAX_REPEAT_ITERATIONS {
                    self.failed(id, "repeat while exceeded maximum iterations");
                    return false;
                }
                let conds = conditions.clone();
                let rep_var = build_repeat_var(idx, None, None);
                *current_var = Some(rep_var.clone());
                if !self.eval_run_conditions(id, &conds, Some(&rep_var)).unwrap_or(false) {
                    return self.pop_frame(id);
                }
                if let Some(run) = self.runs.get_mut(&id) {
                    run.repeat_steps += 1;
                    if let Some(Frame { kind: FrameKind::Repeat { state: LoopState::While { next_index, .. }, .. }, .. }) =
                        run.frames.last_mut()
                    {
                        *next_index += 1;
                    }
                    run.frames.push(Frame { kind: FrameKind::Sequence { actions: body, next: 0 }, suspended: false });
                }
                true
            }
            LoopState::Until { next_index, conditions, started } => {
                if *started {
                    let conds = conditions.clone();
                    let cur = current_var.clone();
                    let stop = match self.eval_run_conditions(id, &conds, cur.as_ref()) {
                        Ok(true) | Err(()) => true,
                        Ok(false) => false,
                    };
                    if stop {
                        return self.pop_frame(id);
                    }
                    let Some(run) = self.runs.get_mut(&id) else { return false };
                    if run.repeat_steps >= MAX_REPEAT_ITERATIONS {
                        self.failed(id, "repeat until exceeded maximum iterations");
                        return false;
                    }
                    let Some(Frame { kind: FrameKind::Repeat { state: LoopState::Until { next_index, .. }, current_var, .. }, .. }) =
                        run.frames.last_mut()
                    else {
                        return false;
                    };
                    if *next_index >= MAX_REPEAT_ITERATIONS {
                        self.failed(id, "repeat until exceeded maximum iterations");
                        return false;
                    }
                    run.repeat_steps += 1;
                    *next_index += 1;
                    *current_var = Some(build_repeat_var(*next_index, None, None));
                    run.frames.push(Frame { kind: FrameKind::Sequence { actions: body, next: 0 }, suspended: false });
                } else {
                    if run.repeat_steps >= MAX_REPEAT_ITERATIONS {
                        self.failed(id, "repeat until exceeded maximum iterations");
                        return false;
                    }
                    run.repeat_steps += 1;
                    *started = true;
                    *current_var = Some(build_repeat_var(*next_index, None, None));
                    run.frames.push(Frame { kind: FrameKind::Sequence { actions: body, next: 0 }, suspended: false });
                }
                true
            }
        }
    }

    /// Start a run, if the automation or script's mode allows another, the way
    /// the oracle's script does.
    async fn start(
        &mut self,
        i: usize,
        source: Option<String>,
        cause: Option<&Context>,
        waiter: Option<u64>,
        trigger: TriggerVar,
        vars: Map<String, Value>,
    ) {
        self.start_at(i, source, cause, waiter, None, trigger, vars, 0, Vec::new(), false).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_at(
        &mut self,
        i: usize,
        source: Option<String>,
        cause: Option<&Context>,
        waiter: Option<u64>,
        announce_waiter: Option<u64>,
        trigger: TriggerVar,
        vars: Map<String, Value>,
        call_depth: usize,
        mut call_stack: Vec<usize>,
        defer_advance: bool,
    ) {
        let is_script = self.runtimes[i].is_script();
        // Scripts reuse the calling context directly; automations allocate a
        // child context whose parent is the trigger/call context.
        let context = if is_script {
            cause.cloned().unwrap_or_else(|| self.host.context())
        } else {
            Context { parent_id: cause.map(|c| c.id.clone()), ..self.host.context() }
        };
        // Set before the mode is consulted, so even a refused run's context
        // is the one the next write carries.
        self.runtimes[i].context = Some((context.clone(), self.host.monotonic()));
        // On the oracle, `ScriptEntity._async_run` fires `script_started`
        // BEFORE checking run mode (`single`/`max`) or `RESTART_WAIT`.
        if let Some(script) = self.runtimes[i].script() {
            let now = self.host.now();
            let run_id = format!("{:032x}", self.host.random());
            let mut data = Map::new();
            data.insert("name".into(), json!(script.alias));
            data.insert("entity_id".into(), json!(self.runtimes[i].entity_id));
            data.insert("item_id".into(), json!(script.object_id));
            data.insert("run_id".into(), json!(run_id));
            self.host.fire(Event {
                event_type: "script_started".into(),
                data: EventData::Custom(Value::Object(data)),
                origin: "LOCAL",
                time_fired: now,
                context: context.clone(),
            });
        }
        let rt = &self.runtimes[i];
        let busy = !rt.runs.is_empty();
        let mode = rt.mode().to_string();
        // Match HA's `script_stack_cv`: synchronous (`wait=True`) recursion into a
        // `queued` or `restart` script already on the active call stack is disallowed.
        if is_script && call_stack.contains(&i) && matches!(mode.as_str(), "queued" | "restart") {
            let message = format!("{}: Disallowed recursion detected", rt.alias());
            self.host.log(message);
            self.release(waiter);
            self.release(announce_waiter);
            return;
        }
        if busy {
            let refused = match mode.as_str() {
                "single" => Some("Already running"),
                "restart" => None,
                _ if rt.runs.len() >= rt.max() as usize => Some("Maximum number of runs exceeded"),
                _ => None,
            };
            if let Some(why) = refused {
                if rt.log_refused_runs() {
                    let message = format!("{}: {why}", rt.alias());
                    self.host.log(message);
                }
                self.release(waiter);
                self.release(announce_waiter);
                return;
            }
        }
        let run_vars_bytes = vars_bytes(&vars);
        let total_vars_bytes: usize = self.runs.values().map(|r| r.vars_bytes).sum();
        if self.runs.len() >= MAX_ACTIVE_RUNS || total_vars_bytes.saturating_add(run_vars_bytes) > MAX_TOTAL_RUN_VARS_BYTES {
            let message = format!("{}: global active run or memory limit exceeded", self.runtimes[i].alias());
            self.host.log(message);
            self.release(waiter);
            self.release(announce_waiter);
            return;
        }
        let actions = Arc::clone(self.runtimes[i].actions());
        let id = self.new_id();
        let queued = busy && mode == "queued";
        call_stack.push(i);
        self.runs.insert(id, Run {
            trigger,
            vars,
            repeat_steps: 0,
            rt: i,
            context,
            frames: vec![Frame { kind: FrameKind::Sequence { actions, next: 0 }, suspended: false }],
            current_action: None,
            parts: Vec::new(),
            gathered: false,
            prepared: None,
            outcome: None,
            waiter,
            announce_waiter,
            waiting_on: None,
            call_depth,
            call_stack,
            vars_bytes: run_vars_bytes,
            queued,
            waiting: None,
            unannounced: None,
        });
        self.runtimes[i].runs.push(id);
        if busy && mode == "restart" {
            // The new run is counted first, as on the oracle, so the
            // automation/script never shows as idle in between. Stop previous
            // runs before registering `id` on `waiter.children`, so restarting
            // a run that triggered this very restart does not cancel `id`.
            for other in self.runtimes[i].runs.clone() {
                if other != id {
                    self.stop_inner(other, true, &[i]).await;
                }
            }
            if let Some(w) = waiter {
                if let Some(entry) = self.waiters.get_mut(&w) {
                    entry.children.push(id);
                } else if let Some(run) = self.runs.get_mut(&id) {
                    run.waiter = None;
                }
            }
            // A restarting run waits for the others to stop, and only then
            // announces itself.
            if let Some(run) = self.runs.get_mut(&id) {
                run.unannounced = Some(source);
            }
            self.next.push_back(Item::Wake(id, RESTART_WAIT));
            return;
        }
        if let Some(w) = waiter {
            if let Some(entry) = self.waiters.get_mut(&w) {
                entry.children.push(id);
            } else if let Some(run) = self.runs.get_mut(&id) {
                run.waiter = None;
            }
        }
        self.announce(id, source);
        // What the start fired, the entity's state among it, reaches
        // the triggers now, and runs it starts go first.
        if self.depth < NESTED_STARTS {
            self.depth += 1;
            Box::pin(self.take_events()).await;
            self.depth -= 1;
        }
        if !queued && self.runs.contains_key(&id) {
            if defer_advance {
                // Schedule child execution via the event loop rather than
                // recursing on the native stack, so deep/branching call trees
                // stay O(1) stack and yield for `turn_off` / `SIGTERM`.
                let w = self.runs.get_mut(&id).and_then(|r| r.announce_waiter.take());
                self.release(w);
                self.next.push_back(Item::Wake(id, 0));
            } else {
                Box::pin(self.advance(id)).await;
            }
        } else {
            let w = self.runs.get_mut(&id).and_then(|r| r.announce_waiter.take());
            self.release(w);
        }
    }

    /// Fire `automation_triggered` (for automations) and write the started state.
    fn announce(&mut self, id: u64, source: Option<String>) {
        let Some((i, context, announce_waiter)) =
            self.runs.get(&id).map(|r| (r.rt, r.context.clone(), r.announce_waiter))
        else {
            return;
        };
        let now = self.host.now();
        if let Some(auto) = self.runtimes[i].automation() {
            // The oracle keeps traces by an automation's id, and only a run
            // with a trace has a run id.
            let has_id = auto.id.is_some();
            let run_id = has_id.then(|| format!("{:032x}", self.host.random()));
            let rt = &mut self.runtimes[i];
            let Some(auto) = rt.automation() else { return };
            let mut data = Map::new();
            data.insert("name".into(), json!(auto.alias));
            data.insert("entity_id".into(), json!(rt.entity_id));
            if let Some(source) = source {
                data.insert("source".into(), json!(source));
            }
            if let Some(item) = &auto.id {
                data.insert("item_id".into(), json!(item));
            }
            if let Some(run_id) = run_id {
                data.insert("run_id".into(), json!(run_id));
            }
            rt.last_triggered = Some(now);
            self.host.fire(Event {
                event_type: "automation_triggered".into(),
                data: EventData::Custom(Value::Object(data)),
                origin: "LOCAL",
                time_fired: now,
                context,
            });
        } else {
            self.runtimes[i].last_triggered = Some(now);
        }
        let written = self.write_state(i);
        if let Some(w) = announce_waiter
            && let Some(state) = written
            && let Some(entry) = self.waiters.get_mut(&w)
        {
            entry.changed.push(state);
        }
    }

    /// Take the run's next actions until one sends a message, the iteration's
    /// shared `MAX_STEPS_PER_TURN` budget is spent, or the run finishes. A
    /// failed call ends the run.
    async fn advance(&mut self, id: u64) {
        while self.step(id).await {
            self.turn_steps += 1;
            if self.turn_steps >= MAX_STEPS_PER_TURN {
                if self.runs.contains_key(&id) {
                    self.next.push_back(Item::Wake(id, 0));
                }
                break;
            }
        }
        // Release any `script.turn_on` / `toggle` announce waiter once the run
        // reaches its first suspension point (matching HA's `eager_start=True`).
        if let Some(w) = self.runs.get_mut(&id).and_then(|r| r.announce_waiter.take()) {
            self.release(Some(w));
        }
    }

    fn failed(&mut self, id: u64, why: &str) {
        if let Some(run) = self.runs.get(&id) {
            let rt = &self.runtimes[run.rt];
            let name = run.current_action.as_deref().unwrap_or("action");
            let message = format!("{}: action {name} failed, so the run ends: {why}", rt.alias());
            self.host.log(message);
        }
        self.finish(id);
    }

    fn set_script_last_action(&mut self, id: u64, rt_idx: usize, label: String, notify: bool) {
        if self.runtimes[rt_idx].is_script() {
            self.runtimes[rt_idx].last_action = Some(label);
            if notify {
                let written = self.write_state(rt_idx);
                if let Some(w) = self.runs.get(&id).and_then(|r| r.announce_waiter)
                    && let Some(state) = written
                    && let Some(entry) = self.waiters.get_mut(&w)
                {
                    entry.changed.push(state);
                }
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
        if let Some(waits) = run.waiting.take() {
            self.leave_wait(id);
            if waits.timed_out && !waits.continue_on_timeout {
                self.finish(id);
                return false;
            }
            return true;
        }
        if let Some(outcome) = run.outcome.take()
            && let Some(why) = outcome.failure()
        {
            self.failed(id, &why);
            return false;
        }
        let (call, held) = match run.prepared.take() {
            Some(call) => (call, true),
            None => {
                let rt_idx = run.rt;
                let repeat_var = run.repeat_var();
                let Some(frame) = run.frames.last_mut() else {
                    self.finish(id);
                    return false;
                };
                let ActionStep { alias, action } = match &mut frame.kind {
                    FrameKind::Repeat { .. } => return self.step_repeat(id),
                    FrameKind::Sequence { actions, next } => {
                        let Some(step) = actions.get(*next).cloned() else {
                            return self.pop_frame(id);
                        };
                        *next += 1;
                        step
                    }
                };
                let action = match action {
                    Action::Call(call) => {
                        run.current_action = Some(format!("{}.{}", call.domain, call.service));
                        if self.runtimes[rt_idx].is_script() {
                            self.runtimes[rt_idx].last_action = Some(alias.unwrap_or_else(|| "call service".into()));
                        }
                        *call
                    }
                    // An empty delay goes straight on, as on the oracle.
                    Action::Delay(d) if d.is_zero() => {
                        let label = alias.unwrap_or_else(|| format!("delay {}", py_timedelta(d)));
                        self.set_script_last_action(id, rt_idx, label, true);
                        return true;
                    }
                    Action::Delay(d) => {
                        run.current_action = Some("delay".into());
                        let label = alias.unwrap_or_else(|| format!("delay {}", py_timedelta(d)));
                        self.set_script_last_action(id, rt_idx, label, true);
                        self.mark_suspended(id);
                        let at = self.host.monotonic().saturating_add(d);
                        self.set_timer(at, Due::Run(id));
                        return false;
                    }
                    Action::WaitForTrigger(wait) => {
                        run.current_action = Some("wait_for_trigger".into());
                        let label = alias.unwrap_or_else(|| "wait for trigger".into());
                        self.set_script_last_action(id, rt_idx, label, true);
                        let cont = self.begin_wait(id, wait).await;
                        if !cont {
                            self.mark_suspended(id);
                        }
                        return cont;
                    }
                    Action::Condition(cond) => {
                        run.current_action = Some("condition".into());
                        let label = alias.unwrap_or_else(|| cond.kind_name().into());
                        self.set_script_last_action(id, rt_idx, label, false);
                        if self.eval_run_conditions(id, &[cond], repeat_var.as_ref()).unwrap_or(false) {
                            return true;
                        }
                        return self.pop_frame(id);
                    }
                    Action::If { conditions, then, otherwise } => {
                        run.current_action = Some("if".into());
                        let branch = if self.eval_run_conditions(id, &conditions, repeat_var.as_ref()).unwrap_or(false) {
                            Some(then)
                        } else {
                            otherwise
                        };
                        if let Some(seq) = branch
                            && let Some(run) = self.runs.get_mut(&id)
                        {
                            run.frames.push(Frame { kind: FrameKind::Sequence { actions: seq, next: 0 }, suspended: false });
                        }
                        return true;
                    }
                    Action::Choose { choices, default } => {
                        run.current_action = Some("choose".into());
                        let mut chosen = None;
                        for choice in choices {
                            if self.eval_run_conditions(id, &choice.conditions, repeat_var.as_ref()).unwrap_or(false) {
                                chosen = Some(choice.sequence);
                                break;
                            }
                        }
                        if let Some(seq) = chosen.or(default)
                            && let Some(run) = self.runs.get_mut(&id)
                        {
                            run.frames.push(Frame { kind: FrameKind::Sequence { actions: seq, next: 0 }, suspended: false });
                        }
                        return true;
                    }
                    Action::Variables(defs) => {
                        run.current_action = Some("variables".into());
                        let label = alias.unwrap_or_else(|| "assigning variables".into());
                        self.set_script_last_action(id, rt_idx, label, false);
                        let mut staged = Map::new();
                        let mut step_budget = MAX_RUN_VARS_BYTES;
                        let render_res = {
                            let (host, templates) = (&self.host, &mut self.templates);
                            let Some(run) = self.runs.get(&id) else { return false };
                            let mut err = None;
                            for (k, val) in defs {
                                match render_value(&val, &mut step_budget, &mut |s| {
                                    render_with(templates, s, host.home(), &run.trigger, &run.vars, &staged, repeat_var.as_ref())
                                }) {
                                    Ok(rendered) => {
                                        staged.insert(k, rendered);
                                    }
                                    Err(why) => {
                                        err = Some(why);
                                        break;
                                    }
                                }
                            }
                            if err.is_none() {
                                let kept: usize = run
                                    .vars
                                    .iter()
                                    .filter(|(k, _)| !staged.contains_key(*k))
                                    .map(|(k, v)| 24 + k.len() + value_bytes(v))
                                    .sum();
                                let new_run_bytes = kept + vars_bytes(&staged);
                                let other_bytes: usize =
                                    self.runs.iter().filter(|(rid, _)| **rid != id).map(|(_, r)| r.vars_bytes).sum();
                                if new_run_bytes > MAX_RUN_VARS_BYTES
                                    || other_bytes.saturating_add(new_run_bytes) > MAX_TOTAL_RUN_VARS_BYTES
                                {
                                    err = Some("variables exceed memory limit".into());
                                }
                            }
                            err
                        };
                        if let Some(why) = render_res {
                            self.failed(id, &why);
                            return false;
                        }
                        if let Some(run) = self.runs.get_mut(&id) {
                            run.vars.extend(staged);
                            run.vars_bytes = vars_bytes(&run.vars);
                        }
                        return true;
                    }
                    Action::Repeat(rep) => {
                        run.current_action = Some("repeat".into());
                        let empty = Map::new();
                        let state = match rep.kind {
                            RepeatKind::Count(v) => {
                                let mut budget = MAX_RUN_VARS_BYTES;
                                let rendered = {
                                    let (host, templates) = (&self.host, &mut self.templates);
                                    let Some(run) = self.runs.get(&id) else { return false };
                                    render_value(&v, &mut budget, &mut |s| {
                                        render_with(templates, s, host.home(), &run.trigger, &run.vars, &empty, repeat_var.as_ref())
                                    })
                                };
                                let rendered = match rendered {
                                    Ok(val) => val,
                                    Err(why) => {
                                        self.failed(id, &why);
                                        return false;
                                    }
                                };
                                let Some(n) = crate::number::py_int_json(&rendered) else {
                                    self.failed(id, &format!("repeat count {rendered} is not an integer"));
                                    return false;
                                };
                                if n <= 0 {
                                    return true;
                                }
                                let Ok(total) = usize::try_from(n) else {
                                    self.failed(id, "repeat count exceeded maximum iterations");
                                    return false;
                                };
                                if total > MAX_REPEAT_ITERATIONS {
                                    self.failed(id, "repeat count exceeded maximum iterations");
                                    return false;
                                }
                                LoopState::Count { next_index: 1, total }
                            }
                            RepeatKind::ForEach(v) => {
                                let mut budget = MAX_RUN_VARS_BYTES;
                                let rendered = {
                                    let (host, templates) = (&self.host, &mut self.templates);
                                    let Some(run) = self.runs.get(&id) else { return false };
                                    render_value(&v, &mut budget, &mut |s| {
                                        render_with(templates, s, host.home(), &run.trigger, &run.vars, &empty, repeat_var.as_ref())
                                    })
                                };
                                let rendered = match rendered {
                                    Ok(val) => val,
                                    Err(why) => {
                                        self.failed(id, &why);
                                        return false;
                                    }
                                };
                                let Value::Array(items) = rendered else {
                                    self.failed(id, "repeat for_each did not evaluate to a list");
                                    return false;
                                };
                                if items.is_empty() {
                                    return true;
                                }
                                if items.len() > MAX_REPEAT_ITERATIONS {
                                    self.failed(id, "repeat for_each exceeded maximum items");
                                    return false;
                                }
                                LoopState::ForEach { next_index: 1, items }
                            }
                            RepeatKind::While(conditions) => LoopState::While { next_index: 1, conditions },
                            RepeatKind::Until(conditions) => LoopState::Until { next_index: 1, conditions, started: false },
                        };
                        if let Some(run) = self.runs.get_mut(&id) {
                            run.frames.push(Frame {
                                kind: FrameKind::Repeat { state, body: rep.sequence, current_var: None },
                                suspended: false,
                            });
                        }
                        return true;
                    }
                };
                let context = run.context.clone();
                let action = if action.templated {
                    let empty = Map::new();
                    let (templates, home, trigger, vars) = (&mut self.templates, self.host.home(), &run.trigger, &run.vars);
                    action.rendered(&mut |source| render_with(templates, source, home.clone(), trigger, vars, &empty, repeat_var.as_ref()))
                } else {
                    Ok(action)
                };
                match action.and_then(|action| self.host.prepare(action, context)) {
                    Err(why) => {
                        self.failed(id, &why);
                        return false;
                    }
                    Ok(PreparedCall::External(call)) => (call, false),
                    Ok(PreparedCall::Internal(icall)) => return self.exec_internal(id, *icall).await,
                }
            }
        };
        match self.host.begin(&call, !held).await {
            Err(why) => {
                self.failed(id, &why);
                false
            }
            Ok(Begun { held: true, .. }) => {
                self.mark_suspended(id);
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
                if waits {
                    for frame in &mut run.frames {
                        frame.suspended = true;
                    }
                }
                for token in tokens {
                    run.parts.push(token);
                    self.unwritten.push((id, token));
                }
                !waits
            }
        }
    }

    /// Execute an in-engine service call (`automation.*` or `script.*`) from run `id`.
    /// Returns whether run `id` continues in this iteration.
    async fn exec_internal(&mut self, id: u64, call: InternalCall) -> bool {
        match call.domain.as_str() {
            "automation" => {
                let targets = self.matching_targets("automation", &call.entity_ids);
                if call.service == "trigger" {
                    let caller_depth = self.runs.get(&id).map_or(0, |r| r.call_depth);
                    if caller_depth >= MAX_CALL_DEPTH {
                        self.failed(id, "maximum nested call depth exceeded");
                        return false;
                    }
                    let skip = call.data.get("skip_condition").and_then(Value::as_bool).unwrap_or(true);
                    let w = self.new_id();
                    self.waiters.insert(
                        w,
                        Waiter { left: 1, children: Vec::new(), changed: Vec::new(), target: WaiterTarget::Run(id) },
                    );
                    if let Some(run) = self.runs.get_mut(&id) {
                        run.waiting_on = Some(w);
                    }
                    for i in targets {
                        if !self.runs.contains_key(&id) || !self.waiters.contains_key(&w) {
                            break;
                        }
                        let trigger = self.runtimes[i].automation().is_some_and(|a| a.templated).then(home::called);
                        let Ok(vars) = self.prepare_run_vars(i, None, &trigger) else { continue };
                        if skip || self.conditions_hold(i, &trigger, &vars) {
                            if let Some(entry) = self.waiters.get_mut(&w) {
                                entry.left += 1;
                            }
                            let stack = self.runs.get(&id).map_or_else(Vec::new, |r| r.call_stack.clone());
                            self.start_at(i, None, Some(&call.context), Some(w), None, trigger, vars, caller_depth + 1, stack, true)
                                .await;
                        }
                    }
                    if let Some(entry) = self.waiters.get_mut(&w) {
                        entry.left -= 1;
                        if entry.left == 0 {
                            self.waiters.remove(&w);
                            if let Some(run) = self.runs.get_mut(&id) {
                                run.waiting_on = None;
                            }
                            return self.runs.contains_key(&id);
                        }
                        // At least one child run started; caller waits until release(Some(w)).
                        self.mark_suspended(id);
                        return false;
                    }
                    // Waiter was already cancelled (e.g. a child stopped this caller run).
                    return false;
                }
                let stop_actions = call.data.get("stop_actions").and_then(coerced_bool).unwrap_or(true);
                for (idx, &i) in targets.iter().enumerate() {
                    let enabled = self.runtimes[i].enabled;
                    let enable = match call.service.as_str() {
                        "turn_on" => true,
                        "turn_off" => false,
                        "toggle" => !enabled,
                        _ => continue,
                    };
                    if !enable && stop_actions {
                        for run_id in self.runtimes[i].runs.clone() {
                            self.stop_inner(run_id, true, &targets[idx..]).await;
                        }
                    }
                    if !enable {
                        self.drop_timers(i);
                        self.runtimes[i].armed.clear();
                    } else if !enabled {
                        self.set_times(i);
                        self.arm_numeric_triggers(i);
                    }
                    self.runtimes[i].enabled = enable;
                    self.runtimes[i].context = Some((call.context.clone(), self.host.monotonic()));
                    self.write_state(i);
                }
                if self.depth < NESTED_STARTS {
                    self.depth += 1;
                    Box::pin(self.take_events()).await;
                    self.depth -= 1;
                }
                self.runs.contains_key(&id)
            }
            "script" => match call.service.as_str() {
                "turn_on" => {
                    let caller_depth = self.runs.get(&id).map_or(0, |r| r.call_depth);
                    if caller_depth >= MAX_CALL_DEPTH {
                        self.failed(id, "maximum nested call depth exceeded");
                        return false;
                    }
                    let targets = self.matching_targets("script", &call.entity_ids);
                    let empty = Map::new();
                    let passed = call.data.get("variables").and_then(Value::as_object).unwrap_or(&empty);
                    for i in targets {
                        if !self.runs.contains_key(&id) {
                            break;
                        }
                        let Ok(vars) = self.prepare_script_vars(i, passed) else {
                            self.failed(id, "failed to prepare script variables");
                            return false;
                        };
                        // Fire-and-forget (`wait=False`) resets the synchronous
                        // recursion stack and runs eagerly up to its first suspend
                        // when within `NESTED_STARTS`, deferring beyond that.
                        if self.depth < NESTED_STARTS {
                            self.depth += 1;
                            Box::pin(self.start_at(
                                i,
                                None,
                                Some(&call.context),
                                None,
                                None,
                                TriggerVar::None,
                                vars,
                                caller_depth + 1,
                                Vec::new(),
                                false,
                            ))
                            .await;
                            self.depth -= 1;
                        } else {
                            self.start_at(
                                i,
                                None,
                                Some(&call.context),
                                None,
                                None,
                                TriggerVar::None,
                                vars,
                                caller_depth + 1,
                                Vec::new(),
                                true,
                            )
                            .await;
                        }
                    }
                    self.runs.contains_key(&id)
                }
                "turn_off" => {
                    let targets = self.matching_targets("script", &call.entity_ids);
                    for (idx, &i) in targets.iter().enumerate() {
                        for run_id in self.runtimes[i].runs.clone() {
                            self.stop_inner(run_id, true, &targets[idx..]).await;
                        }
                        self.runtimes[i].last_action = None;
                        self.runtimes[i].context = Some((call.context.clone(), self.host.monotonic()));
                        self.write_state(i);
                    }
                    if self.depth < NESTED_STARTS {
                        self.depth += 1;
                        Box::pin(self.take_events()).await;
                        self.depth -= 1;
                    }
                    self.runs.contains_key(&id)
                }
                "toggle" => {
                    let caller_depth = self.runs.get(&id).map_or(0, |r| r.call_depth);
                    let targets = self.matching_targets("script", &call.entity_ids);
                    // Snapshot which targets were running before stopping any, so
                    // toggling [parent, child] does not cancel child and then restart it.
                    let was_running: Vec<bool> = targets.iter().map(|&i| !self.runtimes[i].runs.is_empty()).collect();
                    let empty = Map::new();
                    let passed = call.data.get("variables").and_then(Value::as_object).unwrap_or(&empty);
                    for (idx, &i) in targets.iter().enumerate() {
                        if !self.runs.contains_key(&id) {
                            break;
                        }
                        if was_running[idx] {
                            for run_id in self.runtimes[i].runs.clone() {
                                self.stop_inner(run_id, true, &targets[idx..]).await;
                            }
                            self.runtimes[i].last_action = None;
                            self.write_state(i);
                        } else {
                            if caller_depth >= MAX_CALL_DEPTH {
                                self.failed(id, "maximum nested call depth exceeded");
                                return false;
                            }
                            let Ok(vars) = self.prepare_script_vars(i, passed) else {
                                self.failed(id, "failed to prepare script variables");
                                return false;
                            };
                            if self.depth < NESTED_STARTS {
                                self.depth += 1;
                                Box::pin(self.start_at(
                                    i,
                                    None,
                                    Some(&call.context),
                                    None,
                                    None,
                                    TriggerVar::None,
                                    vars,
                                    caller_depth + 1,
                                    Vec::new(),
                                    false,
                                ))
                                .await;
                                self.depth -= 1;
                            } else {
                                self.start_at(
                                    i,
                                    None,
                                    Some(&call.context),
                                    None,
                                    None,
                                    TriggerVar::None,
                                    vars,
                                    caller_depth + 1,
                                    Vec::new(),
                                    true,
                                )
                                .await;
                            }
                        }
                    }
                    if self.depth < NESTED_STARTS {
                        self.depth += 1;
                        Box::pin(self.take_events()).await;
                        self.depth -= 1;
                    }
                    self.runs.contains_key(&id)
                }
                object_id => {
                    let caller_depth = self.runs.get(&id).map_or(0, |r| r.call_depth);
                    if caller_depth >= MAX_CALL_DEPTH {
                        self.failed(id, "maximum nested call depth exceeded");
                        return false;
                    }
                    let Some(target) = self
                        .runtimes
                        .iter()
                        .position(|rt| !rt.gone && rt.script().is_some_and(|s| s.object_id == object_id))
                    else {
                        self.failed(id, &format!("script.{object_id}: no such script"));
                        return false;
                    };
                    let Ok(vars) = self.prepare_script_vars(target, &call.data) else {
                        self.failed(id, "failed to prepare script variables");
                        return false;
                    };
                    let stack = self.runs.get(&id).map_or_else(Vec::new, |r| r.call_stack.clone());
                    let w = self.new_id();
                    self.waiters.insert(
                        w,
                        Waiter { left: 2, children: Vec::new(), changed: Vec::new(), target: WaiterTarget::Run(id) },
                    );
                    if let Some(run) = self.runs.get_mut(&id) {
                        run.waiting_on = Some(w);
                    }
                    self.start_at(
                        target,
                        None,
                        Some(&call.context),
                        Some(w),
                        None,
                        TriggerVar::None,
                        vars,
                        caller_depth + 1,
                        stack,
                        true,
                    )
                    .await;
                    if let Some(entry) = self.waiters.get_mut(&w) {
                        entry.left -= 1;
                        if entry.left == 0 {
                            self.waiters.remove(&w);
                            if let Some(run) = self.runs.get_mut(&id) {
                                run.waiting_on = None;
                            }
                            return self.runs.contains_key(&id);
                        }
                        self.mark_suspended(id);
                        return false;
                    }
                    false
                }
            },
            _ => {
                self.failed(id, &format!("unsupported internal call {}.{}", call.domain, call.service));
                false
            }
        }
    }

    fn matching_targets(&self, domain: &str, entity_ids: &[String]) -> Vec<usize> {
        let all = entity_ids.iter().any(|e| e == "all");
        (0..self.runtimes.len())
            .filter(|&i| {
                let rt = &self.runtimes[i];
                let kind_ok = match domain {
                    "automation" => rt.is_automation(),
                    "script" => rt.is_script(),
                    _ => false,
                };
                kind_ok && !rt.gone && (all || entity_ids.contains(&rt.entity_id))
            })
            .collect()
    }

    fn wake_next_queued(&mut self, rt: usize) {
        if let Some(next) = self.runtimes[rt].runs.first().copied()
            && let Some(queued) = self.runs.get_mut(&next)
            && std::mem::take(&mut queued.queued)
        {
            self.next.push_back(Item::Wake(next, 0));
        }
    }

    /// The run has ended: it no longer counts, and a queued one may go.
    fn finish(&mut self, id: u64) {
        let Some(run) = self.runs.remove(&id) else { return };
        let rt = &mut self.runtimes[run.rt];
        rt.runs.retain(|r| *r != id);
        if rt.runs.is_empty() {
            rt.last_action = None;
        }
        let written = self.write_state(run.rt);
        if let Some(w) = run.announce_waiter
            && let Some(state) = written
            && let Some(entry) = self.waiters.get_mut(&w)
        {
            entry.changed.push(state);
        }
        self.release(run.waiter);
        self.release(run.announce_waiter);
        self.wake_next_queued(run.rt);
    }

    /// End a run where it is: nothing more is sent, and what its calls in
    /// flight assumed is not written. Iteratively cancels any child runs it
    /// was waiting on in O(1) stack. When `write_children` is true, updates
    /// state for every affected child runtime not in `pending_writes` and
    /// always wakes any next queued sibling on those child runtimes.
    async fn stop_inner(&mut self, root_id: u64, write_children: bool, pending_writes: &[usize]) {
        let mut stack: Vec<(u64, bool)> = vec![(root_id, false)];
        let mut touched_children: Vec<usize> = Vec::new();
        while let Some((id, is_child)) = stack.pop() {
            let Some(run) = self.runs.remove(&id) else { continue };
            self.runtimes[run.rt].runs.retain(|r| *r != id);
            if self.runtimes[run.rt].runs.is_empty() {
                self.runtimes[run.rt].last_action = None;
            }
            if is_child && write_children && !touched_children.contains(&run.rt) {
                touched_children.push(run.rt);
            }
            if run.waiting.is_some() {
                self.leave_wait(id);
            }
            if let Some(w) = run.waiting_on
                && let Some(waiter) = self.waiters.remove(&w)
            {
                for child_id in waiter.children.into_iter().rev() {
                    stack.push((child_id, true));
                }
            }
            for token in run.parts {
                self.host.cancel(token).await;
            }
            self.release(run.waiter);
            self.release(run.announce_waiter);
        }
        for child_rt in touched_children {
            if !pending_writes.contains(&child_rt) {
                self.write_state(child_rt);
            }
            self.wake_next_queued(child_rt);
        }
    }

    /// Stop every run, queued ones included, as Marge stops: nothing more
    /// is sent, nothing is written, and every call waiting on a run is
    /// answered. Events that arrive afterwards still start runs; the caller
    /// stops feeding them.
    pub async fn stop_all(&mut self) {
        let mut ids: Vec<u64> = self.runs.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            self.stop_inner(id, false, &[]).await;
        }
        self.next.clear();
        self.unwritten.clear();
        let mut waiters: Vec<(u64, Waiter<H::Reply>)> = self.waiters.drain().collect();
        waiters.sort_unstable_by_key(|(id, _)| *id);
        for (_, waiter) in waiters {
            if let WaiterTarget::External(reply) = waiter.target {
                self.host.answer(reply, Ok(waiter.changed));
            }
        }
    }

    fn release(&mut self, waiter: Option<u64>) {
        let Some(w) = waiter else { return };
        if let Some(entry) = self.waiters.get_mut(&w) {
            entry.left -= 1;
            if entry.left == 0
                && let Some(entry) = self.waiters.remove(&w)
            {
                match entry.target {
                    WaiterTarget::External(reply) => self.host.answer(reply, Ok(entry.changed)),
                    WaiterTarget::Run(caller_id) => {
                        if let Some(run) = self.runs.get_mut(&caller_id) {
                            run.waiting_on = None;
                            self.next.push_back(Item::Wake(caller_id, 0));
                        }
                    }
                }
            }
        }
    }

    /// A call to `automation.*` or `script.*` (except `reload`, handled by the host).
    pub async fn command(&mut self, cmd: Command<H::Reply>) {
        if cmd.domain == "script" {
            match cmd.service.as_str() {
                "turn_on" => {
                    let targets = self.matching_targets("script", &cmd.entity_ids);
                    let empty = Map::new();
                    let passed = cmd.data.get("variables").and_then(Value::as_object).unwrap_or(&empty);
                    let mut prepared = Vec::with_capacity(targets.len());
                    for i in targets {
                        let Ok(vars) = self.prepare_script_vars(i, passed) else {
                            self.host.answer(cmd.reply, Err("failed to prepare script variables".into()));
                            return;
                        };
                        prepared.push((i, vars));
                    }
                    let w = self.new_id();
                    self.waiters.insert(
                        w,
                        Waiter { left: 1, children: Vec::new(), changed: Vec::new(), target: WaiterTarget::External(cmd.reply) },
                    );
                    for (i, vars) in prepared {
                        if let Some(entry) = self.waiters.get_mut(&w) {
                            entry.left += 1;
                        }
                        self.start_at(i, None, Some(&cmd.context), None, Some(w), TriggerVar::None, vars, 0, Vec::new(), false)
                            .await;
                    }
                    self.release(Some(w));
                }
                "turn_off" => {
                    let targets = self.matching_targets("script", &cmd.entity_ids);
                    let mut changed = Vec::new();
                    for (idx, &i) in targets.iter().enumerate() {
                        for id in self.runtimes[i].runs.clone() {
                            self.stop_inner(id, true, &targets[idx..]).await;
                        }
                        self.runtimes[i].last_action = None;
                        self.runtimes[i].context = Some((cmd.context.clone(), self.host.monotonic()));
                        if let Some(state) = self.write_state(i) {
                            changed.push(state);
                        }
                    }
                    self.host.answer(cmd.reply, Ok(changed));
                }
                "toggle" => {
                    let targets = self.matching_targets("script", &cmd.entity_ids);
                    // Snapshot which targets were running before stopping any, so
                    // toggling [parent, child] does not cancel child and then restart it.
                    let was_running: Vec<bool> = targets.iter().map(|&i| !self.runtimes[i].runs.is_empty()).collect();
                    let empty = Map::new();
                    let passed = cmd.data.get("variables").and_then(Value::as_object).unwrap_or(&empty);
                    let mut prepared: Vec<Option<Map<String, Value>>> = Vec::with_capacity(targets.len());
                    for (&i, &running) in targets.iter().zip(&was_running) {
                        if running {
                            prepared.push(None);
                        } else {
                            let Ok(vars) = self.prepare_script_vars(i, passed) else {
                                self.host.answer(cmd.reply, Err("failed to prepare script variables".into()));
                                return;
                            };
                            prepared.push(Some(vars));
                        }
                    }
                    let w = self.new_id();
                    self.waiters.insert(
                        w,
                        Waiter { left: 1, children: Vec::new(), changed: Vec::new(), target: WaiterTarget::External(cmd.reply) },
                    );
                    for (idx, (&i, vars)) in targets.iter().zip(prepared).enumerate() {
                        if let Some(vars) = vars {
                            if let Some(entry) = self.waiters.get_mut(&w) {
                                entry.left += 1;
                            }
                            self.start_at(i, None, Some(&cmd.context), None, Some(w), TriggerVar::None, vars, 0, Vec::new(), false)
                                .await;
                        } else {
                            for id in self.runtimes[i].runs.clone() {
                                self.stop_inner(id, true, &targets[idx..]).await;
                            }
                            self.runtimes[i].last_action = None;
                            // HA's `ToggleEntity.async_toggle` calls `async_turn_off`
                            // without overwriting `self._context`, so state_changed keeps
                            // the existing context and is excluded from the REST response.
                            self.write_state(i);
                        }
                    }
                    self.release(Some(w));
                }
                object_id => {
                    let Some(target) = self
                        .runtimes
                        .iter()
                        .position(|rt| !rt.gone && rt.script().is_some_and(|s| s.object_id == object_id))
                    else {
                        self.host.answer(cmd.reply, Err(format!("script.{object_id}: no such script")));
                        return;
                    };
                    let Ok(vars) = self.prepare_script_vars(target, &cmd.data) else {
                        self.host.answer(cmd.reply, Err("failed to prepare script variables".into()));
                        return;
                    };
                    let w = self.new_id();
                    self.waiters.insert(
                        w,
                        Waiter { left: 2, children: Vec::new(), changed: Vec::new(), target: WaiterTarget::External(cmd.reply) },
                    );
                    self.start_at(target, None, Some(&cmd.context), Some(w), None, TriggerVar::None, vars, 0, Vec::new(), true)
                        .await;
                    self.release(Some(w));
                }
            }
            return;
        }
        let targets = self.matching_targets("automation", &cmd.entity_ids);
        if cmd.service == "trigger" {
            // A manual trigger runs even when the automation is off, and
            // skips the conditions unless told otherwise. The call returns
            // once its runs have finished. The waiter counts itself until
            // every run is started, so none can answer it early.
            let skip = cmd.data.get("skip_condition").and_then(Value::as_bool).unwrap_or(true);
            let w = self.new_id();
            self.waiters.insert(
                w,
                Waiter { left: 1, children: Vec::new(), changed: Vec::new(), target: WaiterTarget::External(cmd.reply) },
            );
            for i in targets {
                let trigger = self.runtimes[i].automation().is_some_and(|a| a.templated).then(home::called);
                let Ok(vars) = self.prepare_run_vars(i, None, &trigger) else { continue };
                if skip || self.conditions_hold(i, &trigger, &vars) {
                    if let Some(entry) = self.waiters.get_mut(&w) {
                        entry.left += 1;
                    }
                    self.start(i, None, Some(&cmd.context), Some(w), trigger, vars).await;
                }
            }
            self.release(Some(w));
            return;
        }
        let stop_actions = cmd.data.get("stop_actions").and_then(coerced_bool).unwrap_or(true);
        let mut changed = Vec::new();
        for (idx, &i) in targets.iter().enumerate() {
            let enabled = self.runtimes[i].enabled;
            let enable = match cmd.service.as_str() {
                "turn_on" => true,
                "turn_off" => false,
                "toggle" => !enabled,
                _ => continue,
            };
            if !enable && stop_actions {
                for id in self.runtimes[i].runs.clone() {
                    self.stop_inner(id, true, &targets[idx..]).await;
                }
            }
            if !enable {
                self.drop_timers(i);
                self.runtimes[i].armed.clear();
            } else if !enabled {
                self.set_times(i);
                self.arm_numeric_triggers(i);
            }
            self.runtimes[i].enabled = enable;
            self.runtimes[i].context = Some((cmd.context.clone(), self.host.monotonic()));
            if let Some(state) = self.write_state(i) {
                changed.push(state);
            }
        }
        self.host.answer(cmd.reply, Ok(changed));
    }

    /// Returns the stored state if this write changed it.
    fn write_state(&mut self, i: usize) -> Option<Arc<State>> {
        let now = self.host.monotonic();
        let rt = &mut self.runtimes[i];
        rt.context.take_if(|(_, at)| now.saturating_sub(*at) >= CONTEXT_RECENT);
        let context = rt.context.as_ref().map_or_else(|| self.host.context(), |(context, _)| context.clone());
        let mut attrs = Map::new();
        let (entity_id, state) = match &rt.kind {
            RuntimeKind::Automation(auto) => {
                if let Some(id) = &auto.id {
                    attrs.insert("id".into(), json!(id));
                }
                attrs.insert("last_triggered".into(), json!(rt.last_triggered.as_ref().map(format_ts)));
                attrs.insert("mode".into(), json!(auto.mode));
                attrs.insert("current".into(), json!(rt.runs.len()));
                if matches!(auto.mode.as_str(), "queued" | "parallel") {
                    attrs.insert("max".into(), json!(auto.max));
                }
                attrs.insert("friendly_name".into(), json!(auto.alias));
                (rt.entity_id.clone(), if rt.enabled { "on" } else { "off" })
            }
            RuntimeKind::Script(script) => {
                attrs.insert("last_triggered".into(), json!(rt.last_triggered.as_ref().map(format_ts)));
                attrs.insert("mode".into(), json!(script.mode));
                attrs.insert("current".into(), json!(rt.runs.len()));
                if matches!(script.mode.as_str(), "queued" | "parallel") {
                    attrs.insert("max".into(), json!(script.max));
                }
                if let Some(last_action) = &rt.last_action {
                    attrs.insert("last_action".into(), json!(last_action));
                }
                attrs.insert("friendly_name".into(), json!(script.alias));
                if let Some(icon) = &script.icon {
                    attrs.insert("icon".into(), json!(icon));
                }
                (rt.entity_id.clone(), if rt.runs.is_empty() { "off" } else { "on" })
            }
        };
        self.host.write(&entity_id, state, attrs, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StateMachine;
    use crate::clock::ContextIds;
    use std::collections::HashSet;
    use std::pin::pin;
    use std::task::{Context as TaskContext, Poll, Waker};

    /// The fake host's futures are ready at once, so polling once is enough.
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = pin!(f);
        match f.as_mut().poll(&mut TaskContext::from_waker(Waker::noop())) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("the fake host never waits"),
        }
    }

    #[derive(Default)]
    struct Done(Option<String>);

    impl Outcome for Done {
        fn merge(&mut self, part: Self) {
            self.0 = self.0.take().or(part.0);
        }
        fn failure(self) -> Option<String> {
            self.0
        }
    }

    /// Switches that behave as optimistic MQTT switches: a call hands over
    /// one message per switch, and once it is written the switch takes the
    /// state it assumed. Every state change is an event, as on the hub.
    struct Fake {
        states: StateMachine,
        ids: ContextIds,
        events: VecDeque<Arc<Event>>,
        fired: Vec<Event>,
        /// Parts in flight: token -> (switch, state it will take).
        parts: HashMap<u64, (String, String)>,
        next_token: u64,
        cancelled: HashSet<u64>,
        log: Vec<String>,
        answers: Vec<(u32, usize)>,
        /// The entities of calls begun, in order.
        begun: Vec<String>,
        /// The monotonic clock, which only a test moves; the wall clock
        /// moves with it.
        elapsed: Duration,
        /// Seconds by which the wall clock was set forward or back.
        set_by: i64,
    }

    fn at() -> DateTime<Utc> {
        DateTime::from_timestamp_millis(1_766_000_000_000).unwrap()
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                states: StateMachine::default(),
                ids: ContextIds::new(1),
                events: VecDeque::new(),
                fired: Vec::new(),
                parts: HashMap::new(),
                next_token: 0,
                cancelled: HashSet::new(),
                log: Vec::new(),
                answers: Vec::new(),
                begun: Vec::new(),
                elapsed: Duration::ZERO,
                set_by: 0,
            }
        }

        fn set(&mut self, id: &str, state: &str) {
            let context = self.context();
            if let Some(e) = self.states.set(id, state, Map::new(), context, at()).unwrap().into_event() {
                self.events.push_back(Arc::new(e));
            }
        }

        fn triggered(&self) -> usize {
            self.fired.iter().filter(|e| e.event_type == "automation_triggered").count()
        }
    }

    /// The home as it was when asked for.
    struct Snapshot {
        states: HashMap<String, Arc<State>>,
        now: DateTime<Utc>,
    }

    impl Home for Snapshot {
        fn state(&self, entity_id: &str) -> Option<Arc<State>> {
            self.states.get(entity_id).cloned()
        }
        fn now(&self) -> DateTime<Utc> {
            self.now
        }
        fn zone(&self) -> Zone {
            Zone::utc()
        }
    }

    impl Host for Fake {
        type Call = (String, Vec<String>);
        type Outcome = Done;
        type Reply = u32;

        fn now(&self) -> DateTime<Utc> {
            at() + self.elapsed + TimeDelta::seconds(self.set_by)
        }
        fn time_zone(&self) -> Zone {
            Zone::utc()
        }
        fn monotonic(&self) -> Duration {
            self.elapsed
        }
        fn context(&self) -> Context {
            self.ids.context(at(), None)
        }
        fn random(&self) -> u128 {
            self.ids.random()
        }
        fn state_of(&self, entity_id: &str) -> Option<String> {
            self.states.get(entity_id).map(|s| s.state.clone())
        }
        fn home(&self) -> Arc<dyn Home> {
            Arc::new(Snapshot { states: self.states.all().into_iter().map(|s| (s.entity_id.clone(), s.clone())).collect(), now: self.now() })
        }
        fn write(&mut self, entity_id: &str, state: &str, attributes: Map<String, Value>, context: Context) -> Option<Arc<State>> {
            let out = self.states.set(entity_id, state, attributes, context, at()).unwrap();
            let stored = out.state().clone();
            let changed = out.into_event().map(|e| self.events.push_back(Arc::new(e))).is_some();
            changed.then_some(stored)
        }
        fn fire(&mut self, event: Event) {
            self.fired.push(event.clone());
            self.events.push_back(Arc::new(event));
        }
        fn next_event(&mut self) -> Option<Arc<Event>> {
            self.events.pop_front()
        }
        fn log(&mut self, message: String) {
            self.log.push(message);
        }
        fn saved(&self, _: &str) -> Option<(String, Map<String, Value>)> {
            None
        }
        fn track(&mut self, _: &str) {}
        fn untrack(&mut self, _: &str) {}
        fn remove(&mut self, entity_id: &str, context: Context) {
            if let Some(e) = self.states.remove(entity_id, context, at()) {
                self.events.push_back(Arc::new(e));
            }
        }
        fn answer(&mut self, reply: u32, changed: Result<Vec<Arc<State>>, String>) {
            self.answers.push((reply, changed.map_or(0, |c| c.len())));
        }
        fn prepare(&mut self, action: ServiceAction, context: Context) -> Result<PreparedCall<Self::Call>, String> {
            if action.domain == "fail" {
                return Err("refused".into());
            }
            let targets: Vec<String> = action.data.get("entity_id").map(|v| match v {
                Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                v => vec![v.as_str().unwrap_or_default().to_string()],
            }).unwrap_or_default();
            if matches!(action.domain.as_str(), "automation" | "script") {
                return Ok(PreparedCall::Internal(Box::new(InternalCall {
                    domain: action.domain,
                    service: action.service,
                    entity_ids: targets,
                    data: action.data,
                    context,
                })));
            }
            Ok(PreparedCall::External((action.service, targets)))
        }
        fn begin(&mut self, call: &Self::Call, hold_several: bool) -> impl Future<Output = Result<Begun<Done>, String>> + Send {
            let several = call.1.len() > 1;
            let mut tokens = Vec::new();
            if !(several && hold_several) {
                for id in &call.1 {
                    let to = match call.0.as_str() {
                        "turn_on" => "on".to_string(),
                        "turn_off" => "off".to_string(),
                        _ => if self.state_of(id).as_deref() == Some("on") { "off" } else { "on" }.to_string(),
                    };
                    self.next_token += 1;
                    self.begun.push(id.clone());
                    self.parts.insert(self.next_token, (id.clone(), to));
                    tokens.push(self.next_token);
                }
            }
            let held = several && hold_several;
            async move { Ok(Begun { tokens, outcome: Done(None), several, held }) }
        }
        fn resume(&mut self, token: u64) -> impl Future<Output = Step<Done>> + Send {
            if let Some((id, to)) = self.parts.remove(&token) {
                self.set(&id, &to);
            }
            async { Step::Done(Done(None)) }
        }
        fn cancel(&mut self, token: u64) -> impl Future<Output = ()> + Send {
            self.parts.remove(&token);
            self.cancelled.insert(token);
            async {}
        }
    }

    fn automation(alias: &str, mode: &str, on: &str, actions: Value) -> Automation {
        Automation::parse(&json!({
            "alias": alias, "mode": mode, "max": 10,
            "triggers": [{"trigger": "state", "entity_id": on}],
            "actions": actions,
        }))
        .unwrap()
    }

    fn toggle(id: &str) -> Value {
        json!([{"action": "switch.toggle", "target": {"entity_id": id}}])
    }

    fn poke(engine: &mut Engine<Fake>, id: &str, state: &str) {
        engine.host_mut().set(id, state);
        let event = engine.host_mut().events.pop_back().unwrap();
        block_on(engine.on_event(&event));
    }

    fn command(engine: &mut Engine<Fake>, service: &str, reply: u32) {
        let context = engine.host().context();
        block_on(engine.command(Command { domain: "automation".into(), service: service.into(), entity_ids: vec!["all".into()], data: Map::new(), context, reply }));
    }

    fn current(engine: &Engine<Fake>, id: &str) -> u64 {
        engine.host().states.get(id).unwrap().attributes["current"].as_u64().unwrap()
    }

    /// The review at cb543c5 hung the automation task with two automations
    /// toggling each other's trigger: settling never ended, so the call to
    /// turn them off was never read. Played an iteration at a time, the
    /// loop keeps going, and a call between iterations ends it.
    #[test]
    fn runs_that_trigger_each_other_can_be_turned_off() {
        let mut engine = Engine::new(Fake::new(), vec![
            automation("Ping", "parallel", "switch.a", toggle("switch.b")),
            automation("Pong", "parallel", "switch.b", toggle("switch.a")),
        ]);
        poke(&mut engine, "switch.a", "on");
        for _ in 0..1000 {
            assert!(block_on(engine.iterate()), "the two keep each other going");
        }
        assert!(engine.host().triggered() > 100);
        command(&mut engine, "turn_off", 7);
        assert_eq!(engine.host().answers, vec![(7, 2)]);
        assert_eq!(engine.running(), 0);
        let mut left = 0;
        while block_on(engine.iterate()) {
            left += 1;
            assert!(left < 10, "the loop ends once both are off");
        }
        assert_eq!(current(&engine, "automation.ping"), 0);
    }

    /// A run whose call hands over a message waits for it to be written:
    /// the client writes at the end of the next iteration, the part ends in
    /// the one after, and the run goes on two iterations after that.
    #[test]
    fn a_call_waits_for_its_message_then_the_run_goes_on() {
        let mut engine = Engine::new(Fake::new(), vec![automation(
            "Two",
            "single",
            "switch.go",
            json!([
                {"action": "switch.turn_on", "target": {"entity_id": "switch.x"}},
                {"action": "switch.turn_on", "target": {"entity_id": "switch.y"}},
            ]),
        )]);
        poke(&mut engine, "switch.go", "on");
        assert_eq!(current(&engine, "automation.two"), 1);
        let mut iterations = 0;
        while engine.host().state_of("switch.y").is_none() {
            assert!(block_on(engine.iterate()));
            iterations += 1;
        }
        // x: write (1), written (2); wake 1 (3), wake 0 hands y over (4);
        // write (5), written (6).
        assert_eq!(iterations, 6);
        assert_eq!(engine.host().state_of("switch.x").as_deref(), Some("on"));
        block_on(engine.settle());
        assert_eq!(current(&engine, "automation.two"), 0);
    }

    /// Single refuses a run while one is going, queued waits its turn,
    /// restart stops the running one, cancelling its call in flight, and
    /// announces itself [`RESTART_WAIT`] iterations later.
    #[test]
    fn modes_admit_refuse_queue_and_restart() {
        let one = |mode| automation("M", mode, "switch.go", toggle("switch.x"));
        let mut single = Engine::new(Fake::new(), vec![one("single")]);
        poke(&mut single, "switch.go", "on");
        poke(&mut single, "switch.go", "off");
        assert_eq!((single.running(), single.host().triggered()), (1, 1));

        let mut queued = Engine::new(Fake::new(), vec![one("queued")]);
        poke(&mut queued, "switch.go", "on");
        poke(&mut queued, "switch.go", "off");
        assert_eq!((queued.running(), queued.host().triggered()), (2, 2));
        assert_eq!(current(&queued, "automation.m"), 2);
        block_on(queued.settle());
        assert_eq!(queued.host().state_of("switch.x").as_deref(), Some("off"), "toggled twice, one after the other");

        let mut restart = Engine::new(Fake::new(), vec![one("restart")]);
        poke(&mut restart, "switch.go", "on");
        poke(&mut restart, "switch.go", "off");
        assert_eq!(restart.host().cancelled.len(), 1, "the first run's call is abandoned");
        assert_eq!((restart.running(), restart.host().triggered()), (1, 1));
        let mut iterations = 0;
        while restart.host().triggered() == 1 {
            assert!(block_on(restart.iterate()));
            iterations += 1;
        }
        // Nine iterations in, as recorded; the oracle cannot yet tell this
        // from ten (see RESTART_WAIT).
        assert_eq!(iterations, 9);

        // Parallel runs go on side by side, their steps in the same
        // iterations, and both finish.
        let mut parallel = Engine::new(Fake::new(), vec![one("parallel")]);
        poke(&mut parallel, "switch.go", "on");
        poke(&mut parallel, "switch.go", "off");
        assert_eq!(current(&parallel, "automation.m"), 2);
        block_on(parallel.settle());
        assert_eq!(parallel.running(), 0);
        assert_eq!(current(&parallel, "automation.m"), 0);
    }

    /// A failed call ends the run and says why; a call that hands over
    /// nothing lets the run go straight on.
    #[test]
    fn a_failed_call_ends_the_run() {
        let mut engine = Engine::new(Fake::new(), vec![automation(
            "F",
            "single",
            "switch.go",
            json!([{"action": "switch.turn_on", "target": {"entity_id": []}}, {"action": "fail.now"}, {"action": "switch.turn_on", "target": {"entity_id": "switch.x"}}]),
        )]);
        poke(&mut engine, "switch.go", "on");
        assert_eq!(engine.running(), 0, "nothing handed over, then a failure: all within the trigger");
        assert_eq!(engine.host().log, vec!["F: action fail.now failed, so the run ends: refused".to_string()]);
        assert_eq!(engine.host().state_of("switch.x"), None);
    }

    /// `automation.trigger` is answered once its runs have finished.
    #[test]
    fn stopping_ends_every_run_and_answers_its_callers() {
        let mut engine = Engine::new(Fake::new(), vec![
            automation("Ping", "parallel", "switch.a", toggle("switch.b")),
            automation("Pong", "parallel", "switch.b", toggle("switch.a")),
            automation("Q", "queued", "switch.q", toggle("switch.x")),
        ]);
        poke(&mut engine, "switch.a", "on");
        for _ in 0..50 {
            assert!(block_on(engine.iterate()));
        }
        command(&mut engine, "trigger", 4);
        command(&mut engine, "trigger", 5);
        assert!(engine.running() >= 2, "{}", engine.running());
        let x = engine.host().states.get("switch.x").map(|s| s.state.clone());
        block_on(engine.stop_all());
        assert_eq!(engine.running(), 0);
        let mut answers = engine.host().answers.clone();
        answers.sort();
        assert_eq!(answers, vec![(4, 0), (5, 0)], "both trigger calls are answered");
        assert!(engine.host().parts.keys().all(|t| engine.host().cancelled.contains(t)), "every part in flight is cancelled");
        assert_eq!(engine.host().states.get("switch.x").map(|s| s.state.clone()), x, "nothing is written");
    }

    fn with_id(id: &str, alias: &str, on: &str, target: &str) -> Automation {
        Automation::parse(&json!({
            "id": id, "alias": alias,
            "triggers": [{"trigger": "state", "entity_id": on}],
            "actions": toggle(target),
        }))
        .unwrap()
    }

    fn reload(engine: &mut Engine<Fake>, automations: Vec<Automation>, reply: u32) {
        let context = engine.host().context();
        block_on(engine.reload(automations, context, reply));
    }

    fn shown(engine: &Engine<Fake>, id: &str) -> Option<String> {
        engine.host().states.get(id).map(|s| s.state.clone())
    }

    /// As recorded in `automation_reload`.
    #[test]
    fn a_reload_keeps_what_is_unchanged_and_replaces_the_rest() {
        let mut engine = Engine::new(Fake::new(), vec![
            with_id("keep", "Keep", "switch.k", "switch.x"),
            with_id("change", "Change", "switch.c", "switch.x"),
            with_id("drop", "Drop", "switch.d", "switch.x"),
            automation("Loose", "single", "switch.l", toggle("switch.x")),
        ]);
        poke(&mut engine, "switch.c", "on");
        block_on(engine.settle());
        let context = engine.host().context();
        let entity_ids = vec!["automation.keep".into(), "automation.change".into()];
        block_on(engine.command(Command { domain: "automation".into(), service: "turn_off".into(), entity_ids, data: Map::new(), context, reply: 1 }));
        let before = engine.host().fired.len();
        reload(&mut engine, vec![
            with_id("keep", "Keep", "switch.k", "switch.x"),
            with_id("change", "Change", "switch.c", "switch.y"),
            with_id("added", "Added", "switch.a", "switch.y"),
        ], 2);
        assert_eq!(engine.host().answers.last(), Some(&(2, 0)), "the call reports no change");
        let fired: Vec<&str> = engine.host().fired[before..].iter().map(|e| e.event_type.as_str()).collect();
        assert_eq!(fired, ["automation_reloaded"]);
        assert_eq!(shown(&engine, "automation.keep").as_deref(), Some("off"), "unchanged, so untouched");
        assert_eq!(shown(&engine, "automation.change").as_deref(), Some("off"), "created again as it was");
        let change = engine.host().states.get("automation.change").unwrap();
        assert!(!change.attributes["last_triggered"].is_null(), "and keeps its last run");
        assert_eq!(shown(&engine, "automation.drop").as_deref(), Some("unavailable"), "the registry keeps it");
        assert_eq!(shown(&engine, "automation.loose"), None, "without an id it is gone");
        assert_eq!(shown(&engine, "automation.added").as_deref(), Some("on"));

        // The removed automation no longer runs; the changed one runs its new actions.
        command(&mut engine, "turn_on", 3);
        poke(&mut engine, "switch.d", "on");
        poke(&mut engine, "switch.c", "off");
        block_on(engine.settle());
        assert_eq!(shown(&engine, "switch.y").as_deref(), Some("on"));
        assert_eq!(engine.host().triggered(), 2, "Change before and after the reload; Drop never");

        // An automation with another id may not take the entity id the
        // registry keeps for Drop; Drop's own id gets it back, as it was.
        reload(&mut engine, vec![
            with_id("keep", "Keep", "switch.k", "switch.x"),
            with_id("change", "Change", "switch.c", "switch.y"),
            with_id("added", "Added", "switch.a", "switch.y"),
            with_id("other", "Drop", "switch.d", "switch.x"),
        ], 4);
        assert_eq!(shown(&engine, "automation.drop_2").as_deref(), Some("on"));
        reload(&mut engine, vec![with_id("drop", "Drop", "switch.d", "switch.x")], 5);
        assert_eq!(shown(&engine, "automation.drop").as_deref(), Some("on"), "on, as when it was removed");
    }

    proptest::proptest! {
        /// Reloading the configuration Marge runs changes nothing: no state
        /// is written, no run is stopped, only `automation_reloaded` fires.
        #[test]
        fn reloading_an_unchanged_configuration_changes_nothing(
            picks in proptest::collection::vec((0..4usize, proptest::option::of(0..3usize), 0..3usize), 0..6),
            pokes in proptest::collection::vec(0..3usize, 0..6),
        ) {
            let make = || -> Vec<Automation> {
                picks.iter().map(|&(alias, id, on)| {
                    let alias = ["A", "B", "A b", "a_b"][alias];
                    let mut v = json!({
                        "alias": alias,
                        "mode": "parallel",
                        "triggers": [{"trigger": "state", "entity_id": format!("switch.s{on}")}],
                        "actions": toggle("switch.out"),
                    });
                    if let Some(id) = id {
                        v["id"] = json!(format!("id{id}"));
                    }
                    Automation::parse(&v).unwrap()
                }).collect()
            };
            let mut engine = Engine::new(Fake::new(), make());
            for (n, on) in pokes.iter().enumerate() {
                poke(&mut engine, &format!("switch.s{on}"), &format!("v{n}"));
            }
            let running = engine.running();
            let writes = |e: &Engine<Fake>| e.host().events.iter().filter(|e| e.event_type == "state_changed").count();
            let (events, fired) = (writes(&engine), engine.host().fired.len());
            let loaded = |e: &Engine<Fake>| -> Vec<(String, String)> {
                let mut shown: Vec<(String, String)> = e.host().states.all().iter()
                    .filter(|s| s.entity_id.starts_with("automation.") && s.state != "unavailable")
                    .map(|s| (s.entity_id.clone(), s.attributes.get("id").map(Value::to_string).unwrap_or_default()))
                    .collect();
                shown.sort();
                shown
            };
            let before = loaded(&engine);
            let ids: Vec<&String> = before.iter().map(|(_, id)| id).filter(|id| !id.is_empty()).collect();
            proptest::prop_assert!(ids.iter().enumerate().all(|(n, id)| !ids[n + 1..].contains(id)), "one automation an id");
            reload(&mut engine, make(), 9);
            proptest::prop_assert_eq!(loaded(&engine), before, "the same automations are loaded");
            // With an id given twice, the oracle compares the automation
            // loaded, the first, with the last; when they differ it is
            // created again (`automation_ids`), and that writes.
            let first_is_last = (0..3).all(|id| {
                let with: Vec<_> = picks.iter().filter(|p| p.1 == Some(id)).collect();
                with.first().map(|p| (p.0, p.2)) == with.last().map(|p| (p.0, p.2))
            });
            proptest::prop_assume!(first_is_last);
            proptest::prop_assert_eq!(engine.running(), running);
            proptest::prop_assert_eq!(writes(&engine), events, "no state was written");
            proptest::prop_assert_eq!(engine.host().fired.len(), fired + 1);
            proptest::prop_assert_eq!(engine.host().fired.last().unwrap().event_type.as_str(), "automation_reloaded");
        }
    }

    /// The review at 8b9a3e1 hung the task with this: each run fires
    /// `automation_triggered`, which starts the next, inside one iteration.
    #[test]
    fn an_automation_that_triggers_itself_can_be_turned_off() {
        let looping = Automation::parse(&json!({
            "alias": "Loop", "mode": "parallel", "max": 10,
            "triggers": [{"trigger": "event", "event_type": "automation_triggered"}],
            "actions": [],
        }))
        .unwrap();
        let mut engine = Engine::new(Fake::new(), vec![looping, automation("Go", "single", "switch.go", toggle("switch.x"))]);
        poke(&mut engine, "switch.go", "on");
        for _ in 0..5 {
            assert!(block_on(engine.iterate()), "each iteration ends, with more to do");
        }
        assert!(engine.host().triggered() > 4 * EVENTS_PER_ITERATION / 3, "{}", engine.host().triggered());
        command(&mut engine, "turn_off", 7);
        assert_eq!(engine.host().answers, vec![(7, 2)]);
        let mut left = 0;
        while block_on(engine.iterate()) {
            left += 1;
            assert!(left < 10, "the loop ends once it is off");
        }
    }

    /// As recorded in `automation_ids`.
    #[test]
    fn of_two_automations_with_one_id_the_first_is_loaded_and_the_other_reported() {
        let mut engine = Engine::new(Fake::new(), vec![
            with_id("one", "One A", "switch.a", "switch.x"),
            with_id("one", "One B", "switch.b", "switch.y"),
        ]);
        assert_eq!(shown(&engine, "automation.one_a").as_deref(), Some("on"));
        assert_eq!(shown(&engine, "automation.one_b"), None);
        assert!(engine.host().log.iter().any(|l| l.contains("One B") && l.contains("automation.one_a")), "{:?}", engine.host().log);
        poke(&mut engine, "switch.b", "on");
        block_on(engine.settle());
        assert_eq!(engine.host().triggered(), 0);
        // A reload compares One A with One B, the last with the id, so One A
        // is created again; One B is again not loaded, and reported.
        let logged = engine.host().log.len();
        reload(&mut engine, vec![
            with_id("one", "One A", "switch.a", "switch.x"),
            with_id("one", "One B", "switch.b", "switch.y"),
        ], 2);
        let changes: Vec<_> = engine.host().events.iter()
            .filter_map(|e| match &e.data {
                EventData::StateChanged { entity_id, new_state: Some(s), .. } if entity_id == "automation.one_a" => Some(s.state.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(changes[changes.len() - 2..], ["unavailable", "on"]);
        assert_eq!(shown(&engine, "automation.one_b"), None);
        assert_eq!(engine.host().log.len(), logged + 1);
    }

    fn registered(id: &str, entity_id: &str, alias: &str) -> Registered {
        Registered { id: id.into(), entity_id: entity_id.into(), alias: alias.into() }
    }

    /// As recorded in `restart_config_changed`.
    #[test]
    fn the_registry_keeps_entity_ids_and_shows_what_is_gone() {
        let engine = Engine::with_registry(
            Fake::new(),
            vec![
                with_id("renamed", "New name", "switch.r", "switch.x"),
                with_id("keep", "Keep", "switch.k", "switch.x"),
                with_id("other", "Drop", "switch.o", "switch.x"),
            ],
            vec![
                registered("renamed", "automation.old_name", "Old name"),
                registered("keep", "automation.keep", "Keep"),
                registered("drop", "automation.drop", "Drop"),
            ],
        );
        assert_eq!(shown(&engine, "automation.old_name").as_deref(), Some("on"), "the old entity id, and on");
        assert_eq!(shown(&engine, "automation.new_name"), None);
        assert_eq!(shown(&engine, "automation.keep").as_deref(), Some("on"));
        assert_eq!(shown(&engine, "automation.drop").as_deref(), Some("unavailable"), "registered, not configured");
        let drop = engine.host().states.get("automation.drop").unwrap();
        assert_eq!(drop.attributes["friendly_name"], "Drop");
        assert_eq!(drop.attributes["restored"], true);
        assert_eq!(shown(&engine, "automation.drop_2").as_deref(), Some("on"), "the registry keeps automation.drop");
        assert_eq!(engine.registered(), vec![
            registered("drop", "automation.drop", "Drop"),
            registered("keep", "automation.keep", "Keep"),
            registered("other", "automation.drop_2", "Drop"),
            registered("renamed", "automation.old_name", "New name"),
        ]);
    }

    #[test]
    fn an_id_that_is_not_text_is_refused() {
        for id in [json!(123), json!(null), json!(["a"])] {
            let refused = Automation::parse(&json!({"id": id, "alias": "N", "triggers": [], "actions": []}));
            assert!(refused.is_err_and(|e| e.contains("id must be text")), "{id}");
        }
    }

    /// As recorded in `automation_state_trigger_on_automation`: a run's
    /// start and end change its automation's state, and a state trigger on
    /// it fires on each, at once, before the run takes its first step. The
    /// automations' creation at start fires nothing.
    #[test]
    fn a_state_trigger_on_an_automation_fires_at_its_start_and_end() {
        let watched = Automation::parse(&json!({
            "alias": "Target", "triggers": [{"trigger": "state", "entity_id": "switch.go"}], "actions": toggle("switch.a"),
        }))
        .unwrap();
        let watch = automation("Watch", "parallel", "automation.target", toggle("switch.b"));
        let mut engine = Engine::new(Fake::new(), vec![watched, watch]);
        block_on(engine.settle());
        assert_eq!(engine.host().triggered(), 0, "creation at start triggers nothing");
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        let order: Vec<String> = engine.host().fired.iter()
            .filter_map(|e| match &e.data {
                EventData::Custom(d) => Some(d["name"].as_str().unwrap().to_string()),
                _ => None,
            })
            .chain(engine.host().begun.iter().cloned())
            .collect();
        assert_eq!(order, ["Target", "Watch", "Watch", "switch.b", "switch.a", "switch.b"]);
    }

    /// A run that triggers itself at its start nests at most
    /// [`NESTED_STARTS`] deep, and takes no more than the iteration's
    /// events; iterations still end, and the loop can be turned off.
    #[test]
    fn starts_inside_starts_are_bounded() {
        let own = Automation::parse(&json!({
            "alias": "Own", "mode": "parallel", "max": 100000,
            "triggers": [{"trigger": "state", "entity_id": "automation.own"}, {"trigger": "state", "entity_id": "switch.go"}],
            "actions": [],
        }))
        .unwrap();
        let mut engine = Engine::new(Fake::new(), vec![own]);
        poke(&mut engine, "switch.go", "on");
        assert!(engine.host().triggered() <= EVENTS_PER_ITERATION + 1, "{}", engine.host().triggered());
        for _ in 0..3 {
            assert!(block_on(engine.iterate()), "each iteration ends, with more to do");
        }
        command(&mut engine, "turn_off", 7);
        let mut left = 0;
        while block_on(engine.iterate()) {
            left += 1;
            assert!(left < 10, "the loop ends once it is off");
        }
    }

    #[test]
    fn a_trigger_call_is_answered_when_its_runs_end() {
        let mut engine = Engine::new(Fake::new(), vec![automation("T", "single", "switch.go", toggle("switch.x"))]);
        command(&mut engine, "trigger", 3);
        assert!(engine.host().answers.is_empty());
        block_on(engine.settle());
        assert_eq!(engine.host().answers, vec![(3, 0)]);
    }

    fn delayed(alias: &str, mode: &str, seconds: u64, then: &str) -> Automation {
        let mut actions = toggle(then);
        actions.as_array_mut().unwrap().insert(0, json!({"delay": seconds}));
        automation(alias, mode, "switch.go", actions)
    }

    /// A delay ends by the host's monotonic clock, and the run goes on two
    /// iterations after the one before it rang, as the oracle's wait sees
    /// its timer end.
    #[test]
    fn a_delayed_run_goes_on_once_its_time_has_come() {
        let mut engine = Engine::new(Fake::new(), vec![delayed("D", "single", 30, "switch.x")]);
        poke(&mut engine, "switch.go", "on");
        assert!(!block_on(engine.iterate()), "nothing to do until the delay ends");
        assert_eq!(engine.next_due(), Some(Duration::from_secs(30)));
        engine.host_mut().elapsed = Duration::from_secs(29);
        assert!(!block_on(engine.iterate()));
        assert!(engine.host().begun.is_empty());
        engine.host_mut().elapsed = Duration::from_secs(30);
        let mut iterations = 0;
        while engine.host().begun.is_empty() {
            assert!(block_on(engine.iterate()));
            iterations += 1;
        }
        assert_eq!(iterations, 2);
        assert_eq!(engine.next_due(), None);
        block_on(engine.settle());
        assert_eq!(engine.host().state_of("switch.x").as_deref(), Some("on"));
        assert_eq!(current(&engine, "automation.d"), 0);
    }

    /// A run that ends while it waits, turned off or restarted, does not
    /// go on when its delay would have ended.
    #[test]
    fn a_run_ended_during_its_delay_stays_ended() {
        let mut off = Engine::new(Fake::new(), vec![delayed("D", "single", 5, "switch.x")]);
        poke(&mut off, "switch.go", "on");
        command(&mut off, "turn_off", 1);
        assert_eq!(off.next_due(), None);
        off.host_mut().elapsed = Duration::from_secs(10);
        block_on(off.settle());
        assert!(off.host().begun.is_empty());

        let mut restart = Engine::new(Fake::new(), vec![delayed("D", "restart", 10, "switch.x")]);
        poke(&mut restart, "switch.go", "on");
        restart.host_mut().elapsed = Duration::from_secs(5);
        poke(&mut restart, "switch.go", "off");
        block_on(restart.settle());
        restart.host_mut().elapsed = Duration::from_secs(11);
        block_on(restart.settle());
        assert!(restart.host().begun.is_empty(), "the first run's delay ended, but that run is gone");
        restart.host_mut().elapsed = Duration::from_secs(15);
        block_on(restart.settle());
        assert_eq!(restart.host().begun, ["switch.x"]);
    }

    /// An empty delay does not wait.
    #[test]
    fn an_empty_delay_goes_straight_on() {
        let mut engine = Engine::new(Fake::new(), vec![delayed("D", "single", 0, "switch.x")]);
        poke(&mut engine, "switch.go", "on");
        assert_eq!(engine.host().begun, ["switch.x"]);
        assert_eq!(engine.next_due(), None);
    }

    fn held(trigger: Value, conditions: Value) -> Automation {
        Automation::parse(&json!({
            "alias": "H", "triggers": [trigger], "conditions": conditions,
            "actions": toggle("switch.x"),
        }))
        .unwrap()
    }

    fn at_second(engine: &mut Engine<Fake>, s: u64) {
        engine.host_mut().elapsed = Duration::from_secs(s);
        block_on(engine.settle());
    }

    /// A trigger with `for:` starts its automation once the entity has
    /// kept the state that long; a change away cancels the wait, and a
    /// change back starts it over.
    #[test]
    fn a_held_state_starts_the_automation_once_its_period_has_passed() {
        let trigger = json!({"trigger": "state", "entity_id": "switch.go", "to": "on", "for": 10});
        let mut engine = Engine::new(Fake::new(), vec![held(trigger, json!([]))]);
        poke(&mut engine, "switch.go", "on");
        assert_eq!(engine.next_due(), Some(Duration::from_secs(10)));
        at_second(&mut engine, 5);
        poke(&mut engine, "switch.go", "off");
        assert_eq!(engine.next_due(), None, "the change away cancels the wait");
        poke(&mut engine, "switch.go", "on");
        at_second(&mut engine, 14);
        assert_eq!(engine.host().triggered(), 0);
        at_second(&mut engine, 15);
        assert_eq!(engine.host().triggered(), 1);
        assert_eq!(engine.host().begun, ["switch.x"]);
    }

    /// With `from` alone, the wait lasts while the entity stays away from
    /// the state it left.
    #[test]
    fn a_held_from_waits_while_the_entity_stays_away() {
        let trigger = json!({"trigger": "state", "entity_id": "switch.go", "from": "idle", "for": 10});
        let mut engine = Engine::new(Fake::new(), vec![held(trigger, json!([]))]);
        poke(&mut engine, "switch.go", "idle");
        poke(&mut engine, "switch.go", "busy");
        poke(&mut engine, "switch.go", "other");
        at_second(&mut engine, 10);
        assert_eq!(engine.host().triggered(), 1);

        let trigger = json!({"trigger": "state", "entity_id": "switch.go", "from": "idle", "for": 10});
        let mut back = Engine::new(Fake::new(), vec![held(trigger, json!([]))]);
        poke(&mut back, "switch.go", "idle");
        poke(&mut back, "switch.go", "busy");
        poke(&mut back, "switch.go", "idle");
        at_second(&mut back, 10);
        assert_eq!(back.host().triggered(), 0);
    }

    /// Turning the automation off drops its waits; the conditions are
    /// read when the period has passed, not when it began.
    #[test]
    fn waits_end_with_the_automation_and_conditions_are_read_at_the_end() {
        let trigger = json!({"trigger": "state", "entity_id": "switch.go", "to": "on", "for": 10});
        let mut off = Engine::new(Fake::new(), vec![held(trigger.clone(), json!([]))]);
        poke(&mut off, "switch.go", "on");
        command(&mut off, "turn_off", 1);
        command(&mut off, "turn_on", 2);
        assert_eq!(off.next_due(), None);
        at_second(&mut off, 20);
        assert_eq!(off.host().triggered(), 0);

        let guard = json!([{"condition": "state", "entity_id": "switch.w", "state": "yes"}]);
        let mut guarded = Engine::new(Fake::new(), vec![held(trigger, guard)]);
        guarded.host_mut().set("switch.w", "yes");
        poke(&mut guarded, "switch.go", "on");
        guarded.host_mut().set("switch.w", "no");
        at_second(&mut guarded, 10);
        assert_eq!(guarded.host().triggered(), 0);
    }

    proptest::proptest! {
        /// Whatever the entity does after turning on, the automation starts
        /// once for each turn on that was not followed, within the period,
        /// by a change away; and only once the period has passed.
        #[test]
        fn a_held_trigger_starts_for_each_unbroken_period(
            steps in proptest::collection::vec((0u64..15, proptest::sample::select(vec!["on", "off", "idle"])), 0..12),
        ) {
            let trigger = json!({"trigger": "state", "entity_id": "switch.go", "to": "on", "for": 10});
            let mut engine = Engine::new(Fake::new(), vec![held(trigger, json!([]))]);
            let (mut now, mut state, mut since, mut expected) = (0u64, String::from("off"), None::<u64>, 0usize);
            engine.host_mut().set("switch.go", "off");
            for (wait, next) in steps {
                // The clock moves on, ringing what fell due on the way.
                let until = now + wait;
                if let Some(t) = since && t + 10 <= until {
                    expected += 1;
                    since = None;
                }
                now = until;
                at_second(&mut engine, now);
                proptest::prop_assert_eq!(engine.host().triggered(), expected);
                if next != state {
                    since = (next == "on").then_some(now);
                    state = next.to_string();
                    poke(&mut engine, "switch.go", &state);
                }
            }
            at_second(&mut engine, now + 10);
            proptest::prop_assert_eq!(engine.host().triggered(), expected + usize::from(since.is_some()));
        }
    }

    /// Starts at 19:33:20, a Wednesday.
    fn timed(at: Value, weekday: Value) -> Engine<Fake> {
        let trigger = json!({"trigger": "time", "at": at, "weekday": weekday});
        Engine::new(Fake::new(), vec![held(trigger, json!([]))])
    }

    #[test]
    fn a_clock_set_back_puts_a_time_off() {
        let mut engine = timed(json!("19:34:20"), json!(["wed"]));
        engine.host_mut().set_by = -30;
        at_second(&mut engine, 60);
        assert_eq!(engine.host().triggered(), 0);
        at_second(&mut engine, 89);
        assert_eq!(engine.host().triggered(), 0);
        at_second(&mut engine, 90);
        assert_eq!(engine.host().triggered(), 1);
    }

    #[test]
    fn an_automation_turned_off_and_on_keeps_one_timer_and_no_leftovers() {
        let mut engine = timed(json!("19:34:20"), json!(["wed"]));
        for n in 0..1000 {
            let service = if n % 2 == 0 { "turn_off" } else { "turn_on" };
            let context = engine.host().context();
            block_on(engine.command(Command {
                domain: "automation".into(),
                service: service.into(),
                entity_ids: vec!["all".into()],
                data: Map::new(),
                context,
                reply: n,
            }));
        }
        assert_eq!(engine.due.len(), 1);
        assert!(engine.timers.len() <= 66, "{} left", engine.timers.len());
        at_second(&mut engine, 60);
        assert_eq!(engine.host().triggered(), 1);
    }

    #[test]
    fn a_clock_set_forward_brings_a_time_nearer() {
        // At 19:33:20, a time an hour off; ten seconds on, the clock is set
        // forward by half an hour.
        let mut engine = timed(json!("20:33:20"), json!(["wed"]));
        assert_eq!(engine.next_due(), Some(Duration::from_secs(60)), "the clocks are compared each minute");
        engine.host_mut().set_by = 1800;
        at_second(&mut engine, 10);
        at_second(&mut engine, 1799);
        assert_eq!(engine.host().triggered(), 0);
        at_second(&mut engine, 1800);
        assert_eq!(engine.host().triggered(), 1);
    }

    #[test]
    fn a_time_the_clock_was_set_past_is_made_up_for_unless_the_clock_was_far_out() {
        for (hours, starts) in [(1, 1), (3, 1), (4, 0)] {
            let mut engine = timed(json!("19:40:00"), json!(["wed", "thu"]));
            engine.host_mut().set_by = hours * 3600;
            at_second(&mut engine, 10);
            assert_eq!(engine.host().triggered(), starts, "set forward by {hours} hours");
            // The next day it starts at its time, by the clock as set.
            let next = 86_400 + 400 - hours as u64 * 3600;
            at_second(&mut engine, next - 1);
            assert_eq!(engine.host().triggered(), starts);
            at_second(&mut engine, next);
            assert_eq!(engine.host().triggered(), starts + 1);
        }
    }

    /// On `switch.go`, wait as `wait` says, then toggle `switch.x`.
    fn waits(wait: Value) -> Engine<Fake> {
        let mut actions = toggle("switch.x");
        actions.as_array_mut().unwrap().insert(0, wait);
        let mut engine = Engine::new(Fake::new(), vec![automation("W", "parallel", "switch.go", actions)]);
        poke(&mut engine, "switch.go", "on");
        assert!(!block_on(engine.iterate()), "nothing to do until the wait ends");
        engine
    }

    #[test]
    fn a_wait_ends_with_its_trigger_and_leaves_nothing_behind() {
        let on = |id: &str| json!({"trigger": "state", "entity_id": id});
        let mut engine = waits(json!({"wait_for_trigger": [on("switch.a"), on("switch.go"), {"trigger": "time", "at": "20:00:00"}], "timeout": 60}));
        assert!(engine.host().begun.is_empty(), "the change that began the run does not end its wait");
        poke(&mut engine, "switch.a", "on");
        block_on(engine.settle());
        assert!(engine.due.is_empty() && engine.waits.is_empty(), "the timeout and the time are dropped");
        assert_eq!(engine.host().begun, ["switch.x"]);
        at_second(&mut engine, 7200);
        assert_eq!(engine.host().begun, ["switch.x"]);
        assert_eq!(current(&engine, "automation.w"), 0);
    }

    #[test]
    fn a_wait_that_runs_out_goes_on_or_ends_the_run() {
        for (goes_on, begun) in [(true, 1), (false, 0)] {
            let mut engine = waits(json!({
                "wait_for_trigger": {"trigger": "event", "event_type": "never"}, "timeout": 30, "continue_on_timeout": goes_on,
            }));
            at_second(&mut engine, 29);
            assert_eq!(current(&engine, "automation.w"), 1);
            at_second(&mut engine, 30);
            assert_eq!(current(&engine, "automation.w"), 0);
            assert_eq!(engine.host().begun.len(), begun);
        }
    }

    /// The same when the trigger comes from what another run does, within
    /// an iteration.
    #[test]
    fn a_wait_ended_by_another_run_goes_on_two_iterations_after() {
        let mut actions = toggle("switch.x");
        actions.as_array_mut().unwrap().insert(0, json!({"wait_for_trigger": {"trigger": "state", "entity_id": "switch.a"}}));
        let other = automation("O", "single", "switch.b", toggle("switch.a"));
        let mut engine = Engine::new(Fake::new(), vec![automation("W", "single", "switch.go", actions), other]);
        poke(&mut engine, "switch.go", "on");
        poke(&mut engine, "switch.b", "on");
        while engine.host().state_of("switch.a").is_none() {
            assert!(block_on(engine.iterate()));
        }
        let mut iterations = 0;
        while !engine.host().begun.iter().any(|b| b == "switch.x") {
            assert!(block_on(engine.iterate()));
            iterations += 1;
        }
        assert_eq!(iterations, 2);
    }

    /// Its trigger comes between iterations, so in the one before the first
    /// played here: two after that.
    #[test]
    fn a_wait_goes_on_two_iterations_after_its_trigger() {
        let mut engine = waits(json!({"wait_for_trigger": {"trigger": "state", "entity_id": "switch.a"}}));
        engine.host_mut().set("switch.a", "on");
        let mut iterations = 0;
        while engine.host().begun.is_empty() {
            assert!(block_on(engine.iterate()));
            iterations += 1;
        }
        assert_eq!(iterations, 2);
    }

    #[test]
    fn a_run_stopped_at_a_wait_stops_listening() {
        let mut engine = waits(json!({"wait_for_trigger": {"trigger": "state", "entity_id": "switch.a", "for": 5}, "timeout": 60}));
        poke(&mut engine, "switch.a", "on");
        assert_eq!(engine.due.len(), 2);
        command(&mut engine, "turn_off", 1);
        assert!(engine.due.is_empty() && engine.waits.is_empty());
        at_second(&mut engine, 100);
        assert!(engine.host().begun.is_empty());
    }

    #[test]
    fn reloads_leave_no_removed_automations_behind() {
        let time = |at: &str, id: &str| {
            Automation::parse(&json!({"id": id, "alias": id, "triggers": [{"trigger": "time", "at": at}], "actions": toggle("switch.x")})).unwrap()
        };
        let mut engine = Engine::new(Fake::new(), vec![time("10:00", "a"), time("19:34:20", "b")]);
        for n in 0..50 {
            let context = engine.host().context();
            block_on(engine.reload(vec![time(&format!("10:{n:02}:30"), "a"), time("19:34:20", "b")], context, n));
        }
        // `a` was replaced each time; `b` stayed, and moved as others went.
        assert_eq!(engine.runtimes.len(), 3, "a, the a before it, and b");
        assert_eq!(engine.due.len(), 2);
        at_second(&mut engine, 60);
        let started: Vec<_> = engine.host().fired.iter().filter(|e| e.event_type == "automation_triggered").collect();
        assert_eq!(started.len(), 1);
        assert!(matches!(&started[0].data, EventData::Custom(d) if d["entity_id"] == "automation.b"));
        let context = engine.host().context();
        block_on(engine.reload(Vec::new(), context, 0));
        assert!(engine.runtimes.iter().all(|r| r.gone && r.automation().is_some_and(|a| a.raw.is_null())));
        assert_eq!(engine.registered().len(), 2, "their entity ids are still theirs");
    }

    proptest::proptest! {
        /// However the clock moves on, each time trigger starts its
        /// automation once for every stretch in which its time came, if
        /// the stretch ends on one of its days.
        #[test]
        fn a_time_starts_once_for_each_move_past_it(
            moves in proptest::collection::vec(1u64..200_000, 1..12),
            second in 0u64..86_400,
            days in proptest::sample::subsequence(vec!["mon", "tue", "wed", "thu", "fri", "sat", "sun"], 0..=7),
        ) {
            let at = format!("{:02}:{:02}:{:02}", second / 3600, second / 60 % 60, second % 60);
            let mut engine = timed(json!(at), json!(days.clone()));
            let start = super::tests::at().timestamp() as u64;
            // How many times the time of day has come by second `t`.
            let came = |t: u64| (start + t + 86_400 - second) / 86_400;
            let names = ["thu", "fri", "sat", "sun", "mon", "tue", "wed"]; // 1 January 1970 was a Thursday
            // The second the automation is loaded in counts.
            let (mut now, mut seen, mut expected) = (0, came(0) - u64::from(start % 86_400 == second), 0);
            for by in moves {
                now += by;
                at_second(&mut engine, now);
                let today = names[((start + now) / 86_400 % 7) as usize];
                expected += usize::from(came(now) > seen && days.contains(&today));
                seen = came(now);
                proptest::prop_assert_eq!(engine.host().triggered(), expected);
            }
        }

        /// The frame stack evaluates arbitrary nested `if`, `choose`, and
        /// inline `condition` trees identically to a direct recursive
        /// evaluator, and always leaves no runs behind.
        #[test]
        fn frame_stack_matches_recursive_branching_semantics(
            init in proptest::array::uniform3(proptest::bool::ANY),
            tree in proptest::collection::vec(0u8..128, 1..24),
        ) {
            #[derive(Clone)]
            enum Node {
                Toggle(usize),
                Cond(usize, bool),
                If(usize, bool, Vec<Node>, Option<Vec<Node>>),
                Choose(Vec<(usize, bool, Vec<Node>)>, Option<Vec<Node>>),
            }
            fn build(bytes: &[u8], pos: &mut usize, depth: usize) -> Vec<Node> {
                let mut out = Vec::new();
                while *pos < bytes.len() && out.len() < 4 {
                    let b = bytes[*pos];
                    *pos += 1;
                    let sw = (b % 3) as usize;
                    let want = (b & 4) != 0;
                    match (b >> 3) & 3 {
                        0 => out.push(Node::Toggle(sw)),
                        1 => out.push(Node::Cond(sw, want)),
                        2 if depth < 3 => {
                            let then = build(bytes, pos, depth + 1);
                            let otherwise = ((b & 32) != 0).then(|| build(bytes, pos, depth + 1));
                            out.push(Node::If(sw, want, then, otherwise));
                        }
                        3 if depth < 3 => {
                            let mut choices = Vec::new();
                            let count = 1 + ((b >> 5) & 1) as usize;
                            for c in 0..count {
                                let seq = build(bytes, pos, depth + 1);
                                choices.push(((sw + c) % 3, want ^ (c == 1), seq));
                            }
                            let default = ((b & 64) != 0).then(|| build(bytes, pos, depth + 1));
                            out.push(Node::Choose(choices, default));
                        }
                        _ => out.push(Node::Toggle(sw)),
                    }
                }
                out
            }
            fn to_json(nodes: &[Node]) -> Vec<Value> {
                let names = ["switch.a", "switch.b", "switch.c"];
                let cond = |sw: usize, want: bool| {
                    let st = if want { "on" } else { "off" };
                    if sw == 2 {
                        json!({"condition": "template", "value_template": format!("{{{{ is_state('{}', '{st}') }}}}", names[sw])})
                    } else {
                        json!({"condition": "state", "entity_id": names[sw], "state": st})
                    }
                };
                nodes.iter().map(|n| match n {
                    Node::Toggle(sw) => json!({"action": "switch.toggle", "target": {"entity_id": names[*sw]}}),
                    Node::Cond(sw, want) => cond(*sw, *want),
                    Node::If(sw, want, then, otherwise) => {
                        let mut m = Map::new();
                        m.insert("if".into(), json!([cond(*sw, *want)]));
                        m.insert("then".into(), json!(to_json(then)));
                        if let Some(el) = otherwise {
                            m.insert("else".into(), json!(to_json(el)));
                        }
                        Value::Object(m)
                    }
                    Node::Choose(choices, default) => {
                        let mut m = Map::new();
                        let list: Vec<Value> = choices.iter().map(|(sw, want, seq)| {
                            json!({"conditions": [cond(*sw, *want)], "sequence": to_json(seq)})
                        }).collect();
                        m.insert("choose".into(), Value::Array(list));
                        if let Some(def) = default {
                            m.insert("default".into(), json!(to_json(def)));
                        }
                        Value::Object(m)
                    }
                }).collect()
            }
            fn eval(nodes: &[Node], state: &mut [bool; 3], trace: &mut Vec<&'static str>) {
                let names = ["switch.a", "switch.b", "switch.c"];
                for n in nodes {
                    match n {
                        Node::Toggle(sw) => {
                            state[*sw] = !state[*sw];
                            trace.push(names[*sw]);
                        }
                        Node::Cond(sw, want) => {
                            if state[*sw] != *want {
                                return;
                            }
                        }
                        Node::If(sw, want, then, otherwise) => {
                            if state[*sw] == *want {
                                eval(then, state, trace);
                            } else if let Some(el) = otherwise {
                                eval(el, state, trace);
                            }
                        }
                        Node::Choose(choices, default) => {
                            if let Some((_, _, seq)) = choices.iter().find(|(sw, want, _)| state[*sw] == *want) {
                                eval(seq, state, trace);
                            } else if let Some(def) = default {
                                eval(def, state, trace);
                            }
                        }
                    }
                }
            }

            let mut pos = 0;
            let nodes = build(&tree, &mut pos, 0);
            let mut expected_state = init;
            let mut expected_trace = Vec::new();
            eval(&nodes, &mut expected_state, &mut expected_trace);

            let auto = automation("B", "single", "switch.go", Value::Array(to_json(&nodes)));
            let mut engine = Engine::new(Fake::new(), vec![auto]);
            let names = ["switch.a", "switch.b", "switch.c"];
            for (idx, on) in init.iter().enumerate() {
                engine.host_mut().set(names[idx], if *on { "on" } else { "off" });
            }
            poke(&mut engine, "switch.go", "on");
            block_on(engine.settle());

            proptest::prop_assert_eq!(engine.host().begun.as_slice(), expected_trace.as_slice());
            proptest::prop_assert_eq!(engine.running(), 0);
            for (idx, on) in expected_state.iter().enumerate() {
                let got = engine.host().state_of(names[idx]);
                proptest::prop_assert_eq!(got.as_deref(), Some(if *on { "on" } else { "off" }));
            }
        }

        /// Nested `repeat` (`count` + `for_each`), inline `condition` skipping
        /// one iteration, and `variables:` accumulation match a direct loop
        /// reference and leave no runs behind.
        #[test]
        fn repeat_and_variables_preserve_loop_invariants(
            outer in 0usize..5,
            skip_idx in 1usize..6,
            items in proptest::collection::vec(0usize..3, 0..5),
        ) {
            let names = ["switch.a", "switch.b", "switch.c"];
            let item_names: Vec<&str> = items.iter().map(|&i| names[i]).collect();
            let auto = Automation::parse(&json!({
                "alias": "R",
                "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
                "variables": {"n": outer, "skip": skip_idx, "targets": item_names},
                "actions": [{
                    "repeat": {
                        "count": "{{ n }}",
                        "sequence": [
                            {"condition": "template", "value_template": "{{ repeat.index != skip }}"},
                            {"repeat": {
                                "for_each": "{{ targets }}",
                                "sequence": [
                                    {"action": "switch.toggle", "target": {"entity_id": "{{ repeat.item }}"}}
                                ]
                            }},
                            {"if": "{{ repeat.last }}", "then": [
                                {"action": "switch.toggle", "target": {"entity_id": "switch.a"}}
                            ]}
                        ]
                    }
                }]
            })).unwrap();
            let mut engine = Engine::new(Fake::new(), vec![auto]);
            poke(&mut engine, "switch.go", "on");
            block_on(engine.settle());

            let mut expected = Vec::new();
            for idx in 1..=outer {
                if idx == skip_idx {
                    continue;
                }
                for &i in &items {
                    expected.push(names[i]);
                }
                if idx == outer {
                    expected.push("switch.a");
                }
            }
            proptest::prop_assert_eq!(engine.host().begun.as_slice(), expected.as_slice());
            proptest::prop_assert_eq!(engine.running(), 0);
        }
    }

    #[test]
    fn nested_repeat_and_variable_amplification_are_bounded() {
        // 200 x 200 nested repeat must abort at MAX_REPEAT_ITERATIONS and log `action repeat failed`.
        let nested = Automation::parse(&json!({
            "alias": "Nested",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "variables": {"x": 0},
            "actions": [{
                "repeat": {
                    "count": 200,
                    "sequence": [{
                        "repeat": {
                            "count": 200,
                            "sequence": [{"variables": {"x": "{{ x + 1 }}"}}]
                        }
                    }]
                }
            }]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![nested]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.host().log.iter().any(|m| m.contains("action repeat failed") && m.contains("maximum iterations")));

        // Array-of-templates memory amplification must abort cleanly under MAX_RUN_VARS_BYTES.
        let copies: Vec<Value> = (0..30).map(|_| json!("{{ big }}")).collect();
        let amp = Automation::parse(&json!({
            "alias": "Amp",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "variables": {"big": "{{ 'x' * 200000 }}"},
            "actions": [
                {"variables": {"arr": copies}},
                {"action": "switch.toggle", "target": {"entity_id": "switch.after"}}
            ]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![amp]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.host().begun.is_empty(), "action after memory-capped variables must not run");
        assert!(engine.host().log.iter().any(|m| m.contains("memory limit")));

        // Templates evaluating to Value::Array must also charge their full nested size.
        let nested_copies: Vec<Value> = (0..15).map(|_| json!("{{ [big] }}")).collect();
        let auto_amp = Automation::parse(&json!({
            "alias": "AutoAmp",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "variables": {"big": "{{ 'x' * 200000 }}", "arr": nested_copies},
            "actions": [{"action": "switch.toggle", "target": {"entity_id": "switch.after"}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![auto_amp]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.host().begun.is_empty());
        assert!(engine.host().log.iter().any(|m| m.contains("memory limit")));
    }

    #[test]
    fn trigger_level_variables_do_not_overwrite_trigger() {
        let auto = Automation::parse(&json!({
            "alias": "T",
            "triggers": [{"trigger": "state", "entity_id": "switch.go", "variables": {"trigger": "clobbered"}}],
            "conditions": ["{{ trigger.entity_id == 'switch.go' }}"],
            "actions": [{"action": "switch.toggle", "target": {"entity_id": "switch.ok"}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![auto]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.host().begun, ["switch.ok"]);
    }

    #[test]
    fn recursive_parallel_automation_trigger_hits_call_depth_limit() {
        let rec = Automation::parse(&json!({
            "alias": "Rec",
            "mode": "parallel",
            "max": 200,
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "actions": [{"action": "automation.trigger", "target": {"entity_id": "automation.rec"}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![rec]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
        assert!(engine.host().log.iter().any(|m| m.contains("maximum nested call depth exceeded")));
    }

    #[test]
    fn stopping_caller_cancels_child_and_wakes_queued_sibling() {
        let child = Automation::parse(&json!({
            "alias": "Child",
            "mode": "queued",
            "max": 5,
            "triggers": [{"trigger": "state", "entity_id": "switch.child_go"}],
            "actions": [
                {"delay": 10},
                {"action": "switch.toggle", "target": {"entity_id": "switch.done"}}
            ]
        })).unwrap();
        let caller = Automation::parse(&json!({
            "alias": "Caller",
            "triggers": [{"trigger": "state", "entity_id": "switch.call"}],
            "actions": [
                {"action": "automation.trigger", "target": {"entity_id": "automation.child"}},
                {"action": "switch.toggle", "target": {"entity_id": "switch.after"}}
            ]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![child, caller]);
        // Start caller -> triggers child (run 1, delayed 10s)
        poke(&mut engine, "switch.call", "on");
        block_on(engine.settle());
        // Queue a second independent run on child
        poke(&mut engine, "switch.child_go", "on");
        block_on(engine.settle());
        assert_eq!(engine.runtimes[0].runs.len(), 2);
        // Turn off caller -> cancels child's run 1 and wakes queued run 2
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "turn_off".into(),
            entity_ids: vec!["automation.caller".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        block_on(engine.settle());
        assert_eq!(engine.runtimes[1].runs.len(), 0);
        assert_eq!(engine.runtimes[0].runs.len(), 1);
        assert!(engine.host().begun.is_empty());
        // Advance 10s -> queued run 2 finishes and toggles switch.done (not switch.after)
        engine.host_mut().elapsed += Duration::from_secs(10);
        block_on(engine.settle());
        assert_eq!(engine.host().begun, ["switch.done"]);
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
    }

    #[test]
    fn stopping_callee_unblocks_waiting_caller() {
        let child = Automation::parse(&json!({
            "alias": "Child",
            "triggers": [{"trigger": "state", "entity_id": "switch.never"}],
            "actions": [{"delay": 10}]
        })).unwrap();
        let caller = Automation::parse(&json!({
            "alias": "Caller",
            "triggers": [{"trigger": "state", "entity_id": "switch.call"}],
            "actions": [
                {"action": "automation.trigger", "target": {"entity_id": "automation.child"}},
                {"action": "switch.toggle", "target": {"entity_id": "switch.after"}}
            ]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![child, caller]);
        poke(&mut engine, "switch.call", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 2);
        // Turn off child directly -> unblocks caller so switch.after toggles
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "turn_off".into(),
            entity_ids: vec!["automation.child".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        block_on(engine.settle());
        assert_eq!(engine.host().begun, ["switch.after"]);
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// Random graphs of automations calling automation.* services (including
        /// cycles, self-calls, all modes, delays, and turn_off mid-flight) never
        /// panic and leave zero leaked runs or waiters after settling/stopping.
        #[test]
        fn random_automation_call_graphs_never_leak_or_panic(
            modes in proptest::collection::vec(0usize..4, 3..=4),
            ops in proptest::collection::vec((0usize..4, 0usize..4, 0usize..4, proptest::bool::ANY), 2..=8),
            stop_target in 0usize..4,
        ) {
            let mode_names = ["single", "restart", "queued", "parallel"];
            let n = modes.len();
            let mut action_lists: Vec<Vec<Value>> = vec![Vec::new(); n];
            for (src, svc_idx, dst, flag) in ops {
                let src = src % n;
                let dst = dst % n;
                let target = format!("automation.a{dst}");
                let act = match svc_idx {
                    0 => json!({"action": "automation.turn_off", "target": {"entity_id": target}, "data": {"stop_actions": flag}}),
                    1 => json!({"action": "automation.turn_on", "target": {"entity_id": target}}),
                    2 => json!({"action": "automation.toggle", "target": {"entity_id": target}}),
                    _ => json!({"action": "automation.trigger", "target": {"entity_id": target}, "data": {"skip_condition": flag}}),
                };
                action_lists[src].push(act);
            }
            let autos: Vec<Automation> = (0..n).map(|i| {
                let mut acts = action_lists[i].clone();
                if i % 2 == 1 {
                    acts.push(json!({"delay": 1}));
                }
                Automation::parse(&json!({
                    "alias": format!("A{i}"),
                    "mode": mode_names[modes[i]],
                    "max": 4,
                    "triggers": [{"trigger": "state", "entity_id": format!("switch.go{i}")}],
                    "actions": acts,
                })).unwrap()
            }).collect();

            let mut engine = Engine::new(Fake::new(), autos);
            for i in 0..n {
                poke(&mut engine, &format!("switch.go{i}"), "on");
                for _ in 0..12 {
                    if !block_on(engine.iterate()) {
                        break;
                    }
                }
            }
            // Mid-flight turn_off on one automation
            let ctx = engine.host().context();
            block_on(engine.command(Command {
                domain: "automation".into(),
                service: "turn_off".into(),
                entity_ids: vec![format!("automation.a{}", stop_target % n)],
                data: Map::new(),
                context: ctx,
                reply: 1,
            }));
            engine.host_mut().elapsed += Duration::from_secs(5);
            for _ in 0..64 {
                if !block_on(engine.iterate()) {
                    break;
                }
            }
            // Invariant: rt.runs matches self.runs entries AND stored `current` attribute matches rt.runs.len()
            let total_rt_runs: usize = engine.runtimes.iter().map(|rt| rt.runs.len()).sum();
            proptest::prop_assert_eq!(total_rt_runs, engine.running());
            for rt in &engine.runtimes {
                let stored_cur = engine
                    .host()
                    .states
                    .get(&rt.entity_id)
                    .and_then(|s| s.attributes.get("current").and_then(Value::as_u64))
                    .unwrap_or(0) as usize;
                proptest::prop_assert_eq!(stored_cur, rt.runs.len());
            }

            block_on(engine.stop_all());
            proptest::prop_assert_eq!(engine.running(), 0);
            proptest::prop_assert!(engine.waiters.is_empty());
            for rt in &engine.runtimes {
                proptest::prop_assert!(rt.runs.is_empty());
            }
        }
    }

    #[test]
    fn branching_parallel_trigger_preempts_promptly_and_linear_depth_uses_constant_stack() {
        // Defect 1: linear parallel self-trigger at max=64 on a 2 MiB thread stack must not overflow.
        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let lin = Automation::parse(&json!({
                    "alias": "Lin",
                    "mode": "parallel",
                    "max": 64,
                    "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
                    "actions": [{"action": "automation.trigger", "target": {"entity_id": "automation.lin"}}]
                })).unwrap();
                let mut engine = Engine::new(Fake::new(), vec![lin]);
                poke(&mut engine, "switch.go", "on");
                block_on(engine.settle());
                assert_eq!(engine.running(), 0);
                assert!(engine.waiters.is_empty());
                assert_eq!(engine.host().states.get("automation.lin").unwrap().attributes["current"], json!(0));
            })
            .unwrap();
        handle.join().unwrap();

        // Defect 2: branching parallel self-trigger yields after one iterate() so turn_off preempts immediately.
        let boom = Automation::parse(&json!({
            "alias": "Boom",
            "mode": "parallel",
            "max": 10,
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "actions": [{
                "repeat": {
                    "count": 10,
                    "sequence": [{"action": "automation.trigger", "target": {"entity_id": "automation.boom"}}]
                }
            }]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![boom]);
        poke(&mut engine, "switch.go", "on");
        assert!(block_on(engine.iterate()));
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "turn_off".into(),
            entity_ids: vec!["automation.boom".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
        assert_eq!(engine.host().states.get("automation.boom").unwrap().attributes["current"], json!(0));
    }

    #[test]
    fn restart_self_trigger_and_multi_target_turn_off_keep_current_consistent() {
        // Defect 3a: mode: restart self-trigger hits call_depth and returns to current: 0.
        let self_r = Automation::parse(&json!({
            "alias": "Self R",
            "mode": "restart",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "actions": [{"action": "automation.trigger", "target": {"entity_id": "automation.self_r"}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![self_r]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert_eq!(engine.host().states.get("automation.self_r").unwrap().attributes["current"], json!(0));

        // Defect 3b + 4: child_off (initially off, defined first) running under caller_a, then turn_off([child_off, caller_a]).
        let child_off = Automation::parse(&json!({
            "alias": "Child Off",
            "initial_state": false,
            "triggers": [{"trigger": "state", "entity_id": "switch.never"}],
            "actions": [{"delay": 60}]
        })).unwrap();
        let caller_a = Automation::parse(&json!({
            "alias": "Caller A",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "actions": [{"action": "automation.trigger", "target": {"entity_id": "automation.child_off"}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![child_off, caller_a]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.host().states.get("automation.child_off").unwrap().attributes["current"], json!(1));
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "turn_off".into(),
            entity_ids: vec!["automation.child_off".into(), "automation.caller_a".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert_eq!(engine.host().states.get("automation.child_off").unwrap().attributes["current"], json!(0));
        assert_eq!(engine.host().states.get("automation.caller_a").unwrap().attributes["current"], json!(0));

        // Defect 3b (toggle + queued sibling): child_q (queued, initially off) defined before caller_q.
        let child_q = Automation::parse(&json!({
            "alias": "Child Q",
            "mode": "queued",
            "initial_state": false,
            "triggers": [{"trigger": "state", "entity_id": "switch.never"}],
            "actions": [{"delay": 5}, {"action": "switch.toggle", "target": {"entity_id": "switch.done"}}]
        })).unwrap();
        let caller_q = Automation::parse(&json!({
            "alias": "Caller Q",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "actions": [{"action": "automation.trigger", "target": {"entity_id": "automation.child_q"}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![child_q, caller_q]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        // Queue a second independent run on child_q
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "trigger".into(),
            entity_ids: vec!["automation.child_q".into()],
            data: Map::new(),
            context: ctx,
            reply: 2,
        }));
        block_on(engine.settle());
        assert_eq!(engine.host().states.get("automation.child_q").unwrap().attributes["current"], json!(2));
        // Toggle both caller_q (on->off, stopping run 1 of child_q) and child_q (off->on)
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "toggle".into(),
            entity_ids: vec!["automation.caller_q".into(), "automation.child_q".into()],
            data: Map::new(),
            context: ctx,
            reply: 3,
        }));
        block_on(engine.settle());
        assert_eq!(engine.host().states.get("automation.child_q").unwrap().state, "on");
        assert_eq!(engine.host().states.get("automation.child_q").unwrap().attributes["current"], json!(1));
        // Queued run 2 must wake and finish after 5s
        engine.host_mut().elapsed += Duration::from_secs(5);
        block_on(engine.settle());
        assert_eq!(engine.host().begun, ["switch.done"]);
        assert_eq!(engine.host().states.get("automation.child_q").unwrap().attributes["current"], json!(0));
        assert_eq!(engine.running(), 0);
    }

    #[test]
    fn multi_target_trigger_cancels_siblings_when_first_target_stops_caller() {
        // Defect 5: multi triggers [killer, second]; killer turns off multi -> second is also cancelled.
        let killer = Automation::parse(&json!({
            "alias": "Killer",
            "triggers": [{"trigger": "state", "entity_id": "switch.never"}],
            "actions": [{"action": "automation.turn_off", "target": {"entity_id": "automation.multi"}}]
        })).unwrap();
        let second = Automation::parse(&json!({
            "alias": "Second",
            "triggers": [{"trigger": "state", "entity_id": "switch.never"}],
            "actions": [{"delay": 10}]
        })).unwrap();
        let multi = Automation::parse(&json!({
            "alias": "Multi",
            "triggers": [{"trigger": "state", "entity_id": "switch.go"}],
            "actions": [{"action": "automation.trigger", "target": {"entity_id": ["automation.killer", "automation.second"]}}]
        })).unwrap();
        let mut engine = Engine::new(Fake::new(), vec![killer, second, multi]);
        poke(&mut engine, "switch.go", "on");
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
        assert_eq!(engine.host().states.get("automation.second").unwrap().attributes["current"], json!(0));
    }

    #[test]
    fn scripts_call_wait_cancel_reload_and_bound_recursion() {
        let slow = Script::parse("slow", &json!({
            "alias": "Slow",
            "sequence": [
                {"delay": 10},
                {"action": "switch.turn_on", "target": {"entity_id": "switch.done"}}
            ]
        })).unwrap();
        let outer = Script::parse("outer", &json!({
            "alias": "Outer",
            "sequence": [
                {"action": "script.slow"},
                {"action": "switch.turn_on", "target": {"entity_id": "switch.after"}}
            ]
        })).unwrap();
        let rec = Script::parse("rec", &json!({
            "alias": "Recursive",
            "mode": "parallel",
            "max": 100,
            "sequence": [{"action": "script.rec"}]
        })).unwrap();
        let mut engine = Engine::with_registry_and_scripts(Fake::new(), vec![], vec![slow, outer, rec], vec![]);
        assert_eq!(engine.host().states.get("script.slow").unwrap().state, "off");

        // Direct call to outer waits on slow; turning off outer cancels slow and clears last_action.
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "script".into(),
            service: "turn_on".into(),
            entity_ids: vec!["script.outer".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        block_on(engine.settle());
        assert_eq!(engine.host().states.get("script.outer").unwrap().state, "on");
        assert_eq!(engine.host().states.get("script.slow").unwrap().state, "on");
        assert_eq!(engine.host().states.get("script.slow").unwrap().attributes["last_action"], json!("delay 0:00:10"));

        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "script".into(),
            service: "turn_off".into(),
            entity_ids: vec!["script.outer".into()],
            data: Map::new(),
            context: ctx,
            reply: 2,
        }));
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
        assert_eq!(engine.host().states.get("script.outer").unwrap().state, "off");
        assert_eq!(engine.host().states.get("script.slow").unwrap().state, "off");
        assert!(!engine.host().states.get("script.slow").unwrap().attributes.contains_key("last_action"));

        // Recursive parallel script hits MAX_CALL_DEPTH cleanly without overflowing stack or leaking waiters.
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "script".into(),
            service: "rec".into(),
            entity_ids: vec![],
            data: Map::new(),
            context: ctx,
            reply: 3,
        }));
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert!(engine.waiters.is_empty());
        assert!(engine.host().answers.iter().any(|(r, _)| *r == 3));
        assert!(engine.host().log.iter().any(|m| m.contains("maximum nested call depth")));

        // Reload removes dropped scripts (unavailable, no id) and keeps unchanged ones.
        let keep = Script::parse("slow", &json!({
            "alias": "Slow",
            "sequence": [
                {"delay": 10},
                {"action": "switch.turn_on", "target": {"entity_id": "switch.done"}}
            ]
        })).unwrap();
        block_on(engine.reload_scripts(vec![keep]));
        assert_eq!(engine.script_names(), vec!["slow".to_string()]);
        let dropped = engine.host().states.get("script.outer").unwrap();
        assert_eq!(dropped.state, "unavailable");
        assert_eq!(dropped.attributes["restored"], json!(true));
        assert!(!dropped.attributes.contains_key("id"));
    }

    #[test]
    fn script_queued_and_restart_recursion_and_multitarget_toggle() {
        // Defect #1: direct & mutual queued recursion + restart self-recursion are refused cleanly.
        let qself = Script::parse("qself", &json!({
            "alias": "QSelf",
            "mode": "queued",
            "max": 2,
            "sequence": [{"action": "script.qself"}]
        })).unwrap();
        let qa = Script::parse("qa", &json!({
            "alias": "QA",
            "mode": "queued",
            "max": 2,
            "sequence": [{"action": "script.qb"}]
        })).unwrap();
        let qb = Script::parse("qb", &json!({
            "alias": "QB",
            "mode": "single",
            "sequence": [{"action": "script.qa"}]
        })).unwrap();
        let rself = Script::parse("rself", &json!({
            "alias": "RSelf",
            "mode": "restart",
            "sequence": [{"action": "script.rself"}]
        })).unwrap();
        let inner = Script::parse("inner", &json!({
            "alias": "Inner",
            "sequence": [{"delay": 60}]
        })).unwrap();
        let outer = Script::parse("outer", &json!({
            "alias": "Outer",
            "sequence": [{"action": "script.inner"}]
        })).unwrap();
        let mut engine =
            Engine::with_registry_and_scripts(Fake::new(), vec![], vec![qself, qa, qb, rself, outer, inner], vec![]);

        for (reply, svc) in [(1, "qself"), (2, "qa"), (3, "rself")] {
            let ctx = engine.host().context();
            block_on(engine.command(Command {
                domain: "script".into(),
                service: svc.into(),
                entity_ids: vec![],
                data: Map::new(),
                context: ctx,
                reply,
            }));
            block_on(engine.settle());
            assert_eq!(engine.running(), 0, "{svc} must not deadlock or spin");
            assert!(engine.waiters.is_empty(), "{svc} leaked waiter");
            assert!(engine.host().answers.iter().any(|(r, _)| *r == reply));
        }
        assert!(engine.host().log.iter().filter(|m| m.contains("Disallowed recursion detected")).count() >= 3);

        // Defect #3: toggling [outer, inner] while both running leaves BOTH off.
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "script".into(),
            service: "turn_on".into(),
            entity_ids: vec!["script.outer".into()],
            data: Map::new(),
            context: ctx,
            reply: 4,
        }));
        block_on(engine.settle());
        assert_eq!(engine.host().states.get("script.outer").unwrap().state, "on");
        assert_eq!(engine.host().states.get("script.inner").unwrap().state, "on");

        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "script".into(),
            service: "toggle".into(),
            entity_ids: vec!["script.outer".into(), "script.inner".into()],
            data: Map::new(),
            context: ctx,
            reply: 5,
        }));
        block_on(engine.settle());
        assert_eq!(engine.running(), 0);
        assert_eq!(engine.host().states.get("script.outer").unwrap().state, "off");
        assert_eq!(engine.host().states.get("script.inner").unwrap().state, "off");
    }

    proptest::proptest! {
        /// Any random graph of script calls (`script.<id>`, `turn_on`, `turn_off`,
        /// `toggle`) across all four modes terminates cleanly without panicking,
        /// leaking waiters/runs, or leaving stale `state`/`current`/`last_action`.
        #[test]
        fn random_script_call_graphs_never_leak_or_panic(
            modes in proptest::collection::vec(0usize..4, 2..5),
            edges in proptest::collection::vec((0usize..4, 0usize..4, 0usize..4), 1..10),
            stop_target in 0usize..4,
        ) {
            let mode_names = ["single", "restart", "queued", "parallel"];
            let n = modes.len();
            let mut scripts = Vec::new();
            for (i, &m) in modes.iter().enumerate() {
                let mut seq = Vec::new();
                for &(src, dst, kind) in &edges {
                    if src % n == i {
                        let target = format!("s{}", dst % n);
                        match kind {
                            0 => seq.push(json!({"action": format!("script.{target}")})),
                            1 => seq.push(json!({"action": "script.turn_on", "target": {"entity_id": format!("script.{target}")}})),
                            2 => seq.push(json!({"action": "script.turn_off", "target": {"entity_id": format!("script.{target}")}})),
                            _ => seq.push(json!({"action": "script.toggle", "target": {"entity_id": format!("script.{target}")}})),
                        }
                    }
                }
                seq.push(json!({"delay": 1}));
                let mut obj = Map::new();
                obj.insert("alias".into(), json!(format!("S{i}")));
                obj.insert("mode".into(), json!(mode_names[m]));
                if matches!(mode_names[m], "queued" | "parallel") {
                    obj.insert("max".into(), json!(3));
                }
                obj.insert("sequence".into(), Value::Array(seq));
                scripts.push(Script::parse(&format!("s{i}"), &Value::Object(obj)).unwrap());
            }
            let mut engine = Engine::with_registry_and_scripts(Fake::new(), vec![], scripts, vec![]);
            let ctx = engine.host().context();
            block_on(engine.command(Command {
                domain: "script".into(),
                service: "turn_on".into(),
                entity_ids: vec!["script.s0".into()],
                data: Map::new(),
                context: ctx,
                reply: 1,
            }));
            for _ in 0..4 {
                if !block_on(engine.iterate()) {
                    break;
                }
            }
            let ctx = engine.host().context();
            block_on(engine.command(Command {
                domain: "script".into(),
                service: "turn_off".into(),
                entity_ids: vec![format!("script.s{}", stop_target % n)],
                data: Map::new(),
                context: ctx,
                reply: 2,
            }));
            for _ in 0..5 {
                engine.host_mut().elapsed += Duration::from_secs(2);
                block_on(engine.settle());
            }
            // Mid-flight invariants hold even when a queued script deadlocks waiting on itself.
            let total_rt_runs: usize = engine.runtimes.iter().map(|rt| rt.runs.len()).sum();
            proptest::prop_assert_eq!(total_rt_runs, engine.running());
            for (i, rt) in engine.runtimes.iter().enumerate() {
                let st = engine.host().states.get(&format!("script.s{i}")).unwrap();
                let expected_state = if rt.runs.is_empty() { "off" } else { "on" };
                proptest::prop_assert_eq!(st.state.as_str(), expected_state);
                proptest::prop_assert_eq!(&st.attributes["current"], &json!(rt.runs.len()));
                if rt.runs.is_empty() {
                    proptest::prop_assert!(!st.attributes.contains_key("last_action"));
                }
            }
            // Turning off all scripts breaks any queued self-wait deadlocks cleanly.
            let ctx = engine.host().context();
            block_on(engine.command(Command {
                domain: "script".into(),
                service: "turn_off".into(),
                entity_ids: vec!["all".into()],
                data: Map::new(),
                context: ctx,
                reply: 3,
            }));
            block_on(engine.settle());
            proptest::prop_assert_eq!(engine.running(), 0);
            proptest::prop_assert!(engine.waiters.is_empty());
            for i in 0..n {
                let st = engine.host().states.get(&format!("script.s{i}")).unwrap();
                proptest::prop_assert_eq!(st.state.as_str(), "off");
                proptest::prop_assert_eq!(&st.attributes["current"], &json!(0));
                proptest::prop_assert!(!st.attributes.contains_key("last_action"));
            }
        }
    }

    #[test]
    fn numeric_state_rearms_on_enable_and_works_in_wait_for_trigger() {
        let auto = Automation::parse(&json!({
            "alias": "Num Watch",
            "triggers": [{
                "trigger": "numeric_state",
                "entity_id": "sensor.t",
                "above": 20
            }],
            "actions": [
                {"action": "switch.turn_on", "target": {"entity_id": "switch.a"}},
                {"wait_for_trigger": [{"trigger": "numeric_state", "entity_id": "sensor.t", "below": 10}]},
                {"action": "switch.turn_off", "target": {"entity_id": "switch.a"}}
            ]
        }))
        .unwrap();
        let mut fake = Fake::new();
        fake.write("sensor.t", "15", Map::new(), fake.context());
        let mut engine = Engine::new(fake, vec![auto]);
        block_on(engine.settle());
        assert!(engine.host().begun.is_empty());

        // Cross above 20 -> fires turn_on and enters wait_for_trigger (armed since 25 is not < 10).
        let ctx = engine.host().context();
        engine.host_mut().write("sensor.t", "25", Map::new(), ctx);
        block_on(engine.settle());
        assert_eq!(engine.host().begun.len(), 1);
        assert_eq!(engine.running(), 1);

        // Drop to 5 -> satisfies wait_for_trigger numeric_state below 10 -> finishes with turn_off.
        let ctx = engine.host().context();
        engine.host_mut().write("sensor.t", "5", Map::new(), ctx);
        block_on(engine.settle());
        assert_eq!(engine.host().begun.len(), 2);
        assert_eq!(engine.running(), 0);

        // Disable and re-enable while sensor.t is 5 (outside >20): re-arms and fires on 25.
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "turn_off".into(),
            entity_ids: vec!["automation.num_watch".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "automation".into(),
            service: "turn_on".into(),
            entity_ids: vec!["automation.num_watch".into()],
            data: Map::new(),
            context: ctx,
            reply: 2,
        }));
        let ctx = engine.host().context();
        engine.host_mut().write("sensor.t", "25", Map::new(), ctx);
        block_on(engine.settle());
        assert_eq!(engine.host().begun.len(), 3);
    }

    #[test]
    fn script_action_alias_sets_last_action() {
        let script = Script::parse(
            "aliased",
            &json!({
                "alias": "Aliased",
                "sequence": [
                    {"alias": "Pause briefly", "delay": 5}
                ]
            }),
        )
        .unwrap();
        let mut engine = Engine::with_registry_and_scripts(Fake::new(), vec![], vec![script], vec![]);
        let ctx = engine.host().context();
        block_on(engine.command(Command {
            domain: "script".into(),
            service: "turn_on".into(),
            entity_ids: vec!["script.aliased".into()],
            data: Map::new(),
            context: ctx,
            reply: 1,
        }));
        let st = engine.host().states.get("script.aliased").unwrap();
        assert_eq!(st.state, "on");
        assert_eq!(st.attributes.get("last_action"), Some(&json!("Pause briefly")));
    }
}

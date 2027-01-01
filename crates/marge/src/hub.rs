//! Shared runtime state: the state machine plus the bus that carries its events.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use std::time::Duration;
use std::sync::atomic::Ordering;

use chrono::{DateTime, Utc};
use marge_core::clock::{Clock, ContextIds};
use marge_core::{Context, Event, SetError, SetOutcome, State, StateMachine};
use marge_core::zone::Zone;
use serde_json::{Map, Value};
use tokio::sync::{broadcast, mpsc};

use crate::storage::{Restore, Storage};
use crate::{automation, mqtt};

/// What a write did to the state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Created,
    Updated,
    Unchanged,
}

pub struct Hub {
    pub token: String,
    /// Stands in for the authenticated user until Marge has real accounts.
    pub user_id: String,
    states: Mutex<StateMachine>,
    bus: broadcast::Sender<Arc<Event>>,
    /// Mailbox of the MQTT task, once MQTT is configured.
    pub mqtt: OnceLock<mpsc::Sender<mqtt::Msg>>,
    /// Mailbox of the automation task.
    pub automation: OnceLock<mpsc::Sender<automation::Msg>>,
    /// Every event, for the automation task. Unlike the bus it never drops
    /// an event when its reader falls behind: past [`EVENT_FEED_LIMIT`]
    /// unread events Marge stops instead.
    automation_events: OnceLock<mpsc::Sender<Arc<Event>>>,
    /// Where Marge keeps what it remembers between runs; None keeps nothing.
    pub storage: Option<Arc<Storage>>,
    /// The states entities take back after a restart.
    pub restore: Restore,
    /// Where time comes from.
    clock: Arc<dyn Clock>,
    /// Where context ids, and the other ids the oracle makes at random,
    /// come from.
    ids: ContextIds,
    /// Set once Marge has begun a clean stop, during which core tasks end
    /// on purpose.
    pub stopping: std::sync::atomic::AtomicBool,
    /// The entity registry as it last stood, prepared and not yet written:
    /// what a stop that cannot wait for the MQTT task writes.
    pub unsaved_registry: Mutex<Option<crate::storage::Prepared>>,
    /// Raised once when the automation feed overflows. Events are fired
    /// under the state lock, where nothing can be saved, so the task that
    /// waits on this saves and exits.
    pub overrun: tokio::sync::Notify,
    overran: std::sync::atomic::AtomicBool,
    /// Raised when the harness's test clock has moved forward: the
    /// automation task sleeps by real time, and timers may be due.
    pub clock_moved: tokio::sync::Notify,
    /// The home's time zone (`MARGE_TIME_ZONE`).
    pub time_zone: Zone,
    /// Currently loaded script object ids (without `script.` prefix), updated on
    /// startup and `script.reload` so service checks know which `script.<id>` exist.
    scripts: std::sync::RwLock<std::collections::HashSet<String>>,
    /// Active scenes and id-bearing scene registry.
    pub scenes: Mutex<crate::scene::SceneStore>,
    /// Active YAML input helpers (`input_boolean`, `input_text`, `input_number`, `input_select`, `input_datetime`).
    pub helpers: Mutex<crate::helper::HelperStore>,
}

/// The real clock: wall time from the system, and a monotonic reading from
/// when Marge started. Both carry an offset that only moves forward, and
/// only when the harness's test clock is on (`MARGE_TEST_CLOCK`).
pub struct SystemClock {
    start: std::time::Instant,
    offset_ns: std::sync::atomic::AtomicU64,
}

impl SystemClock {
    pub fn new() -> Self {
        SystemClock { start: std::time::Instant::now(), offset_ns: 0.into() }
    }

    /// Move both clocks forward by `by`.
    pub fn advance(&self, by: Duration) {
        let ns = u64::try_from(by.as_nanos()).unwrap_or(u64::MAX);
        let _ = self.offset_ns.try_update(Ordering::SeqCst, Ordering::SeqCst, |o| Some(o.saturating_add(ns)));
    }

    pub fn offset(&self) -> Duration {
        Duration::from_nanos(self.offset_ns.load(Ordering::SeqCst))
    }
}

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now() + self.offset()
    }

    fn monotonic(&self) -> Duration {
        self.start.elapsed() + self.offset()
    }
}

/// A seed for the id stream from the operating system's random source,
/// which std's hash keys are drawn from.
pub fn random_seed() -> u64 {
    use std::hash::BuildHasher;
    std::collections::hash_map::RandomState::new().hash_one(0u64)
}

/// Capacity of each task's mailbox. A sender waits while it is full.
pub const MAILBOX: usize = 1024;

/// Unread events the automation feed holds before Marge gives up. Events
/// are fired under the state lock, where nothing can wait, and dropping one
/// would leave automations acting on a wrong picture.
pub const EVENT_FEED_LIMIT: usize = 1 << 16;

/// Compare a presented token with the configured one in time that does not
/// depend on where they differ.
pub fn token_matches(given: &str, expected: &str) -> bool {
    let (g, e) = (given.as_bytes(), expected.as_bytes());
    let mut diff = u8::from(g.len() != e.len());
    for (i, b) in g.iter().enumerate() {
        diff |= b ^ e.get(i).copied().unwrap_or(!b);
    }
    std::hint::black_box(diff) == 0 && !e.is_empty()
}

/// What automations' templates read.
impl marge_core::template::home::Home for Hub {
    fn state(&self, entity_id: &str) -> Option<Arc<State>> {
        self.get(entity_id)
    }

    fn now(&self) -> DateTime<Utc> {
        Hub::now(self)
    }

    fn zone(&self) -> Zone {
        self.time_zone.clone()
    }
}

impl Hub {
    #[cfg(test)]
    pub fn new(token: String) -> Self {
        Hub::with(token, None, Restore::default(), Arc::new(SystemClock::new()), ContextIds::new(random_seed()), Zone::utc())
    }

    pub fn with(
        token: String,
        storage: Option<Arc<Storage>>,
        restore: Restore,
        clock: Arc<dyn Clock>,
        ids: ContextIds,
        time_zone: Zone,
    ) -> Self {
        Hub {
            time_zone,
            restore,
            storage,
            token,
            user_id: ids.id(clock.now()).to_lowercase(),
            clock,
            ids,
            stopping: Default::default(),
            unsaved_registry: Mutex::new(None),
            overrun: tokio::sync::Notify::new(),
            overran: Default::default(),
            clock_moved: Default::default(),
            states: Mutex::new(StateMachine::default()),
            bus: broadcast::channel(4096).0,
            mqtt: OnceLock::new(),
            automation: OnceLock::new(),
            automation_events: OnceLock::new(),
            scripts: std::sync::RwLock::new(std::collections::HashSet::new()),
            scenes: Mutex::new(crate::scene::SceneStore::default()),
            helpers: Mutex::new(crate::helper::HelperStore::default()),
        }
    }

    pub fn token_ok(&self, given: &str) -> bool {
        token_matches(given, &self.token)
    }

    /// The state machine. A panic while it was held may have left it half
    /// written, so then Marge stops rather than serve it.
    fn machine(&self) -> MutexGuard<'_, StateMachine> {
        self.states.lock().unwrap_or_else(|_| {
            tracing::error!("a task panicked while writing state; exiting");
            std::process::exit(1)
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.bus.subscribe()
    }

    /// The lossless event feed, for the one reader that must see every
    /// event. Returns None once it has been taken.
    pub fn take_event_feed(&self) -> Option<mpsc::Receiver<Arc<Event>>> {
        let (tx, rx) = mpsc::channel(EVENT_FEED_LIMIT);
        self.automation_events.set(tx).ok().map(|_| rx)
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    /// Time since an arbitrary start, for how long ago something happened.
    pub fn monotonic(&self) -> Duration {
        self.clock.monotonic()
    }

    /// A new context with no parent.
    pub fn context(&self, user_id: Option<String>) -> Context {
        self.ids.context(self.now(), user_id)
    }

    /// 128 bits from the id stream, for ids the oracle makes at random.
    pub fn random(&self) -> u128 {
        self.ids.random()
    }

    pub fn user_context(&self) -> Context {
        self.context(Some(self.user_id.clone()))
    }

    pub fn fire(&self, event: Event) {
        let event = Arc::new(event);
        if let Some(feed) = self.automation_events.get()
            && let Err(mpsc::error::TrySendError::Full(_)) = feed.try_send(event.clone())
            && !self.overran.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            tracing::error!(behind = EVENT_FEED_LIMIT, "automations are too far behind; saving and exiting");
            self.overrun.notify_one();
        }
        let _ = self.bus.send(event);
    }

    pub fn get(&self, entity_id: &str) -> Option<Arc<State>> {
        self.machine().get(entity_id)
    }

    pub fn all(&self) -> Vec<Arc<State>> {
        self.machine().all()
    }

    /// Events are published while the state lock is held, so bus order always
    /// equals mutation order.
    pub fn set(
        &self,
        entity_id: &str,
        state: &str,
        attributes: Map<String, Value>,
        context: Context,
    ) -> Result<(Arc<State>, Change), SetError> {
        self.set_forced(entity_id, state, attributes, context, false)
    }

    /// Write an entity's state, optionally forcing `state_changed` even when
    /// the state and attributes have not changed.
    pub fn set_forced(
        &self,
        entity_id: &str,
        state: &str,
        attributes: Map<String, Value>,
        context: Context,
        force_update: bool,
    ) -> Result<(Arc<State>, Change), SetError> {
        let mut sm = self.machine();
        let outcome = sm.set_with_force(entity_id, state, attributes, context, self.now(), force_update)?;
        let change = match &outcome {
            SetOutcome::Created(..) => Change::Created,
            SetOutcome::Updated(..) => Change::Updated,
            SetOutcome::Unchanged(..) => Change::Unchanged,
        };
        let stored = outcome.state().clone();
        if let Some(e) = outcome.into_event() {
            self.fire(e);
        }
        Ok((stored, change))
    }

    pub fn remove(&self, entity_id: &str, context: Context) -> bool {
        let mut sm = self.machine();
        match sm.remove(entity_id, context, self.now()) {
            Some(e) => {
                self.fire(e);
                true
            }
            None => false,
        }
    }

    pub fn has_script(&self, name: &str) -> bool {
        self.scripts.read().unwrap_or_else(|e| e.into_inner()).contains(name)
    }

    pub fn set_scripts(&self, names: Vec<String>) {
        let mut guard = self.scripts.write().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.extend(names);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marge_core::EventData;
    use marge_core::clock::ManualClock;

    #[test]
    fn the_system_clock_moves_forward_when_advanced() {
        let clock = SystemClock::new();
        let (now, mono) = (clock.now(), clock.monotonic());
        clock.advance(Duration::from_secs(30));
        assert!(clock.now() - now >= chrono::Duration::seconds(30));
        assert!(clock.monotonic() - mono >= Duration::from_secs(30));
        assert_eq!(clock.offset(), Duration::from_secs(30));
    }

    /// Given the same clock and seed, a hub writes the same states, ids and
    /// timestamps: nothing it does reads the time or a random source itself.
    #[test]
    fn the_same_clock_and_seed_give_the_same_run() {
        let start = DateTime::from_timestamp_millis(1_766_000_000_000).unwrap();
        let run = || {
            let clock = Arc::new(ManualClock::new(start));
            let hub = Hub::with("t".into(), None, Restore::default(), clock.clone(), ContextIds::new(7), Zone::utc());
            let mut states = Vec::new();
            for i in 0..5 {
                clock.advance(Duration::from_millis(250));
                let (s, _) = hub.set("sensor.a", &i.to_string(), Map::new(), hub.context(None)).unwrap();
                states.push((*s).clone());
            }
            (hub.user_id.clone(), hub.random(), states)
        };
        let (a, b) = (run(), run());
        assert_eq!(a, b);
        assert_eq!(a.2[1].last_changed, start + chrono::Duration::milliseconds(500));
        assert_ne!(a.2[0].context.id, a.2[1].context.id);
    }

    /// The automation feed keeps every event, in order, however far its
    /// reader falls behind; the bus, past its capacity, does not.
    #[tokio::test]
    async fn the_automation_feed_never_drops_an_event() {
        let hub = Hub::new("t".into());
        let mut feed = hub.take_event_feed().unwrap();
        assert!(hub.take_event_feed().is_none(), "there is one feed");
        let mut bus = hub.subscribe();
        let n = EVENT_FEED_LIMIT;
        for i in 0..n {
            hub.fire(Event {
                event_type: format!("e{i}"),
                data: EventData::Custom(serde_json::json!({})),
                origin: "LOCAL",
                time_fired: hub.now(),
                context: hub.context(None),
            });
        }
        for i in 0..n {
            assert_eq!(feed.recv().await.unwrap().event_type, format!("e{i}"));
        }
        assert!(matches!(bus.recv().await, Err(broadcast::error::RecvError::Lagged(_))));
    }

    /// One event past the limit raises `overrun` once, and the process does
    /// not exit under the state lock.
    #[tokio::test]
    async fn an_overflowing_feed_raises_overrun_once() {
        let hub = Hub::new("t".into());
        let _feed = hub.take_event_feed().unwrap();
        let fire = |i: usize| hub.fire(Event {
            event_type: format!("e{i}"),
            data: EventData::Custom(serde_json::json!({})),
            origin: "LOCAL",
            time_fired: hub.now(),
            context: hub.context(None),
        });
        for i in 0..EVENT_FEED_LIMIT + 3 {
            fire(i);
        }
        tokio::time::timeout(std::time::Duration::from_secs(1), hub.overrun.notified()).await.expect("raised");
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), hub.overrun.notified()).await.is_err(), "once");
    }

    #[test]
    fn tokens_match_only_exactly() {
        assert!(token_matches("secret", "secret"));
        for given in ["", "secre", "secret!", "Secret", "secreu", "\u{0}ecret"] {
            assert!(!token_matches(given, "secret"), "{given:?}");
        }
        assert!(!token_matches("", ""), "an empty token never matches");
    }
}

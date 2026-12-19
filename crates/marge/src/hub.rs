//! Shared runtime state: the state machine plus the bus that carries its events.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use chrono::Utc;
use marge_core::{Context, Event, SetError, SetOutcome, State, StateMachine};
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
    pub automation: OnceLock<mpsc::Sender<automation::Cmd>>,
    /// Every event, for the automation task. Unlike the bus it never drops
    /// an event when its reader falls behind: past [`EVENT_FEED_LIMIT`]
    /// unread events Marge stops instead.
    automation_events: OnceLock<mpsc::Sender<Arc<Event>>>,
    /// Where Marge keeps what it remembers between runs; None keeps nothing.
    pub storage: Option<Arc<Storage>>,
    /// The states entities take back after a restart.
    pub restore: Restore,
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

impl Hub {
    #[cfg(test)]
    pub fn new(token: String) -> Self {
        Hub::with_storage(token, None)
    }

    pub fn with_storage(token: String, storage: Option<Arc<Storage>>) -> Self {
        Hub {
            restore: Restore::new(storage.clone()),
            storage,
            token,
            user_id: Context::new(None).id.to_lowercase(),
            states: Mutex::new(StateMachine::default()),
            bus: broadcast::channel(4096).0,
            mqtt: OnceLock::new(),
            automation: OnceLock::new(),
            automation_events: OnceLock::new(),
        }
    }

    pub fn token_ok(&self, given: &str) -> bool {
        token_matches(given, &self.token)
    }

    /// The state machine. A panic while it was held may have left it half
    /// written, so then Marge stops rather than serve it.
    fn machine(&self) -> MutexGuard<'_, StateMachine> {
        self.states.lock().unwrap_or_else(|_| {
            eprintln!("marge: a task panicked while writing state; exiting");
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

    pub fn user_context(&self) -> Context {
        Context::new(Some(self.user_id.clone()))
    }

    pub fn fire(&self, event: Event) {
        let event = Arc::new(event);
        if let Some(feed) = self.automation_events.get()
            && let Err(mpsc::error::TrySendError::Full(_)) = feed.try_send(event.clone())
        {
            eprintln!("marge: automations are {EVENT_FEED_LIMIT} events behind; exiting");
            std::process::exit(1);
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
        let mut sm = self.machine();
        let outcome = sm.set(entity_id, state, attributes, context, Utc::now())?;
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
        match sm.remove(entity_id, context, Utc::now()) {
            Some(e) => {
                self.fire(e);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marge_core::EventData;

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
                time_fired: Utc::now(),
                context: Context::new(None),
            });
        }
        for i in 0..n {
            assert_eq!(feed.recv().await.unwrap().event_type, format!("e{i}"));
        }
        assert!(matches!(bus.recv().await, Err(broadcast::error::RecvError::Lagged(_))));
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

//! Shared runtime state: the state machine plus the bus that carries its events.

use std::sync::{Arc, Mutex, OnceLock};

use chrono::Utc;
use marge_core::{Context, Event, SetError, SetOutcome, State, StateMachine};
use serde_json::{Map, Value};
use tokio::sync::{broadcast, mpsc};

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
    pub mqtt: OnceLock<mpsc::UnboundedSender<mqtt::Msg>>,
    /// Mailbox of the automation task.
    pub automation: OnceLock<mpsc::UnboundedSender<automation::Cmd>>,
    /// Every event, for the automation task. Unlike the bus it never drops
    /// an event when its reader falls behind.
    automation_events: OnceLock<mpsc::UnboundedSender<Arc<Event>>>,
}

impl Hub {
    pub fn new(token: String) -> Self {
        Hub {
            token,
            user_id: Context::new(None).id.to_lowercase(),
            states: Mutex::new(StateMachine::default()),
            bus: broadcast::channel(4096).0,
            mqtt: OnceLock::new(),
            automation: OnceLock::new(),
            automation_events: OnceLock::new(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.bus.subscribe()
    }

    /// The lossless event feed, for the one reader that must see every
    /// event. Returns None once it has been taken.
    pub fn take_event_feed(&self) -> Option<mpsc::UnboundedReceiver<Arc<Event>>> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.automation_events.set(tx).ok().map(|_| rx)
    }

    pub fn user_context(&self) -> Context {
        Context::new(Some(self.user_id.clone()))
    }

    pub fn fire(&self, event: Event) {
        let event = Arc::new(event);
        if let Some(feed) = self.automation_events.get() {
            let _ = feed.send(event.clone());
        }
        let _ = self.bus.send(event);
    }

    pub fn get(&self, entity_id: &str) -> Option<Arc<State>> {
        self.states.lock().unwrap().get(entity_id)
    }

    pub fn all(&self) -> Vec<Arc<State>> {
        self.states.lock().unwrap().all()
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
        let mut sm = self.states.lock().unwrap();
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
        let mut sm = self.states.lock().unwrap();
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
        let n = 10_000;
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
}

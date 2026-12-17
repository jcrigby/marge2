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
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.bus.subscribe()
    }

    pub fn user_context(&self) -> Context {
        Context::new(Some(self.user_id.clone()))
    }

    pub fn fire(&self, event: Event) {
        let _ = self.bus.send(Arc::new(event));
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

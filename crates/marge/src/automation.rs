//! Runs automations: watches the bus, checks conditions, calls services.

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marge_core::automation::Automation;
use marge_core::{Context, Event, EventData, State, format_ts, valid_entity_id};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Change, Hub};
use crate::services;

/// A call to one of the `automation.*` services.
pub struct Cmd {
    pub service: String,
    pub entity_ids: Vec<String>,
    pub data: Map<String, Value>,
    pub context: Context,
    /// Receives the states the call changed.
    pub reply: oneshot::Sender<Result<Vec<Arc<State>>, crate::services::ServiceError>>,
}

struct Runtime {
    entity_id: String,
    automation: Automation,
    enabled: bool,
    last_triggered: Option<DateTime<Utc>>,
    /// Runs in progress.
    current: u32,
}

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
    let mut bus = hub.take_event_feed().expect("the automation task is started once");
    let (tx, mut rx) = mpsc::channel::<Cmd>(crate::hub::MAILBOX);
    let _ = hub.automation.set(tx);
    let mut engine = Engine { hub, runtimes: Vec::new() };
    for automation in automations {
        let base = format!("automation.{}", marge_core::mqtt::slugify(&automation.alias));
        if !valid_entity_id(&base) {
            eprintln!("automation `{}`: alias yields no entity id; not loaded", automation.alias);
            continue;
        }
        let taken = |c: &str| engine.runtimes.iter().any(|r| r.entity_id == c);
        let entity_id =
            if taken(&base) { (2..).map(|n| format!("{base}_{n}")).find(|c| !taken(c)).unwrap() } else { base };
        engine.runtimes.push(Runtime { entity_id, automation, enabled: true, last_triggered: None, current: 0 });
        engine.write_state(engine.runtimes.len() - 1, Context::new(None));
    }
    tokio::spawn(async move {
        loop {
            tokio::select! {
                event = bus.recv() => match event {
                    Some(event) => engine.on_event(&event).await,
                    None => return,
                },
                Some(cmd) = rx.recv() => {
                    let changed = engine.on_service(&cmd).await;
                    let _ = cmd.reply.send(Ok(changed));
                }
            }
        }
    })
}

struct Engine {
    hub: Arc<Hub>,
    runtimes: Vec<Runtime>,
}

impl Engine {
    async fn on_event(&mut self, event: &Event) {
        // Cheap exit for the common case: our own bookkeeping and events nothing listens for.
        if matches!(&event.data, EventData::StateChanged { entity_id, .. } if entity_id.starts_with("automation.")) {
            return;
        }
        for i in 0..self.runtimes.len() {
            let rt = &self.runtimes[i];
            if !rt.enabled {
                continue;
            }
            let Some(source) = rt.automation.triggered_by(event) else { continue };
            if !self.conditions_hold(i) {
                continue;
            }
            // Runs are awaited one after another. That is safe only while
            // no action waits; one that can must run as its own task.
            self.run(i, Some(source), &event.context).await;
        }
    }

    fn conditions_hold(&self, i: usize) -> bool {
        let hub = &self.hub;
        self.runtimes[i].automation.conditions_hold(&|entity_id| hub.get(entity_id).map(|s| s.state.clone()))
    }

    /// One run: announce it, mark it in progress, perform the actions, mark it finished.
    async fn run(&mut self, i: usize, source: Option<String>, cause: &Context) {
        let context = Context { parent_id: Some(cause.id.clone()), ..Context::new(None) };
        let now = Utc::now();
        let rt = &mut self.runtimes[i];
        let mut data = Map::new();
        data.insert("name".into(), json!(rt.automation.alias));
        data.insert("entity_id".into(), json!(rt.entity_id));
        if let Some(source) = source {
            data.insert("source".into(), json!(source));
        }
        if let Some(id) = &rt.automation.id {
            data.insert("item_id".into(), json!(id));
        }
        data.insert("run_id".into(), json!(format!("{:032x}", ulid::Ulid::new().0)));
        self.hub.fire(Event {
            event_type: "automation_triggered".into(),
            data: EventData::Custom(Value::Object(data)),
            origin: "LOCAL",
            time_fired: now,
            context: context.clone(),
        });
        rt.last_triggered = Some(now);
        rt.current += 1;
        let actions = rt.automation.actions.clone();
        self.write_state(i, context.clone());
        for action in actions {
            // `load` refused automation services, which would re-enter this task.
            let _ = services::call(&self.hub, &action.domain, &action.service, action.data, context.clone()).await;
        }
        self.runtimes[i].current -= 1;
        self.write_state(i, context);
    }

    async fn on_service(&mut self, cmd: &Cmd) -> Vec<Arc<State>> {
        let all = cmd.entity_ids.iter().any(|e| e == "all");
        let mut changed = Vec::new();
        for i in 0..self.runtimes.len() {
            if !(all || cmd.entity_ids.contains(&self.runtimes[i].entity_id)) {
                continue;
            }
            let enabled = self.runtimes[i].enabled;
            let enable = match cmd.service.as_str() {
                "trigger" => {
                    // A manual trigger runs even when the automation is off,
                    // and skips the conditions unless told otherwise.
                    let skip = cmd.data.get("skip_condition").and_then(Value::as_bool).unwrap_or(true);
                    if skip || self.conditions_hold(i) {
                        self.run(i, None, &cmd.context).await;
                    }
                    continue;
                }
                "turn_on" => true,
                "turn_off" => false,
                "toggle" => !enabled,
                _ => continue,
            };
            self.runtimes[i].enabled = enable;
            if let Some(state) = self.write_state(i, cmd.context.clone()) {
                changed.push(state);
            }
        }
        changed
    }

    /// Returns the stored state if this write changed it.
    fn write_state(&self, i: usize, context: Context) -> Option<Arc<State>> {
        let rt = &self.runtimes[i];
        let mut attrs = Map::new();
        if let Some(id) = &rt.automation.id {
            attrs.insert("id".into(), json!(id));
        }
        attrs.insert("last_triggered".into(), json!(rt.last_triggered.as_ref().map(format_ts)));
        attrs.insert("mode".into(), json!(rt.automation.mode));
        attrs.insert("current".into(), json!(rt.current));
        attrs.insert("friendly_name".into(), json!(rt.automation.alias));
        match self.hub.set(&rt.entity_id, if rt.enabled { "on" } else { "off" }, attrs, context) {
            Ok((state, Change::Created | Change::Updated)) => Some(state),
            _ => None,
        }
    }
}

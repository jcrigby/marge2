//! MQTT client and discovery. Marge connects to a broker as a client.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use marge_core::mqtt::{Config, Kind, MqttEntity, is_wildcard, parse_config_topic, topic_matches};
use marge_core::template::Templates;
use marge_core::{Context, State, valid_entity_id};
use serde_json::{Map, Value};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Change, Hub};

const DISCOVERY_PREFIX: &str = "homeassistant";
const DISCOVERY_FILTERS: [&str; 2] = ["homeassistant/+/+/config", "homeassistant/+/+/+/config"];
const BIRTH_TOPIC: &str = "homeassistant/status";

/// A state write that follows a service call this soon is attributed to it.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

pub enum Msg {
    Connected,
    Publish { topic: String, payload: Vec<u8> },
    Service {
        domain: String,
        service: String,
        entity_ids: Vec<String>,
        data: Map<String, Value>,
        context: Context,
        /// Receives the states the call changed.
        reply: oneshot::Sender<Vec<Arc<State>>>,
    },
}

pub fn spawn(hub: Arc<Hub>, host: String, port: u16) {
    let mut opts = MqttOptions::new("marge", host, port);
    opts.set_keep_alive(Duration::from_secs(60));
    opts.set_max_packet_size(1 << 20, 1 << 20);
    let (client, mut eventloop) = AsyncClient::new(opts, 1024);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let _ = hub.mqtt.set(tx.clone());

    // The network task only moves packets. All handling happens in one
    // second task, in arrival order, so it can await client calls without
    // stalling the connection.
    tokio::spawn(async move {
        loop {
            match eventloop.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    let _ = tx.send(Msg::Connected);
                }
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    let _ = tx.send(Msg::Publish { topic: p.topic, payload: p.payload.to_vec() });
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!("mqtt: {e}; reconnecting");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    });

    tokio::spawn(async move {
        let mut platform = Platform { hub, client, templates: Templates::default(), slots: HashMap::new(),
                                      exact: HashMap::new(), wild: HashMap::new() };
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Connected => platform.on_connected().await,
                Msg::Publish { topic, payload } => platform.on_publish(&topic, &payload).await,
                Msg::Service { domain, service, entity_ids, data, context, reply } => {
                    let changed = platform.on_service(&domain, &service, &entity_ids, &data, context).await;
                    let _ = reply.send(changed);
                }
            }
        }
    });
}

struct Slot {
    entity_id: String,
    entity: MqttEntity,
    /// The last service call aimed at this entity, and when.
    context: Option<(Context, Instant)>,
}

struct Platform {
    hub: Arc<Hub>,
    client: AsyncClient,
    templates: Templates,
    /// Discovered entities by discovery id.
    slots: HashMap<String, Slot>,
    /// Subscribed topic -> discovery ids listening on it. A topic is
    /// subscribed on the broker while its list is non-empty.
    exact: HashMap<String, Vec<String>>,
    wild: HashMap<String, Vec<String>>,
}

impl Platform {
    async fn on_connected(&mut self) {
        for f in DISCOVERY_FILTERS {
            let _ = self.client.subscribe(f, QoS::AtMostOnce).await;
        }
        for topic in self.exact.keys().chain(self.wild.keys()) {
            let _ = self.client.subscribe(topic.as_str(), QoS::AtMostOnce).await;
        }
        let _ = self.client.publish(BIRTH_TOPIC, QoS::AtMostOnce, false, "online").await;
    }

    async fn on_publish(&mut self, topic: &str, payload: &[u8]) {
        if let Some(key) = parse_config_topic(DISCOVERY_PREFIX, topic) {
            if let Some(kind) = Kind::from_component(&key.component) {
                self.on_discovery(&key.id(), kind, payload).await;
            }
            return;
        }
        let mut listeners: Vec<String> = self.exact.get(topic).cloned().unwrap_or_default();
        for (filter, ids) in &self.wild {
            if topic_matches(filter, topic) {
                listeners.extend(ids.iter().cloned());
            }
        }
        if listeners.is_empty() {
            return;
        }
        let payload = String::from_utf8_lossy(payload);
        for id in listeners {
            let Some(slot) = self.slots.get_mut(&id) else { continue };
            if slot.entity.on_message(topic, &payload, &self.templates, &id) {
                write_state(&self.hub, slot);
            }
        }
    }

    async fn on_service(
        &mut self,
        domain: &str,
        service: &str,
        entity_ids: &[String],
        data: &Map<String, Value>,
        context: Context,
    ) -> Vec<Arc<State>> {
        let all = entity_ids.iter().any(|e| e == "all");
        let mut changed = Vec::new();
        for slot in self.slots.values_mut() {
            if slot.entity.kind.domain() != domain || !(all || entity_ids.contains(&slot.entity_id)) {
                continue;
            }
            let Some(cmd) = slot.entity.command(service, data) else { continue };
            slot.context = Some((context.clone(), Instant::now()));
            let qos = match cmd.qos {
                0 => QoS::AtMostOnce,
                1 => QoS::AtLeastOnce,
                _ => QoS::ExactlyOnce,
            };
            let _ = self.client.publish(cmd.topic, qos, cmd.retain, cmd.payload).await;
            if cmd.write_state {
                if let Some(state) = write_state(&self.hub, slot) {
                    changed.push(state);
                }
            }
        }
        changed
    }

    async fn on_discovery(&mut self, id: &str, kind: Kind, payload: &[u8]) {
        if payload.is_empty() {
            if let Some(slot) = self.slots.remove(id) {
                self.templates.remove(id);
                for topic in slot.entity.config.topics() {
                    self.unlisten(topic, id).await;
                }
                self.hub.remove(&slot.entity_id, Context::new(None));
            }
            return;
        }
        let config = match serde_json::from_slice(payload).map_err(|e| e.to_string())
            .and_then(|v| Config::parse(kind, &v))
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("mqtt discovery {id}: ignored: {e}");
                return;
            }
        };
        if let Some(src) = &config.value_template {
            if let Err(e) = self.templates.set(id, src) {
                eprintln!("mqtt discovery {id}: ignored: bad value_template: {e}");
                return;
            }
        } else {
            self.templates.remove(id);
        }
        let new_topics: Vec<String> = config.topics().iter().map(|t| t.to_string()).collect();
        let old_topics: Vec<String> = match self.slots.get_mut(id) {
            Some(slot) => {
                let old = slot.entity.config.topics().iter().map(|t| t.to_string()).collect();
                slot.entity.reconfigure(config);
                old
            }
            None => {
                let Some(entity_id) = self.free_entity_id(kind, &config.name) else {
                    eprintln!("mqtt discovery {id}: ignored: name yields no entity id");
                    return;
                };
                self.slots.insert(id.to_string(), Slot { entity_id, entity: MqttEntity::new(kind, config), context: None });
                Vec::new()
            }
        };
        // The entity exists before its topics are subscribed, so a retained
        // message delivered on subscribe finds it.
        if self.slots[id].entity.writable() {
            write_state(&self.hub, &self.slots[id]);
        }
        for t in old_topics.iter().filter(|t| !new_topics.contains(t)) {
            self.unlisten(t, id).await;
        }
        for t in new_topics.iter().filter(|t| !old_topics.contains(t)) {
            self.listen(t, id).await;
        }
    }

    fn free_entity_id(&self, kind: Kind, name: &str) -> Option<String> {
        let base = format!("{}.{}", kind.domain(), marge_core::mqtt::slugify(name));
        if !valid_entity_id(&base) {
            return None;
        }
        let taken = |c: &str| self.hub.get(c).is_some() || self.slots.values().any(|s| s.entity_id == c);
        if !taken(&base) {
            return Some(base);
        }
        (2..).map(|n| format!("{base}_{n}")).find(|c| !taken(c))
    }

    async fn listen(&mut self, topic: &str, id: &str) {
        let map = if is_wildcard(topic) { &mut self.wild } else { &mut self.exact };
        let ids = map.entry(topic.to_string()).or_default();
        ids.push(id.to_string());
        if ids.len() == 1 {
            let _ = self.client.subscribe(topic, QoS::AtMostOnce).await;
        }
    }

    async fn unlisten(&mut self, topic: &str, id: &str) {
        let map = if is_wildcard(topic) { &mut self.wild } else { &mut self.exact };
        if let Some(ids) = map.get_mut(topic) {
            ids.retain(|i| i != id);
            if ids.is_empty() {
                map.remove(topic);
                let _ = self.client.unsubscribe(topic).await;
            }
        }
    }
}

/// Write the entity's current state. Returns the stored state if this changed it.
fn write_state(hub: &Hub, slot: &Slot) -> Option<Arc<State>> {
    let context = match &slot.context {
        Some((ctx, at)) if at.elapsed() < CONTEXT_RECENT => ctx.clone(),
        _ => Context::new(None),
    };
    match hub.set(&slot.entity_id, slot.entity.state(), slot.entity.attributes(), context) {
        Ok((state, Change::Created | Change::Updated)) => Some(state),
        _ => None,
    }
}

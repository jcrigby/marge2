//! MQTT client and discovery. Marge connects to a broker as a client.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use marge_core::mqtt::{Config, Kind, MqttEntity, is_wildcard, parse_config_topic, topic_matches};
use marge_core::template::Templates;
use marge_core::{Context, State};
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Change, Hub};
use crate::services::ServiceError;
use indexmap::IndexMap;
use marge_core::light::Params;

const DISCOVERY_PREFIX: &str = "homeassistant";
const DISCOVERY_FILTERS: [&str; 2] = ["homeassistant/+/+/config", "homeassistant/+/+/+/config"];
const BIRTH_TOPIC: &str = "homeassistant/status";

/// A state write that follows a service call this soon is attributed to it.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

pub enum Msg {
    Connected,
    /// The connection to the broker was lost.
    Disconnected,
    /// The broker confirmed a subscription. Retained messages for it follow.
    SubAck,
    Publish { topic: String, payload: Vec<u8>, retain: bool },
    Service {
        domain: String,
        service: String,
        entity_ids: Vec<String>,
        /// The call's light arguments, already validated.
        params: Box<Params>,
        context: Context,
        /// Receives the states the call changed.
        reply: oneshot::Sender<Result<Vec<Arc<State>>, ServiceError>>,
    },
}

/// A client id for this run, as the oracle makes one: 22 base-62 digits of
/// a random number, so two hubs on one broker do not log each other out.
fn random_client_id() -> String {
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut n = ulid::Ulid::new().0;
    (0..22)
        .map(|_| {
            let d = DIGITS[(n % 62) as usize];
            n /= 62;
            d as char
        })
        .collect()
}

/// Waits between reconnection attempts: doubling from one second up to the
/// oracle's fixed ten.
const RECONNECT_FIRST: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(10);

/// Requests the client may queue for the network task. The platform's own
/// subscribe and publish calls wait while this is full, and the network task
/// waits while the platform's mailbox is full, so it is kept far above what
/// the platform asks at once (a subscription per topic on reconnecting).
/// Service commands use `try_publish` and fail instead of waiting.
const CLIENT_REQUESTS: usize = 1 << 16;

pub fn spawn(hub: Arc<Hub>, host: String, port: u16, client_id: Option<String>) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let mut opts = MqttOptions::new(client_id.unwrap_or_else(random_client_id), host, port);
    opts.set_keep_alive(Duration::from_secs(60));
    opts.set_max_packet_size(1 << 20, 1 << 20);
    let (client, mut eventloop) = AsyncClient::new(opts, CLIENT_REQUESTS);
    let (tx, mut rx) = mpsc::channel(crate::hub::MAILBOX);
    let _ = hub.mqtt.set(tx.clone());

    // The network task only moves packets. All handling happens in one
    // second task, in arrival order, so it can await client calls without
    // stalling the connection.
    let network = tokio::spawn(async move {
        let mut connected = false;
        let mut wait = RECONNECT_FIRST;
        // A full mailbox makes this task wait, and so stop reading from the
        // broker: the broker's connection, not Marge's memory, takes the load.
        loop {
            let msg = match eventloop.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    connected = true;
                    wait = RECONNECT_FIRST;
                    Msg::Connected
                }
                Ok(Event::Incoming(Packet::SubAck(_))) => Msg::SubAck,
                Ok(Event::Incoming(Packet::Publish(p))) => {
                    Msg::Publish { topic: p.topic, payload: p.payload.to_vec(), retain: p.retain }
                }
                Ok(_) => continue,
                Err(e) => {
                    if std::mem::take(&mut connected) {
                        let _ = tx.send(Msg::Disconnected).await;
                    }
                    eprintln!("mqtt: {e}; reconnecting in {}s", wait.as_secs());
                    tokio::time::sleep(wait).await;
                    wait = (wait * 2).min(RECONNECT_MAX);
                    continue;
                }
            };
            if tx.send(msg).await.is_err() {
                return;
            }
        }
    });

    let platform = tokio::spawn(async move {
        let mut platform = Platform {
            hub,
            client,
            templates: Templates::default(),
            slots: IndexMap::new(),
            devices: HashMap::new(),
            registry: HashMap::new(),
            disabled: HashMap::new(),
            exact: HashMap::new(),
            wild: HashMap::new(),
            asked: VecDeque::new(),
            answering: None,
        };
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Connected => platform.on_connected().await,
                Msg::Disconnected => platform.on_disconnected(),
                Msg::SubAck => platform.answering = platform.asked.pop_front(),
                Msg::Publish { topic, payload, retain } => platform.on_publish(&topic, &payload, retain).await,
                Msg::Service { domain, service, entity_ids, params, context, reply } => {
                    let changed = platform.on_service(&domain, &service, &entity_ids, &params, context).await;
                    let _ = reply.send(changed);
                }
            }
        }
    });
    (network, platform)
}

struct Slot {
    entity_id: String,
    entity: MqttEntity,
    /// The last service call aimed at this entity, and when.
    context: Option<(Context, Instant)>,
}

/// One SUBSCRIBE sent to the broker, and who it was sent for.
struct Subscription {
    filter: String,
    /// Discovery ids waiting for the retained messages it brings.
    ids: Vec<String>,
}

struct Platform {
    hub: Arc<Hub>,
    client: AsyncClient,
    templates: Templates,
    /// Discovered entities by discovery id.
    /// In discovery order, so a call to several entities sends its
    /// commands in the same order every time.
    slots: IndexMap<String, Slot>,
    /// Device identifier -> the device's current name.
    devices: HashMap<String, String>,
    /// (domain, unique id) -> entity id. An entity that is removed and
    /// announced again gets the id it had. Not kept across restarts yet.
    registry: HashMap<(&'static str, String), String>,
    /// Discovery ids of entities announced as disabled, with the entity id
    /// each holds on to.
    disabled: HashMap<String, String>,
    /// Subscribed topic -> discovery ids listening on it. A topic is
    /// subscribed on the broker while its list is non-empty.
    exact: HashMap<String, Vec<String>>,
    wild: HashMap<String, Vec<String>>,
    /// Subscriptions the broker has not confirmed yet, oldest first.
    asked: VecDeque<Subscription>,
    /// The subscription confirmed last. The broker sends a subscription's
    /// retained messages right after confirming it, so a retained message
    /// belongs to this one.
    answering: Option<Subscription>,
}

impl Platform {
    /// Without the broker no entity can be reached: each shows as
    /// unavailable, and takes no commands, until the broker is back.
    fn on_disconnected(&mut self) {
        for slot in self.slots.values_mut() {
            slot.entity.set_broker_connected(false);
            write_state(&self.hub, slot);
        }
    }

    async fn on_connected(&mut self) {
        // Back from an outage: entities show their last state again.
        for slot in self.slots.values_mut() {
            if !slot.entity.broker_connected() {
                slot.entity.set_broker_connected(true);
                write_state(&self.hub, slot);
            }
        }
        self.asked.clear();
        self.answering = None;
        for f in DISCOVERY_FILTERS {
            self.subscribe(f, Vec::new()).await;
        }
        let listening: Vec<(String, Vec<String>)> =
            self.exact.iter().chain(self.wild.iter()).map(|(t, ids)| (t.clone(), ids.clone())).collect();
        for (topic, ids) in listening {
            self.subscribe(&topic, ids).await;
        }
        let _ = self.client.publish(BIRTH_TOPIC, QoS::AtMostOnce, false, "online").await;
    }

    async fn subscribe(&mut self, filter: &str, ids: Vec<String>) {
        if self.client.subscribe(filter, QoS::AtMostOnce).await.is_ok() {
            self.asked.push_back(Subscription { filter: filter.to_string(), ids });
        }
    }

    /// Who a retained message is for: the entities whose subscription it
    /// answers. Entities that were already listening saw it when they
    /// subscribed and must not see it again. None means it cannot be tied to
    /// a subscription, and everyone listening gets it.
    fn retained_for(&self, topic: &str) -> Option<Vec<String>> {
        if let Some(sub) = self.answering.as_ref().filter(|s| topic_matches(&s.filter, topic)) {
            return Some(sub.ids.clone());
        }
        let ids: Vec<String> =
            self.asked.iter().filter(|s| topic_matches(&s.filter, topic)).flat_map(|s| s.ids.iter().cloned()).collect();
        if ids.is_empty() { None } else { Some(ids) }
    }

    async fn on_publish(&mut self, topic: &str, payload: &[u8], retain: bool) {
        if let Some(key) = parse_config_topic(DISCOVERY_PREFIX, topic) {
            match Kind::from_component(&key.component) {
                Some(kind) => self.on_discovery(&key.id(), kind, payload).await,
                None if payload.is_empty() => {}
                None => eprintln!("mqtt discovery {}: ignored: the {} component is not implemented", key.id(), key.component),
            }
            return;
        }
        if let Some(rest) = topic.strip_prefix(DISCOVERY_PREFIX).and_then(|r| r.strip_prefix('/')).and_then(|r| r.strip_suffix("/config"))
            && (1..=2).contains(&rest.matches('/').count())
        {
            eprintln!("mqtt discovery: ignored {topic:?}: ids may hold only ASCII letters, digits, '_' and '-'");
        }
        let mut listeners: Vec<String> = self.exact.get(topic).cloned().unwrap_or_default();
        for (filter, ids) in &self.wild {
            if topic_matches(filter, topic) {
                listeners.extend(ids.iter().cloned());
            }
        }
        if retain
            && let Some(ids) = self.retained_for(topic) {
                listeners.retain(|id| ids.contains(id));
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
        params: &Params,
        context: Context,
    ) -> Result<Vec<Arc<State>>, ServiceError> {
        let all = entity_ids.iter().any(|e| e == "all");
        let mut changed = Vec::new();
        let mut failed = false;
        let mut refused = None;
        let mut refused_by_entity = None;
        for (id, slot) in self.slots.iter_mut() {
            if slot.entity.kind.domain() != domain || !(all || entity_ids.contains(&slot.entity_id)) {
                continue;
            }
            // The oracle runs the other entities of a call even when one fails.
            let cmd = match slot.entity.command_with(service, params, &self.templates, id, &slot.entity_id) {
                Ok(Some(cmd)) => cmd,
                Ok(None) => continue,
                Err(_) => {
                    eprintln!("light {}: {domain}.{service} fails as it does on the oracle", slot.entity_id);
                    failed = true;
                    continue;
                }
            };
            if let Some(message) = cmd.refused {
                eprintln!("{}: {domain}.{service} refused: {message}", slot.entity_id);
                refused_by_entity.get_or_insert(message);
                continue;
            }
            slot.context = Some((context.clone(), Instant::now()));
            let qos = match cmd.qos {
                0 => QoS::AtMostOnce,
                1 => QoS::AtLeastOnce,
                _ => QoS::ExactlyOnce,
            };
            // Never wait for room in the client's queue: a full queue would
            // stall every entity. A command that does not fit is dropped.
            for (topic, payload) in cmd.messages {
                if let Err(e) = self.client.try_publish(&topic, qos, cmd.retain, payload) {
                    eprintln!("mqtt: command to {topic} dropped: {e}");
                }
            }
            if let Some(e) = cmd.error {
                eprintln!("light {}: {domain}.{service}: {e}", slot.entity_id);
                refused.get_or_insert(e);
                continue;
            }
            if cmd.write_state
                && let Some(state) = write_state(&self.hub, slot) {
                    changed.push(state);
                }
        }
        if failed {
            Err(ServiceError::Internal)
        } else if let Some(message) = refused_by_entity {
            Err(ServiceError::Failed(message))
        } else if let Some(e) = refused {
            Err(ServiceError::Failed(format!("Error rendering a command template for {}: {e}", entity_ids.join(", "))))
        } else {
            Ok(changed)
        }
    }

    async fn on_discovery(&mut self, id: &str, kind: Kind, payload: &[u8]) {
        if self.disabled.contains_key(id) {
            if payload.is_empty() {
                eprintln!("mqtt discovery {id}: ignored: removing a disabled entity is not implemented");
            } else {
                eprintln!("mqtt discovery {id}: ignored: the entity is disabled, and enabling one is not implemented");
            }
            return;
        }
        if payload.is_empty() {
            if let Some(slot) = self.slots.shift_remove(id) {
                for (suffix, _) in slot.entity.config.templates() {
                    self.templates.remove(&format!("{id}{suffix}"));
                }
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
        for (_, source) in config.templates() {
            if let Err(e) = self.templates.check(source) {
                eprintln!("mqtt discovery {id}: ignored: bad template: {e}");
                return;
            }
        }
        let known = self.slots.contains_key(id);
        if let (false, Some(uid)) = (known, &config.unique_id) {
            let clash = |s: &Slot| s.entity.kind == kind && s.entity.config.unique_id.as_ref() == Some(uid);
            if self.slots.values().any(clash) {
                eprintln!("mqtt discovery {id}: ignored: unique_id {uid} is already in use");
                return;
            }
        }

        // The device first: a new name for it reaches every entity it has,
        // this one included, before this one's own changes are applied.
        let device_name = config.device.as_ref().map(|d| d.name.clone());
        if let Some(device) = &config.device {
            let old = self.devices.insert(device.id.clone(), device.name.clone());
            if old.is_some_and(|o| o != device.name) {
                for slot in self.slots.values_mut() {
                    if slot.entity.config.device.as_ref().is_some_and(|d| d.id == device.id) {
                        slot.entity.friendly_name = slot.entity.config.friendly_name(Some(&device.name));
                        if slot.entity.writable() {
                            write_state(&self.hub, slot);
                        }
                    }
                }
            }
        }
        let friendly_name = config.friendly_name(device_name.as_deref());

        let new_topics: Vec<String> = config.topics().iter().map(|t| t.to_string()).collect();
        let old_topics: Vec<String> = match self.slots.get_mut(id) {
            Some(slot) => {
                let old = slot.entity.config.topics().iter().map(|t| t.to_string()).collect();
                for (suffix, _) in slot.entity.config.templates() {
                    self.templates.remove(&format!("{id}{suffix}"));
                }
                slot.entity.reconfigure(config);
                slot.entity.friendly_name = friendly_name;
                old
            }
            None => {
                let entity_id = self.entity_id_for(kind, &config, device_name.as_deref());
                if !config.enabled_by_default {
                    eprintln!("mqtt discovery {id}: {entity_id} is disabled by default; it will show no state");
                    self.disabled.insert(id.to_string(), entity_id);
                    return;
                }
                let mut entity = MqttEntity::new(kind, config);
                entity.friendly_name = friendly_name;
                self.slots.insert(id.to_string(), Slot { entity_id, entity, context: None });
                Vec::new()
            }
        };
        for (suffix, source) in self.slots[id].entity.config.templates() {
            // Checked above, so this cannot fail.
            let _ = self.templates.set(&format!("{id}{suffix}"), source);
        }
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

    /// The entity id for a newly announced entity: the one its unique id had
    /// before, or else the first free one made from its name.
    fn entity_id_for(&mut self, kind: Kind, config: &Config, device_name: Option<&str>) -> String {
        let key = config.unique_id.as_ref().map(|uid| (kind.domain(), uid.clone()));
        if let Some(id) = key.as_ref().and_then(|k| self.registry.get(k)) {
            return id.clone();
        }
        // `Config::parse` guarantees the object id is a non-empty slug.
        let base = format!("{}.{}", kind.domain(), config.object_id(device_name));
        let taken = |c: &str| {
            self.hub.get(c).is_some()
                || self.slots.values().any(|s| s.entity_id == c)
                || self.disabled.values().any(|e| e == c)
                || self.registry.values().any(|e| e == c)
        };
        let entity_id =
            if taken(&base) { (2..).map(|n| format!("{base}_{n}")).find(|c| !taken(c)).expect("unbounded") } else { base };
        if let Some(key) = key {
            self.registry.insert(key, entity_id.clone());
        }
        entity_id
    }

    async fn listen(&mut self, topic: &str, id: &str) {
        let map = if is_wildcard(topic) { &mut self.wild } else { &mut self.exact };
        map.entry(topic.to_string()).or_default().push(id.to_string());
        // Subscribing again to a topic others already listen on is how the
        // newcomer gets the topic's retained message.
        self.subscribe(topic, vec![id.to_string()]).await;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_ids_are_random_base62() {
        let (a, b) = (random_client_id(), random_client_id());
        assert_ne!(a, b);
        for id in [a, b] {
            assert_eq!(id.len(), 22, "{id}");
            assert!(id.bytes().all(|c| c.is_ascii_alphanumeric()), "{id}");
        }
    }
}

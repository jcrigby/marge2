//! MQTT client and discovery. Marge connects to a broker as a client.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use marge_core::mqtt::{
    Assumed, Config, Kind, MqttEntity, discovery_fingerprint, is_wildcard, normalise_discovery,
    parse_config_topic, topic_matches,
};
use marge_core::template::Templates;
use marge_core::{Context, State};
use rumqttc::tokio_rustls::rustls::pki_types::pem::PemObject;
use rumqttc::tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rumqttc::tokio_rustls::rustls::crypto::aws_lc_rs;
use rumqttc::tokio_rustls::rustls::{ClientConfig, RootCertStore};
use rumqttc::{AsyncClient, Event, LastWill, MqttOptions, Packet, QoS, TlsConfiguration, Transport};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Change, Hub};
use crate::services::ServiceError;
use crate::storage::{SaveStates, Storage};
use indexmap::IndexMap;
use marge_core::call::Call;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const DISCOVERY_PREFIX: &str = "homeassistant";
const DISCOVERY_FILTERS: [&str; 2] = ["homeassistant/+/+/config", "homeassistant/+/+/+/config"];
const BIRTH_TOPIC: &str = "homeassistant/status";

/// A state write that follows a service call this soon is attributed to it.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

pub enum Msg {
    /// Marge is stopping: say so on the birth topic, keep the registry,
    /// and leave the broker.
    /// The reply says whether the registry, if it changed, was written.
    Shutdown { reply: oneshot::Sender<bool> },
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
        /// What the call asks, already validated.
        call: Box<Call>,
        context: Context,
        /// Receives the states the call changed.
        reply: oneshot::Sender<Result<Vec<Arc<State>>, ServiceError>>,
    },
    /// The start of a call that runs alongside others, as an automation's
    /// does: each entity decides and sends its first message. What follows
    /// waits for [`Msg::Resume`], one step for each of the returned tokens.
    Begin {
        domain: String,
        service: String,
        entity_ids: Vec<String>,
        call: Box<Call>,
        context: Context,
        /// When the call reaches several entities, do nothing yet and say
        /// so: the oracle starts their parts a step later.
        hold_several: bool,
        reply: oneshot::Sender<Result<Begun, ServiceError>>,
    },
    /// One more step of an entity's part of a call: send its next message,
    /// or, once all are out, write the state it assumed.
    Resume { token: u64, reply: oneshot::Sender<Step> },
    /// Abandon an entity's part of a call: send nothing more, write nothing.
    Cancel { token: u64 },
}

/// A call under way: the parts still to finish, and how it has gone so far.
pub type Begun = marge_core::engine::Begun<Outcome>;

/// One more step of a call's part.
pub type Step = marge_core::engine::Step<Outcome>;

/// How a call went, gathered from its entities.
#[derive(Default)]
pub struct Outcome {
    changed: Vec<Arc<State>>,
    /// An entity failed as it does on the oracle.
    failed: bool,
    /// An entity refused the call before sending anything.
    refused_by_entity: Option<String>,
    /// A command template failed.
    template_error: Option<String>,
    /// A message did not fit in the client's queue and was not sent.
    dropped: bool,
    /// The entities the call named, for the message.
    targets: String,
}

impl marge_core::engine::Outcome for Outcome {
    fn merge(&mut self, part: Self) {
        Outcome::merge(self, part);
    }

    fn failure(self) -> Option<String> {
        self.into_result().err().map(|e| format!("{e:?}"))
    }
}

impl Outcome {
    /// A part that could not be carried out because the MQTT task is gone.
    pub fn failed() -> Self {
        Outcome { failed: true, ..Outcome::default() }
    }

    pub fn merge(&mut self, part: Outcome) {
        self.changed.extend(part.changed);
        self.failed |= part.failed;
        self.dropped |= part.dropped;
        if self.refused_by_entity.is_none() {
            self.refused_by_entity = part.refused_by_entity;
        }
        if self.template_error.is_none() {
            self.template_error = part.template_error;
        }
    }

    pub fn into_result(self) -> Result<Vec<Arc<State>>, ServiceError> {
        if self.failed {
            Err(ServiceError::Internal)
        } else if let Some(message) = self.refused_by_entity {
            Err(ServiceError::Failed(message))
        } else if let Some(e) = self.template_error {
            Err(ServiceError::Failed(format!("Error rendering a command template for {}: {e}", self.targets)))
        } else if self.dropped {
            Err(ServiceError::Failed(format!("The MQTT client's queue is full; the command for {} was not sent", self.targets)))
        } else {
            Ok(self.changed)
        }
    }
}

/// An entity's part of a call that has not finished.
struct Pending {
    /// The entity's discovery id.
    id: String,
    /// Messages not sent yet.
    messages: VecDeque<(String, String)>,
    qos: QoS,
    retain: bool,
    /// What an optimistic command assumed, written once the messages are out.
    assumed: Option<Assumed>,
    /// The template failure that ends the part once the messages are out.
    error: Option<String>,
    /// The entity was announced again or removed: it writes nothing.
    stale: bool,
    /// A message did not fit in the client's queue: the rest are not sent,
    /// nothing is assumed, and the call fails.
    dropped: bool,
}

/// A client id for this run, as the oracle makes one: 22 base-62 digits of
/// a random number, so two hubs on one broker do not log each other out.
fn random_client_id(hub: &Hub) -> String {
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut n = hub.random();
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

/// How to reach the broker, from the `MARGE_MQTT_*` settings.
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub client_id: Option<String>,
    pub credentials: Option<(String, String)>,
    /// TLS, checked when the settings are read: the certificate authority
    /// to trust, and a client certificate and key if the broker asks for one.
    pub tls: Option<Arc<ClientConfig>>,
}

/// Shows everything but the password, so that no log or panic message can
/// carry it.
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("client_id", &self.client_id)
            .field("username", &self.credentials.as_ref().map(|(user, _)| user))
            .field("tls", &self.tls.is_some())
            .finish()
    }
}

/// A TLS configuration from PEM files, or why they will not do.
fn tls_config(ca: &[u8], client: Option<(&[u8], &[u8])>) -> Result<ClientConfig, String> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca) {
        let cert = cert.map_err(|e| format!("not PEM certificates: {e}"))?;
        roots.add(cert).map_err(|e| format!("not a usable certificate: {e}"))?;
    }
    if roots.is_empty() {
        return Err("holds no certificate".into());
    }
    let builder = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots);
    let Some((cert, key)) = client else { return Ok(builder.with_no_client_auth()) };
    let chain = CertificateDer::pem_slice_iter(cert)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("client certificate: not PEM certificates: {e}"))?;
    if chain.is_empty() {
        return Err("client certificate: holds no certificate".into());
    }
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|e| format!("client key: {e}"))?;
    builder.with_client_auth_cert(chain, key).map_err(|e| format!("client certificate and key: {e}"))
}

impl Settings {
    /// None without `MARGE_MQTT_HOST`: MQTT is off. Settings that do not
    /// fit together, or files that cannot be read, are an error.
    pub fn read(var: impl Fn(&str) -> Option<String>, file: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Option<Settings>, String> {
        let var = |name: &str| var(name).filter(|v| !v.is_empty());
        let Some(host) = var("MARGE_MQTT_HOST") else {
            let set: Vec<&str> = [
                "MARGE_MQTT_PORT", "MARGE_MQTT_USERNAME", "MARGE_MQTT_PASSWORD", "MARGE_MQTT_PASSWORD_FILE",
                "MARGE_MQTT_CA_FILE", "MARGE_MQTT_CLIENT_CERT_FILE", "MARGE_MQTT_CLIENT_KEY_FILE",
            ]
            .into_iter()
            .filter(|n| var(n).is_some())
            .collect();
            return if set.is_empty() { Ok(None) } else { Err(format!("{} set without MARGE_MQTT_HOST", set.join(", "))) };
        };
        let port = match var("MARGE_MQTT_PORT") {
            None => 1883,
            Some(p) => p.parse().map_err(|_| format!("MARGE_MQTT_PORT must be a port number, not {p:?}"))?,
        };
        let password = match (var("MARGE_MQTT_PASSWORD"), var("MARGE_MQTT_PASSWORD_FILE")) {
            (Some(_), Some(_)) => return Err("set MARGE_MQTT_PASSWORD or MARGE_MQTT_PASSWORD_FILE, not both".into()),
            (Some(p), None) => Some(p),
            (None, Some(path)) => {
                let bytes = file(&path)?;
                let text = String::from_utf8(bytes).map_err(|_| format!("{path}: the password is not UTF-8"))?;
                // A trailing newline is the file's, not the password's.
                Some(text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(&text).to_string())
            }
            (None, None) => None,
        };
        let credentials = match (var("MARGE_MQTT_USERNAME"), password) {
            (Some(user), password) => Some((user, password.unwrap_or_default())),
            (None, Some(_)) => return Err("a password is set without MARGE_MQTT_USERNAME".into()),
            (None, None) => None,
        };
        let client = match (var("MARGE_MQTT_CLIENT_CERT_FILE"), var("MARGE_MQTT_CLIENT_KEY_FILE")) {
            (Some(cert), Some(key)) => Some((file(&cert)?, file(&key)?)),
            (None, None) => None,
            _ => return Err("set MARGE_MQTT_CLIENT_CERT_FILE and MARGE_MQTT_CLIENT_KEY_FILE together".into()),
        };
        let tls = match (var("MARGE_MQTT_CA_FILE"), client) {
            (Some(path), client) => {
                let ca = file(&path)?;
                let client = client.as_ref().map(|(c, k)| (c.as_slice(), k.as_slice()));
                Some(Arc::new(tls_config(&ca, client).map_err(|e| format!("TLS from {path}: {e}"))?))
            }
            (None, Some(_)) => return Err("a client certificate needs MARGE_MQTT_CA_FILE, which turns TLS on".into()),
            (None, None) => None,
        };
        Ok(Some(Settings { host, port, client_id: var("MARGE_MQTT_CLIENT_ID"), credentials, tls }))
    }
}

pub fn spawn(hub: Arc<Hub>, settings: Settings, registry: Loaded, save: SaveStates) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let Settings { host, port, client_id, credentials, tls } = settings;
    let mut opts = MqttOptions::new(client_id.unwrap_or_else(|| random_client_id(&hub)), host, port);
    opts.set_keep_alive(Duration::from_secs(60));
    opts.set_max_packet_size(1 << 20, 1 << 20);
    // As on the oracle: if Marge goes without saying goodbye, the broker
    // says it for it, so devices know their hub is gone.
    opts.set_last_will(LastWill::new(BIRTH_TOPIC, "offline", QoS::AtMostOnce, false));
    if let Some((user, password)) = credentials {
        opts.set_credentials(user, password);
    }
    if let Some(config) = tls {
        opts.set_transport(Transport::Tls(TlsConfiguration::Rustls(config)));
    }
    let (client, mut eventloop) = AsyncClient::new(opts, CLIENT_REQUESTS);
    // Messages are small and often several leave at once (an automation's
    // calls, a state and its attributes): without this, the second waits for
    // the broker's delayed acknowledgement of the first, about 40 ms.
    let mut network = eventloop.network_options();
    network.set_tcp_nodelay(true);
    eventloop.set_network_options(network);
    let (tx, mut rx) = mpsc::channel(crate::hub::MAILBOX);
    let _ = hub.mqtt.set(tx.clone());

    // The network task only moves packets. All handling happens in one
    // second task, in arrival order, so it can await client calls without
    // stalling the connection.
    let stopping = hub.clone();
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
                Err(_) if stopping.stopping.load(std::sync::atomic::Ordering::SeqCst) => {
                    // Marge left the broker itself.
                    return;
                }
                Err(e) => {
                    if std::mem::take(&mut connected) {
                        let _ = tx.send(Msg::Disconnected).await;
                    }
                    tracing::warn!(error = %e, retry_s = wait.as_secs(), "mqtt connection failed; reconnecting");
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
        let (registry, deleted) = registry;
        let mut platform = Platform {
            hub: hub.clone(),
            client,
            templates: Templates::default(),
            slots: IndexMap::new(),
            devices: HashMap::new(),
            registry,
            deleted,
            registry_dirty: false,
            registry_stage_due: None,
            registry_due: None,
            save,
            registry_retry: Arc::default(),
            disabled: HashMap::new(),
            exact: HashMap::new(),
            wild: HashMap::new(),
            asked: VecDeque::new(),
            answering: None,
            pending: HashMap::new(),
            next_token: 0,
            warned: HashMap::new(),
        };
        // Until its discovery arrives again, each registered entity shows as
        // unavailable, with what the registry kept for it, as on the oracle.
        let mut registered: Vec<&Registered> = platform.registry.values().filter(|r| !r.disabled).collect();
        registered.sort_by(|a, b| a.entity_id.cmp(&b.entity_id));
        for r in registered {
            let _ = platform.hub.set(&r.entity_id, "unavailable", r.attributes.clone(), platform.hub.context(None));
        }
        let mut retry = tokio::time::interval(REGISTRY_FLUSH);
        loop {
            let due = platform.registry_due;
            let stage = platform.registry_stage_due;
            let msg = tokio::select! {
                msg = rx.recv() => match msg {
                    Some(msg) => msg,
                    None => break,
                },
                _ = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => {
                    platform.registry_due = None;
                    platform.save_registry();
                    continue;
                }
                // The registry is prepared for a stop that cannot wait for
                // this task at most once a second, not at each change.
                _ = tokio::time::sleep_until(stage.unwrap_or_else(tokio::time::Instant::now)), if stage.is_some() => {
                    platform.stage_registry();
                    continue;
                }
                _ = retry.tick() => {
                    if platform.registry_retry.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        platform.registry_changed();
                    }
                    continue;
                }
            };
            match msg {
                Msg::Shutdown { reply } => {
                    let _ = platform.client.publish(BIRTH_TOPIC, QoS::AtMostOnce, false, "offline").await;
                    let _ = platform.client.disconnect().await;
                    let saved = match platform.save_registry() {
                        Some(write) => write.await.unwrap_or(false),
                        None => true,
                    };
                    let _ = reply.send(saved);
                    // Nothing after the stop may change a state: the lost
                    // connection would otherwise make every entity
                    // unavailable, and that is what the final save would
                    // keep for the next start.
                    break;
                }
                Msg::Connected => platform.on_connected().await,
                Msg::Disconnected => platform.on_disconnected(),
                Msg::SubAck => platform.answering = platform.asked.pop_front(),
                Msg::Publish { topic, payload, retain } => platform.on_publish(&topic, &payload, retain).await,
                Msg::Service { domain, service, entity_ids, call, context, reply } => {
                    let _ = reply.send(platform.call(&domain, &service, &entity_ids, &call, context));
                }
                Msg::Begin { domain, service, entity_ids, call, context, hold_several, reply } => {
                    let several = platform.reached(&domain, &entity_ids) > 1;
                    let begun = if several && hold_several {
                        Begun { several, held: true, ..Begun::default() }
                    } else {
                        Begun { several, ..platform.begin(&domain, &service, &entity_ids, &call, context) }
                    };
                    let _ = reply.send(Ok(begun));
                }
                Msg::Resume { token, reply } => {
                    let _ = reply.send(platform.resume(token));
                }
                Msg::Cancel { token } => {
                    platform.pending.remove(&token);
                }
            }
        }
    });
    (network, platform)
}

/// What the registry keeps for an entity with a unique id.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Registered {
    entity_id: String,
    disabled: bool,
    /// The attributes it shows after a restart until its discovery returns.
    attributes: Map<String, Value>,
}

/// One registry entry as stored.
#[derive(Deserialize, Serialize)]
struct StoredEntry {
    domain: String,
    unique_id: String,
    entity_id: String,
    disabled: bool,
    attributes: Map<String, Value>,
    /// Removed: kept only so the unique id gets its entity id back if it
    /// returns while that id is free.
    #[serde(default)]
    deleted: bool,
}

/// The registry as loaded: live entries, and removed ones by the entity id
/// they had.
pub(crate) type Loaded = (HashMap<(&'static str, String), Registered>, HashMap<(&'static str, String), String>);

const REGISTRY_FILE: &str = "entity_registry";

/// How soon a change to the registry reaches its file. With
/// `MARGE_SAVE_STATES=ha` it is written once it has gone this long without
/// changing, as the oracle writes it; a crash before then loses the change
/// there too.
const REGISTRY_SETTLE: Duration = Duration::from_secs(10);
/// With `MARGE_SAVE_STATES=on-change`, at most this long after any change.
const REGISTRY_FLUSH: Duration = Duration::from_secs(1);
/// How often, at most, the registry is prepared for a stop that cannot wait
/// for the MQTT task; such a stop can miss the changes of the last second.
const REGISTRY_STAGE: Duration = Duration::from_secs(1);

/// The registry as stored, keyed again. Entries for domains Marge does not
/// know are left out, and said to be.
pub(crate) fn load_registry(storage: &Storage) -> Result<Loaded, String> {
    let entries: Vec<StoredEntry> = storage.load(REGISTRY_FILE)?.unwrap_or_default();
    let (mut out, mut deleted) = Loaded::default();
    for e in entries {
        match Kind::from_component(&e.domain) {
            Some(kind) if e.deleted => {
                deleted.insert((kind.domain(), e.unique_id), e.entity_id);
            }
            Some(kind) => {
                out.insert((kind.domain(), e.unique_id), Registered { entity_id: e.entity_id, disabled: e.disabled, attributes: e.attributes });
            }
            None => tracing::warn!(entity_id = %e.entity_id, domain = %e.domain, "registry entry of an unknown domain left out"),
        }
    }
    Ok((out, deleted))
}

struct Slot {
    entity_id: String,
    entity: MqttEntity,
    /// Fingerprint of the last accepted discovery JSON payload (key-order
    /// independent), so unchanged re-sent discovery messages are ignored as
    /// the oracle ignores them without holding the full JSON tree in memory.
    discovery_fingerprint: (u64, u64),
    /// The last service call aimed at this entity, and when.
    /// The context of the last command, and when it was sent, by the
    /// hub's monotonic clock.
    context: Option<(Context, Duration)>,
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
    /// The entity registry: (domain, unique id) -> what is kept for the
    /// entity across restarts. Removing an entity moves its entry to
    /// `deleted`.
    registry: HashMap<(&'static str, String), Registered>,
    /// Removed entities: (domain, unique id) -> the entity id they had,
    /// which they get back if they return while it is free.
    deleted: HashMap<(&'static str, String), String>,
    /// The registry changed since it was last written.
    registry_dirty: bool,
    /// When the registry, changed since it was last prepared in
    /// `hub.unsaved_registry`, is prepared again.
    registry_stage_due: Option<tokio::time::Instant>,
    /// When the registry is next written.
    registry_due: Option<tokio::time::Instant>,
    save: SaveStates,
    /// The last write of the registry failed.
    registry_retry: Arc<std::sync::atomic::AtomicBool>,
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
    /// Parts of calls in flight, by token.
    pending: HashMap<u64, Pending>,
    next_token: u64,
    /// Discovery ids, or topics, whose last message was ignored, with a
    /// hash of that message, so that it is logged once.
    warned: HashMap<String, u64>,
}

impl Platform {
    /// Note a change to the registry and when it is to be written.
    fn registry_changed(&mut self) {
        self.registry_dirty = true;
        let now = tokio::time::Instant::now();
        self.registry_stage_due.get_or_insert(now + REGISTRY_STAGE);
        self.registry_due = match self.save {
            SaveStates::Ha => Some(now + REGISTRY_SETTLE),
            SaveStates::OnChange => Some(self.registry_due.unwrap_or(now + REGISTRY_FLUSH)),
        };
    }

    /// Prepare the registry as it stands in `hub.unsaved_registry`, where
    /// the next write, or a stop that cannot wait for this task, takes it.
    fn stage_registry(&mut self) {
        self.registry_stage_due = None;
        let Some(storage) = &self.hub.storage else { return };
        let mut entries: Vec<StoredEntry> = self
            .registry
            .iter()
            .map(|((domain, uid), r)| StoredEntry {
                domain: domain.to_string(),
                unique_id: uid.clone(),
                entity_id: r.entity_id.clone(),
                disabled: r.disabled,
                attributes: r.attributes.clone(),
                deleted: false,
            })
            .chain(self.deleted.iter().map(|((domain, uid), entity_id)| StoredEntry {
                domain: domain.to_string(),
                unique_id: uid.clone(),
                entity_id: entity_id.clone(),
                disabled: false,
                attributes: Map::new(),
                deleted: true,
            }))
            .collect();
        entries.sort_by(|a, b| (a.deleted, &a.entity_id, &a.unique_id).cmp(&(b.deleted, &b.entity_id, &b.unique_id)));
        match storage.prepare(REGISTRY_FILE, &entries) {
            Ok(write) => *self.hub.unsaved_registry.lock().unwrap_or_else(|e| e.into_inner()) = Some(write),
            Err(e) => tracing::error!(error = %e, "the entity registry cannot be encoded"),
        }
    }

    /// Write the registry, if it changed, on a thread that may block on the
    /// disk; this task carries every message and call. A failed write is
    /// tried again soon after. The handle answers whether it was written.
    fn save_registry(&mut self) -> Option<tokio::task::JoinHandle<bool>> {
        if self.registry_retry.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.registry_changed();
        }
        if !self.registry_dirty {
            return None;
        }
        if self.registry_stage_due.is_some() {
            self.stage_registry();
        }
        self.registry_dirty = false;
        let storage = self.hub.storage.clone()?;
        let write = self.hub.unsaved_registry.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let retry = self.registry_retry.clone();
        Some(tokio::task::spawn_blocking(move || {
            let written = storage.write(write).is_ok();
            if !written {
                retry.store(true, std::sync::atomic::Ordering::SeqCst); // logged by the storage
            }
            written
        }))
    }

    /// Keep what the registry shows for a slot's entity after a restart.
    fn register(&mut self, id: &str) {
        let slot = &self.slots[id];
        let Some(uid) = &slot.entity.config.unique_id else { return };
        let key = (slot.entity.kind().domain(), uid.clone());
        let attributes = slot.entity.registry_attributes();
        if let Some(r) = self.registry.get_mut(&key)
            && r.attributes != attributes
        {
            r.attributes = attributes;
            self.registry_changed();
        }
    }

    /// Set a slot's entity up as the oracle does each time: take what it
    /// assumed before Marge last stopped, and save its state from now on.
    fn restore(&mut self, id: &str) {
        let slot = &mut self.slots[id];
        if !slot.entity.takes_commands() {
            return;
        }
        self.hub.restore.track(&slot.entity_id);
        if let Some(saved) = self.hub.restore.last(&slot.entity_id) {
            slot.entity.restore(&saved.state, &saved.attributes);
        }
    }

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
                None => self.ignored(&key.id(), payload, format_args!("component {} not implemented", key.component)),
            }
            return;
        }
        if let Some(rest) = topic.strip_prefix(DISCOVERY_PREFIX).and_then(|r| r.strip_prefix('/')).and_then(|r| r.strip_suffix("/config"))
            && (1..=2).contains(&rest.matches('/').count())
        {
            self.ignored(topic, payload, format_args!("ids may hold only ASCII letters, digits, '_' and '-'"));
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
        let Ok(payload) = std::str::from_utf8(payload) else {
            tracing::warn!(topic, "ignoring non-UTF-8 MQTT payload");
            return;
        };
        for id in listeners {
            let Some(slot) = self.slots.get_mut(&id) else { continue };
            if slot.entity.on_message(topic, payload, &self.templates, &id) {
                write_state(&self.hub, slot);
            }
        }
    }

    /// A call made on its own, as from the API: it runs to the end at once.
    fn call(
        &mut self,
        domain: &str,
        service: &str,
        entity_ids: &[String],
        call: &Call,
        context: Context,
    ) -> Result<Vec<Arc<State>>, ServiceError> {
        let Begun { tokens, mut outcome, .. } = self.begin(domain, service, entity_ids, call, context);
        for token in tokens {
            loop {
                if let Step::Done(part) = self.resume(token) {
                    outcome.merge(part);
                    break;
                }
            }
        }
        outcome.into_result()
    }

    /// How many entities a call naming `entity_ids` reaches: those named
    /// that are available.
    fn reached(&self, domain: &str, entity_ids: &[String]) -> usize {
        let all = entity_ids.iter().any(|e| e == "all");
        self.slots
            .values()
            .filter(|s| s.entity.kind().domain() == domain && (all || entity_ids.contains(&s.entity_id)) && s.entity.available())
            .count()
    }

    /// Each entity the call names decides what to do and sends its first
    /// message. An entity with messages to send gets a token for the rest.
    fn begin(&mut self, domain: &str, service: &str, entity_ids: &[String], call: &Call, context: Context) -> Begun {
        let all = entity_ids.iter().any(|e| e == "all");
        let mut outcome = Outcome { targets: entity_ids.join(", "), ..Outcome::default() };
        let mut tokens = Vec::new();
        // Published for no entity, so its part writes nothing at the end.
        if let Call::Publish { topic, payload, qos, retain } = call {
            let qos = quality(*qos);
            if publish(&self.client, topic, qos, *retain, payload.clone()) {
                self.next_token += 1;
                self.pending.insert(self.next_token, Pending {
                    id: String::new(),
                    messages: VecDeque::new(),
                    qos,
                    retain: *retain,
                    assumed: None,
                    error: None,
                    stale: false,
                    dropped: false,
                });
                tokens.push(self.next_token);
            } else {
                outcome.targets.clone_from(topic);
                outcome.dropped = true;
            }
            return Begun { tokens, outcome, ..Begun::default() };
        }
        for (id, slot) in self.slots.iter_mut() {
            if slot.entity.kind().domain() != domain || !(all || entity_ids.contains(&slot.entity_id)) {
                continue;
            }
            // The oracle runs the other entities of a call even when one fails.
            let now_ts = self.hub.now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
            let (cmd, assumed) = match slot.entity.command_held_at(call, &self.templates, id, &slot.entity_id, &now_ts) {
                Ok(Some(held)) => held,
                Ok(None) => continue,
                Err(_) => {
                    tracing::warn!(entity_id = %slot.entity_id, service = %format_args!("{domain}.{service}"), "call fails, as it does on the oracle");
                    outcome.failed = true;
                    continue;
                }
            };
            if let Some(message) = cmd.refused {
                tracing::warn!(entity_id = %slot.entity_id, service = %format_args!("{domain}.{service}"), reason = %message, "call refused");
                outcome.refused_by_entity.get_or_insert(message);
                continue;
            }
            slot.context = Some((context.clone(), self.hub.monotonic()));
            let qos = quality(cmd.qos);
            if let Some(e) = &cmd.error {
                tracing::warn!(entity_id = %slot.entity_id, service = %format_args!("{domain}.{service}"), error = %e, "call failed");
            }
            let mut part = Pending {
                id: id.clone(),
                messages: cmd.messages.into(),
                qos,
                retain: cmd.retain,
                assumed,
                error: cmd.error,
                stale: false,
                dropped: false,
            };
            match part.messages.pop_front() {
                Some((topic, payload)) => {
                    if publish(&self.client, &topic, qos, part.retain, payload) {
                        self.next_token += 1;
                        self.pending.insert(self.next_token, part);
                        tokens.push(self.next_token);
                    } else {
                        part.dropped = true;
                        outcome.merge(finish(&self.hub, slot, part));
                    }
                }
                // Nothing to send, so nothing to wait for.
                None => outcome.merge(finish(&self.hub, slot, part)),
            }
        }
        Begun { tokens, outcome, ..Begun::default() }
    }

    /// Send the part's next message, or finish it once all are out. An
    /// unknown token is a part that was abandoned, so it is finished.
    fn resume(&mut self, token: u64) -> Step {
        let Some(part) = self.pending.get_mut(&token) else { return Step::Done(Outcome::default()) };
        if !part.stale
            && let Some((topic, payload)) = part.messages.pop_front()
        {
            // A message is out, so a light takes on its brightness and
            // colour; on or off waits for the last message.
            if let Some(assumed) = part.assumed.as_mut()
                && let Some(slot) = self.slots.get_mut(&part.id)
            {
                slot.entity.assume_sent(assumed);
            }
            if publish(&self.client, &topic, part.qos, part.retain, payload) {
                return Step::More;
            }
            part.dropped = true;
        }
        let part = self.pending.remove(&token).expect("looked up above");
        match self.slots.get_mut(&part.id) {
            Some(slot) if !part.stale => Step::Done(finish(&self.hub, slot, part)),
            _ => Step::Done(Outcome::default()),
        }
    }

    /// Log why a discovery message was ignored, once for each payload: the
    /// broker sends retained ones again at every reconnect, and the same
    /// refusal need not be logged each time.
    fn ignored(&mut self, id: &str, payload: &[u8], why: std::fmt::Arguments<'_>) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        payload.hash(&mut hasher);
        let hash = hasher.finish();
        if self.warned.insert(id.to_string(), hash) == Some(hash) {
            tracing::debug!(discovery = id, "discovery ignored again: {why}");
        } else {
            tracing::warn!(discovery = id, "discovery ignored: {why}");
        }
    }

    async fn on_discovery(&mut self, id: &str, kind: Kind, payload: &[u8]) {
        if self.disabled.contains_key(id) {
            if payload.is_empty() {
                self.ignored(id, payload, format_args!("removing a disabled entity is not implemented"));
            } else {
                self.ignored(id, payload, format_args!("the entity is disabled, and enabling one is not implemented"));
            }
            return;
        }
        if payload.is_empty() {
            // A command in flight assumed the entity as it was announced before.
            for part in self.pending.values_mut().filter(|p| p.id == id) {
                part.stale = true;
            }
            self.warned.remove(id);
            if let Some(slot) = self.slots.shift_remove(id) {
                for (suffix, _) in slot.entity.config.templates() {
                    self.templates.remove(&format!("{id}{suffix}"));
                }
                for topic in slot.entity.config.topics() {
                    self.unlisten(topic, id).await;
                }
                self.hub.remove(&slot.entity_id, self.hub.context(None));
                self.hub.restore.untrack(&slot.entity_id);
                if let Some(uid) = &slot.entity.config.unique_id {
                    let key = (slot.entity.kind().domain(), uid.clone());
                    if let Some(r) = self.registry.remove(&key) {
                        self.deleted.insert(key, r.entity_id);
                    }
                    self.registry_changed();
                }
            }
            return;
        }
        let raw_payload: Value = match serde_json::from_slice(payload) {
            Ok(v) => v,
            Err(e) => {
                self.ignored(id, payload, format_args!("{e}"));
                return;
            }
        };
        let normalised = match normalise_discovery(&raw_payload) {
            Ok(m) => m,
            Err(e) => {
                self.ignored(id, payload, format_args!("{e}"));
                return;
            }
        };
        let fingerprint = discovery_fingerprint(&normalised);
        if self.slots.get(id).is_some_and(|s| s.discovery_fingerprint == fingerprint) {
            return;
        }
        let config = match Config::parse_normalised(kind, &normalised) {
            Ok(c) => c,
            Err(e) => {
                self.ignored(id, payload, format_args!("{e}"));
                return;
            }
        };
        for (_, source) in config.templates() {
            if let Err(e) = self.templates.check(source) {
                self.ignored(id, payload, format_args!("bad template: {e}"));
                return;
            }
        }
        let known = self.slots.contains_key(id);
        if let (false, Some(uid)) = (known, &config.unique_id) {
            let clash = |s: &Slot| s.entity.kind() == kind && s.entity.config.unique_id.as_ref() == Some(uid);
            if self.slots.values().any(clash) {
                self.ignored(id, payload, format_args!("unique_id {uid} already in use"));
                return;
            }
        }
        // A command in flight assumed the entity as it was announced before.
        for part in self.pending.values_mut().filter(|p| p.id == id) {
            part.stale = true;
        }
        self.warned.remove(id);

        // The device first: a new name for it reaches every entity it has,
        // this one included, before this one's own changes are applied.
        let device_name = config.device.as_ref().map(|d| d.name.clone());
        if let Some(device) = &config.device {
            let old = self.devices.insert(device.id.clone(), device.name.clone());
            if old.is_some_and(|o| o != device.name) {
                let mut renamed = Vec::new();
                for (sid, slot) in self.slots.iter_mut() {
                    if slot.entity.config.device.as_ref().is_some_and(|d| d.id == device.id) {
                        slot.entity.friendly_name = slot.entity.config.friendly_name(Some(&device.name));
                        if slot.entity.writable() {
                            write_state(&self.hub, slot);
                        }
                        renamed.push(sid.clone());
                    }
                }
                for sid in renamed {
                    self.register(&sid);
                }
            }
        }
        let friendly_name = config.friendly_name(device_name.as_deref());

        let new_topics: Vec<String> = config.topics().iter().map(|t| t.to_string()).collect();
        let (old_topics, registry_updated): (Vec<String>, bool) = match self.slots.get_mut(id) {
            Some(slot) => {
                let old = slot.entity.config.topics().iter().map(|t| t.to_string()).collect();
                let metadata_updated =
                    slot.entity.config.unique_id.is_some() && slot.entity.registry_metadata_differs(&config);
                for (suffix, _) in slot.entity.config.templates() {
                    self.templates.remove(&format!("{id}{suffix}"));
                }
                slot.entity.reconfigure(config);
                slot.entity.friendly_name = friendly_name;
                slot.discovery_fingerprint = fingerprint;
                (old, metadata_updated)
            }
            None => {
                let (entity_id, newly_registered) = self.entity_id_for(kind, &config, device_name.as_deref());
                let key = config.unique_id.as_ref().map(|uid| (kind.domain(), uid.clone()));
                // The registry decides, once the entity is in it.
                let disabled = match key.as_ref().and_then(|k| self.registry.get(k)) {
                    Some(r) => r.disabled,
                    None => !config.enabled_by_default,
                };
                if disabled {
                    tracing::info!(discovery = %id, entity_id = %entity_id, "disabled by default; it will show no state");
                    self.disabled.insert(id.to_string(), entity_id);
                    return;
                }
                let mut entity = MqttEntity::new(config);
                entity.friendly_name = friendly_name;
                self.slots.insert(id.to_string(), Slot { entity_id, entity, discovery_fingerprint: fingerprint, context: None });
                (Vec::new(), newly_registered)
            }
        };
        self.restore(id);
        self.register(id);
        for (suffix, source) in self.slots[id].entity.config.templates() {
            // Checked above, so this cannot fail.
            let _ = self.templates.set(&format!("{id}{suffix}"), source);
        }
        // The entity exists before its topics are subscribed, so a retained
        // message delivered on subscribe finds it.
        if self.slots[id].entity.writable() {
            write_state(&self.hub, &self.slots[id]);
            if registry_updated && self.slots[id].entity.force_update() {
                // On the oracle, registering a brand-new entity or updating its
                // registry metadata (`capabilities`, `device_class`,
                // `supported_features`, `original_name`) emits
                // `entity_registry_updated`, whose listener calls
                // `async_write_ha_state()` a second time.
                write_state(&self.hub, &self.slots[id]);
            }
        }
        for t in old_topics.iter().filter(|t| !new_topics.contains(t)) {
            self.unlisten(t, id).await;
        }
        for t in new_topics.iter().filter(|t| !old_topics.contains(t)) {
            self.listen(t, id).await;
        }
    }

    /// The entity id for a newly announced entity: the one its unique id had
    /// before, or else the first free one made from its name. Also returns
    /// whether this created a brand-new entity-registry entry (not previously
    /// registered or deleted).
    fn entity_id_for(&mut self, kind: Kind, config: &Config, device_name: Option<&str>) -> (String, bool) {
        let key = config.unique_id.as_ref().map(|uid| (kind.domain(), uid.clone()));
        if let Some(r) = key.as_ref().and_then(|k| self.registry.get(k)) {
            return (r.entity_id.clone(), false);
        }
        // `Config::parse` guarantees the object id is a non-empty slug.
        let base = format!("{}.{}", kind.domain(), config.object_id(device_name));
        let taken = |c: &str| {
            self.hub.get(c).is_some()
                || self.slots.values().any(|s| s.entity_id == c)
                || self.disabled.values().any(|e| e == c)
                || self.registry.values().any(|r| r.entity_id == c)
        };
        let before = key.as_ref().and_then(|k| self.deleted.get(k)).filter(|e| !taken(e)).cloned();
        let entity_id = match before {
            Some(e) => e,
            None if taken(&base) => (2..).map(|n| format!("{base}_{n}")).find(|c| !taken(c)).expect("unbounded"),
            None => base,
        };
        let newly_registered = if let Some(key) = key {
            let was_deleted = self.deleted.remove(&key).is_some();
            let disabled = !config.enabled_by_default;
            self.registry.insert(key, Registered { entity_id: entity_id.clone(), disabled, attributes: Map::new() });
            self.registry_changed();
            !was_deleted
        } else {
            false
        };
        (entity_id, newly_registered)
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

fn quality(qos: u8) -> QoS {
    match qos {
        0 => QoS::AtMostOnce,
        1 => QoS::AtLeastOnce,
        _ => QoS::ExactlyOnce,
    }
}

/// Never wait for room in the client's queue: a full queue would stall
/// every entity. A command that does not fit is dropped, and its call
/// fails. Whether it was queued.
fn publish(client: &AsyncClient, topic: &str, qos: QoS, retain: bool, payload: String) -> bool {
    match client.try_publish(topic, qos, retain, payload) {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(topic, error = %e, "mqtt command dropped");
            false
        }
    }
}

/// The end of an entity's part of a call: its messages are out, so it takes
/// on what it assumed.
fn finish(hub: &Hub, slot: &mut Slot, part: Pending) -> Outcome {
    let mut outcome = Outcome::default();
    if part.dropped {
        outcome.dropped = true;
        return outcome;
    }
    if let Some(mut assumed) = part.assumed {
        while slot.entity.apply_intermediate(&mut assumed) {
            if let Some(state) = write_state(hub, slot) {
                outcome.changed.push(state);
            }
        }
        slot.entity.assume(assumed);
        if let Some(state) = write_state(hub, slot) {
            outcome.changed.push(state);
        }
    }
    if let Some(e) = part.error {
        outcome.template_error = Some(e);
    }
    outcome
}

/// Write the entity's current state. Returns the stored state if this changed it.
fn write_state(hub: &Hub, slot: &Slot) -> Option<Arc<State>> {
    let context = match &slot.context {
        Some((ctx, at)) if hub.monotonic().saturating_sub(*at) < CONTEXT_RECENT => ctx.clone(),
        _ => hub.context(None),
    };
    match hub.set_forced(&slot.entity_id, slot.entity.state(), slot.entity.attributes(), context, slot.entity.force_update()) {
        Ok((state, Change::Created | Change::Updated)) => Some(state),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(vars: &[(&str, &str)]) -> Result<Option<Settings>, String> {
        let vars: std::collections::HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Settings::read(
            |n| vars.get(n).cloned(),
            |path| match path {
                "/pw" => Ok(b"s3cret\n".to_vec()),
                "/pw-crlf" => Ok(b"s3cret\r\n".to_vec()),
                "/ca" => Ok(include_bytes!("testdata/mqtt-tls/ca.pem").to_vec()),
                "/cert" => Ok(include_bytes!("testdata/mqtt-tls/client.pem").to_vec()),
                "/key" => Ok(include_bytes!("testdata/mqtt-tls/client.key").to_vec()),
                "/garbage" => Ok(b"s3cret\n".to_vec()),
                "/broken" => Ok(b"-----BEGIN CERTIFICATE-----\nnot base64!\n-----END CERTIFICATE-----\n".to_vec()),
                _ => Err(format!("{path}: not found")),
            },
        )
    }

    /// A command the client's queue has no room for is not sent, and its
    /// call fails rather than report success.
    #[test]
    fn a_command_that_does_not_fit_fails_its_call() {
        let (client, _unpolled) = AsyncClient::new(MqttOptions::new("t", "localhost", 1883), 1);
        assert!(publish(&client, "a/set", QoS::AtMostOnce, false, "ON".into()));
        assert!(!publish(&client, "a/set", QoS::AtMostOnce, false, "OFF".into()), "the queue holds one");
        let mut outcome = Outcome { targets: "switch.a".into(), ..Outcome::default() };
        outcome.merge(Outcome { dropped: true, ..Outcome::default() });
        let failed = outcome.into_result();
        assert!(matches!(&failed, Err(ServiceError::Failed(m)) if m.contains("switch.a was not sent")), "{failed:?}");
    }

    #[test]
    fn broker_settings_are_read_whole_or_refused() {
        assert!(settings(&[]).unwrap().is_none());
        let plain = settings(&[("MARGE_MQTT_HOST", "b")]).unwrap().unwrap();
        assert_eq!((plain.host.as_str(), plain.port), ("b", 1883));
        assert!(plain.client_id.is_none() && plain.credentials.is_none() && plain.tls.is_none());

        let full = settings(&[
            ("MARGE_MQTT_HOST", "b"),
            ("MARGE_MQTT_PORT", "8883"),
            ("MARGE_MQTT_CLIENT_ID", "marge"),
            ("MARGE_MQTT_USERNAME", "u"),
            ("MARGE_MQTT_PASSWORD_FILE", "/pw"),
            ("MARGE_MQTT_CA_FILE", "/ca"),
            ("MARGE_MQTT_CLIENT_CERT_FILE", "/cert"),
            ("MARGE_MQTT_CLIENT_KEY_FILE", "/key"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(full.port, 8883);
        assert_eq!(full.client_id.as_deref(), Some("marge"));
        assert_eq!(full.credentials, Some(("u".into(), "s3cret".into())));
        let shown = format!("{full:?}");
        assert!(!shown.contains("s3cret") && shown.contains("\"u\""), "{shown}");
        assert!(full.tls.unwrap().client_auth_cert_resolver.has_certs());
        let server_only = settings(&[("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/ca")]).unwrap().unwrap();
        assert!(!server_only.tls.unwrap().client_auth_cert_resolver.has_certs());

        let crlf = settings(&[("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_USERNAME", "u"), ("MARGE_MQTT_PASSWORD_FILE", "/pw-crlf")]);
        assert_eq!(crlf.unwrap().unwrap().credentials, Some(("u".into(), "s3cret".into())));
        let inline = settings(&[("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_USERNAME", "u"), ("MARGE_MQTT_PASSWORD", "p\n")]);
        assert_eq!(inline.unwrap().unwrap().credentials, Some(("u".into(), "p\n".into())), "only a file's newline is dropped");
        let user_only = settings(&[("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_USERNAME", "u")]);
        assert_eq!(user_only.unwrap().unwrap().credentials, Some(("u".into(), String::new())));

        for (bad, says) in [
            (vec![("MARGE_MQTT_USERNAME", "u")], "without MARGE_MQTT_HOST"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_PORT", "x")], "port number"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_PASSWORD", "p")], "without MARGE_MQTT_USERNAME"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_USERNAME", "u"), ("MARGE_MQTT_PASSWORD", "p"), ("MARGE_MQTT_PASSWORD_FILE", "/pw")], "not both"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_USERNAME", "u"), ("MARGE_MQTT_PASSWORD_FILE", "/nope")], "/nope"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/ca"), ("MARGE_MQTT_CLIENT_CERT_FILE", "/cert")], "together"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CLIENT_CERT_FILE", "/cert"), ("MARGE_MQTT_CLIENT_KEY_FILE", "/key")], "turns TLS on"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/nope")], "/nope"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/garbage")], "no certificate"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/broken")], "not PEM"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/ca"), ("MARGE_MQTT_CLIENT_CERT_FILE", "/garbage"), ("MARGE_MQTT_CLIENT_KEY_FILE", "/key")], "client certificate: holds no"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/ca"), ("MARGE_MQTT_CLIENT_CERT_FILE", "/cert"), ("MARGE_MQTT_CLIENT_KEY_FILE", "/garbage")], "client key"),
            (vec![("MARGE_MQTT_HOST", "b"), ("MARGE_MQTT_CA_FILE", "/ca"), ("MARGE_MQTT_CLIENT_CERT_FILE", "/ca"), ("MARGE_MQTT_CLIENT_KEY_FILE", "/key")], "client certificate and key"),
        ] {
            let e = settings(&bad).unwrap_err();
            assert!(e.contains(says), "{bad:?}: {e}");
        }
    }

    #[test]
    fn client_ids_are_random_base62() {
        let hub = Hub::new("t".into());
        let (a, b) = (random_client_id(&hub), random_client_id(&hub));
        assert_ne!(a, b);
        for id in [a, b] {
            assert_eq!(id.len(), 22, "{id}");
            assert!(id.bytes().all(|c| c.is_ascii_alphanumeric()), "{id}");
        }
    }
}

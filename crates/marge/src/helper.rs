//! Runtime store for the five YAML input helpers (`input_boolean`, `input_text`,
//! `input_number`, `input_select`, `input_datetime`), handling startup restore,
//! service calls, and live YAML reload.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use marge_core::helper::{
    HelperDomain, HelperError, InputBoolean, InputBooleanConfig, InputDatetime, InputDatetimeConfig, InputNumber,
    InputNumberConfig, InputSelect, InputSelectConfig, InputText, InputTextConfig, SetDatetimeArgs,
    load_input_booleans, load_input_datetimes, load_input_numbers, load_input_selects, load_input_texts,
};
use marge_core::{Context, State};
use serde_json::{Map, Value};

use crate::hub::{Change, Hub};
use crate::services::ServiceError;

/// Cap on helper YAML file size, matching `automation.rs` and `scene.rs`.
const LARGEST_FILE: u64 = 4 << 20;

/// HA `CONTEXT_RECENT_TIME_SECONDS`: entity reuses its last service context
/// for state writes/removals within 5 seconds.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

struct Live<T> {
    entity: T,
    last_context: Option<(Context, Instant)>,
}

impl<T> Live<T> {
    fn new(entity: T) -> Self {
        Self { entity, last_context: None }
    }

    fn recent_ctx(&self, now: Instant) -> Option<Context> {
        self.last_context
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < CONTEXT_RECENT)
            .map(|(c, _)| c.clone())
    }
}

/// Active input helpers across all five domains, guarded by a mutex on [`Hub`].
#[derive(Default)]
pub struct HelperStore {
    config_dir: Option<PathBuf>,
    booleans: IndexMap<String, Live<InputBoolean>>,
    texts: IndexMap<String, Live<InputText>>,
    numbers: IndexMap<String, Live<InputNumber>>,
    selects: IndexMap<String, Live<InputSelect>>,
    datetimes: IndexMap<String, Live<InputDatetime>>,
}

/// Parsed startup configurations for all five helper domains.
#[derive(Default)]
pub struct LoadedHelpers {
    pub booleans: Vec<InputBooleanConfig>,
    pub texts: Vec<InputTextConfig>,
    pub numbers: Vec<InputNumberConfig>,
    pub selects: Vec<InputSelectConfig>,
    pub datetimes: Vec<InputDatetimeConfig>,
}

fn read_text(dir: &Path, domain: HelperDomain) -> Result<String, String> {
    use std::io::Read;
    let path = dir.join(domain.file_name());
    let file = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if meta.len() > LARGEST_FILE {
        return Err(format!("{}: file is {} bytes (limit {LARGEST_FILE})", path.display(), meta.len()));
    }
    let mut buf = Vec::new();
    file.take(LARGEST_FILE + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() as u64 > LARGEST_FILE {
        return Err(format!("{}: file exceeds limit of {LARGEST_FILE} bytes", path.display()));
    }
    String::from_utf8(buf).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_if_present<T>(dir: &Path, domain: HelperDomain, load: impl Fn(&str) -> Result<Vec<T>, String>) -> Result<Vec<T>, String> {
    let path = dir.join(domain.file_name());
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = read_text(dir, domain)?;
    load(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Read all present `input_*.yaml` files from `dir` on startup.
pub fn read_all(dir: &Path) -> Result<LoadedHelpers, String> {
    Ok(LoadedHelpers {
        booleans: read_if_present(dir, HelperDomain::InputBoolean, load_input_booleans)?,
        texts: read_if_present(dir, HelperDomain::InputText, load_input_texts)?,
        numbers: read_if_present(dir, HelperDomain::InputNumber, load_input_numbers)?,
        selects: read_if_present(dir, HelperDomain::InputSelect, load_input_selects)?,
        datetimes: read_if_present(dir, HelperDomain::InputDatetime, load_input_datetimes)?,
    })
}

/// Populate initial helper entities on startup, restoring saved states when
/// `initial` is omitted, tracking them in `hub.restore`, and writing initial states.
pub fn init(hub: &Hub, loaded: LoadedHelpers, config_dir: Option<PathBuf>) {
    let now = hub.now();
    let tz = &hub.time_zone;
    let mut writes: Vec<(String, String, Map<String, Value>)> = Vec::new();
    {
        let mut store = hub.helpers.lock().expect("helpers lock");
        store.config_dir = config_dir;

        for cfg in loaded.booleans {
            let eid = format!("input_boolean.{}", cfg.object_id);
            let restored = hub.restore.last(&eid);
            let entity = InputBoolean::new(cfg, restored.as_ref().map(|s| s.state.as_str()));
            let (st, attrs) = entity.state_and_attrs();
            store.booleans.insert(eid.clone(), Live::new(entity));
            hub.restore.track(&eid);
            writes.push((eid, st, attrs));
        }
        for cfg in loaded.texts {
            let eid = format!("input_text.{}", cfg.object_id);
            let restored = hub.restore.last(&eid);
            let entity = InputText::new(cfg, restored.as_ref().map(|s| s.state.as_str()));
            let (st, attrs) = entity.state_and_attrs();
            store.texts.insert(eid.clone(), Live::new(entity));
            hub.restore.track(&eid);
            writes.push((eid, st, attrs));
        }
        for cfg in loaded.numbers {
            let eid = format!("input_number.{}", cfg.object_id);
            let restored = hub.restore.last(&eid);
            let entity = InputNumber::new(cfg, restored.as_ref().map(|s| s.state.as_str()));
            let (st, attrs) = entity.state_and_attrs();
            store.numbers.insert(eid.clone(), Live::new(entity));
            hub.restore.track(&eid);
            writes.push((eid, st, attrs));
        }
        for cfg in loaded.selects {
            let eid = format!("input_select.{}", cfg.object_id);
            let restored = hub.restore.last(&eid);
            let entity = InputSelect::new(cfg, restored.as_ref().map(|s| s.state.as_str()));
            let (st, attrs) = entity.state_and_attrs();
            store.selects.insert(eid.clone(), Live::new(entity));
            hub.restore.track(&eid);
            writes.push((eid, st, attrs));
        }
        for cfg in loaded.datetimes {
            let eid = format!("input_datetime.{}", cfg.object_id);
            let restored = hub.restore.last(&eid);
            let entity = InputDatetime::new(cfg, restored.as_ref().map(|s| s.state.as_str()), now, tz);
            let (st, attrs) = entity.state_and_attrs(tz);
            store.datetimes.insert(eid.clone(), Live::new(entity));
            hub.restore.track(&eid);
            writes.push((eid, st, attrs));
        }
    }
    for (eid, st, attrs) in writes {
        let _ = hub.set(&eid, &st, attrs, hub.context(None));
    }
}

fn map_err(e: HelperError) -> ServiceError {
    match e {
        HelperError::Invalid(m) => ServiceError::Invalid(m),
        HelperError::Validation(m) => ServiceError::Failed(m),
    }
}

fn matching_keys<T>(map: &IndexMap<String, Live<T>>, entity_ids: &[String]) -> Vec<String> {
    let all = entity_ids.iter().any(|e| e == "all");
    if all {
        map.keys().cloned().collect()
    } else {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for eid in entity_ids {
            if map.contains_key(eid) && seen.insert(eid.clone()) {
                out.push(eid.clone());
            }
        }
        out
    }
}

fn commit_writes(
    hub: &Hub,
    writes: Vec<(String, String, Map<String, Value>)>,
    context: &Context,
) -> Vec<Arc<State>> {
    let mut changed = Vec::new();
    for (eid, st, attrs) in writes {
        if let Ok((s, Change::Created | Change::Updated)) = hub.set(&eid, &st, attrs, context.clone()) {
            changed.push(s);
        }
    }
    changed
}

// --------------------------------------------------------------------------
// Entity service handlers

pub fn call_input_boolean(
    hub: &Hub,
    service: &str,
    entity_ids: &[String],
    context: &Context,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let now = Instant::now();
    let writes = {
        let mut store = hub.helpers.lock().expect("helpers lock");
        let keys = matching_keys(&store.booleans, entity_ids);
        let mut out = Vec::with_capacity(keys.len());
        for eid in keys {
            if let Some(live) = store.booleans.get_mut(&eid) {
                match service {
                    "turn_on" => live.entity.turn_on(),
                    "turn_off" => live.entity.turn_off(),
                    "toggle" => live.entity.toggle(),
                    _ => return Err(ServiceError::NotFound),
                }
                live.last_context = Some((context.clone(), now));
                let (st, attrs) = live.entity.state_and_attrs();
                out.push((eid, st, attrs));
            }
        }
        out
    };
    Ok(commit_writes(hub, writes, context))
}

pub fn call_input_text_set(
    hub: &Hub,
    entity_ids: &[String],
    value: String,
    context: &Context,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let now = Instant::now();
    let writes = {
        let mut store = hub.helpers.lock().expect("helpers lock");
        let keys = matching_keys(&store.texts, entity_ids);
        let mut out = Vec::new();
        for eid in keys {
            if let Some(live) = store.texts.get_mut(&eid) {
                live.last_context = Some((context.clone(), now));
                if live.entity.set_value(value.clone()) {
                    let (st, attrs) = live.entity.state_and_attrs();
                    out.push((eid, st, attrs));
                } else {
                    tracing::warn!(entity_id = %eid, "Invalid value for input_text.set_value");
                }
            }
        }
        out
    };
    Ok(commit_writes(hub, writes, context))
}

pub fn call_input_number(
    hub: &Hub,
    service: &str,
    entity_ids: &[String],
    value: Option<f64>,
    context: &Context,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let now = Instant::now();
    let (writes, err) = {
        let mut store = hub.helpers.lock().expect("helpers lock");
        let keys = matching_keys(&store.numbers, entity_ids);
        let mut out = Vec::with_capacity(keys.len());
        let mut err = None;
        for eid in keys {
            if let Some(live) = store.numbers.get_mut(&eid) {
                live.last_context = Some((context.clone(), now));
                let res = match service {
                    "set_value" => match value {
                        Some(v) => live.entity.set_value(v).map_err(map_err),
                        None => Err(ServiceError::Invalid("required key not provided @ data['value']".into())),
                    },
                    "increment" => {
                        live.entity.increment();
                        Ok(())
                    }
                    "decrement" => {
                        live.entity.decrement();
                        Ok(())
                    }
                    _ => Err(ServiceError::NotFound),
                };
                match res {
                    Ok(()) => {
                        let (st, attrs) = live.entity.state_and_attrs();
                        out.push((eid, st, attrs));
                    }
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
        }
        (out, err)
    };
    let changed = commit_writes(hub, writes, context);
    if let Some(e) = err {
        return Err(e);
    }
    Ok(changed)
}

pub fn call_input_select(
    hub: &Hub,
    service: &str,
    entity_ids: &[String],
    option: Option<String>,
    options: Option<Vec<String>>,
    cycle: bool,
    context: &Context,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let now = Instant::now();
    let (writes, err) = {
        let mut store = hub.helpers.lock().expect("helpers lock");
        let keys = matching_keys(&store.selects, entity_ids);
        let mut out = Vec::with_capacity(keys.len());
        let mut err = None;
        for eid in keys {
            if let Some(live) = store.selects.get_mut(&eid) {
                live.last_context = Some((context.clone(), now));
                let res = match service {
                    "select_option" => match option.clone() {
                        Some(opt) => live.entity.select_option(opt).map_err(map_err),
                        None => Err(ServiceError::Invalid("required key not provided @ data['option']".into())),
                    },
                    "select_first" => {
                        live.entity.select_first();
                        Ok(())
                    }
                    "select_last" => {
                        live.entity.select_last();
                        Ok(())
                    }
                    "select_next" => {
                        live.entity.select_next(cycle);
                        Ok(())
                    }
                    "select_previous" => {
                        live.entity.select_previous(cycle);
                        Ok(())
                    }
                    "set_options" => match options.clone() {
                        Some(opts) => live.entity.set_options(opts).map_err(map_err),
                        None => Err(ServiceError::Invalid("required key not provided @ data['options']".into())),
                    },
                    _ => Err(ServiceError::NotFound),
                };
                match res {
                    Ok(()) => {
                        let (st, attrs) = live.entity.state_and_attrs();
                        out.push((eid, st, attrs));
                    }
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
        }
        (out, err)
    };
    let changed = commit_writes(hub, writes, context);
    if let Some(e) = err {
        return Err(e);
    }
    Ok(changed)
}

pub fn call_input_datetime_set(
    hub: &Hub,
    entity_ids: &[String],
    args: SetDatetimeArgs,
    context: &Context,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let now = Instant::now();
    let tz = &hub.time_zone;
    let (writes, err) = {
        let mut store = hub.helpers.lock().expect("helpers lock");
        let keys = matching_keys(&store.datetimes, entity_ids);
        let mut out = Vec::with_capacity(keys.len());
        let mut err = None;
        for eid in keys {
            if let Some(live) = store.datetimes.get_mut(&eid) {
                live.last_context = Some((context.clone(), now));
                match live.entity.set_datetime(args.clone(), tz).map_err(map_err) {
                    Ok(()) => {
                        let (st, attrs) = live.entity.state_and_attrs(tz);
                        out.push((eid, st, attrs));
                    }
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
        }
        (out, err)
    };
    let changed = commit_writes(hub, writes, context);
    if let Some(e) = err {
        return Err(e);
    }
    Ok(changed)
}

// --------------------------------------------------------------------------
// Reload

struct ReloadSet {
    eid: String,
    state: String,
    attrs: Map<String, Value>,
    ctx: Option<Context>,
}

struct ReloadOps {
    remove: Vec<(String, Option<Context>)>,
    set: Vec<ReloadSet>,
}

trait HelperOps<C>: Sized {
    const DOMAIN: HelperDomain;
    fn object_id(cfg: &C) -> &str;
    fn from_config(cfg: C, restored: Option<&str>, hub: &Hub) -> Self;
    fn apply_config(&mut self, cfg: C);
    fn render(&self, hub: &Hub) -> (String, Map<String, Value>);
}

impl HelperOps<InputBooleanConfig> for InputBoolean {
    const DOMAIN: HelperDomain = HelperDomain::InputBoolean;
    fn object_id(cfg: &InputBooleanConfig) -> &str { &cfg.object_id }
    fn from_config(cfg: InputBooleanConfig, restored: Option<&str>, _hub: &Hub) -> Self { Self::new(cfg, restored) }
    fn apply_config(&mut self, cfg: InputBooleanConfig) { self.update_config(cfg); }
    fn render(&self, _hub: &Hub) -> (String, Map<String, Value>) { self.state_and_attrs() }
}

impl HelperOps<InputTextConfig> for InputText {
    const DOMAIN: HelperDomain = HelperDomain::InputText;
    fn object_id(cfg: &InputTextConfig) -> &str { &cfg.object_id }
    fn from_config(cfg: InputTextConfig, restored: Option<&str>, _hub: &Hub) -> Self { Self::new(cfg, restored) }
    fn apply_config(&mut self, cfg: InputTextConfig) { self.update_config(cfg); }
    fn render(&self, _hub: &Hub) -> (String, Map<String, Value>) { self.state_and_attrs() }
}

impl HelperOps<InputNumberConfig> for InputNumber {
    const DOMAIN: HelperDomain = HelperDomain::InputNumber;
    fn object_id(cfg: &InputNumberConfig) -> &str { &cfg.object_id }
    fn from_config(cfg: InputNumberConfig, restored: Option<&str>, _hub: &Hub) -> Self { Self::new(cfg, restored) }
    fn apply_config(&mut self, cfg: InputNumberConfig) { self.update_config(cfg); }
    fn render(&self, _hub: &Hub) -> (String, Map<String, Value>) { self.state_and_attrs() }
}

impl HelperOps<InputSelectConfig> for InputSelect {
    const DOMAIN: HelperDomain = HelperDomain::InputSelect;
    fn object_id(cfg: &InputSelectConfig) -> &str { &cfg.object_id }
    fn from_config(cfg: InputSelectConfig, restored: Option<&str>, _hub: &Hub) -> Self { Self::new(cfg, restored) }
    fn apply_config(&mut self, cfg: InputSelectConfig) { self.update_config(cfg); }
    fn render(&self, _hub: &Hub) -> (String, Map<String, Value>) { self.state_and_attrs() }
}

impl HelperOps<InputDatetimeConfig> for InputDatetime {
    const DOMAIN: HelperDomain = HelperDomain::InputDatetime;
    fn object_id(cfg: &InputDatetimeConfig) -> &str { &cfg.object_id }
    fn from_config(cfg: InputDatetimeConfig, restored: Option<&str>, hub: &Hub) -> Self {
        Self::new(cfg, restored, hub.now(), &hub.time_zone)
    }
    fn apply_config(&mut self, cfg: InputDatetimeConfig) { self.update_config(cfg); }
    fn render(&self, hub: &Hub) -> (String, Map<String, Value>) { self.state_and_attrs(&hub.time_zone) }
}

fn sync_collection<C, E: HelperOps<C>>(
    hub: &Hub,
    map: &mut IndexMap<String, Live<E>>,
    configs: Vec<C>,
) -> ReloadOps {
    let now = Instant::now();
    let prefix = E::DOMAIN.as_str();
    let mut old = std::mem::take(map);
    let mut new_map: IndexMap<String, Live<E>> = IndexMap::with_capacity(configs.len());
    let mut set = Vec::new();

    for cfg in configs {
        let eid = format!("{prefix}.{}", E::object_id(&cfg));
        if let Some(mut live) = old.shift_remove(&eid) {
            let ctx = live.recent_ctx(now);
            live.entity.apply_config(cfg);
            let (state, attrs) = live.entity.render(hub);
            new_map.insert(eid.clone(), live);
            set.push(ReloadSet { eid, state, attrs, ctx });
        } else {
            let restored = hub.restore.last(&eid);
            let entity = E::from_config(cfg, restored.as_ref().map(|s| s.state.as_str()), hub);
            let (state, attrs) = entity.render(hub);
            new_map.insert(eid.clone(), Live::new(entity));
            hub.restore.track(&eid);
            set.push(ReloadSet { eid, state, attrs, ctx: None });
        }
    }

    let mut remove = Vec::with_capacity(old.len());
    for (old_eid, old_live) in old {
        hub.restore.untrack(&old_eid);
        remove.push((old_eid, old_live.recent_ctx(now)));
    }

    *map = new_map;
    ReloadOps { remove, set }
}

/// Reload one helper domain from its `<domain>.yaml` file.
pub async fn reload(hub: &Hub, domain: HelperDomain) -> Result<Vec<Arc<State>>, ServiceError> {
    let dir = {
        let store = hub.helpers.lock().expect("helpers lock");
        store.config_dir.clone()
    };
    let Some(d) = dir else {
        return Err(ServiceError::Failed(
            "MARGE_CONFIG_DIR is not set, so there is nothing to reload".into(),
        ));
    };
    let text = tokio::task::spawn_blocking(move || read_text(&d, domain))
        .await
        .map_err(|_| ServiceError::Internal)?
        .map_err(ServiceError::Failed)?;

    let ops = match domain {
        HelperDomain::InputBoolean => {
            let configs = load_input_booleans(&text).map_err(ServiceError::Failed)?;
            let mut store = hub.helpers.lock().expect("helpers lock");
            sync_collection(hub, &mut store.booleans, configs)
        }
        HelperDomain::InputText => {
            let configs = load_input_texts(&text).map_err(ServiceError::Failed)?;
            let mut store = hub.helpers.lock().expect("helpers lock");
            sync_collection(hub, &mut store.texts, configs)
        }
        HelperDomain::InputNumber => {
            let configs = load_input_numbers(&text).map_err(ServiceError::Failed)?;
            let mut store = hub.helpers.lock().expect("helpers lock");
            sync_collection(hub, &mut store.numbers, configs)
        }
        HelperDomain::InputSelect => {
            let configs = load_input_selects(&text).map_err(ServiceError::Failed)?;
            let mut store = hub.helpers.lock().expect("helpers lock");
            sync_collection(hub, &mut store.selects, configs)
        }
        HelperDomain::InputDatetime => {
            let configs = load_input_datetimes(&text).map_err(ServiceError::Failed)?;
            let mut store = hub.helpers.lock().expect("helpers lock");
            sync_collection(hub, &mut store.datetimes, configs)
        }
    };

    for (eid, recent_ctx) in ops.remove {
        hub.remove(&eid, recent_ctx.unwrap_or_else(|| hub.context(None)));
    }
    for s in ops.set {
        let _ = hub.set(&s.eid, &s.state, s.attrs, s.ctx.unwrap_or_else(|| hub.context(None)));
    }
    Ok(Vec::new())
}

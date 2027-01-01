//! Runtime scene store (`scenes.yaml`, `scene.turn_on`, `scene.apply`,
//! `scene.create`, `scene.delete`, `scene.reload`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use marge_core::scene::{SceneConfig, SceneEntityState, load_scenes, reproduce_state, scene_entity_id};
use marge_core::{Context, Event, EventData, State};
use serde_json::{Map, Value, json};

use crate::hub::{Change, Hub};
use crate::services::{self, ServiceError};

/// Cap on `scenes.yaml` size, matching `automation.rs`'s `LARGEST_FILE`.
const LARGEST_FILE: u64 = 4 << 20;

/// HA `CONTEXT_RECENT_TIME_SECONDS`: entity reuses its last service context
/// for state writes/removals within 5 seconds.
const CONTEXT_RECENT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct LiveScene {
    config: SceneConfig,
    from_service: bool,
    last_activated: Option<String>,
    last_context: Option<(Context, Instant)>,
}

#[derive(Clone, Debug)]
struct RegEntry {
    entity_id: String,
    name: String,
    icon: Option<String>,
}

/// Active scenes and `id`-bearing scene registry, guarded by a mutex on [`Hub`].
#[derive(Default)]
pub struct SceneStore {
    config_dir: Option<PathBuf>,
    scenes: IndexMap<String, LiveScene>,
    /// `unique_id` -> registry metadata (so removed YAML scenes with `id` become
    /// `unavailable` + `restored: true` on `scene.reload`, matching HA).
    registry: IndexMap<String, RegEntry>,
    /// Last non-unknown state per `scene.<id>` (mirrors HA `RestoreStateData`
    /// when a scene entity is removed and later re-added with the same entity_id).
    restored_states: HashMap<String, String>,
}

/// Read `scenes.yaml` from `dir`.
pub fn read_file(dir: &Path) -> Result<Vec<SceneConfig>, String> {
    let path = dir.join("scenes.yaml");
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > LARGEST_FILE {
        return Err(format!("{}: file is {} bytes (limit {LARGEST_FILE})", path.display(), meta.len()));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    load_scenes(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn scene_attributes(cfg: &SceneConfig) -> Map<String, Value> {
    let mut a = Map::new();
    let entity_ids: Vec<&str> = cfg.entities.iter().map(|e| e.entity_id.as_str()).collect();
    a.insert("entity_id".into(), json!(entity_ids));
    if let Some(id) = &cfg.id {
        a.insert("id".into(), json!(id));
    }
    if let Some(icon) = &cfg.icon {
        a.insert("icon".into(), json!(icon));
    }
    if !cfg.name.is_empty() {
        a.insert("friendly_name".into(), json!(cfg.name));
    }
    a
}

fn restored_attributes(reg: &RegEntry) -> Map<String, Value> {
    let mut a = Map::new();
    a.insert("restored".into(), Value::Bool(true));
    if !reg.name.is_empty() {
        a.insert("friendly_name".into(), json!(reg.name));
    }
    if let Some(icon) = &reg.icon {
        a.insert("icon".into(), json!(icon));
    }
    a.insert("supported_features".into(), json!(0));
    a
}

/// Populate initial scenes on startup and write their initial `"unknown"` states.
pub fn init(hub: &Hub, scenes: Vec<SceneConfig>, config_dir: Option<PathBuf>) {
    let mut store = hub.scenes.lock().expect("scenes lock");
    store.config_dir = config_dir;
    let writes = apply_yaml_scenes(&mut store, scenes, false);
    drop(store);
    for (eid, state, attrs) in writes.set {
        let _ = hub.set(&eid, &state, attrs, hub.context(None));
    }
}

struct SyncWrites {
    remove: Vec<(String, Option<Context>)>,
    set: Vec<(String, String, Map<String, Value>)>,
}

fn apply_yaml_scenes(store: &mut SceneStore, configs: Vec<SceneConfig>, is_reload: bool) -> SyncWrites {
    let old_scenes = std::mem::take(&mut store.scenes);
    let mut new_scenes: IndexMap<String, LiveScene> = IndexMap::new();
    let mut reg_entity_ids: HashSet<String> =
        store.registry.values().map(|r| r.entity_id.clone()).collect();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for cfg in configs {
        let eid = if let Some(uid) = &cfg.id {
            if !seen_ids.insert(uid.clone()) {
                tracing::warn!(id = %uid, name = %cfg.name, "duplicate scene id ignored");
                continue;
            }
            if let Some(entry) = store.registry.get_mut(uid) {
                entry.name = cfg.name.clone();
                entry.icon = cfg.icon.clone();
                entry.entity_id.clone()
            } else {
                let eid = scene_entity_id(&cfg.name, Some(uid), |cand| {
                    new_scenes.contains_key(cand) || reg_entity_ids.contains(cand)
                });
                reg_entity_ids.insert(eid.clone());
                store.registry.insert(
                    uid.clone(),
                    RegEntry { entity_id: eid.clone(), name: cfg.name.clone(), icon: cfg.icon.clone() },
                );
                eid
            }
        } else {
            scene_entity_id(&cfg.name, None, |cand| {
                new_scenes.contains_key(cand) || reg_entity_ids.contains(cand)
            })
        };
        let last_activated = old_scenes
            .get(&eid)
            .and_then(|old| old.last_activated.clone())
            .or_else(|| store.restored_states.get(&eid).cloned());
        new_scenes.insert(
            eid,
            LiveScene { config: cfg, from_service: false, last_activated, last_context: None },
        );
    }

    let mut remove = Vec::new();
    let mut set = Vec::new();
    let now = Instant::now();

    if is_reload {
        for (old_eid, old_live) in &old_scenes {
            if !new_scenes.contains_key(old_eid) {
                if let Some(ts) = &old_live.last_activated {
                    store.restored_states.insert(old_eid.clone(), ts.clone());
                }
                if let Some(uid) = &old_live.config.id
                    && let Some(reg) = store.registry.get(uid)
                {
                    set.push((old_eid.clone(), "unavailable".into(), restored_attributes(reg)));
                } else {
                    let recent_ctx = old_live
                        .last_context
                        .as_ref()
                        .filter(|(_, at)| now.saturating_duration_since(*at) < CONTEXT_RECENT)
                        .map(|(c, _)| c.clone());
                    remove.push((old_eid.clone(), recent_ctx));
                }
            }
        }
    }

    for (eid, live) in &new_scenes {
        let state = live.last_activated.clone().unwrap_or_else(|| "unknown".into());
        set.push((eid.clone(), state, scene_attributes(&live.config)));
    }

    store.scenes = new_scenes;
    SyncWrites { remove, set }
}

/// Reproduce `entities` by issuing domain service calls via `services::call_inner`.
pub async fn reproduce_entities(
    hub: &Hub,
    entities: &[SceneEntityState],
    transition: Option<f64>,
    context: &Context,
    in_automation: bool,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let mut changed = Vec::new();
    for target in entities {
        let cur = hub.get(&target.entity_id);
        let cur_ref = cur.as_ref().map(|s| (s.state.as_str(), &s.attributes));
        let calls = reproduce_state(target, cur_ref, transition);
        for c in calls {
            if in_automation && matches!(c.domain.as_str(), "automation" | "script") {
                return Err(ServiceError::Unimplemented(format!(
                    "reproducing {}.{} from an automation action",
                    c.domain, c.service
                )));
            }
            match Box::pin(services::call_inner(
                hub,
                &c.domain,
                &c.service,
                c.data,
                context.clone(),
                in_automation,
            ))
            .await
            {
                Ok(states) => changed.extend(states),
                Err(ServiceError::Invalid(msg)) if c.domain == "input_number" && c.service == "set_value" => {
                    tracing::warn!(entity_id = %target.entity_id, error = %msg, "ignoring out-of-range input_number in scene reproduce_state");
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(changed)
}

/// Execute `scene.turn_on`.
pub async fn turn_on(
    hub: &Hub,
    entity_ids: &[String],
    transition: Option<f64>,
    context: &Context,
    in_automation: bool,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let all = entity_ids.iter().any(|e| e == "all");
    let now_ts = hub.now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    let now_inst = Instant::now();

    let targets: Vec<(String, Map<String, Value>, Vec<SceneEntityState>)> = {
        let mut store = hub.scenes.lock().expect("scenes lock");
        let mut out = Vec::new();
        for (eid, live) in store.scenes.iter_mut() {
            if all || entity_ids.contains(eid) {
                live.last_activated = Some(now_ts.clone());
                live.last_context = Some((context.clone(), now_inst));
                out.push((eid.clone(), scene_attributes(&live.config), live.config.entities.clone()));
            }
        }
        for (eid, _, _) in &out {
            store.restored_states.insert(eid.clone(), now_ts.clone());
        }
        out
    };

    let mut changed = Vec::new();
    for (eid, attrs, entities) in targets {
        if let Ok((st, Change::Created | Change::Updated)) = hub.set(&eid, &now_ts, attrs, context.clone()) {
            changed.push(st);
        }
        let sub = reproduce_entities(hub, &entities, transition, context, in_automation).await?;
        changed.extend(sub);
    }
    Ok(changed)
}

/// Execute `scene.create`.
pub fn create(
    hub: &Hub,
    scene_id: String,
    mut entities: Vec<SceneEntityState>,
    snapshot_entities: Vec<String>,
) -> Result<Vec<Arc<State>>, ServiceError> {
    let mut seen: HashSet<String> = entities.iter().map(|e| e.entity_id.clone()).collect();
    for eid in snapshot_entities {
        if !seen.insert(eid.clone()) {
            continue;
        }
        match hub.get(&eid) {
            Some(st) => entities.push(SceneEntityState {
                entity_id: st.entity_id.clone(),
                state: st.state.clone(),
                attributes: st.attributes.clone(),
            }),
            None => {
                tracing::warn!(entity_id = %eid, "Entity not found for scene.create snapshot_entities");
            }
        }
    }
    if entities.is_empty() {
        tracing::warn!(scene_id = %scene_id, "Empty scenes are not allowed");
        return Ok(Vec::new());
    }
    let requested_eid = format!("scene.{scene_id}");
    let cfg = SceneConfig { id: None, name: scene_id.clone(), icon: None, entities };
    let attrs = scene_attributes(&cfg);
    let (entity_id, replaced_dynamic, initial_state) = {
        let mut store = hub.scenes.lock().expect("scenes lock");
        if let Some(existing) = store.scenes.get(&requested_eid) {
            if !existing.from_service {
                tracing::warn!(entity_id = %requested_eid, "Scene already exists and was not created with scene.create");
                return Ok(Vec::new());
            }
            let restored = store.restored_states.get(&requested_eid).cloned();
            store.scenes.insert(
                requested_eid.clone(),
                LiveScene { config: cfg, from_service: true, last_activated: restored.clone(), last_context: None },
            );
            (requested_eid, true, restored.unwrap_or_else(|| "unknown".into()))
        } else {
            let reg_eids: HashSet<String> = store.registry.values().map(|r| r.entity_id.clone()).collect();
            let entity_id = if reg_eids.contains(&requested_eid) {
                scene_entity_id(&scene_id, None, |cand| {
                    store.scenes.contains_key(cand) || reg_eids.contains(cand)
                })
            } else {
                requested_eid
            };
            let restored = store.restored_states.get(&entity_id).cloned();
            store.scenes.insert(
                entity_id.clone(),
                LiveScene { config: cfg, from_service: true, last_activated: restored.clone(), last_context: None },
            );
            (entity_id, false, restored.unwrap_or_else(|| "unknown".into()))
        }
    };
    if replaced_dynamic {
        hub.remove(&entity_id, hub.context(None));
    }
    let _ = hub.set(&entity_id, &initial_state, attrs, hub.context(None));
    Ok(Vec::new())
}

/// Execute `scene.delete`.
pub fn delete(hub: &Hub, entity_ids: &[String]) -> Result<Vec<Arc<State>>, ServiceError> {
    let to_remove: Vec<String> = {
        let mut store = hub.scenes.lock().expect("scenes lock");
        for eid in entity_ids {
            if eid == "all" {
                continue;
            }
            match store.scenes.get(eid) {
                None => return Err(ServiceError::Failed(format!("{eid} is not a valid entity ID of a scene"))),
                Some(live) if !live.from_service => {
                    return Err(ServiceError::Failed(format!(
                        "The scene {eid} is not created with action `scene.create`"
                    )));
                }
                Some(_) => {}
            }
        }
        let mut removed = Vec::with_capacity(entity_ids.len());
        for eid in entity_ids {
            if eid == "all" {
                continue;
            }
            if store.scenes.shift_remove(eid).is_some() {
                removed.push(eid.clone());
            }
        }
        removed
    };
    for eid in to_remove {
        hub.remove(&eid, hub.context(None));
    }
    Ok(Vec::new())
}

/// Execute `scene.reload`.
pub async fn reload(hub: &Hub, context: &Context) -> Result<Vec<Arc<State>>, ServiceError> {
    let dir = {
        let store = hub.scenes.lock().expect("scenes lock");
        store.config_dir.clone()
    };
    let Some(d) = dir else {
        return Err(ServiceError::Failed(
            "MARGE_CONFIG_DIR is not set, so there is nothing to reload".into(),
        ));
    };
    let configs = tokio::task::spawn_blocking(move || read_file(&d))
        .await
        .map_err(|_| ServiceError::Internal)?
        .map_err(ServiceError::Failed)?;
    let writes = {
        let mut store = hub.scenes.lock().expect("scenes lock");
        apply_yaml_scenes(&mut store, configs, true)
    };
    for (eid, recent_ctx) in writes.remove {
        hub.remove(&eid, recent_ctx.unwrap_or_else(|| hub.context(None)));
    }
    for (eid, state, attrs) in writes.set {
        let _ = hub.set(&eid, &state, attrs, hub.context(None));
    }
    hub.fire(Event {
        event_type: "scene_reloaded".into(),
        data: EventData::Custom(json!({})),
        origin: "LOCAL",
        time_fired: hub.now(),
        context: context.clone(),
    });
    Ok(Vec::new())
}

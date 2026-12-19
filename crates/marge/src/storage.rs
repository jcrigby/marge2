//! What Marge keeps between runs: the files in its storage directory, and
//! the states it saves for entities to take back after a restart.
//!
//! Each file is JSON, `{"version": 1, "data": ...}`, written to a temporary
//! file, flushed to disk and renamed over the old one, so a crash leaves the
//! old file or the new one and never half of either. A file that cannot be
//! read is moved aside as `<name>.corrupt` and Marge starts without it,
//! saying so.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Duration, Utc};
use marge_core::State;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::hub::Hub;

const VERSION: u64 = 1;

pub struct Storage {
    dir: PathBuf,
}

impl Storage {
    /// The storage directory, created if need be.
    pub fn open(dir: PathBuf) -> Result<Storage, String> {
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Storage { dir })
    }

    /// The data of file `name`. None when there is none yet, or when it
    /// cannot be read, which is reported.
    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let path = self.dir.join(name);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                eprintln!("storage {}: cannot be read: {e}; starting without it", path.display());
                return None;
            }
        };
        #[derive(Deserialize)]
        struct File<T> {
            version: u64,
            data: T,
        }
        match serde_json::from_str::<File<T>>(&text) {
            Ok(f) if f.version == VERSION => Some(f.data),
            Ok(f) => {
                eprintln!("storage {}: version {} is not {VERSION}; starting without it", path.display(), f.version);
                None
            }
            Err(e) => {
                let aside = self.dir.join(format!("{name}.corrupt"));
                let moved = fs::rename(&path, &aside).is_ok();
                eprintln!(
                    "storage {}: cannot be read ({e}); starting without it{}",
                    path.display(),
                    if moved { format!(", and it is kept as {}", aside.display()) } else { String::new() }
                );
                None
            }
        }
    }

    /// Replace file `name` with `data`, whole or not at all.
    pub fn save<T: Serialize>(&self, name: &str, data: &T) -> Result<(), String> {
        let path = self.dir.join(name);
        let tmp = self.dir.join(format!("{name}.tmp"));
        let text = serde_json::to_vec(&json!({"version": VERSION, "data": data})).map_err(|e| e.to_string())?;
        let write = || -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&text)?;
            f.sync_all()?;
            fs::rename(&tmp, &path)?;
            fs::File::open(&self.dir)?.sync_all()
        };
        write().map_err(|e| format!("storage {}: cannot be written: {e}", path.display()))
    }
}

/// A state as saved, for its entity to take back after a restart.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Saved {
    pub state: String,
    pub attributes: Map<String, Value>,
    /// When it was last saved for an entity that was there.
    saved_at: String,
}

/// Saved states not taken back by any entity are dropped after a week, as
/// on the oracle.
const EXPIRY_DAYS: i64 = 7;

const RESTORE_FILE: &str = "restore_state";

/// The states entities take back after a restart.
///
/// Entities take them from the states saved when Marge last stopped, which
/// do not change while it runs: an entity set up again later in the run,
/// as by a new discovery payload, takes the same saved state again. Only
/// the regular save, every [`SNAPSHOT_EVERY`], and the save at shutdown
/// replace them, as on the oracle. The file is also written soon after any
/// saved entity changes, so a crash loses little; that write leaves the
/// states entities take alone.
#[derive(Default)]
pub struct Restore {
    storage: Option<Arc<Storage>>,
    /// The saved states entities take back, by entity id.
    snapshot: RwLock<HashMap<String, Saved>>,
    /// Entities whose states are saved.
    tracked: Mutex<HashSet<String>>,
    /// The states last written for them, to tell when to write again.
    written: Mutex<HashMap<String, Arc<State>>>,
}

/// How often the saved states entities take back are replaced.
pub const SNAPSHOT_EVERY: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How soon a change to a saved entity reaches the file.
pub const FLUSH_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// When saved states reach their file, set by `MARGE_SAVE_STATES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveStates {
    /// `on-change`, the default: also within [`FLUSH_EVERY`] of a saved
    /// entity changing, so a crash loses at most that much.
    OnChange,
    /// `ha`: only every [`SNAPSHOT_EVERY`] and at shutdown, as Home
    /// Assistant saves them, so after a crash both come back alike.
    Ha,
}

impl SaveStates {
    /// The setting's value; unset or empty means the default.
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("") {
            "" | "on-change" => Ok(Self::OnChange),
            "ha" => Ok(Self::Ha),
            other => Err(format!("MARGE_SAVE_STATES must be on-change or ha, not {other:?}")),
        }
    }
}

impl Restore {
    pub fn new(storage: Option<Arc<Storage>>) -> Restore {
        let snapshot = storage.as_ref().and_then(|s| s.load(RESTORE_FILE)).unwrap_or_default();
        Restore { storage, snapshot: RwLock::new(snapshot), ..Restore::default() }
    }

    /// The state `entity_id` had when Marge last stopped.
    pub fn last(&self, entity_id: &str) -> Option<Saved> {
        self.snapshot.read().unwrap_or_else(|e| e.into_inner()).get(entity_id).cloned()
    }

    /// Save `entity_id`'s state from now on.
    pub fn track(&self, entity_id: &str) {
        self.tracked.lock().unwrap_or_else(|e| e.into_inner()).insert(entity_id.to_string());
    }

    /// Stop saving `entity_id`'s state: it is gone. What was saved for it
    /// before is kept until it expires.
    pub fn untrack(&self, entity_id: &str) {
        self.tracked.lock().unwrap_or_else(|e| e.into_inner()).remove(entity_id);
    }

    /// Write the file if a saved entity changed since it was last written.
    pub fn flush(&self, hub: &Hub) {
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        let changed = tracked.len() != written.len()
            || tracked.iter().any(|id| match (hub.get(id), written.get(id)) {
                (Some(now), Some(then)) => !Arc::ptr_eq(&now, then),
                (None, None) => false,
                _ => true,
            });
        drop(written);
        if changed {
            self.save(hub, false);
        }
    }

    /// Write every saved entity's state, with what is kept for entities not
    /// here. With `snapshot`, entities set up from now on take these.
    pub fn save(&self, hub: &Hub, snapshot: bool) {
        let Some(storage) = &self.storage else { return };
        let now = Utc::now();
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut out: HashMap<String, Saved> = HashMap::new();
        let mut written = HashMap::new();
        for id in &tracked {
            if let Some(state) = hub.get(id) {
                out.insert(id.clone(), Saved {
                    state: state.state.clone(),
                    attributes: state.attributes.clone(),
                    saved_at: now.to_rfc3339(),
                });
                written.insert(id.clone(), state);
            }
        }
        let oldest = now - Duration::days(EXPIRY_DAYS);
        for (id, saved) in self.snapshot.read().unwrap_or_else(|e| e.into_inner()).iter() {
            let fresh = DateTime::parse_from_rfc3339(&saved.saved_at).is_ok_and(|t| t > oldest);
            if fresh && !out.contains_key(id) {
                out.insert(id.clone(), saved.clone());
            }
        }
        if let Err(e) = storage.save(RESTORE_FILE, &out) {
            eprintln!("{e}");
            return;
        }
        *self.written.lock().unwrap_or_else(|e| e.into_inner()) = written;
        if snapshot {
            *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("marge-storage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_file_round_trips_and_a_bad_one_is_kept_aside() {
        let d = dir("roundtrip");
        let s = Storage::open(d.clone()).unwrap();
        assert_eq!(s.load::<Vec<u32>>("x"), None);
        s.save("x", &vec![1u32, 2]).unwrap();
        assert_eq!(s.load::<Vec<u32>>("x"), Some(vec![1, 2]));
        assert!(!d.join("x.tmp").exists());
        fs::write(d.join("x"), b"{\"version\": 1, \"da").unwrap();
        assert_eq!(s.load::<Vec<u32>>("x"), None);
        assert!(d.join("x.corrupt").exists() && !d.join("x").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_save_setting_takes_two_values_and_refuses_others() {
        assert_eq!(SaveStates::parse(None), Ok(SaveStates::OnChange));
        assert_eq!(SaveStates::parse(Some("")), Ok(SaveStates::OnChange));
        assert_eq!(SaveStates::parse(Some("on-change")), Ok(SaveStates::OnChange));
        assert_eq!(SaveStates::parse(Some("ha")), Ok(SaveStates::Ha));
        for bad in ["HA", "onchange", " ha", "off"] {
            assert!(SaveStates::parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn saved_states_are_taken_from_the_snapshot_only() {
        let d = dir("restore");
        let storage = Arc::new(Storage::open(d.clone()).unwrap());
        let hub = Hub::new("t".into());
        let restore = Restore::new(Some(storage.clone()));
        restore.track("switch.a");
        hub.set("switch.a", "on", Map::new(), marge_core::Context::new(None)).unwrap();
        restore.flush(&hub);
        // Written, but not what entities take until a snapshot save.
        assert!(restore.last("switch.a").is_none());
        assert_eq!(Restore::new(Some(storage.clone())).last("switch.a").map(|s| s.state), Some("on".into()));
        hub.set("switch.a", "off", Map::new(), marge_core::Context::new(None)).unwrap();
        restore.save(&hub, true);
        assert_eq!(restore.last("switch.a").map(|s| s.state), Some("off".into()));
        // Gone entities keep what was saved for them.
        restore.untrack("switch.a");
        restore.save(&hub, true);
        assert_eq!(Restore::new(Some(storage)).last("switch.a").map(|s| s.state), Some("off".into()));
        let _ = fs::remove_dir_all(&d);
    }
}

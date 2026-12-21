//! What Marge keeps between runs: the files in its storage directory, and
//! the states it saves for entities to take back after a restart.
//!
//! Each file is JSON, `{"version": 1, "data": ...}`, written to a temporary
//! file, flushed to disk and renamed over the old one, so a crash leaves the
//! old file or the new one and never half of either. A file that is not
//! valid JSON is moved aside as `<name>.corrupt` and Marge starts without
//! it, saying so. A file of another version, or one that cannot be read for
//! any reason but not being there, stops Marge at start: starting without
//! it would overwrite it at the next save. One Marge at a time may use a
//! storage directory.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Duration};
use marge_core::State;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::hub::Hub;

const VERSION: u64 = 1;

pub struct Storage {
    dir: PathBuf,
    /// Held for the life of the process: the directory's lock.
    _lock: fs::File,
    /// The newest write made to each file, by sequence number. Writes are
    /// made one at a time, and one older than what a file holds is dropped.
    written: Mutex<HashMap<String, u64>>,
    next: AtomicU64,
    /// The last write failed; the next failure is not logged again.
    failing: AtomicBool,
}

/// Why the storage directory cannot be had.
#[derive(Debug)]
pub enum OpenError {
    /// Another Marge holds it, perhaps one still stopping: worth a retry.
    Busy(String),
    /// It cannot be used as it is.
    Unusable(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::Busy(m) | OpenError::Unusable(m) => f.write_str(m),
        }
    }
}

/// A file's new contents, taken at one moment, to be written later and
/// perhaps on another thread.
pub struct Prepared {
    name: String,
    seq: u64,
    bytes: Vec<u8>,
}

impl Storage {
    /// The storage directory, created if need be, and locked against
    /// another Marge.
    pub fn open(dir: PathBuf) -> Result<Storage, OpenError> {
        let unusable = OpenError::Unusable;
        fs::create_dir_all(&dir).map_err(|e| unusable(format!("{}: {e}", dir.display())))?;
        let lock_path = dir.join("lock");
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| unusable(format!("{}: {e}", lock_path.display())))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => OpenError::Busy(format!("{}: another Marge is using it", dir.display())),
            fs::TryLockError::Error(e) => unusable(format!("{}: {e}", lock_path.display())),
        })?;
        Ok(Storage { dir, _lock: lock, written: Mutex::default(), next: AtomicU64::new(0), failing: AtomicBool::new(false) })
    }

    /// The data of file `name`: None when there is none yet, or when it is
    /// not valid JSON and has been moved aside. An error when it cannot be
    /// read or is of another version, which starting without would lose.
    pub fn load<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, String> {
        let path = self.dir.join(name);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: cannot be read: {e}", path.display())),
        };
        let corrupt = |e: String| {
            let aside = self.dir.join(format!("{name}.corrupt"));
            let moved = fs::rename(&path, &aside).is_ok();
            tracing::error!(
                path = %path.display(),
                error = %e,
                kept_as = moved.then(|| aside.display().to_string()),
                "storage file cannot be read; starting without it"
            );
            Ok(None)
        };
        let file: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => return corrupt(e.to_string()),
        };
        match file.get("version").and_then(Value::as_u64) {
            Some(VERSION) => {}
            Some(v) => return Err(format!("{}: version {v}, which this Marge does not read", path.display())),
            None => return corrupt("no version".into()),
        }
        match file.get("data").map(|d| T::deserialize(d)) {
            Some(Ok(data)) => Ok(Some(data)),
            Some(Err(e)) => corrupt(e.to_string()),
            None => corrupt("no data".into()),
        }
    }

    /// Take `data` as file `name`'s next contents. Writes taken later win.
    pub fn prepare<T: Serialize>(&self, name: &str, data: &T) -> Result<Prepared, String> {
        let bytes = serde_json::to_vec(&json!({"version": VERSION, "data": data})).map_err(|e| e.to_string())?;
        Ok(Prepared { name: name.to_string(), seq: self.next.fetch_add(1, Ordering::SeqCst), bytes })
    }

    /// Replace a file with what was prepared, whole or not at all, unless
    /// something prepared later is there already. This blocks on the disk:
    /// run it off the tasks that carry messages. A failure is logged when
    /// writes start failing and when they work again, not every time.
    pub fn write(&self, w: Prepared) -> Result<(), String> {
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if written.get(&w.name).is_some_and(|&seq| seq > w.seq) {
            return Ok(());
        }
        let path = self.dir.join(&w.name);
        let tmp = self.dir.join(format!("{}.tmp", w.name));
        let result = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&w.bytes)?;
            f.sync_all()?;
            fs::rename(&tmp, &path)?;
            fs::File::open(&self.dir)?.sync_all()
        })()
        .map_err(|e| format!("storage {}: cannot be written: {e}", path.display()));
        match &result {
            Ok(()) => {
                written.insert(w.name, w.seq);
                if self.failing.swap(false, Ordering::SeqCst) {
                    tracing::info!(dir = %self.dir.display(), "storage writes succeed again");
                }
            }
            Err(e) if !self.failing.swap(true, Ordering::SeqCst) => {
                tracing::error!(error = %e, "storage write failed; further failures are not logged until a write succeeds");
            }
            Err(_) => {}
        }
        result
    }

    /// Prepare and write at once.
    pub fn save<T: Serialize>(&self, name: &str, data: &T) -> Result<(), String> {
        self.write(self.prepare(name, data)?)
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
    /// Held while a save gathers, writes and takes note, so two saves
    /// cannot interleave.
    saving: Mutex<()>,
}

/// How often the saved states entities take back are replaced.
pub const SNAPSHOT_EVERY: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// How soon a change to a saved entity reaches the file.
pub const FLUSH_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// When saved states reach their file, set by `MARGE_SAVE_STATES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveStates {
    /// `ha`, the default: only every [`SNAPSHOT_EVERY`], at a clean stop
    /// and when Marge ends itself after a fault, as Home Assistant saves
    /// them, so after a crash both come back alike. The oracle judges it.
    Ha,
    /// `on-change`: also within [`FLUSH_EVERY`] of a saved entity changing,
    /// so a crash loses at most that much, at the cost of rewriting the
    /// file that often, which wears an SD card.
    OnChange,
}

impl SaveStates {
    /// The setting's value; unset or empty means the default.
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("") {
            "" | "ha" => Ok(Self::Ha),
            "on-change" => Ok(Self::OnChange),
            other => Err(format!("MARGE_SAVE_STATES must be on-change or ha, not {other:?}")),
        }
    }
}

impl Restore {
    /// What was saved, or an error if the file is there and cannot be used.
    pub fn new(storage: Option<Arc<Storage>>) -> Result<Restore, String> {
        let snapshot = match &storage {
            Some(s) => s.load(RESTORE_FILE)?.unwrap_or_default(),
            None => HashMap::new(),
        };
        Ok(Restore { storage, snapshot: RwLock::new(snapshot), ..Restore::default() })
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
    /// Returns whether it wrote. Blocks on the disk.
    pub fn flush(&self, hub: &Hub) -> bool {
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        // An entity tracked with no state is written as nothing, so it
        // matches nothing written; one untracked since still needs writing out.
        let changed = written.keys().any(|id| !tracked.contains(id))
            || tracked.iter().any(|id| match (hub.get(id), written.get(id)) {
                (Some(now), Some(then)) => !Arc::ptr_eq(&now, then),
                (None, None) => false,
                _ => true,
            });
        drop(written);
        changed && self.save(hub, false)
    }

    /// Write every saved entity's state, with what is kept for entities not
    /// here. With `snapshot`, entities set up from now on take these.
    /// Returns whether it wrote. Blocks on the disk.
    pub fn save(&self, hub: &Hub, snapshot: bool) -> bool {
        let Some(storage) = &self.storage else { return false };
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let now = hub.now();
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
        if storage.save(RESTORE_FILE, &out).is_err() {
            return false; // logged by the storage
        }
        *self.written.lock().unwrap_or_else(|e| e.into_inner()) = written;
        if snapshot {
            *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = out;
        }
        true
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
        assert_eq!(s.load::<Vec<u32>>("x"), Ok(None));
        s.save("x", &vec![1u32, 2]).unwrap();
        assert_eq!(s.load::<Vec<u32>>("x"), Ok(Some(vec![1, 2])));
        assert!(!d.join("x.tmp").exists());
        fs::write(d.join("x"), b"{\"version\": 1, \"da").unwrap();
        assert_eq!(s.load::<Vec<u32>>("x"), Ok(None));
        assert!(d.join("x.corrupt").exists() && !d.join("x").exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// A file Marge cannot use but did not damage is left alone, and Marge
    /// does not start: from another version, or unreadable.
    #[test]
    fn a_file_of_another_version_or_unreadable_stops_the_start() {
        let d = dir("version");
        let s = Storage::open(d.clone()).unwrap();
        let newer = b"{\"version\": 2, \"data\": [1]}";
        fs::write(d.join("x"), newer).unwrap();
        assert!(s.load::<Vec<u32>>("x").unwrap_err().contains("version 2"));
        assert_eq!(fs::read(d.join("x")).unwrap(), newer);
        fs::create_dir(d.join("y")).unwrap();
        assert!(s.load::<Vec<u32>>("y").unwrap_err().contains("cannot be read"));
        assert!(d.join("y").is_dir());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn one_marge_at_a_time_uses_a_directory() {
        let d = dir("lock");
        let first = Storage::open(d.clone()).unwrap();
        assert!(matches!(Storage::open(d.clone()), Err(OpenError::Busy(m)) if m.contains("another Marge")));
        drop(first);
        assert!(Storage::open(d.clone()).is_ok());
        let _ = fs::remove_dir_all(&d);
    }

    /// Writes taken in one order and made in another leave the later one.
    #[test]
    fn an_older_write_never_replaces_a_newer_one() {
        let d = dir("order");
        let s = Storage::open(d.clone()).unwrap();
        let (older, newer) = (s.prepare("x", &1u32).unwrap(), s.prepare("x", &2u32).unwrap());
        s.write(newer).unwrap();
        s.write(older).unwrap();
        assert_eq!(s.load::<u32>("x"), Ok(Some(2)));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn the_save_setting_takes_two_values_and_refuses_others() {
        assert_eq!(SaveStates::parse(None), Ok(SaveStates::Ha));
        assert_eq!(SaveStates::parse(Some("")), Ok(SaveStates::Ha));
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
        let restore = Restore::new(Some(storage.clone())).unwrap();
        restore.track("switch.a");
        hub.set("switch.a", "on", Map::new(), hub.context(None)).unwrap();
        assert!(restore.flush(&hub));
        // Written, but not what entities take until a snapshot save.
        assert!(restore.last("switch.a").is_none());
        assert_eq!(storage.load::<HashMap<String, Saved>>(RESTORE_FILE).unwrap().unwrap()["switch.a"].state, "on");
        hub.set("switch.a", "off", Map::new(), hub.context(None)).unwrap();
        restore.save(&hub, true);
        assert_eq!(restore.last("switch.a").map(|s| s.state), Some("off".into()));
        // Gone entities keep what was saved for them.
        restore.untrack("switch.a");
        restore.save(&hub, true);
        assert_eq!(storage.load::<HashMap<String, Saved>>(RESTORE_FILE).unwrap().unwrap()["switch.a"].state, "off");
        let _ = fs::remove_dir_all(&d);
    }

    /// The review at cb543c5 saw the file rewritten every two seconds for
    /// ever once a saved entity's state was deleted.
    #[test]
    fn a_deleted_state_is_written_once() {
        let d = dir("deleted");
        let storage = Arc::new(Storage::open(d.clone()).unwrap());
        let hub = Hub::new("t".into());
        let restore = Restore::new(Some(storage)).unwrap();
        restore.track("automation.quiet");
        assert!(!restore.flush(&hub), "nothing to write for a state not there yet");
        hub.set("automation.quiet", "on", Map::new(), hub.context(None)).unwrap();
        assert!(restore.flush(&hub));
        assert!(!restore.flush(&hub));
        hub.remove("automation.quiet", hub.context(None));
        assert!(restore.flush(&hub));
        assert!(!restore.flush(&hub), "written once, then left alone");
        restore.untrack("automation.quiet");
        assert!(!restore.flush(&hub));
        let _ = fs::remove_dir_all(&d);
    }
}

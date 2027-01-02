//! WebAssembly compiler (`marge-core` -> `MFB1` Forth ROM) and `MFB1`
//! token-threaded Forth VM for the Marge Browser Studio.
//!
//! Exports pure raw `extern "C"` WASM ABI functions with zero `wasm-bindgen`
//! dependency. Binary layout and opcodes match `tools/forth-cc/src/main.rs`
//! and `forth/vm.h` byte-for-byte.

use std::alloc::{Layout, alloc, dealloc};
use std::cell::UnsafeCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::slice;

use chrono::Timelike;
use marge_core::automation::{
    Action, Automation, Condition, NumericStateSpec, PatternField, RepeatKind, ServiceAction, Step,
    Threshold, Trigger, Variables,
};
use marge_core::mqtt::slugify;
use marge_core::yaml::{self, Document};
use serde_json::{Value, json};

#[path = "../../forth-cc/src/cfg2.rs"]
mod cfg2;

// ---- MFB1 format constants (matching forth/vm.h & tools/forth-cc/src/main.rs) ----
const MFB_MAGIC: &[u8; 4] = b"MFB1";
const MFB_HEADER_LEN: usize = 24;
const MFB_AUTO_LEN: usize = 14;
const MFB_TRIG_LEN: usize = 30;
const MFB_TRIG_LEN_EXT: usize = 32;
const MFB_FLAG_TRIG_ID: u32 = 0x0000_0001;

const OP_EXIT: u8 = 0x00;
const OP_LIT_I32: u8 = 0x01;
const OP_DUP: u8 = 0x03;
const OP_DROP: u8 = 0x04;
const OP_AND: u8 = 0x07;
const OP_OR: u8 = 0x08;
const OP_NOT: u8 = 0x09;
const OP_BRANCH: u8 = 0x0E;
const OP_0BRANCH: u8 = 0x0F;
const OP_STATE_EQ: u8 = 0x10;
const OP_STATE_NUM_CMP: u8 = 0x11;
const OP_SVC_CALL: u8 = 0x12;
const OP_MQTT_PUB: u8 = 0x13;
const OP_DELAY_MS: u8 = 0x14;
const OP_ASSERT_COND: u8 = 0x15;
const OP_DEC_JNZ: u8 = 0x16;
const OP_SVC_CALL_ONE: u8 = 0x17;
const OP_CALL_SUB: u8 = 0x18;
const OP_RET: u8 = 0x19;
const OP_TRIG_ID_EQ: u8 = 0x1A;
const OP_SVC_CALL_ARG: u8 = 0x1B;
const OP_SVC_CALL_NUM: u8 = 0x1C;
const OP_WAIT_STATE: u8 = 0x1D;
const OP_ADD: u8 = 0x20;
const OP_SUB: u8 = 0x21;
const OP_MUL_FP: u8 = 0x22;
const OP_DIV_FP: u8 = 0x23;
const OP_MIN: u8 = 0x24;
const OP_MAX: u8 = 0x25;
const OP_CMP_GT: u8 = 0x26;
const OP_CMP_LT: u8 = 0x27;
const OP_CMP_GE: u8 = 0x28;
const OP_CMP_LE: u8 = 0x29;
const OP_CMP_EQ: u8 = 0x2A;
const OP_GET_NUM_DEF: u8 = 0x2B;
const OP_SET_NUM: u8 = 0x2C;
const OP_LOAD_VAR: u8 = 0x2D;
const OP_STORE_VAR: u8 = 0x2E;
const OP_MOD_FP: u8 = 0x2F;

const MODE_SINGLE: u8 = 0;
const MODE_RESTART: u8 = 1;
const MODE_QUEUED: u8 = 2;
const MODE_PARALLEL: u8 = 3;

const TRIG_STATE: u8 = 0;
const TRIG_EVENT: u8 = 1;
const TRIG_NUMERIC: u8 = 2;
const TRIG_TIME: u8 = 3;
const TRIG_TIME_PATTERN: u8 = 4;

const NO_STR: u16 = 0xFFFF;
const NO_PC: u16 = 0xFFFF;

const VM_DSTACK_SIZE: usize = 32;
const VM_RSTACK_SIZE: usize = 16;
const VM_MAX_LOCALS: usize = 8;
const VM_MAX_TASKS: usize = 32;
const VM_MAX_QUEUED: usize = 16;
const MAX_TRACE_ENTRIES: usize = 250;
const MAX_TRIGGER_DEPTH: usize = 12;

// ---- Single-threaded WASM global cell ----

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: wasm32-unknown-unknown without atomics is strictly single-threaded.
unsafe impl<T> Sync for SyncCell<T> {}

struct RuntimeState {
    result_buf: Vec<u8>,
    vm: ForthVm,
}

static STATE: SyncCell<Option<RuntimeState>> = SyncCell(UnsafeCell::new(None));

fn with_state<R>(f: impl FnOnce(&mut RuntimeState) -> R) -> R {
    // SAFETY: WASM execution is single-threaded and non-reentrant across FFI calls.
    let slot = unsafe { &mut *STATE.0.get() };
    let state = slot.get_or_insert_with(|| RuntimeState {
        result_buf: Vec::new(),
        vm: ForthVm::new(),
    });
    f(state)
}

fn set_result_json(state: &mut RuntimeState, value: &Value) {
    state.result_buf = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
}

// =========================================================================
// 1. Compiler: Home Assistant YAML (via marge-core) -> MFB1 + .fth + Entities
// =========================================================================

struct StringPool {
    map: HashMap<String, u16>,
    items: Vec<String>,
}

impl StringPool {
    fn new() -> Self {
        Self { map: HashMap::new(), items: Vec::new() }
    }

    fn intern(&mut self, s: &str) -> Result<u16, String> {
        if let Some(&idx) = self.map.get(s) {
            return Ok(idx);
        }
        if self.items.len() >= 65534 {
            return Err("string pool exceeds 65534 entries".into());
        }
        let idx = self.items.len() as u16;
        self.items.push(s.to_string());
        self.map.insert(s.to_string(), idx);
        Ok(idx)
    }

    fn encode(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for s in &self.items {
            let bytes = s.as_bytes();
            let len = u16::try_from(bytes.len()).map_err(|_| "string exceeds 65535 bytes")?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(bytes);
            out.push(0); // NUL terminator for zero-copy C ROM access
        }
        Ok(out)
    }
}

struct CompiledTrigger {
    auto_idx: u16,
    kind: u8,
    flags: u8,
    target_str: u16,
    from_str: u16,
    to_str: u16,
    hold_ms: u32,
    above: f64,
    below: f64,
    trig_id_str: u16,
}

struct CompiledAuto {
    id_str: u16,
    alias_str: u16,
    entity_id_str: u16,
    mode: u8,
    initial_state: u8,
    max_runs: u16,
    cond_pc: u16,
    act_pc: u16,
}

#[derive(Default, Clone)]
struct DiscoveredEntity {
    entity_id: String,
    is_numeric: bool,
    roles: BTreeSet<String>,
    states: BTreeSet<String>,
    thresholds: Vec<f64>,
}

struct Compiler {
    strings: StringPool,
    code: Vec<u8>,
    autos: Vec<CompiledAuto>,
    triggers: Vec<CompiledTrigger>,
    locals: HashMap<String, u8>,
    listing: String,
    warnings: Vec<String>,
    entities: BTreeMap<String, DiscoveredEntity>,
    events: BTreeSet<String>,
    bundle: cfg2::CompiledBundle,
}

impl Compiler {
    fn new() -> Self {
        Self {
            strings: StringPool::new(),
            code: Vec::new(),
            autos: Vec::new(),
            triggers: Vec::new(),
            locals: HashMap::new(),
            listing: String::new(),
            warnings: Vec::new(),
            entities: BTreeMap::new(),
            events: BTreeSet::new(),
            bundle: cfg2::CompiledBundle::default(),
        }
    }

    fn note_entity(&mut self, eid: &str, role: &str) -> &mut DiscoveredEntity {
        let key = eid.trim().to_lowercase();
        let entry = self.entities.entry(key.clone()).or_insert_with(|| DiscoveredEntity {
            entity_id: key,
            ..Default::default()
        });
        entry.roles.insert(role.to_string());
        entry
    }

    fn pc(&self) -> Result<u16, String> {
        u16::try_from(self.code.len()).map_err(|_| "Forth bytecode exceeds 64 KiB".into())
    }

    fn emit_u8(&mut self, v: u8) {
        self.code.push(v);
    }

    fn emit_u16(&mut self, v: u16) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_i16(&mut self, v: i16) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_i32(&mut self, v: i32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_f64(&mut self, v: f64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_branch_placeholder(&mut self, op: u8) -> usize {
        self.emit_u8(op);
        let patch_at = self.code.len();
        self.emit_i16(0);
        patch_at
    }

    fn patch_branch(&mut self, patch_at: usize) -> Result<(), String> {
        let target = self.code.len() as isize;
        let base = (patch_at + 2) as isize;
        let rel = i16::try_from(target - base).map_err(|_| "branch offset overflow")?;
        let bytes = rel.to_le_bytes();
        self.code[patch_at] = bytes[0];
        self.code[patch_at + 1] = bytes[1];
        Ok(())
    }

    fn alloc_local(&mut self, name: &str) -> Result<u8, String> {
        if let Some(&slot) = self.locals.get(name) {
            return Ok(slot);
        }
        let next = self.locals.len();
        if next >= VM_MAX_LOCALS {
            return Err(format!("exceeded max {VM_MAX_LOCALS} local variables at `{name}`"));
        }
        self.locals.insert(name.to_string(), next as u8);
        Ok(next as u8)
    }

    fn compile_variables(&mut self, vars: &Variables, indent: &str) -> Result<(), String> {
        for (name, val) in vars {
            let slot = self.alloc_local(name)?;
            match val {
                Value::Number(n) => {
                    let f = n.as_f64().ok_or_else(|| format!("non-finite variable `{name}`"))?;
                    let m = f64_to_milli(f)?;
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(m);
                    let _ = writeln!(self.listing, "{indent}{m}  \\ {name} = {f}");
                }
                Value::Bool(b) => {
                    let m = if *b { 1000 } else { 0 };
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(m);
                    let _ = writeln!(self.listing, "{indent}{m}  \\ {name} = {b}");
                }
                Value::String(s) => {
                    let trimmed = s.trim();
                    if let Some(inner) = trimmed
                        .strip_prefix("{{")
                        .and_then(|x| x.strip_suffix("}}"))
                        .map(str::trim)
                    {
                        self.compile_num_expr(inner, indent)?;
                    } else if let Ok(f) = trimmed.parse::<f64>()
                        && f.is_finite()
                    {
                        let m = f64_to_milli(f)?;
                        self.emit_u8(OP_LIT_I32);
                        self.emit_i32(m);
                    } else {
                        return Err(format!(
                            "variable `{name}` non-numeric value `{s}` not compiled to Forth"
                        ));
                    }
                }
                _ => return Err(format!("variable `{name}` unsupported value type in Forth")),
            }
            self.emit_u8(OP_STORE_VAR);
            self.emit_u8(slot);
            let _ = writeln!(self.listing, "{indent}TO var[{slot}]  \\ {name}");
        }
        Ok(())
    }

    fn compile_automation(&mut self, auto: &Automation, entity_id: &str) -> Result<(), String> {
        let trig_mark = self.triggers.len();
        let code_mark = self.code.len();
        let listing_mark = self.listing.len();
        let entities_snap = self.entities.clone();
        let events_snap = self.events.clone();
        self.locals.clear();
        let res = self.compile_automation_inner(auto, entity_id);
        if res.is_err() {
            self.triggers.truncate(trig_mark);
            self.code.truncate(code_mark);
            self.listing.truncate(listing_mark);
            self.entities = entities_snap;
            self.events = events_snap;
        }
        res
    }

    fn compile_automation_inner(&mut self, auto: &Automation, entity_id: &str) -> Result<(), String> {
        let auto_idx = u16::try_from(self.autos.len()).map_err(|_| "too many automations")?;
        let id_str = match auto.id.as_deref() {
            Some(s) => self.strings.intern(s)?,
            None => NO_STR,
        };
        let alias_str = self.strings.intern(&auto.alias)?;
        let entity_id_str = self.strings.intern(entity_id)?;
        let mode = match auto.mode.as_str() {
            "single" => MODE_SINGLE,
            "restart" => MODE_RESTART,
            "queued" => MODE_QUEUED,
            "parallel" => MODE_PARALLEL,
            other => return Err(format!("unsupported mode `{other}`")),
        };
        let initial_state = u8::from(auto.initial_state.unwrap_or(true));
        let max_runs = u16::try_from(auto.max.min(u16::MAX as u32)).unwrap_or(10);

        let _ = writeln!(
            self.listing,
            "\\ ------------------------------------------------------------"
        );
        let _ = writeln!(
            self.listing,
            "\\ Automation #{auto_idx}: {entity_id} (alias: {:?}, mode: {})",
            auto.alias, auto.mode
        );

        for (ti, trig) in auto.triggers.iter().enumerate() {
            let trig_id_str = match auto.names.get(ti).and_then(|n| n.id.as_deref()) {
                Some(s) => self.strings.intern(s)?,
                None => NO_STR,
            };
            match trig {
                Trigger::State { entity_ids, from, to, attribute, hold } => {
                    if attribute.is_some() {
                        return Err("attribute state triggers are not yet compiled to Forth".into());
                    }
                    let hold_ms =
                        hold.map(|d| d.as_millis().min(u32::MAX as u128) as u32).unwrap_or(0);
                    let froms: Vec<Option<&str>> = match from {
                        Some(v) if !v.is_empty() => v.iter().map(|s| Some(s.as_str())).collect(),
                        _ => vec![None],
                    };
                    let tos: Vec<Option<&str>> = match to {
                        Some(v) if !v.is_empty() => v.iter().map(|s| Some(s.as_str())).collect(),
                        _ => vec![None],
                    };
                    for eid in entity_ids {
                        let target_str = self.strings.intern(eid)?;
                        {
                            let ent = self.note_entity(eid, "trigger");
                            for &f in &froms {
                                if let Some(s) = f {
                                    ent.states.insert(s.to_string());
                                }
                            }
                            for &t in &tos {
                                if let Some(s) = t {
                                    ent.states.insert(s.to_string());
                                }
                            }
                        }
                        for &f in &froms {
                            let from_str = match f {
                                Some(s) => self.strings.intern(s)?,
                                None => NO_STR,
                            };
                            for &t in &tos {
                                let to_str = match t {
                                    Some(s) => self.strings.intern(s)?,
                                    None => NO_STR,
                                };
                                self.triggers.push(CompiledTrigger {
                                    auto_idx,
                                    kind: TRIG_STATE,
                                    flags: 0,
                                    target_str,
                                    from_str,
                                    to_str,
                                    hold_ms,
                                    above: f64::NAN,
                                    below: f64::NAN,
                                    trig_id_str,
                                });
                                let _ = writeln!(
                                    self.listing,
                                    "\\   TRIGGER state {eid} from={:?} to={:?} hold={}ms",
                                    f.unwrap_or("*"),
                                    t.unwrap_or("*"),
                                    hold_ms
                                );
                            }
                        }
                    }
                }
                Trigger::Event { event_types, event_data } => {
                    if event_data.is_some() {
                        return Err("event_data filters are not yet compiled to Forth".into());
                    }
                    for et in event_types {
                        let target_str = self.strings.intern(et)?;
                        self.events.insert(et.clone());
                        self.triggers.push(CompiledTrigger {
                            auto_idx,
                            kind: TRIG_EVENT,
                            flags: 0,
                            target_str,
                            from_str: NO_STR,
                            to_str: NO_STR,
                            hold_ms: 0,
                            above: f64::NAN,
                            below: f64::NAN,
                            trig_id_str,
                        });
                        let _ = writeln!(self.listing, "\\   TRIGGER event {et}");
                    }
                }
                Trigger::NumericState { spec, hold } => {
                    let hold_ms =
                        hold.map(|d| d.as_millis().min(u32::MAX as u128) as u32).unwrap_or(0);
                    let (mask, above, below) = compile_numeric_bounds(spec)?;
                    for eid in &spec.entity_ids {
                        let target_str = self.strings.intern(eid)?;
                        {
                            let ent = self.note_entity(eid, "trigger");
                            ent.is_numeric = true;
                            if (mask & 1) != 0 {
                                ent.thresholds.push(above);
                            }
                            if (mask & 2) != 0 {
                                ent.thresholds.push(below);
                            }
                        }
                        self.triggers.push(CompiledTrigger {
                            auto_idx,
                            kind: TRIG_NUMERIC,
                            flags: mask,
                            target_str,
                            from_str: NO_STR,
                            to_str: NO_STR,
                            hold_ms,
                            above,
                            below,
                            trig_id_str,
                        });
                        let _ = writeln!(
                            self.listing,
                            "\\   TRIGGER numeric_state {eid} above={above:?} below={below:?}"
                        );
                    }
                }
                Trigger::Time { at } => {
                    for tod in at {
                        let t = tod.time();
                        let sec_of_day = t.num_seconds_from_midnight();
                        let mut mask = 0u8;
                        for (di, &on) in tod.days().iter().enumerate() {
                            if on {
                                mask |= 1u8 << di;
                            }
                        }
                        self.triggers.push(CompiledTrigger {
                            auto_idx,
                            kind: TRIG_TIME,
                            flags: mask,
                            target_str: NO_STR,
                            from_str: NO_STR,
                            to_str: NO_STR,
                            hold_ms: sec_of_day,
                            above: f64::NAN,
                            below: f64::NAN,
                            trig_id_str,
                        });
                        let _ = writeln!(
                            self.listing,
                            "\\   TRIGGER time {:02}:{:02}:{:02} days=0x{mask:02x}",
                            t.hour(),
                            t.minute(),
                            t.second()
                        );
                    }
                }
                Trigger::TimePattern(tp) => {
                    let enc = |pf: PatternField| -> u8 {
                        match pf {
                            PatternField::Any => 0xFF,
                            PatternField::Step(n) => 0x80 | (n.min(127) as u8),
                            PatternField::Exact(x) => x.min(59) as u8,
                        }
                    };
                    let packed = (enc(tp.hours) as u32)
                        | ((enc(tp.minutes) as u32) << 8)
                        | ((enc(tp.seconds) as u32) << 16);
                    self.triggers.push(CompiledTrigger {
                        auto_idx,
                        kind: TRIG_TIME_PATTERN,
                        flags: 0,
                        target_str: NO_STR,
                        from_str: NO_STR,
                        to_str: NO_STR,
                        hold_ms: packed,
                        above: f64::NAN,
                        below: f64::NAN,
                        trig_id_str,
                    });
                    let _ = writeln!(self.listing, "\\   TRIGGER time_pattern packed=0x{packed:06x}");
                }
            }
        }

        let cond_pc = if auto.conditions.is_empty() {
            NO_PC
        } else {
            let start = self.pc()?;
            let _ = writeln!(self.listing, ": auto_{auto_idx}_cond  ( -- flag )  \\ @0x{start:04x}");
            if !auto.variables.is_empty() {
                self.compile_variables(&auto.variables, "  ")?;
            }
            self.compile_conditions(&auto.conditions, "  ")?;
            self.emit_u8(OP_EXIT);
            let end = self.pc()?;
            let _ = writeln!(self.listing, ";  \\ {} bytes", end - start);
            start
        };

        let act_pc = self.pc()?;
        let _ = writeln!(self.listing, ": auto_{auto_idx}_act   ( -- )       \\ @0x{act_pc:04x}");
        if !auto.variables.is_empty() {
            self.compile_variables(&auto.variables, "  ")?;
        }
        self.compile_steps(&auto.actions, "  ")?;
        self.emit_u8(OP_EXIT);
        let end = self.pc()?;
        let _ = writeln!(self.listing, ";  \\ {} bytes\n", end - act_pc);

        self.autos.push(CompiledAuto {
            id_str,
            alias_str,
            entity_id_str,
            mode,
            initial_state,
            max_runs,
            cond_pc,
            act_pc,
        });
        Ok(())
    }

    fn compile_conditions(&mut self, conds: &[Condition], indent: &str) -> Result<(), String> {
        if conds.is_empty() {
            self.emit_u8(OP_LIT_I32);
            self.emit_i32(1);
            let _ = writeln!(self.listing, "{indent}1");
            return Ok(());
        }
        for (i, cond) in conds.iter().enumerate() {
            self.compile_condition(cond, indent)?;
            if i > 0 {
                self.emit_u8(OP_AND);
                let _ = writeln!(self.listing, "{indent}AND");
            }
        }
        Ok(())
    }

    fn compile_condition(&mut self, cond: &Condition, indent: &str) -> Result<(), String> {
        match cond {
            Condition::State { entity_ids, states } => {
                for (ei, eid) in entity_ids.iter().enumerate() {
                    let eid_s = self.strings.intern(eid)?;
                    {
                        let ent = self.note_entity(eid, "condition");
                        for st in states {
                            ent.states.insert(st.clone());
                        }
                    }
                    for (si, st) in states.iter().enumerate() {
                        let st_s = self.strings.intern(st)?;
                        self.emit_u8(OP_STATE_EQ);
                        self.emit_u16(eid_s);
                        self.emit_u16(st_s);
                        let _ = writeln!(self.listing, "{indent}S\" {eid}\" S\" {st}\" STATE=");
                        if si > 0 {
                            self.emit_u8(OP_OR);
                            let _ = writeln!(self.listing, "{indent}OR");
                        }
                    }
                    if ei > 0 {
                        self.emit_u8(OP_AND);
                        let _ = writeln!(self.listing, "{indent}AND");
                    }
                }
                Ok(())
            }
            Condition::NumericState(spec) => {
                let (mask, above, below) = compile_numeric_bounds(spec)?;
                for (ei, eid) in spec.entity_ids.iter().enumerate() {
                    let eid_s = self.strings.intern(eid)?;
                    {
                        let ent = self.note_entity(eid, "condition");
                        ent.is_numeric = true;
                        if (mask & 1) != 0 {
                            ent.thresholds.push(above);
                        }
                        if (mask & 2) != 0 {
                            ent.thresholds.push(below);
                        }
                    }
                    self.emit_u8(OP_STATE_NUM_CMP);
                    self.emit_u16(eid_s);
                    self.emit_u8(mask);
                    self.emit_f64(above);
                    self.emit_f64(below);
                    let _ = writeln!(
                        self.listing,
                        "{indent}S\" {eid}\" {above} {below} NUM-IN-RANGE?"
                    );
                    if ei > 0 {
                        self.emit_u8(OP_AND);
                        let _ = writeln!(self.listing, "{indent}AND");
                    }
                }
                Ok(())
            }
            Condition::And(subs) => self.compile_conditions(subs, indent),
            Condition::Or(subs) => {
                if subs.is_empty() {
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(0);
                    let _ = writeln!(self.listing, "{indent}0");
                    return Ok(());
                }
                for (i, sub) in subs.iter().enumerate() {
                    self.compile_condition(sub, indent)?;
                    if i > 0 {
                        self.emit_u8(OP_OR);
                        let _ = writeln!(self.listing, "{indent}OR");
                    }
                }
                Ok(())
            }
            Condition::Not(subs) => {
                if subs.is_empty() {
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(1);
                    let _ = writeln!(self.listing, "{indent}1");
                    return Ok(());
                }
                for (i, sub) in subs.iter().enumerate() {
                    self.compile_condition(sub, indent)?;
                    if i > 0 {
                        self.emit_u8(OP_OR);
                        let _ = writeln!(self.listing, "{indent}OR");
                    }
                }
                self.emit_u8(OP_NOT);
                let _ = writeln!(self.listing, "{indent}0=");
                Ok(())
            }
            Condition::Template(src) => self.compile_template_condition(src, indent),
            Condition::Trigger { ids } => {
                if ids.is_empty() {
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(0);
                    let _ = writeln!(self.listing, "{indent}0");
                    return Ok(());
                }
                for (i, id) in ids.iter().enumerate() {
                    let id_s = self.strings.intern(id)?;
                    self.emit_u8(OP_TRIG_ID_EQ);
                    self.emit_u16(id_s);
                    let _ = writeln!(self.listing, "{indent}S\" {id}\" TRIG-ID=");
                    if i > 0 {
                        self.emit_u8(OP_OR);
                        let _ = writeln!(self.listing, "{indent}OR");
                    }
                }
                Ok(())
            }
        }
    }

    fn compile_template_condition(&mut self, src: &str, indent: &str) -> Result<(), String> {
        let trimmed = src.trim();
        let inner = trimmed
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            .map(str::trim)
            .ok_or_else(|| format!("template condition `{src}` cannot be statically compiled"))?;
        self.compile_bool_expr(inner, indent)
    }

    fn compile_bool_expr(&mut self, expr: &str, indent: &str) -> Result<(), String> {
        let expr = expr.trim();
        if let Some((left, right)) = split_top_level(expr, " or ") {
            self.compile_bool_expr(left, indent)?;
            self.compile_bool_expr(right, indent)?;
            self.emit_u8(OP_OR);
            let _ = writeln!(self.listing, "{indent}OR");
            return Ok(());
        }
        if let Some((left, right)) = split_top_level(expr, " and ") {
            self.compile_bool_expr(left, indent)?;
            self.compile_bool_expr(right, indent)?;
            self.emit_u8(OP_AND);
            let _ = writeln!(self.listing, "{indent}AND");
            return Ok(());
        }
        if let Some(rest) = expr.strip_prefix("not ") {
            self.compile_bool_expr(rest, indent)?;
            self.emit_u8(OP_NOT);
            let _ = writeln!(self.listing, "{indent}0=");
            return Ok(());
        }
        if expr.eq_ignore_ascii_case("true") {
            self.emit_u8(OP_LIT_I32);
            self.emit_i32(1);
            let _ = writeln!(self.listing, "{indent}1");
            return Ok(());
        }
        if expr.eq_ignore_ascii_case("false") {
            self.emit_u8(OP_LIT_I32);
            self.emit_i32(0);
            let _ = writeln!(self.listing, "{indent}0");
            return Ok(());
        }
        if let Some(args) = expr.strip_prefix("is_state(").and_then(|s| s.strip_suffix(')')) {
            let parts: Vec<&str> = args.split(',').map(str::trim).collect();
            if parts.len() == 2 {
                let eid = unquote(parts[0])
                    .ok_or_else(|| format!("non-literal entity_id in `{expr}`"))?;
                let st = unquote(parts[1])
                    .ok_or_else(|| format!("non-literal state in `{expr}`"))?;
                let eid_s = self.strings.intern(eid)?;
                let st_s = self.strings.intern(st)?;
                self.note_entity(eid, "condition").states.insert(st.to_string());
                self.emit_u8(OP_STATE_EQ);
                self.emit_u16(eid_s);
                self.emit_u16(st_s);
                let _ = writeln!(self.listing, "{indent}S\" {eid}\" S\" {st}\" STATE=");
                return Ok(());
            }
        }
        if let Some((lhs, rhs)) = split_top_level(expr, "==") {
            let lhs = lhs.trim();
            let rhs = rhs.trim();
            if lhs == "trigger.id"
                && let Some(tid) = unquote(rhs)
            {
                let tid_s = self.strings.intern(tid)?;
                self.emit_u8(OP_TRIG_ID_EQ);
                self.emit_u16(tid_s);
                let _ = writeln!(self.listing, "{indent}S\" {tid}\" TRIG-ID=");
                return Ok(());
            }
            if let Some(inner) = lhs.strip_prefix("states(").and_then(|s| s.strip_suffix(')'))
                && let (Some(eid), Some(st)) = (unquote(inner.trim()), unquote(rhs))
            {
                let eid_s = self.strings.intern(eid)?;
                let st_s = self.strings.intern(st)?;
                self.note_entity(eid, "condition").states.insert(st.to_string());
                self.emit_u8(OP_STATE_EQ);
                self.emit_u16(eid_s);
                self.emit_u16(st_s);
                let _ = writeln!(self.listing, "{indent}S\" {eid}\" S\" {st}\" STATE=");
                return Ok(());
            }
        }
        for (op_str, op_code, forth_sym, negate) in [
            (">=", OP_CMP_GE, ">=", false),
            ("<=", OP_CMP_LE, "<=", false),
            ("!=", OP_CMP_EQ, "=", true),
            ("==", OP_CMP_EQ, "=", false),
            (">", OP_CMP_GT, ">", false),
            ("<", OP_CMP_LT, "<", false),
        ] {
            if let Some((lhs, rhs)) = split_top_level_cmp(expr, op_str) {
                let code_mark = self.code.len();
                let list_mark = self.listing.len();
                if self.compile_num_expr(lhs, indent).is_ok()
                    && self.compile_num_expr(rhs, indent).is_ok()
                {
                    self.emit_u8(op_code);
                    if negate {
                        self.emit_u8(OP_NOT);
                        let _ = writeln!(self.listing, "{indent}{forth_sym} 0=");
                    } else {
                        let _ = writeln!(self.listing, "{indent}{forth_sym}");
                    }
                    return Ok(());
                }
                self.code.truncate(code_mark);
                self.listing.truncate(list_mark);
            }
        }
        Err(format!("template expression `{expr}` is not statically compilable to Forth"))
    }

    fn compile_num_expr(&mut self, expr: &str, indent: &str) -> Result<(), String> {
        let mut expr = expr.trim();
        while expr.starts_with('(') && expr.ends_with(')') && parens_wrap_whole(expr) {
            expr = expr[1..expr.len() - 1].trim();
        }
        if expr.is_empty() {
            return Err("empty numeric expression".into());
        }
        if let Some((lhs, op, rhs)) = rsplit_top_level_add_sub(expr) {
            self.compile_num_expr(lhs, indent)?;
            self.compile_num_expr(rhs, indent)?;
            if op == '+' {
                self.emit_u8(OP_ADD);
                let _ = writeln!(self.listing, "{indent}+");
            } else {
                self.emit_u8(OP_SUB);
                let _ = writeln!(self.listing, "{indent}-");
            }
            return Ok(());
        }
        if let Some((lhs, op, rhs)) = rsplit_top_level_mul_div(expr) {
            self.compile_num_expr(lhs, indent)?;
            self.compile_num_expr(rhs, indent)?;
            if op == '*' {
                self.emit_u8(OP_MUL_FP);
                let _ = writeln!(self.listing, "{indent}*FP");
            } else if op == '/' {
                self.emit_u8(OP_DIV_FP);
                let _ = writeln!(self.listing, "{indent}/FP");
            } else {
                self.emit_u8(OP_MOD_FP);
                let _ = writeln!(self.listing, "{indent}MOD");
            }
            return Ok(());
        }
        if let Some(rest) = expr.strip_prefix('-') {
            let rest = rest.trim();
            if let Ok(v) = rest.parse::<f64>()
                && v.is_finite()
            {
                let milli = f64_to_milli(-v)?;
                self.emit_u8(OP_LIT_I32);
                self.emit_i32(milli);
                let _ = writeln!(self.listing, "{indent}{milli}  \\ -{rest}");
                return Ok(());
            }
            self.emit_u8(OP_LIT_I32);
            self.emit_i32(0);
            self.compile_num_expr(rest, indent)?;
            self.emit_u8(OP_SUB);
            let _ = writeln!(self.listing, "{indent}NEGATE");
            return Ok(());
        }
        for (fname, op_code, forth_name) in [("min(", OP_MIN, "MIN"), ("max(", OP_MAX, "MAX")] {
            if let Some(args) = expr.strip_prefix(fname).and_then(|s| s.strip_suffix(')'))
                && let Some((a, b)) = split_top_level(args, ",")
            {
                self.compile_num_expr(a, indent)?;
                self.compile_num_expr(b, indent)?;
                self.emit_u8(op_code);
                let _ = writeln!(self.listing, "{indent}{forth_name}");
                return Ok(());
            }
        }
        if let Some((eid, def_milli)) = parse_states_num_expr(expr)? {
            let eid_s = self.strings.intern(eid)?;
            self.note_entity(eid, "condition").is_numeric = true;
            self.emit_u8(OP_GET_NUM_DEF);
            self.emit_u16(eid_s);
            self.emit_i32(def_milli);
            let _ = writeln!(self.listing, "{indent}S\" {eid}\" {def_milli} GET-NUM");
            return Ok(());
        }
        let var_ident = expr
            .split('|')
            .next()
            .map(str::trim)
            .unwrap_or(expr);
        if let Some(&slot) = self.locals.get(var_ident) {
            self.emit_u8(OP_LOAD_VAR);
            self.emit_u8(slot);
            let _ = writeln!(self.listing, "{indent}var[{slot}] @  \\ {var_ident}");
            return Ok(());
        }
        if let Ok(v) = expr.parse::<f64>()
            && v.is_finite()
        {
            let milli = f64_to_milli(v)?;
            self.emit_u8(OP_LIT_I32);
            self.emit_i32(milli);
            let _ = writeln!(self.listing, "{indent}{milli}  \\ {expr}");
            return Ok(());
        }
        Err(format!("unsupported numeric expression `{expr}` in Forth target"))
    }

    fn compile_steps(&mut self, steps: &[Step], indent: &str) -> Result<(), String> {
        for step in steps {
            self.compile_action(&step.action, indent)?;
        }
        Ok(())
    }

    fn compile_action(&mut self, action: &Action, indent: &str) -> Result<(), String> {
        match action {
            Action::Call(call) => self.compile_call(call, indent),
            Action::Delay(dur) => {
                let ms = dur.as_millis().min(u32::MAX as u128) as u32;
                self.emit_u8(OP_DELAY_MS);
                self.emit_u32(ms);
                let _ = writeln!(self.listing, "{indent}{ms} MS-DELAY");
                Ok(())
            }
            Action::Condition(cond) => {
                self.compile_condition(cond, indent)?;
                self.emit_u8(OP_ASSERT_COND);
                let _ = writeln!(self.listing, "{indent}ASSERT-COND");
                Ok(())
            }
            Action::If { conditions, then, otherwise } => {
                self.compile_conditions(conditions, indent)?;
                let jump_else = self.emit_branch_placeholder(OP_0BRANCH);
                let _ = writeln!(self.listing, "{indent}IF");
                let inner_indent = format!("{indent}  ");
                self.compile_steps(then, &inner_indent)?;
                if let Some(else_steps) = otherwise {
                    let jump_end = self.emit_branch_placeholder(OP_BRANCH);
                    self.patch_branch(jump_else)?;
                    let _ = writeln!(self.listing, "{indent}ELSE");
                    self.compile_steps(else_steps, &inner_indent)?;
                    self.patch_branch(jump_end)?;
                } else {
                    self.patch_branch(jump_else)?;
                }
                let _ = writeln!(self.listing, "{indent}THEN");
                Ok(())
            }
            Action::Choose { choices, default } => {
                let mut end_jumps = Vec::new();
                let inner_indent = format!("{indent}  ");
                for (ci, choice) in choices.iter().enumerate() {
                    let _ = writeln!(self.listing, "{indent}\\ choose #{ci}");
                    self.compile_conditions(&choice.conditions, indent)?;
                    let skip_branch = self.emit_branch_placeholder(OP_0BRANCH);
                    let _ = writeln!(self.listing, "{indent}IF");
                    self.compile_steps(&choice.sequence, &inner_indent)?;
                    end_jumps.push(self.emit_branch_placeholder(OP_BRANCH));
                    self.patch_branch(skip_branch)?;
                    let _ = writeln!(self.listing, "{indent}THEN");
                }
                if let Some(def_steps) = default {
                    let _ = writeln!(self.listing, "{indent}\\ default");
                    self.compile_steps(def_steps, &inner_indent)?;
                }
                for j in end_jumps {
                    self.patch_branch(j)?;
                }
                Ok(())
            }
            Action::Repeat(rep) => match &rep.kind {
                RepeatKind::Count(Value::Number(n)) => {
                    let count = n.as_i64().unwrap_or(0).max(0) as i32;
                    if count == 0 {
                        return Ok(());
                    }
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(count);
                    let loop_start = self.code.len();
                    let _ = writeln!(self.listing, "{indent}{count} BEGIN  \\ repeat count");
                    let inner_indent = format!("{indent}  ");
                    self.compile_steps(&rep.sequence, &inner_indent)?;
                    self.emit_u8(OP_DEC_JNZ);
                    let base = (self.code.len() + 2) as isize;
                    let rel = i16::try_from(loop_start as isize - base)
                        .map_err(|_| "loop jump overflow")?;
                    self.emit_i16(rel);
                    self.emit_u8(OP_DROP);
                    let _ = writeln!(self.listing, "{indent}1- DUP 0> UNTIL DROP");
                    Ok(())
                }
                RepeatKind::Count(Value::String(tmpl)) => {
                    let trimmed = tmpl.trim();
                    let inner = trimmed
                        .strip_prefix("{{")
                        .and_then(|s| s.strip_suffix("}}"))
                        .map(str::trim)
                        .unwrap_or(trimmed);
                    // Convert fixed-point milli count -> integer count by dividing by 1_000_000 (1000.0 in FP)
                    self.compile_num_expr(inner, indent)?;
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(1_000_000);
                    self.emit_u8(OP_DIV_FP);
                    // Skip loop if count <= 0: DUP 0 > 0BRANCH(end)
                    self.emit_u8(OP_DUP);
                    self.emit_u8(OP_LIT_I32);
                    self.emit_i32(0);
                    self.emit_u8(OP_CMP_GT);
                    let skip_loop = self.emit_branch_placeholder(OP_0BRANCH);
                    let loop_start = self.code.len();
                    let _ = writeln!(self.listing, "{indent}BEGIN  \\ repeat dynamic count");
                    let inner_indent = format!("{indent}  ");
                    self.compile_steps(&rep.sequence, &inner_indent)?;
                    self.emit_u8(OP_DEC_JNZ);
                    let base = (self.code.len() + 2) as isize;
                    let rel = i16::try_from(loop_start as isize - base)
                        .map_err(|_| "loop jump overflow")?;
                    self.emit_i16(rel);
                    self.patch_branch(skip_loop)?;
                    self.emit_u8(OP_DROP);
                    let _ = writeln!(self.listing, "{indent}1- DUP 0> UNTIL DROP");
                    Ok(())
                }
                RepeatKind::While(conds) => {
                    let loop_start = self.code.len();
                    let _ = writeln!(self.listing, "{indent}BEGIN  \\ repeat while");
                    self.compile_conditions(conds, indent)?;
                    let exit_jump = self.emit_branch_placeholder(OP_0BRANCH);
                    let _ = writeln!(self.listing, "{indent}WHILE");
                    let inner_indent = format!("{indent}  ");
                    self.compile_steps(&rep.sequence, &inner_indent)?;
                    self.emit_u8(OP_BRANCH);
                    let base = (self.code.len() + 2) as isize;
                    let rel = i16::try_from(loop_start as isize - base)
                        .map_err(|_| "while jump overflow")?;
                    self.emit_i16(rel);
                    self.patch_branch(exit_jump)?;
                    let _ = writeln!(self.listing, "{indent}REPEAT");
                    Ok(())
                }
                RepeatKind::Until(conds) => {
                    let loop_start = self.code.len();
                    let _ = writeln!(self.listing, "{indent}BEGIN  \\ repeat until");
                    let inner_indent = format!("{indent}  ");
                    self.compile_steps(&rep.sequence, &inner_indent)?;
                    self.compile_conditions(conds, indent)?;
                    self.emit_u8(OP_0BRANCH);
                    let base = (self.code.len() + 2) as isize;
                    let rel = i16::try_from(loop_start as isize - base)
                        .map_err(|_| "until jump overflow")?;
                    self.emit_i16(rel);
                    let _ = writeln!(self.listing, "{indent}UNTIL");
                    Ok(())
                }
                _ => Err("repeat.for_each is not compiled to Forth".into()),
            },
            Action::WaitForTrigger(wait) => {
                if wait.triggers.len() != 1 {
                    return Err("wait_for_trigger with multiple triggers is not compiled to Forth".into());
                }
                match &wait.triggers[0] {
                    Trigger::State { entity_ids, from, to, attribute, hold } => {
                        if entity_ids.len() != 1 || from.is_some() || attribute.is_some() || hold.is_some() {
                            return Err("wait_for_trigger requires single state entity without from/attribute/for".into());
                        }
                        let eid = &entity_ids[0];
                        let eid_s = self.strings.intern(eid)?;
                        let to_str = match to {
                            Some(v) if v.len() == 1 => {
                                self.note_entity(eid, "trigger").states.insert(v[0].clone());
                                self.strings.intern(&v[0])?
                            }
                            None => {
                                self.note_entity(eid, "trigger");
                                NO_STR
                            }
                            _ => return Err("wait_for_trigger with multiple `to` states not compiled to Forth".into()),
                        };
                        let tmo_ms = wait
                            .timeout
                            .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
                            .unwrap_or(0);
                        let cont = u8::from(wait.continue_on_timeout);
                        self.emit_u8(OP_WAIT_STATE);
                        self.emit_u16(eid_s);
                        self.emit_u16(to_str);
                        self.emit_u32(tmo_ms);
                        self.emit_u8(cont);
                        let _ = writeln!(
                            self.listing,
                            "{indent}S\" {eid}\" {tmo_ms} {cont} WAIT-STATE"
                        );
                        Ok(())
                    }
                    _ => Err("wait_for_trigger currently compiles state triggers only in Forth".into()),
                }
            }
            Action::Variables(vars) => self.compile_variables(vars, indent),
        }
    }

    fn compile_call(&mut self, call: &ServiceAction, indent: &str) -> Result<(), String> {
        if call.domain == "mqtt" && call.service == "publish" {
            if call.templated {
                return Err("templated mqtt.publish is not statically compilable to Forth".into());
            }
            for k in call.data.keys() {
                if !matches!(k.as_str(), "topic" | "payload" | "qos" | "retain") {
                    return Err(format!("unsupported mqtt.publish option `{k}` in Forth target"));
                }
            }
            let topic = call
                .data
                .get("topic")
                .and_then(Value::as_str)
                .ok_or("mqtt.publish missing string topic")?;
            let payload = match call.data.get("payload") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
            };
            let qos = call.data.get("qos").and_then(Value::as_u64).unwrap_or(0).min(2) as u8;
            let retain = call.data.get("retain").and_then(Value::as_bool).unwrap_or(false) as u8;
            let topic_s = self.strings.intern(topic)?;
            let payload_s = self.strings.intern(&payload)?;
            self.emit_u8(OP_MQTT_PUB);
            self.emit_u16(topic_s);
            self.emit_u16(payload_s);
            self.emit_u8(qos);
            self.emit_u8(retain);
            let _ = writeln!(
                self.listing,
                "{indent}S\" {topic}\" S\" {payload}\" {qos} {retain} MQTT-PUB"
            );
            return Ok(());
        }

        // Parameterized helper services: input_number.set_value, input_select.select_option, input_text.set_value
        if (call.domain == "input_number" && call.service == "set_value")
            || (call.domain == "input_select" && call.service == "select_option")
            || (call.domain == "input_text" && call.service == "set_value")
        {
            let arg_key = if call.domain == "input_select" { "option" } else { "value" };
            for k in call.data.keys() {
                if k != "entity_id" && k != arg_key {
                    return Err(format!(
                        "unsupported key `{k}` on `{}.{}` in Forth target",
                        call.domain, call.service
                    ));
                }
            }
            let val = call
                .data
                .get(arg_key)
                .ok_or_else(|| format!("{}.{} missing `{arg_key}`", call.domain, call.service))?;
            let (_, eids) = extract_eids(call.data.get("entity_id"));
            let dom_s = self.strings.intern(&call.domain)?;
            let svc_s = self.strings.intern(&call.service)?;

            // Check if value is a numeric Jinja template (`{{ ... }}`) for input_number.set_value
            if call.domain == "input_number"
                && let Value::String(s) = val
                && let Some(inner) = s
                    .trim()
                    .strip_prefix("{{")
                    .and_then(|x| x.strip_suffix("}}"))
                    .map(str::trim)
            {
                for eid in eids {
                    let eid_s = if eid.is_empty() {
                        NO_STR
                    } else {
                        self.note_entity(&eid, "action").is_numeric = true;
                        self.strings.intern(&eid)?
                    };
                    self.compile_num_expr(inner, indent)?;
                    self.emit_u8(OP_SVC_CALL_NUM);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    let _ = writeln!(
                        self.listing,
                        "{indent}S\" input_number.set_value\" S\" {eid}\" SVC-CALL-NUM"
                    );
                }
                return Ok(());
            }
            if call.templated {
                return Err(format!(
                    "templated call `{}.{}` is not statically compilable to Forth",
                    call.domain, call.service
                ));
            }
            let arg_str = match val {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => {
                    if *b {
                        "true".to_string()
                    } else {
                        "false".to_string()
                    }
                }
                _ => return Err(format!("{}.{}: non-scalar `{arg_key}`", call.domain, call.service)),
            };
            let arg_s = self.strings.intern(&arg_str)?;
            for eid in eids {
                let eid_s = if eid.is_empty() {
                    NO_STR
                } else {
                    let ent = self.note_entity(&eid, "action");
                    if call.domain == "input_number" {
                        ent.is_numeric = true;
                    } else {
                        ent.states.insert(arg_str.clone());
                    }
                    self.strings.intern(&eid)?
                };
                self.emit_u8(OP_SVC_CALL_ARG);
                self.emit_u16(dom_s);
                self.emit_u16(svc_s);
                self.emit_u16(eid_s);
                self.emit_u16(arg_s);
                let _ = writeln!(
                    self.listing,
                    "{indent}S\" {}.{}\" S\" {eid}\" S\" {arg_str}\" SVC-CALL-ARG",
                    call.domain, call.service
                );
            }
            return Ok(());
        }

        if call.templated {
            return Err(format!(
                "templated call `{}.{}` is not statically compilable to Forth",
                call.domain, call.service
            ));
        }

        let supported = matches!(
            (call.domain.as_str(), call.service.as_str()),
            ("switch" | "light" | "fan" | "siren" | "input_boolean", "turn_on" | "turn_off" | "toggle")
                | ("cover", "open_cover" | "close_cover" | "stop_cover")
                | ("valve", "open_valve" | "close_valve" | "stop_valve")
                | ("lock", "lock" | "unlock")
                | ("input_number", "increment" | "decrement")
                | ("automation", "turn_on" | "turn_off" | "toggle" | "trigger")
        );
        if !supported {
            return Err(format!(
                "service `{}.{}` is not supported by the Marge-Forth VM",
                call.domain, call.service
            ));
        }
        for k in call.data.keys() {
            if k != "entity_id" {
                return Err(format!(
                    "unsupported service data key `{k}` on `{}.{}` in Forth target",
                    call.domain, call.service
                ));
            }
        }

        let dom_s = self.strings.intern(&call.domain)?;
        let svc_s = self.strings.intern(&call.service)?;
        let (is_array, eids) = extract_eids(call.data.get("entity_id"));
        let op = if is_array { OP_SVC_CALL } else { OP_SVC_CALL_ONE };
        for eid in eids {
            let eid_s = if eid.is_empty() {
                NO_STR
            } else {
                if !eid.starts_with("automation.") && eid != "all" {
                    let ent = self.note_entity(&eid, "action");
                    match call.domain.as_str() {
                        "input_number" => ent.is_numeric = true,
                        "cover" | "valve" => {
                            ent.states.insert("closed".into());
                            ent.states.insert("open".into());
                        }
                        "lock" => {
                            ent.states.insert("locked".into());
                            ent.states.insert("unlocked".into());
                        }
                        _ => {}
                    }
                }
                self.strings.intern(&eid)?
            };
            self.emit_u8(op);
            self.emit_u16(dom_s);
            self.emit_u16(svc_s);
            self.emit_u16(eid_s);
            let _ = writeln!(
                self.listing,
                "{indent}S\" {}.{}\" S\" {eid}\" SVC-CALL",
                call.domain, call.service
            );
        }
        Ok(())
    }

    fn finish_binary(&self) -> Result<(Vec<u8>, usize), String> {
        let str_bytes = self.strings.encode()?;
        let has_trig_ids = self.triggers.iter().any(|t| t.trig_id_str != NO_STR);
        let has_cfg2 = !self.bundle.is_empty();
        let mut flags = if has_trig_ids { MFB_FLAG_TRIG_ID } else { 0u32 };
        if has_cfg2 {
            flags |= cfg2::MFB_FLAG_CFG2;
        }
        let trig_entry_len = if has_trig_ids { MFB_TRIG_LEN_EXT } else { MFB_TRIG_LEN };
        let cfg2_off: u32 = if has_cfg2 {
            (MFB_HEADER_LEN
                + str_bytes.len()
                + self.autos.len() * MFB_AUTO_LEN
                + self.triggers.len() * trig_entry_len
                + self.code.len()) as u32
        } else {
            0
        };

        let mut out = Vec::new();
        out.extend_from_slice(MFB_MAGIC);
        out.extend_from_slice(&(self.strings.items.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.autos.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.triggers.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.code.len() as u16).to_le_bytes());
        out.extend_from_slice(&(str_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&cfg2_off.to_le_bytes());

        out.extend_from_slice(&str_bytes);

        for a in &self.autos {
            out.extend_from_slice(&a.id_str.to_le_bytes());
            out.extend_from_slice(&a.alias_str.to_le_bytes());
            out.extend_from_slice(&a.entity_id_str.to_le_bytes());
            out.push(a.mode);
            out.push(a.initial_state);
            out.extend_from_slice(&a.max_runs.to_le_bytes());
            out.extend_from_slice(&a.cond_pc.to_le_bytes());
            out.extend_from_slice(&a.act_pc.to_le_bytes());
        }

        for t in &self.triggers {
            out.extend_from_slice(&t.auto_idx.to_le_bytes());
            out.push(t.kind);
            out.push(t.flags);
            out.extend_from_slice(&t.target_str.to_le_bytes());
            out.extend_from_slice(&t.from_str.to_le_bytes());
            out.extend_from_slice(&t.to_str.to_le_bytes());
            out.extend_from_slice(&t.hold_ms.to_le_bytes());
            out.extend_from_slice(&t.above.to_le_bytes());
            out.extend_from_slice(&t.below.to_le_bytes());
            if has_trig_ids {
                out.extend_from_slice(&t.trig_id_str.to_le_bytes());
            }
        }

        out.extend_from_slice(&self.code);
        if has_cfg2 {
            out.extend_from_slice(&self.bundle.encode());
        }
        Ok((out, str_bytes.len()))
    }

    fn build_discovered_entities_json(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for ent in self.entities.values() {
            let domain = ent.entity_id.split('.').next().unwrap_or("sensor");
            let is_toggle_domain = matches!(
                domain,
                "binary_sensor" | "switch" | "light" | "fan" | "siren" | "input_boolean"
            );
            let kind = if ent.is_numeric {
                "numeric"
            } else if is_toggle_domain {
                if domain == "binary_sensor" {
                    "binary"
                } else {
                    "switch"
                }
            } else if domain == "sensor" && ent.states.is_empty() {
                "numeric"
            } else {
                "state"
            };

            let mut suggested: Vec<String> = ent.states.iter().cloned().collect();
            if kind == "binary" || kind == "switch" {
                for s in ["off", "on"] {
                    if !suggested.iter().any(|x| x == s) {
                        suggested.push(s.to_string());
                    }
                }
            } else if kind == "state" && suggested.is_empty() {
                suggested.push("off".to_string());
                suggested.push("on".to_string());
            }

            let (min_v, max_v, default_state) = if kind == "numeric" {
                if ent.thresholds.is_empty() {
                    (0.0, 100.0, "20".to_string())
                } else {
                    let lo = ent
                        .thresholds
                        .iter()
                        .copied()
                        .fold(f64::INFINITY, f64::min);
                    let hi = ent
                        .thresholds
                        .iter()
                        .copied()
                        .fold(f64::NEG_INFINITY, f64::max);
                    let span = (hi - lo).abs().max(20.0);
                    let min_v = ((lo - span).floor()).min(0.0);
                    let max_v = (hi + span).ceil();
                    let def = (lo - (span * 0.25).max(5.0)).round();
                    (min_v, max_v, format_num(def))
                }
            } else if kind == "binary" || kind == "switch" {
                (0.0, 1.0, "off".to_string())
            } else {
                let def = suggested.first().cloned().unwrap_or_else(|| "idle".to_string());
                (0.0, 1.0, def)
            };

            out.push(json!({
                "entity_id": ent.entity_id,
                "domain": domain,
                "kind": kind,
                "default_state": default_state,
                "suggested_states": suggested,
                "min": min_v,
                "max": max_v,
                "thresholds": ent.thresholds,
                "roles": ent.roles.iter().cloned().collect::<Vec<_>>(),
            }));
        }
        out
    }
}

fn extract_eids(val: Option<&Value>) -> (bool, Vec<String>) {
    match val {
        Some(Value::String(s)) => (false, s.split(',').map(|x| x.trim().to_lowercase()).collect()),
        Some(Value::Array(arr)) => (
            true,
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_lowercase())
                .collect(),
        ),
        _ => (false, vec![String::new()]),
    }
}

fn format_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{v:.1}")
    }
}

fn format_milli(milli: i32, force_dot_zero: bool) -> String {
    let mut out = String::new();
    let mag: u32 = if milli < 0 {
        out.push('-');
        (-(i64::from(milli))) as u32
    } else {
        milli as u32
    };
    let whole = mag / 1000;
    let frac = mag % 1000;
    let _ = write!(out, "{whole}");
    if frac != 0 {
        out.push('.');
        let d0 = (b'0' + (frac / 100) as u8) as char;
        let d1 = (b'0' + ((frac / 10) % 10) as u8) as char;
        let d2 = (b'0' + (frac % 10) as u8) as char;
        out.push(d0);
        if d2 != '0' {
            out.push(d1);
            out.push(d2);
        } else if d1 != '0' {
            out.push(d1);
        }
    } else if force_dot_zero {
        out.push_str(".0");
    }
    out
}

fn compile_numeric_bounds(spec: &NumericStateSpec) -> Result<(u8, f64, f64), String> {
    if spec.attribute.is_some() || spec.value_template.is_some() {
        return Err("numeric_state attribute/value_template not yet compiled to Forth".into());
    }
    let mut mask = 0u8;
    let above = match &spec.above {
        Some(Threshold::Number(n)) => {
            mask |= 1;
            *n
        }
        Some(Threshold::Entity(_)) => return Err("entity threshold not yet compiled to Forth".into()),
        None => f64::NAN,
    };
    let below = match &spec.below {
        Some(Threshold::Number(n)) => {
            mask |= 2;
            *n
        }
        Some(Threshold::Entity(_)) => return Err("entity threshold not yet compiled to Forth".into()),
        None => f64::NAN,
    };
    Ok((mask, above, below))
}

fn unquote(s: &str) -> Option<&str> {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('\'') && s.ends_with('\''))
            || (s.starts_with('"') && s.ends_with('"')))
    {
        Some(&s[1..s.len() - 1])
    } else {
        None
    }
}

fn f64_to_milli(v: f64) -> Result<i32, String> {
    if !v.is_finite() {
        return Err("non-finite numeric literal".into());
    }
    let scaled = (v * 1000.0).round();
    if !(-2_147_483_000.0..=2_147_483_000.0).contains(&scaled) {
        return Err(format!("numeric literal `{v}` exceeds fixed-point milli-unit range"));
    }
    Ok(scaled as i32)
}

fn parse_milli_str(s: &str) -> Option<i32> {
    let v = s.trim().parse::<f64>().ok()?;
    if !v.is_finite() {
        return None;
    }
    let scaled = (v * 1000.0).round().clamp(-2_147_483_000.0, 2_147_483_000.0);
    Some(scaled as i32)
}

fn parens_wrap_whole(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'(' || bytes[bytes.len() - 1] != b')' {
        return false;
    }
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 && i + 1 < bytes.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn split_top_level_cmp<'a>(s: &'a str, sep: &str) -> Option<(&'a str, &'a str)> {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let sep_b = sep.as_bytes();
    let mut i = 0;
    while i + sep_b.len() <= bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && &bytes[i..i + sep_b.len()] == sep_b => {
                if sep_b.len() == 1 && i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    i += 2;
                    continue;
                }
                return Some((&s[..i], &s[i + sep_b.len()..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn rsplit_top_level_add_sub(s: &str) -> Option<(&str, char, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut last: Option<(usize, char)> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'+' | b'-' if depth == 0 => {
                let prev = s[..i].trim_end().as_bytes().last().copied();
                let is_unary = match prev {
                    None => true,
                    Some(c) => matches!(c, b'+' | b'-' | b'*' | b'/' | b'%' | b'(' | b',' | b'|'),
                };
                if !is_unary {
                    last = Some((i, b as char));
                }
            }
            _ => {}
        }
    }
    last.map(|(idx, op)| (&s[..idx], op, &s[idx + 1..]))
}

fn rsplit_top_level_mul_div(s: &str) -> Option<(&str, char, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut last: Option<(usize, char)> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'*' | b'/' | b'%' if depth == 0 => {
                last = Some((i, b as char));
            }
            _ => {}
        }
    }
    last.map(|(idx, op)| (&s[..idx], op, &s[idx + 1..]))
}

fn parse_states_num_expr(expr: &str) -> Result<Option<(&str, i32)>, String> {
    let expr = expr.trim();
    if let Some((lhs, rhs)) = split_top_level(expr, "|") {
        let lhs = lhs.trim();
        let rhs = rhs.trim();
        if let Some(inner) = lhs.strip_prefix("states(").and_then(|s| s.strip_suffix(')'))
            && let Some(eid) = unquote(inner.trim())
        {
            let def = if rhs == "float" || rhs == "int" {
                0
            } else if let Some(arg) = rhs
                .strip_prefix("float(")
                .or_else(|| rhs.strip_prefix("int("))
                .and_then(|s| s.strip_suffix(')'))
            {
                let arg = arg.trim();
                if arg.is_empty() {
                    0
                } else {
                    let v: f64 = arg
                        .parse()
                        .map_err(|_| format!("non-numeric default `{arg}` in `{expr}`"))?;
                    f64_to_milli(v)?
                }
            } else {
                return Ok(None);
            };
            return Ok(Some((eid, def)));
        }
    }
    if let Some(args) = expr
        .strip_prefix("float(")
        .or_else(|| expr.strip_prefix("int("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let (first, def) = if let Some((a, b)) = split_top_level(args, ",") {
            let v: f64 = b
                .trim()
                .parse()
                .map_err(|_| format!("non-numeric default `{}` in `{expr}`", b.trim()))?;
            (a.trim(), f64_to_milli(v)?)
        } else {
            (args.trim(), 0)
        };
        if let Some(inner) = first.strip_prefix("states(").and_then(|s| s.strip_suffix(')'))
            && let Some(eid) = unquote(inner.trim())
        {
            return Ok(Some((eid, def)));
        }
    }
    Ok(None)
}

fn split_top_level<'a>(s: &'a str, sep: &str) -> Option<(&'a str, &'a str)> {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let sep_b = sep.as_bytes();
    let mut i = 0;
    while i + sep_b.len() <= bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && &bytes[i..i + sep_b.len()] == sep_b => {
                return Some((&s[..i], &s[i + sep_b.len()..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// =========================================================================
// 2. Live MFB1 Token-Threaded Forth VM (matching forth/vm.h & marge_forth.c)
// =========================================================================

#[derive(Clone)]
struct VmAuto {
    id_str: u16,
    alias_str: u16,
    entity_id_str: u16,
    mode: u8,
    initial_state: u8,
    max_runs: u16,
    cond_pc: u16,
    act_pc: u16,
    enabled: bool,
    current_runs: u16,
    queued_runs: u16,
    queued_trig_ids: Vec<u16>,
    last_triggered_ms: Option<u64>,
    trigger_count: u32,
}

#[derive(Clone)]
struct VmTrigger {
    auto_idx: u16,
    kind: u8,
    flags: u8,
    target_str: u16,
    from_str: u16,
    to_str: u16,
    hold_ms: u32,
    above: f64,
    below: f64,
    trig_id_str: u16,
}

#[derive(Clone)]
struct VmTask {
    id: u32,
    active: bool,
    sleeping: bool,
    waiting: bool,
    wait_continue: bool,
    auto_idx: u16,
    pc: u16,
    trig_id_str: u16,
    wait_eid_str: u16,
    wait_to_str: u16,
    dstack: [i32; VM_DSTACK_SIZE],
    sp: usize,
    rstack: [u16; VM_RSTACK_SIZE],
    rsp: usize,
    locals: [i32; VM_MAX_LOCALS],
    wake_ms: u64,
    delay_total_ms: u32,
}

impl Default for VmTask {
    fn default() -> Self {
        Self {
            id: 0,
            active: false,
            sleeping: false,
            waiting: false,
            wait_continue: false,
            auto_idx: 0,
            pc: 0,
            trig_id_str: NO_STR,
            wait_eid_str: NO_STR,
            wait_to_str: NO_STR,
            dstack: [0; VM_DSTACK_SIZE],
            sp: 0,
            rstack: [0; VM_RSTACK_SIZE],
            rsp: 0,
            locals: [0; VM_MAX_LOCALS],
            wake_ms: 0,
            delay_total_ms: 0,
        }
    }
}

#[derive(Clone)]
struct HoldTimer {
    trig_idx: usize,
    auto_idx: u16,
    trig_id_str: u16,
    entity_id: String,
    fire_at_ms: u64,
    hold_ms: u32,
}

#[derive(Clone)]
struct TraceEntry {
    seq: u64,
    time_ms: u64,
    kind: String, // "op" | "trigger" | "service" | "mqtt" | "delay" | "state" | "event" | "mode"
    auto_idx: Option<u16>,
    pc: Option<u16>,
    op: String,
    detail: String,
    stack: Vec<i32>,
}

struct ForthVm {
    loaded: bool,
    rom_total_bytes: usize,
    str_pool_bytes: usize,
    strings: Vec<String>,
    autos: Vec<VmAuto>,
    triggers: Vec<VmTrigger>,
    code: Vec<u8>,
    entities: BTreeMap<String, String>,
    tasks: Vec<VmTask>,
    hold_timers: Vec<HoldTimer>,
    now_ms: u64,
    ops_executed: u64,
    stack_high_water: usize,
    state_changes: u64,
    events_fired: u64,
    mqtt_published: u64,
    next_task_id: u32,
    trace_seq: u64,
    trace: Vec<TraceEntry>,
    trigger_depth: usize,
}

impl ForthVm {
    fn new() -> Self {
        Self {
            loaded: false,
            rom_total_bytes: 0,
            str_pool_bytes: 0,
            strings: Vec::new(),
            autos: Vec::new(),
            triggers: Vec::new(),
            code: Vec::new(),
            entities: BTreeMap::new(),
            tasks: vec![VmTask::default(); VM_MAX_TASKS],
            hold_timers: Vec::new(),
            now_ms: 0,
            ops_executed: 0,
            stack_high_water: 0,
            state_changes: 0,
            events_fired: 0,
            mqtt_published: 0,
            next_task_id: 1,
            trace_seq: 0,
            trace: Vec::new(),
            trigger_depth: 0,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    fn vm_str(&self, idx: u16) -> &str {
        if idx == NO_STR {
            return "";
        }
        self.strings.get(idx as usize).map(String::as_str).unwrap_or("")
    }

    fn push_trace(
        &mut self,
        kind: &str,
        auto_idx: Option<u16>,
        pc: Option<u16>,
        op: impl Into<String>,
        detail: impl Into<String>,
        stack: &[i32],
    ) {
        self.trace_seq += 1;
        self.trace.push(TraceEntry {
            seq: self.trace_seq,
            time_ms: self.now_ms,
            kind: kind.to_string(),
            auto_idx,
            pc,
            op: op.into(),
            detail: detail.into(),
            stack: stack.to_vec(),
        });
        if self.trace.len() > MAX_TRACE_ENTRIES {
            let drain = self.trace.len() - MAX_TRACE_ENTRIES;
            self.trace.drain(0..drain);
        }
    }

    fn load_mfb(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.reset();
        if bytes.len() < MFB_HEADER_LEN || &bytes[0..4] != MFB_MAGIC {
            return Err(format!("invalid MFB1 header ({} bytes)", bytes.len()));
        }
        let n_strings = rd_u16(bytes, 4) as usize;
        let n_autos = rd_u16(bytes, 6) as usize;
        let n_triggers = rd_u16(bytes, 8) as usize;
        let code_len = rd_u16(bytes, 10) as usize;
        let str_pool_bytes = rd_u32(bytes, 12) as usize;
        let hdr_flags = rd_u32(bytes, 16);
        let has_trig_ids = (hdr_flags & MFB_FLAG_TRIG_ID) != 0;
        let trig_len = if has_trig_ids { MFB_TRIG_LEN_EXT } else { MFB_TRIG_LEN };

        let mut off = MFB_HEADER_LEN;
        let mut strings = Vec::with_capacity(n_strings);
        for _ in 0..n_strings {
            if off + 2 > bytes.len() {
                return Err("truncated string length in MFB1".into());
            }
            let slen = rd_u16(bytes, off) as usize;
            off += 2;
            if off + slen + 1 > bytes.len() {
                return Err("truncated string data in MFB1".into());
            }
            let s = String::from_utf8_lossy(&bytes[off..off + slen]).into_owned();
            strings.push(s);
            off += slen + 1;
        }
        if off != MFB_HEADER_LEN + str_pool_bytes {
            return Err("string pool size mismatch in MFB1".into());
        }

        let mut autos = Vec::with_capacity(n_autos);
        for _ in 0..n_autos {
            if off + MFB_AUTO_LEN > bytes.len() {
                return Err("truncated automation table in MFB1".into());
            }
            let initial_state = bytes[off + 7];
            autos.push(VmAuto {
                id_str: rd_u16(bytes, off),
                alias_str: rd_u16(bytes, off + 2),
                entity_id_str: rd_u16(bytes, off + 4),
                mode: bytes[off + 6],
                initial_state,
                max_runs: rd_u16(bytes, off + 8),
                cond_pc: rd_u16(bytes, off + 10),
                act_pc: rd_u16(bytes, off + 12),
                enabled: initial_state != 0,
                current_runs: 0,
                queued_runs: 0,
                queued_trig_ids: Vec::new(),
                last_triggered_ms: None,
                trigger_count: 0,
            });
            off += MFB_AUTO_LEN;
        }

        let mut triggers = Vec::with_capacity(n_triggers);
        for _ in 0..n_triggers {
            if off + trig_len > bytes.len() {
                return Err("truncated trigger table in MFB1".into());
            }
            let trig_id_str = if has_trig_ids { rd_u16(bytes, off + 30) } else { NO_STR };
            triggers.push(VmTrigger {
                auto_idx: rd_u16(bytes, off),
                kind: bytes[off + 2],
                flags: bytes[off + 3],
                target_str: rd_u16(bytes, off + 4),
                from_str: rd_u16(bytes, off + 6),
                to_str: rd_u16(bytes, off + 8),
                hold_ms: rd_u32(bytes, off + 10),
                above: rd_f64(bytes, off + 14),
                below: rd_f64(bytes, off + 22),
                trig_id_str,
            });
            off += trig_len;
        }

        if off + code_len > bytes.len() {
            return Err("truncated bytecode section in MFB1".into());
        }
        let code = bytes[off..off + code_len].to_vec();

        self.loaded = true;
        self.rom_total_bytes = bytes.len();
        self.str_pool_bytes = str_pool_bytes;
        self.strings = strings;
        self.autos = autos;
        self.triggers = triggers;
        self.code = code;

        for idx in 0..self.autos.len() {
            let eid = self.vm_str(self.autos[idx].entity_id_str).to_string();
            let st = if self.autos[idx].enabled { "on" } else { "off" };
            self.entities.insert(eid, st.to_string());
        }

        self.push_trace(
            "mode",
            None,
            None,
            "ROM-LOAD",
            format!(
                "Loaded MFB1 ROM: {} B ({} autos, {} triggers, {} B bytecode, 0 mallocs)",
                self.rom_total_bytes,
                self.autos.len(),
                self.triggers.len(),
                self.code.len()
            ),
            &[],
        );
        Ok(())
    }

    fn set_state(&mut self, eid: &str, new_state: &str, fire_triggers: bool) {
        let key = eid.trim().to_lowercase();
        let old_state = self.entities.get(&key).cloned();
        self.entities.insert(key.clone(), new_state.to_string());
        self.state_changes += 1;

        let changed = old_state.as_deref() != Some(new_state);
        self.push_trace(
            "state",
            None,
            None,
            "STATE-SET",
            format!(
                "{key}: {} -> {new_state}",
                old_state.as_deref().unwrap_or("<init>")
            ),
            &[],
        );

        if fire_triggers && changed && self.trigger_depth < MAX_TRIGGER_DEPTH {
            self.trigger_depth += 1;
            self.on_state_changed(&key, old_state.as_deref(), new_state);
            self.trigger_depth -= 1;
        }
    }

    fn on_state_changed(&mut self, eid: &str, old_state: Option<&str>, new_state: &str) {
        // 0. Wake any task suspended in OP_WAIT_STATE whose trigger matched.
        for idx in 0..self.tasks.len() {
            if !self.tasks[idx].active || !self.tasks[idx].waiting {
                continue;
            }
            if self.vm_str(self.tasks[idx].wait_eid_str) != eid {
                continue;
            }
            let to_s = self.tasks[idx].wait_to_str;
            if to_s != NO_STR && new_state != self.vm_str(to_s) {
                continue;
            }
            let aidx = self.tasks[idx].auto_idx;
            let pc = self.tasks[idx].pc;
            self.tasks[idx].waiting = false;
            self.tasks[idx].wake_ms = 0;
            let st = self.task_stack_vec(idx);
            self.push_trace(
                "delay",
                Some(aidx),
                Some(pc),
                "WAIT-WAKE",
                format!("{eid} -> {new_state}; resuming task @ 0x{pc:04x}"),
                &st,
            );
            self.run_task(idx);
        }

        // Cancel any pending hold timer for this entity if its condition no longer holds.
        let mut kept_timers = Vec::with_capacity(self.hold_timers.len());
        let old_timers = std::mem::take(&mut self.hold_timers);
        for ht in old_timers {
            if ht.entity_id == eid {
                let still_holds = self
                    .triggers
                    .get(ht.trig_idx)
                    .map(|tr| self.trigger_currently_holds(tr, new_state))
                    .unwrap_or(false);
                if still_holds {
                    kept_timers.push(ht);
                } else {
                    self.push_trace(
                        "delay",
                        Some(ht.auto_idx),
                        None,
                        "HOLD-CANCEL",
                        format!("{eid} left state before {}ms hold expired", ht.hold_ms),
                        &[],
                    );
                }
            } else {
                kept_timers.push(ht);
            }
        }
        self.hold_timers = kept_timers;

        let n_triggers = self.triggers.len();
        for ti in 0..n_triggers {
            let tr = self.triggers[ti].clone();
            let aidx = tr.auto_idx as usize;
            if aidx >= self.autos.len() || !self.autos[aidx].enabled {
                continue;
            }
            if tr.kind != TRIG_STATE && tr.kind != TRIG_NUMERIC {
                continue;
            }
            if self.vm_str(tr.target_str) != eid {
                continue;
            }

            let matched = match tr.kind {
                TRIG_STATE => {
                    let from_ok = tr.from_str == NO_STR
                        || old_state.is_some_and(|o| o == self.vm_str(tr.from_str));
                    let to_ok = tr.to_str == NO_STR || new_state == self.vm_str(tr.to_str);
                    from_ok && to_ok
                }
                TRIG_NUMERIC => {
                    let Ok(nv) = parse_strict_f64(new_state) else {
                        continue;
                    };
                    let mut new_in = true;
                    if (tr.flags & 1) != 0 && !(nv > tr.above) {
                        new_in = false;
                    }
                    if (tr.flags & 2) != 0 && !(nv < tr.below) {
                        new_in = false;
                    }
                    if !new_in {
                        false
                    } else {
                        let old_in = old_state
                            .and_then(|o| parse_strict_f64(o).ok())
                            .map(|ov| {
                                let mut ok = true;
                                if (tr.flags & 1) != 0 && !(ov > tr.above) {
                                    ok = false;
                                }
                                if (tr.flags & 2) != 0 && !(ov < tr.below) {
                                    ok = false;
                                }
                                ok
                            })
                            .unwrap_or(false);
                        !old_in
                    }
                }
                _ => false,
            };

            if !matched {
                continue;
            }

            if tr.hold_ms > 0 {
                // Schedule hold timer (replacing any existing timer for this trigger).
                self.hold_timers.retain(|h| h.trig_idx != ti);
                let fire_at_ms = self.now_ms.saturating_add(tr.hold_ms as u64);
                self.hold_timers.push(HoldTimer {
                    trig_idx: ti,
                    auto_idx: tr.auto_idx,
                    trig_id_str: tr.trig_id_str,
                    entity_id: eid.to_string(),
                    fire_at_ms,
                    hold_ms: tr.hold_ms,
                });
                self.push_trace(
                    "delay",
                    Some(tr.auto_idx),
                    None,
                    "HOLD-ARM",
                    format!("{eid} matched; waiting {}ms hold", tr.hold_ms),
                    &[],
                );
                continue;
            }

            self.fire_matched_trigger(
                tr.auto_idx,
                tr.trig_id_str,
                &format!("state of {eid} -> {new_state}"),
            );
        }
    }

    fn trigger_currently_holds(&self, tr: &VmTrigger, state: &str) -> bool {
        match tr.kind {
            TRIG_STATE => tr.to_str == NO_STR || state == self.vm_str(tr.to_str),
            TRIG_NUMERIC => {
                let Ok(v) = parse_strict_f64(state) else {
                    return false;
                };
                if (tr.flags & 1) != 0 && !(v > tr.above) {
                    return false;
                }
                if (tr.flags & 2) != 0 && !(v < tr.below) {
                    return false;
                }
                true
            }
            _ => false,
        }
    }

    fn fire_event(&mut self, event_type: &str) {
        let ev = event_type.trim();
        self.events_fired += 1;
        self.push_trace("event", None, None, "EVENT", format!("Fired event '{ev}'"), &[]);
        let n_triggers = self.triggers.len();
        for ti in 0..n_triggers {
            let tr = self.triggers[ti].clone();
            if tr.kind != TRIG_EVENT {
                continue;
            }
            let aidx = tr.auto_idx as usize;
            if aidx >= self.autos.len() || !self.autos[aidx].enabled {
                continue;
            }
            if self.vm_str(tr.target_str) != ev {
                continue;
            }
            self.fire_matched_trigger(tr.auto_idx, tr.trig_id_str, &format!("event '{ev}'"));
        }
    }

    fn fire_matched_trigger(&mut self, auto_idx: u16, trig_id_str: u16, reason: &str) {
        let aidx = auto_idx as usize;
        if aidx >= self.autos.len() {
            return;
        }
        let cond_pc = self.autos[aidx].cond_pc;
        let alias = self.vm_str(self.autos[aidx].alias_str).to_string();
        self.push_trace(
            "trigger",
            Some(auto_idx),
            if cond_pc == NO_PC { None } else { Some(cond_pc) },
            "TRIGGER",
            format!("#{auto_idx} \"{alias}\" matched ({reason})"),
            &[],
        );
        if self.eval_cond(auto_idx, cond_pc, trig_id_str) {
            self.start_auto_run(auto_idx, trig_id_str);
        } else {
            self.push_trace(
                "mode",
                Some(auto_idx),
                Some(cond_pc),
                "COND-FALSE",
                format!("#{auto_idx} \"{alias}\" blocked by top-level condition"),
                &[],
            );
        }
    }

    fn eval_cond(&mut self, auto_idx: u16, start_pc: u16, trig_id_str: u16) -> bool {
        if start_pc == NO_PC || (start_pc as usize) >= self.code.len() {
            return true;
        }
        let mut dstack = [0i32; VM_DSTACK_SIZE];
        let mut sp = 0usize;
        let mut rstack = [0u16; VM_RSTACK_SIZE];
        let mut rsp = 0usize;
        let mut locals = [0i32; VM_MAX_LOCALS];
        let mut pc = start_pc as usize;
        let mut guard = 4096usize;

        while guard > 0 && pc < self.code.len() {
            guard -= 1;
            let op_pc = pc as u16;
            let op = self.code[pc];
            pc += 1;
            self.ops_executed += 1;

            match op {
                OP_EXIT => {
                    let res = pop_stack(&mut dstack, &mut sp);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "EXIT (cond)",
                        format!("-> {}", if res != 0 { "TRUE (1)" } else { "FALSE (0)" }),
                        &dstack[..sp],
                    );
                    return res != 0;
                }
                OP_CALL_SUB => {
                    if pc + 2 > self.code.len() || rsp >= VM_RSTACK_SIZE {
                        return false;
                    }
                    let target = rd_u16(&self.code, pc);
                    pc += 2;
                    if (target as usize) >= self.code.len() {
                        return false;
                    }
                    rstack[rsp] = pc as u16;
                    rsp += 1;
                    pc = target as usize;
                }
                OP_RET => {
                    if rsp > 0 {
                        rsp -= 1;
                        pc = rstack[rsp] as usize;
                    } else {
                        return pop_stack(&mut dstack, &mut sp) != 0;
                    }
                }
                OP_LIT_I32 => {
                    if pc + 4 > self.code.len() {
                        return false;
                    }
                    let v = rd_i32(&self.code, pc);
                    pc += 4;
                    push_stack(&mut dstack, &mut sp, v, &mut self.stack_high_water);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "LIT",
                        format!("{v}"),
                        &dstack[..sp],
                    );
                }
                OP_DUP => {
                    let v = if sp > 0 { dstack[sp - 1] } else { 0 };
                    push_stack(&mut dstack, &mut sp, v, &mut self.stack_high_water);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "DUP", "", &dstack[..sp]);
                }
                OP_DROP => {
                    pop_stack(&mut dstack, &mut sp);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "DROP", "", &dstack[..sp]);
                }
                OP_AND => {
                    let b = pop_stack(&mut dstack, &mut sp);
                    let a = pop_stack(&mut dstack, &mut sp);
                    push_stack(
                        &mut dstack,
                        &mut sp,
                        i32::from(a != 0 && b != 0),
                        &mut self.stack_high_water,
                    );
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "AND", "", &dstack[..sp]);
                }
                OP_OR => {
                    let b = pop_stack(&mut dstack, &mut sp);
                    let a = pop_stack(&mut dstack, &mut sp);
                    push_stack(
                        &mut dstack,
                        &mut sp,
                        i32::from(a != 0 || b != 0),
                        &mut self.stack_high_water,
                    );
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "OR", "", &dstack[..sp]);
                }
                OP_NOT => {
                    let a = pop_stack(&mut dstack, &mut sp);
                    push_stack(
                        &mut dstack,
                        &mut sp,
                        i32::from(a == 0),
                        &mut self.stack_high_water,
                    );
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "0=", "", &dstack[..sp]);
                }
                OP_BRANCH => {
                    if pc + 2 > self.code.len() {
                        return false;
                    }
                    let rel = rd_i16(&self.code, pc) as isize;
                    pc = ((pc + 2) as isize + rel) as usize;
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "BRANCH",
                        format!("-> 0x{pc:04x}"),
                        &dstack[..sp],
                    );
                }
                OP_0BRANCH => {
                    if pc + 2 > self.code.len() {
                        return false;
                    }
                    let rel = rd_i16(&self.code, pc) as isize;
                    pc += 2;
                    let flag = pop_stack(&mut dstack, &mut sp);
                    let taken = flag == 0;
                    if taken {
                        pc = (pc as isize + rel) as usize;
                    }
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "0BRANCH",
                        if taken {
                            format!("taken -> 0x{pc:04x}")
                        } else {
                            "fallthrough".into()
                        },
                        &dstack[..sp],
                    );
                }
                OP_STATE_EQ => {
                    if pc + 4 > self.code.len() {
                        return false;
                    }
                    let es = rd_u16(&self.code, pc);
                    let ss = rd_u16(&self.code, pc + 2);
                    pc += 4;
                    let eid = self.vm_str(es).to_string();
                    let want = self.vm_str(ss).to_string();
                    let cur = self.entities.get(&eid).map(String::as_str);
                    let ok = cur == Some(want.as_str());
                    push_stack(&mut dstack, &mut sp, i32::from(ok), &mut self.stack_high_water);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "STATE=",
                        format!(
                            "{eid} ({}) == \"{want}\" -> {}",
                            cur.unwrap_or("unknown"),
                            i32::from(ok)
                        ),
                        &dstack[..sp],
                    );
                }
                OP_STATE_NUM_CMP => {
                    if pc + 19 > self.code.len() {
                        return false;
                    }
                    let es = rd_u16(&self.code, pc);
                    let mask = self.code[pc + 2];
                    let above = rd_f64(&self.code, pc + 3);
                    let below = rd_f64(&self.code, pc + 11);
                    pc += 19;
                    let eid = self.vm_str(es).to_string();
                    let cur = self.entities.get(&eid).map(String::as_str);
                    let ok = check_numeric_state(cur, mask, above, below);
                    push_stack(&mut dstack, &mut sp, i32::from(ok), &mut self.stack_high_water);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "NUM-IN-RANGE?",
                        format!(
                            "{eid} ({}) {} -> {}",
                            cur.unwrap_or("unknown"),
                            fmt_bounds(mask, above, below),
                            i32::from(ok)
                        ),
                        &dstack[..sp],
                    );
                }
                OP_TRIG_ID_EQ => {
                    if pc + 2 > self.code.len() {
                        return false;
                    }
                    let exp_s = rd_u16(&self.code, pc);
                    pc += 2;
                    let eq = trig_id_str != NO_STR
                        && exp_s != NO_STR
                        && (trig_id_str == exp_s
                            || self.vm_str(trig_id_str) == self.vm_str(exp_s));
                    push_stack(&mut dstack, &mut sp, i32::from(eq), &mut self.stack_high_water);
                    let exp = self.vm_str(exp_s).to_string();
                    let cur = if trig_id_str == NO_STR {
                        "<none>".to_string()
                    } else {
                        self.vm_str(trig_id_str).to_string()
                    };
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "TRIG-ID=",
                        format!("trigger.id ({cur}) == \"{exp}\" -> {}", i32::from(eq)),
                        &dstack[..sp],
                    );
                }
                OP_ADD | OP_SUB | OP_MUL_FP | OP_DIV_FP | OP_MOD_FP | OP_MIN | OP_MAX
                | OP_CMP_GT | OP_CMP_LT | OP_CMP_GE | OP_CMP_LE | OP_CMP_EQ => {
                    let b = pop_stack(&mut dstack, &mut sp);
                    let a = pop_stack(&mut dstack, &mut sp);
                    let (name, res) = match op {
                        OP_ADD => ("+", a.wrapping_add(b)),
                        OP_SUB => ("-", a.wrapping_sub(b)),
                        OP_MUL_FP => {
                            let prod = i64::from(a) * i64::from(b);
                            let r = if prod >= 0 { (prod + 500) / 1000 } else { (prod - 500) / 1000 };
                            ("*FP", r as i32)
                        }
                        OP_DIV_FP => {
                            if b == 0 {
                                return false;
                            }
                            ("/FP", ((i64::from(a) * 1000) / i64::from(b)) as i32)
                        }
                        OP_MOD_FP => {
                            if b == 0 {
                                return false;
                            }
                            ("MOD", (i64::from(a) % i64::from(b)) as i32)
                        }
                        OP_MIN => ("MIN", a.min(b)),
                        OP_MAX => ("MAX", a.max(b)),
                        OP_CMP_GT => (">", i32::from(a > b)),
                        OP_CMP_LT => ("<", i32::from(a < b)),
                        OP_CMP_GE => (">=", i32::from(a >= b)),
                        OP_CMP_LE => ("<=", i32::from(a <= b)),
                        OP_CMP_EQ => ("=", i32::from(a == b)),
                        _ => unreachable!(),
                    };
                    push_stack(&mut dstack, &mut sp, res, &mut self.stack_high_water);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        name,
                        format!("{a} {name} {b} -> {res}"),
                        &dstack[..sp],
                    );
                }
                OP_GET_NUM_DEF => {
                    if pc + 6 > self.code.len() {
                        return false;
                    }
                    let es = rd_u16(&self.code, pc);
                    let def_m = rd_i32(&self.code, pc + 2);
                    pc += 6;
                    let eid = self.vm_str(es).to_string();
                    let val = self
                        .entities
                        .get(&eid)
                        .and_then(|s| parse_milli_str(s))
                        .unwrap_or(def_m);
                    push_stack(&mut dstack, &mut sp, val, &mut self.stack_high_water);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "GET-NUM",
                        format!("{eid} -> {val} (milli)"),
                        &dstack[..sp],
                    );
                }
                OP_LOAD_VAR => {
                    if pc + 1 > self.code.len() {
                        return false;
                    }
                    let slot = self.code[pc] as usize;
                    pc += 1;
                    if slot >= VM_MAX_LOCALS {
                        return false;
                    }
                    let v = locals[slot];
                    push_stack(&mut dstack, &mut sp, v, &mut self.stack_high_water);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "VAR@",
                        format!("var[{slot}] -> {v}"),
                        &dstack[..sp],
                    );
                }
                OP_STORE_VAR => {
                    if pc + 1 > self.code.len() {
                        return false;
                    }
                    let slot = self.code[pc] as usize;
                    pc += 1;
                    if slot >= VM_MAX_LOCALS {
                        return false;
                    }
                    let v = pop_stack(&mut dstack, &mut sp);
                    locals[slot] = v;
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "TO-VAR",
                        format!("var[{slot}] = {v}"),
                        &dstack[..sp],
                    );
                }
                _ => return false,
            }
        }
        false
    }

    fn cancel_auto_tasks(&mut self, auto_idx: u16) {
        for task in &mut self.tasks {
            if task.active && task.auto_idx == auto_idx {
                task.active = false;
                task.sleeping = false;
                task.waiting = false;
            }
        }
        if let Some(a) = self.autos.get_mut(auto_idx as usize) {
            a.current_runs = 0;
            a.queued_runs = 0;
            a.queued_trig_ids.clear();
        }
    }

    fn start_auto_run(&mut self, auto_idx: u16, trig_id_str: u16) {
        let aidx = auto_idx as usize;
        if aidx >= self.autos.len() {
            return;
        }
        let (mode, current_runs, queued_runs, max_runs, act_pc) = {
            let a = &self.autos[aidx];
            (a.mode, a.current_runs, a.queued_runs, a.max_runs, a.act_pc)
        };

        if mode == MODE_SINGLE && current_runs >= 1 {
            self.push_trace(
                "mode",
                Some(auto_idx),
                None,
                "MODE-SINGLE",
                "Already running — ignored new trigger",
                &[],
            );
            return;
        }
        if mode == MODE_RESTART && current_runs >= 1 {
            self.cancel_auto_tasks(auto_idx);
            self.push_trace(
                "mode",
                Some(auto_idx),
                None,
                "MODE-RESTART",
                "Cancelled previous sleeping task; restarting from act_pc",
                &[],
            );
        }
        if mode == MODE_QUEUED && current_runs >= 1 {
            if queued_runs < max_runs && (queued_runs as usize) < VM_MAX_QUEUED {
                self.autos[aidx].queued_runs += 1;
                self.autos[aidx].queued_trig_ids.push(trig_id_str);
                let q = self.autos[aidx].queued_runs;
                self.push_trace(
                    "mode",
                    Some(auto_idx),
                    None,
                    "MODE-QUEUED",
                    format!("Enqueued run ({q} waiting)"),
                    &[],
                );
            }
            return;
        }
        if mode == MODE_PARALLEL && current_runs >= max_runs {
            self.push_trace(
                "mode",
                Some(auto_idx),
                None,
                "MODE-PARALLEL",
                format!("Max parallel runs ({max_runs}) reached — ignored"),
                &[],
            );
            return;
        }

        let Some(slot_idx) = self.tasks.iter().position(|t| !t.active) else {
            self.push_trace("mode", Some(auto_idx), None, "TASK-FULL", "No free VM task slots", &[]);
            return;
        };

        let task_id = self.next_task_id;
        self.next_task_id += 1;
        self.tasks[slot_idx] = VmTask {
            id: task_id,
            active: true,
            sleeping: false,
            waiting: false,
            wait_continue: false,
            auto_idx,
            pc: act_pc,
            trig_id_str,
            wait_eid_str: NO_STR,
            wait_to_str: NO_STR,
            dstack: [0; VM_DSTACK_SIZE],
            sp: 0,
            rstack: [0; VM_RSTACK_SIZE],
            rsp: 0,
            locals: [0; VM_MAX_LOCALS],
            wake_ms: 0,
            delay_total_ms: 0,
        };

        self.autos[aidx].current_runs += 1;
        self.autos[aidx].last_triggered_ms = Some(self.now_ms);
        self.autos[aidx].trigger_count += 1;

        self.run_task(slot_idx);
    }

    fn finish_task(&mut self, slot_idx: usize) {
        let auto_idx = self.tasks[slot_idx].auto_idx;
        self.tasks[slot_idx].active = false;
        self.tasks[slot_idx].sleeping = false;
        self.tasks[slot_idx].waiting = false;
        let aidx = auto_idx as usize;
        if aidx < self.autos.len() {
            if self.autos[aidx].current_runs > 0 {
                self.autos[aidx].current_runs -= 1;
            }
            if self.autos[aidx].mode == MODE_QUEUED
                && self.autos[aidx].queued_runs > 0
                && self.autos[aidx].current_runs == 0
            {
                self.autos[aidx].queued_runs -= 1;
                let next_tid = if self.autos[aidx].queued_trig_ids.is_empty() {
                    NO_STR
                } else {
                    self.autos[aidx].queued_trig_ids.remove(0)
                };
                self.start_auto_run(auto_idx, next_tid);
            }
        }
    }

    fn run_task(&mut self, slot_idx: usize) {
        let mut guard = 8192usize;
        while self.tasks[slot_idx].active
            && !self.tasks[slot_idx].sleeping
            && !self.tasks[slot_idx].waiting
            && guard > 0
            && (self.tasks[slot_idx].pc as usize) < self.code.len()
        {
            guard -= 1;
            let auto_idx = self.tasks[slot_idx].auto_idx;
            let op_pc = self.tasks[slot_idx].pc;
            let mut pc = op_pc as usize;
            let op = self.code[pc];
            pc += 1;
            self.tasks[slot_idx].pc = pc as u16;
            self.ops_executed += 1;

            match op {
                OP_EXIT => {
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "EXIT", "Task complete", &st);
                    self.finish_task(slot_idx);
                    return;
                }
                OP_LIT_I32 => {
                    if pc + 4 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let v = rd_i32(&self.code, pc);
                    self.tasks[slot_idx].pc = (pc + 4) as u16;
                    self.task_push(slot_idx, v);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "LIT", format!("{v}"), &st);
                }
                OP_DUP => {
                    let v = {
                        let t = &self.tasks[slot_idx];
                        if t.sp > 0 { t.dstack[t.sp - 1] } else { 0 }
                    };
                    self.task_push(slot_idx, v);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "DUP", "", &st);
                }
                OP_DROP => {
                    self.task_pop(slot_idx);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "DROP", "", &st);
                }
                OP_AND => {
                    let b = self.task_pop(slot_idx);
                    let a = self.task_pop(slot_idx);
                    self.task_push(slot_idx, i32::from(a != 0 && b != 0));
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "AND", "", &st);
                }
                OP_OR => {
                    let b = self.task_pop(slot_idx);
                    let a = self.task_pop(slot_idx);
                    self.task_push(slot_idx, i32::from(a != 0 || b != 0));
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "OR", "", &st);
                }
                OP_NOT => {
                    let a = self.task_pop(slot_idx);
                    self.task_push(slot_idx, i32::from(a == 0));
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace("op", Some(auto_idx), Some(op_pc), "0=", "", &st);
                }
                OP_BRANCH => {
                    if pc + 2 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let rel = rd_i16(&self.code, pc) as isize;
                    let next_pc = ((pc + 2) as isize + rel) as u16;
                    self.tasks[slot_idx].pc = next_pc;
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "BRANCH",
                        format!("-> 0x{next_pc:04x}"),
                        &st,
                    );
                }
                OP_0BRANCH => {
                    if pc + 2 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let rel = rd_i16(&self.code, pc) as isize;
                    let after = pc + 2;
                    let flag = self.task_pop(slot_idx);
                    let next_pc = if flag == 0 {
                        (after as isize + rel) as u16
                    } else {
                        after as u16
                    };
                    self.tasks[slot_idx].pc = next_pc;
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "0BRANCH",
                        if flag == 0 {
                            format!("taken -> 0x{next_pc:04x}")
                        } else {
                            "fallthrough".into()
                        },
                        &st,
                    );
                }
                OP_STATE_EQ => {
                    if pc + 4 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let es = rd_u16(&self.code, pc);
                    let ss = rd_u16(&self.code, pc + 2);
                    self.tasks[slot_idx].pc = (pc + 4) as u16;
                    let eid = self.vm_str(es).to_string();
                    let want = self.vm_str(ss).to_string();
                    let cur = self.entities.get(&eid).cloned();
                    let ok = cur.as_deref() == Some(want.as_str());
                    self.task_push(slot_idx, i32::from(ok));
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "STATE=",
                        format!(
                            "{eid} ({}) == \"{want}\" -> {}",
                            cur.as_deref().unwrap_or("unknown"),
                            i32::from(ok)
                        ),
                        &st,
                    );
                }
                OP_STATE_NUM_CMP => {
                    if pc + 19 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let es = rd_u16(&self.code, pc);
                    let mask = self.code[pc + 2];
                    let above = rd_f64(&self.code, pc + 3);
                    let below = rd_f64(&self.code, pc + 11);
                    self.tasks[slot_idx].pc = (pc + 19) as u16;
                    let eid = self.vm_str(es).to_string();
                    let cur = self.entities.get(&eid).cloned();
                    let ok = check_numeric_state(cur.as_deref(), mask, above, below);
                    self.task_push(slot_idx, i32::from(ok));
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "NUM-IN-RANGE?",
                        format!(
                            "{eid} ({}) {} -> {}",
                            cur.as_deref().unwrap_or("unknown"),
                            fmt_bounds(mask, above, below),
                            i32::from(ok)
                        ),
                        &st,
                    );
                }
                OP_TRIG_ID_EQ => {
                    if pc + 2 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let exp_s = rd_u16(&self.code, pc);
                    self.tasks[slot_idx].pc = (pc + 2) as u16;
                    let tid = self.tasks[slot_idx].trig_id_str;
                    let eq = tid != NO_STR
                        && exp_s != NO_STR
                        && (tid == exp_s || self.vm_str(tid) == self.vm_str(exp_s));
                    self.task_push(slot_idx, i32::from(eq));
                    let exp = self.vm_str(exp_s).to_string();
                    let cur = if tid == NO_STR {
                        "<none>".to_string()
                    } else {
                        self.vm_str(tid).to_string()
                    };
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "TRIG-ID=",
                        format!("trigger.id ({cur}) == \"{exp}\" -> {}", i32::from(eq)),
                        &st,
                    );
                }
                OP_SVC_CALL | OP_SVC_CALL_ONE => {
                    if pc + 6 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let ds = rd_u16(&self.code, pc);
                    let ss = rd_u16(&self.code, pc + 2);
                    let es = rd_u16(&self.code, pc + 4);
                    self.tasks[slot_idx].pc = (pc + 6) as u16;
                    let domain = self.vm_str(ds).to_string();
                    let service = self.vm_str(ss).to_string();
                    let eid = if es == NO_STR {
                        String::new()
                    } else {
                        self.vm_str(es).to_string()
                    };
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "service",
                        Some(auto_idx),
                        Some(op_pc),
                        "SVC-CALL",
                        if eid.is_empty() {
                            format!("{domain}.{service}()")
                        } else {
                            format!("{domain}.{service}({eid})")
                        },
                        &st,
                    );
                    self.execute_service(&domain, &service, &eid, None);
                }
                OP_SVC_CALL_ARG => {
                    if pc + 8 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let ds = rd_u16(&self.code, pc);
                    let ss = rd_u16(&self.code, pc + 2);
                    let es = rd_u16(&self.code, pc + 4);
                    let arg_s = rd_u16(&self.code, pc + 6);
                    self.tasks[slot_idx].pc = (pc + 8) as u16;
                    let domain = self.vm_str(ds).to_string();
                    let service = self.vm_str(ss).to_string();
                    let eid = if es == NO_STR {
                        String::new()
                    } else {
                        self.vm_str(es).to_string()
                    };
                    let arg = if arg_s == NO_STR {
                        None
                    } else {
                        Some(self.vm_str(arg_s).to_string())
                    };
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "service",
                        Some(auto_idx),
                        Some(op_pc),
                        "SVC-CALL-ARG",
                        format!(
                            "{domain}.{service}({eid}, \"{}\")",
                            arg.as_deref().unwrap_or("")
                        ),
                        &st,
                    );
                    self.execute_service(&domain, &service, &eid, arg.as_deref());
                }
                OP_SVC_CALL_NUM => {
                    if pc + 6 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let ds = rd_u16(&self.code, pc);
                    let ss = rd_u16(&self.code, pc + 2);
                    let es = rd_u16(&self.code, pc + 4);
                    self.tasks[slot_idx].pc = (pc + 6) as u16;
                    let val = self.task_pop(slot_idx);
                    let domain = self.vm_str(ds).to_string();
                    let service = self.vm_str(ss).to_string();
                    let eid = if es == NO_STR {
                        String::new()
                    } else {
                        self.vm_str(es).to_string()
                    };
                    let arg_str = format_milli(val, false);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "service",
                        Some(auto_idx),
                        Some(op_pc),
                        "SVC-CALL-NUM",
                        format!("{domain}.{service}({eid}, {arg_str})"),
                        &st,
                    );
                    self.execute_service(&domain, &service, &eid, Some(&arg_str));
                }
                OP_WAIT_STATE => {
                    if pc + 9 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let es = rd_u16(&self.code, pc);
                    let to_s = rd_u16(&self.code, pc + 2);
                    let tmo_ms = rd_u32(&self.code, pc + 4);
                    let cont = self.code[pc + 8] != 0;
                    self.tasks[slot_idx].pc = (pc + 9) as u16;
                    self.tasks[slot_idx].waiting = true;
                    self.tasks[slot_idx].wait_eid_str = es;
                    self.tasks[slot_idx].wait_to_str = to_s;
                    self.tasks[slot_idx].wait_continue = cont;
                    self.tasks[slot_idx].wake_ms = if tmo_ms > 0 {
                        self.now_ms.saturating_add(tmo_ms as u64)
                    } else {
                        0
                    };
                    self.tasks[slot_idx].delay_total_ms = tmo_ms;
                    let eid = self.vm_str(es).to_string();
                    let to_desc = if to_s == NO_STR {
                        "*".to_string()
                    } else {
                        self.vm_str(to_s).to_string()
                    };
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "delay",
                        Some(auto_idx),
                        Some(op_pc),
                        "WAIT-STATE",
                        format!(
                            "Wait for {eid} -> \"{to_desc}\" (timeout={tmo_ms}ms, continue={cont})"
                        ),
                        &st,
                    );
                    return;
                }
                OP_MQTT_PUB => {
                    if pc + 6 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let ts = rd_u16(&self.code, pc);
                    let ps = rd_u16(&self.code, pc + 2);
                    let qos = self.code[pc + 4];
                    let retain = self.code[pc + 5] != 0;
                    self.tasks[slot_idx].pc = (pc + 6) as u16;
                    let topic = self.vm_str(ts).to_string();
                    let payload = self.vm_str(ps).to_string();
                    self.mqtt_published += 1;
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "mqtt",
                        Some(auto_idx),
                        Some(op_pc),
                        "MQTT-PUB",
                        format!(
                            "topic=\"{topic}\" payload=\"{payload}\" qos={qos} retain={retain}"
                        ),
                        &st,
                    );
                }
                OP_DELAY_MS => {
                    if pc + 4 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let ms = rd_u32(&self.code, pc);
                    self.tasks[slot_idx].pc = (pc + 4) as u16;
                    let st = self.task_stack_vec(slot_idx);
                    if ms > 0 {
                        self.tasks[slot_idx].sleeping = true;
                        self.tasks[slot_idx].wake_ms = self.now_ms.saturating_add(ms as u64);
                        self.tasks[slot_idx].delay_total_ms = ms;
                        self.push_trace(
                            "delay",
                            Some(auto_idx),
                            Some(op_pc),
                            "MS-DELAY",
                            format!("Yield task for {ms} ms (wake @ t={}ms)", self.tasks[slot_idx].wake_ms),
                            &st,
                        );
                        return;
                    }
                }
                OP_ASSERT_COND => {
                    let flag = self.task_pop(slot_idx);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "ASSERT-COND",
                        if flag != 0 { "pass" } else { "FAILED -> abort sequence" },
                        &st,
                    );
                    if flag == 0 {
                        self.finish_task(slot_idx);
                        return;
                    }
                }
                OP_DEC_JNZ => {
                    if pc + 2 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let rel = rd_i16(&self.code, pc) as isize;
                    let after = pc + 2;
                    let n = self.task_pop(slot_idx).wrapping_sub(1);
                    self.task_push(slot_idx, n);
                    let next_pc = if n > 0 {
                        (after as isize + rel) as u16
                    } else {
                        after as u16
                    };
                    self.tasks[slot_idx].pc = next_pc;
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "DEC-JNZ",
                        if n > 0 {
                            format!("remaining={n} -> loop 0x{next_pc:04x}")
                        } else {
                            "remaining=0 -> exit loop".into()
                        },
                        &st,
                    );
                }
                OP_CALL_SUB => {
                    if pc + 2 > self.code.len() || self.tasks[slot_idx].rsp >= VM_RSTACK_SIZE {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let target = rd_u16(&self.code, pc);
                    let ret_pc = (pc + 2) as u16;
                    if (target as usize) >= self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let rsp = self.tasks[slot_idx].rsp;
                    self.tasks[slot_idx].rstack[rsp] = ret_pc;
                    self.tasks[slot_idx].rsp = rsp + 1;
                    self.tasks[slot_idx].pc = target;
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "CALL",
                        format!("-> 0x{target:04x} (ret 0x{ret_pc:04x})"),
                        &st,
                    );
                }
                OP_RET => {
                    if self.tasks[slot_idx].rsp > 0 {
                        let rsp = self.tasks[slot_idx].rsp - 1;
                        self.tasks[slot_idx].rsp = rsp;
                        let ret_pc = self.tasks[slot_idx].rstack[rsp];
                        self.tasks[slot_idx].pc = ret_pc;
                        let st = self.task_stack_vec(slot_idx);
                        self.push_trace(
                            "op",
                            Some(auto_idx),
                            Some(op_pc),
                            "RET",
                            format!("-> 0x{ret_pc:04x}"),
                            &st,
                        );
                    } else {
                        self.finish_task(slot_idx);
                        return;
                    }
                }
                OP_ADD | OP_SUB | OP_MUL_FP | OP_DIV_FP | OP_MOD_FP | OP_MIN | OP_MAX
                | OP_CMP_GT | OP_CMP_LT | OP_CMP_GE | OP_CMP_LE | OP_CMP_EQ => {
                    let b = self.task_pop(slot_idx);
                    let a = self.task_pop(slot_idx);
                    let (name, res) = match op {
                        OP_ADD => ("+", a.wrapping_add(b)),
                        OP_SUB => ("-", a.wrapping_sub(b)),
                        OP_MUL_FP => {
                            let prod = i64::from(a) * i64::from(b);
                            let r = if prod >= 0 { (prod + 500) / 1000 } else { (prod - 500) / 1000 };
                            ("*FP", r as i32)
                        }
                        OP_DIV_FP => {
                            if b == 0 {
                                self.finish_task(slot_idx);
                                return;
                            }
                            ("/FP", ((i64::from(a) * 1000) / i64::from(b)) as i32)
                        }
                        OP_MOD_FP => {
                            if b == 0 {
                                self.finish_task(slot_idx);
                                return;
                            }
                            ("MOD", (i64::from(a) % i64::from(b)) as i32)
                        }
                        OP_MIN => ("MIN", a.min(b)),
                        OP_MAX => ("MAX", a.max(b)),
                        OP_CMP_GT => (">", i32::from(a > b)),
                        OP_CMP_LT => ("<", i32::from(a < b)),
                        OP_CMP_GE => (">=", i32::from(a >= b)),
                        OP_CMP_LE => ("<=", i32::from(a <= b)),
                        OP_CMP_EQ => ("=", i32::from(a == b)),
                        _ => unreachable!(),
                    };
                    self.task_push(slot_idx, res);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        name,
                        format!("{a} {name} {b} -> {res}"),
                        &st,
                    );
                }
                OP_GET_NUM_DEF => {
                    if pc + 6 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let es = rd_u16(&self.code, pc);
                    let def_m = rd_i32(&self.code, pc + 2);
                    self.tasks[slot_idx].pc = (pc + 6) as u16;
                    let eid = self.vm_str(es).to_string();
                    let val = self
                        .entities
                        .get(&eid)
                        .and_then(|s| parse_milli_str(s))
                        .unwrap_or(def_m);
                    self.task_push(slot_idx, val);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "GET-NUM",
                        format!("{eid} -> {val} (milli)"),
                        &st,
                    );
                }
                OP_SET_NUM => {
                    if pc + 2 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let es = rd_u16(&self.code, pc);
                    self.tasks[slot_idx].pc = (pc + 2) as u16;
                    let val = self.task_pop(slot_idx);
                    let eid = self.vm_str(es).to_string();
                    let formatted = format_milli(val, false);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "SET-NUM",
                        format!("{eid} = {formatted}"),
                        &st,
                    );
                    if !eid.is_empty() {
                        self.set_state(&eid, &formatted, true);
                    }
                }
                OP_LOAD_VAR => {
                    if pc + 1 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let slot = self.code[pc] as usize;
                    self.tasks[slot_idx].pc = (pc + 1) as u16;
                    if slot >= VM_MAX_LOCALS {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let v = self.tasks[slot_idx].locals[slot];
                    self.task_push(slot_idx, v);
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "VAR@",
                        format!("var[{slot}] -> {v}"),
                        &st,
                    );
                }
                OP_STORE_VAR => {
                    if pc + 1 > self.code.len() {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let slot = self.code[pc] as usize;
                    self.tasks[slot_idx].pc = (pc + 1) as u16;
                    if slot >= VM_MAX_LOCALS {
                        self.finish_task(slot_idx);
                        return;
                    }
                    let v = self.task_pop(slot_idx);
                    self.tasks[slot_idx].locals[slot] = v;
                    let st = self.task_stack_vec(slot_idx);
                    self.push_trace(
                        "op",
                        Some(auto_idx),
                        Some(op_pc),
                        "TO-VAR",
                        format!("var[{slot}] = {v}"),
                        &st,
                    );
                }
                _ => {
                    self.finish_task(slot_idx);
                    return;
                }
            }
        }
        if self.tasks[slot_idx].active
            && !self.tasks[slot_idx].sleeping
            && !self.tasks[slot_idx].waiting
        {
            self.finish_task(slot_idx);
        }
    }

    fn execute_service(&mut self, domain: &str, service: &str, eid: &str, arg: Option<&str>) {
        if domain == "automation" {
            let target_all = eid == "all";
            for aidx in 0..self.autos.len() {
                let aeid = self.vm_str(self.autos[aidx].entity_id_str).to_string();
                if !target_all && aeid != eid {
                    continue;
                }
                match service {
                    "turn_on" => {
                        self.autos[aidx].enabled = true;
                        self.entities.insert(aeid, "on".into());
                    }
                    "turn_off" => {
                        self.cancel_auto_tasks(aidx as u16);
                        self.autos[aidx].enabled = false;
                        self.entities.insert(aeid, "off".into());
                    }
                    "toggle" => {
                        let next = !self.autos[aidx].enabled;
                        if !next {
                            self.cancel_auto_tasks(aidx as u16);
                        }
                        self.autos[aidx].enabled = next;
                        self.entities.insert(aeid, if next { "on" } else { "off" }.into());
                    }
                    "trigger" => {
                        self.start_auto_run(aidx as u16, NO_STR);
                    }
                    _ => {}
                }
            }
            return;
        }

        if eid.is_empty() {
            return;
        }
        match domain {
            "switch" | "light" | "fan" | "siren" | "input_boolean" | "homeassistant" => {
                let next_state = match service {
                    "turn_on" => Some("on"),
                    "turn_off" => Some("off"),
                    "toggle" => {
                        let is_on = self.entities.get(eid).map(String::as_str) == Some("on");
                        Some(if is_on { "off" } else { "on" })
                    }
                    _ => None,
                };
                if let Some(st) = next_state {
                    self.set_state(eid, st, true);
                }
            }
            "cover" | "valve" => {
                let next_state = match service {
                    "open_cover" | "open_valve" => Some("open"),
                    "close_cover" | "close_valve" => Some("closed"),
                    "stop_cover" | "stop_valve" => Some("stopped"),
                    _ => None,
                };
                if let Some(st) = next_state {
                    self.set_state(eid, st, true);
                }
            }
            "lock" => {
                let next_state = match service {
                    "lock" => Some("locked"),
                    "unlock" => Some("unlocked"),
                    _ => None,
                };
                if let Some(st) = next_state {
                    self.set_state(eid, st, true);
                }
            }
            "input_number" => {
                let cur_m = self
                    .entities
                    .get(eid)
                    .and_then(|s| parse_milli_str(s))
                    .unwrap_or(0);
                let next_m = match service {
                    "set_value" => arg.and_then(parse_milli_str),
                    "increment" => Some(cur_m.saturating_add(1000)),
                    "decrement" => Some(cur_m.saturating_sub(1000)),
                    _ => None,
                };
                if let Some(m) = next_m {
                    let formatted = format_milli(m, true);
                    self.set_state(eid, &formatted, true);
                }
            }
            "input_select" => {
                if service == "select_option"
                    && let Some(opt) = arg
                {
                    self.set_state(eid, opt, true);
                }
            }
            "input_text" => {
                if service == "set_value"
                    && let Some(val) = arg
                {
                    self.set_state(eid, val, true);
                }
            }
            _ => {}
        }
    }

    fn advance_ms(&mut self, delta_ms: u32) {
        let target_ms = self.now_ms.saturating_add(delta_ms as u64);
        // Step through scheduled wakeups in chronological order so chained delays/restarts/waits fire at exact timestamps.
        let mut guard = 256usize;
        while guard > 0 {
            guard -= 1;
            let next_task_wake = self
                .tasks
                .iter()
                .filter(|t| {
                    t.active
                        && (t.sleeping || (t.waiting && t.wake_ms > 0))
                        && t.wake_ms <= target_ms
                })
                .map(|t| t.wake_ms)
                .min();
            let next_hold_wake = self
                .hold_timers
                .iter()
                .filter(|h| h.fire_at_ms <= target_ms)
                .map(|h| h.fire_at_ms)
                .min();
            let next_ev = match (next_task_wake, next_hold_wake) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            let Some(t_ev) = next_ev else {
                break;
            };
            if t_ev > self.now_ms {
                self.now_ms = t_ev;
            }

            // Fire any due hold timers at this timestamp.
            let mut due_holds = Vec::new();
            let mut remaining_holds = Vec::new();
            for h in std::mem::take(&mut self.hold_timers) {
                if h.fire_at_ms <= self.now_ms {
                    due_holds.push(h);
                } else {
                    remaining_holds.push(h);
                }
            }
            self.hold_timers = remaining_holds;
            for h in due_holds {
                self.fire_matched_trigger(
                    h.auto_idx,
                    h.trig_id_str,
                    &format!("{} held for {}ms", h.entity_id, h.hold_ms),
                );
            }

            // Wake any sleeping Forth tasks & handle OP_WAIT_STATE timeouts due at this timestamp.
            for idx in 0..self.tasks.len() {
                if !self.tasks[idx].active {
                    continue;
                }
                if self.tasks[idx].sleeping && self.tasks[idx].wake_ms <= self.now_ms {
                    let aidx = self.tasks[idx].auto_idx;
                    let pc = self.tasks[idx].pc;
                    self.tasks[idx].sleeping = false;
                    let st = self.task_stack_vec(idx);
                    self.push_trace(
                        "delay",
                        Some(aidx),
                        Some(pc),
                        "WAKE",
                        format!("Resuming task @ 0x{pc:04x}"),
                        &st,
                    );
                    self.run_task(idx);
                } else if self.tasks[idx].waiting
                    && self.tasks[idx].wake_ms > 0
                    && self.tasks[idx].wake_ms <= self.now_ms
                {
                    let aidx = self.tasks[idx].auto_idx;
                    let pc = self.tasks[idx].pc;
                    let cont = self.tasks[idx].wait_continue;
                    self.tasks[idx].waiting = false;
                    self.tasks[idx].wake_ms = 0;
                    let st = self.task_stack_vec(idx);
                    if cont {
                        self.push_trace(
                            "delay",
                            Some(aidx),
                            Some(pc),
                            "WAIT-TIMEOUT",
                            format!("Timeout expired (continue_on_timeout=true); resuming @ 0x{pc:04x}"),
                            &st,
                        );
                        self.run_task(idx);
                    } else {
                        self.push_trace(
                            "delay",
                            Some(aidx),
                            Some(pc),
                            "WAIT-TIMEOUT",
                            "Timeout expired (continue_on_timeout=false); aborting task",
                            &st,
                        );
                        self.finish_task(idx);
                    }
                }
            }
        }
        self.now_ms = target_ms;
    }

    fn task_push(&mut self, slot_idx: usize, v: i32) {
        let t = &mut self.tasks[slot_idx];
        push_stack(&mut t.dstack, &mut t.sp, v, &mut self.stack_high_water);
    }

    fn task_pop(&mut self, slot_idx: usize) -> i32 {
        let t = &mut self.tasks[slot_idx];
        pop_stack(&mut t.dstack, &mut t.sp)
    }

    fn task_stack_vec(&self, slot_idx: usize) -> Vec<i32> {
        let t = &self.tasks[slot_idx];
        t.dstack[..t.sp].to_vec()
    }

    fn snapshot_json(&self) -> Value {
        let autos_json: Vec<Value> = self
            .autos
            .iter()
            .enumerate()
            .map(|(i, a)| {
                json!({
                    "index": i,
                    "id": if a.id_str == NO_STR { Value::Null } else { json!(self.vm_str(a.id_str)) },
                    "entity_id": self.vm_str(a.entity_id_str),
                    "alias": self.vm_str(a.alias_str),
                    "mode": mode_name(a.mode),
                    "initial_state": a.initial_state != 0,
                    "enabled": a.enabled,
                    "current_runs": a.current_runs,
                    "queued_runs": a.queued_runs,
                    "max_runs": a.max_runs,
                    "cond_pc": if a.cond_pc == NO_PC { Value::Null } else { json!(a.cond_pc) },
                    "act_pc": a.act_pc,
                    "last_triggered_ms": a.last_triggered_ms,
                    "trigger_count": a.trigger_count,
                })
            })
            .collect();

        let tasks_json: Vec<Value> = self
            .tasks
            .iter()
            .filter(|t| t.active)
            .map(|t| {
                let alias = self
                    .autos
                    .get(t.auto_idx as usize)
                    .map(|a| self.vm_str(a.alias_str))
                    .unwrap_or("");
                let remaining_ms = t.wake_ms.saturating_sub(self.now_ms);
                json!({
                    "id": t.id,
                    "auto_idx": t.auto_idx,
                    "alias": alias,
                    "pc": t.pc,
                    "sleeping": t.sleeping,
                    "waiting": t.waiting,
                    "wake_ms": t.wake_ms,
                    "remaining_ms": remaining_ms,
                    "delay_total_ms": t.delay_total_ms,
                    "stack": &t.dstack[..t.sp],
                })
            })
            .collect();

        let holds_json: Vec<Value> = self
            .hold_timers
            .iter()
            .map(|h| {
                let alias = self
                    .autos
                    .get(h.auto_idx as usize)
                    .map(|a| self.vm_str(a.alias_str))
                    .unwrap_or("");
                json!({
                    "auto_idx": h.auto_idx,
                    "alias": alias,
                    "entity_id": h.entity_id,
                    "fire_at_ms": h.fire_at_ms,
                    "remaining_ms": h.fire_at_ms.saturating_sub(self.now_ms),
                    "hold_ms": h.hold_ms,
                })
            })
            .collect();

        let trace_json: Vec<Value> = self
            .trace
            .iter()
            .map(|tr| {
                json!({
                    "seq": tr.seq,
                    "time_ms": tr.time_ms,
                    "kind": tr.kind,
                    "auto_idx": tr.auto_idx,
                    "pc": tr.pc,
                    "op": tr.op,
                    "detail": tr.detail,
                    "stack": tr.stack,
                })
            })
            .collect();

        json!({
            "loaded": self.loaded,
            "rom_total_bytes": self.rom_total_bytes,
            "now_ms": self.now_ms,
            "ops_executed": self.ops_executed,
            "stack_high_water": self.stack_high_water,
            "state_changes": self.state_changes,
            "events_fired": self.events_fired,
            "mqtt_published": self.mqtt_published,
            "entities": self.entities,
            "automations": autos_json,
            "tasks": tasks_json,
            "hold_timers": holds_json,
            "trace": trace_json,
        })
    }
}

fn push_stack(dstack: &mut [i32; VM_DSTACK_SIZE], sp: &mut usize, v: i32, high_water: &mut usize) {
    if *sp < VM_DSTACK_SIZE {
        dstack[*sp] = v;
        *sp += 1;
        if *sp > *high_water {
            *high_water = *sp;
        }
    }
}

fn pop_stack(dstack: &mut [i32; VM_DSTACK_SIZE], sp: &mut usize) -> i32 {
    if *sp > 0 {
        *sp -= 1;
        dstack[*sp]
    } else {
        0
    }
}

fn parse_strict_f64(s: &str) -> Result<f64, ()> {
    let v: f64 = s.trim().parse().map_err(|_| ())?;
    if v.is_nan() || v.is_infinite() {
        return Err(());
    }
    Ok(v)
}

fn check_numeric_state(cur: Option<&str>, mask: u8, above: f64, below: f64) -> bool {
    let Some(s) = cur else {
        return false;
    };
    let Ok(val) = parse_strict_f64(s) else {
        return false;
    };
    if (mask & 1) != 0 && !(val > above) {
        return false;
    }
    if (mask & 2) != 0 && !(val < below) {
        return false;
    }
    true
}

fn fmt_bounds(mask: u8, above: f64, below: f64) -> String {
    match (mask & 1 != 0, mask & 2 != 0) {
        (true, true) => format!("({above} < x < {below})"),
        (true, false) => format!("(> {above})"),
        (false, true) => format!("(< {below})"),
        (false, false) => "(*)".into(),
    }
}

fn mode_name(m: u8) -> &'static str {
    match m {
        MODE_RESTART => "restart",
        MODE_QUEUED => "queued",
        MODE_PARALLEL => "parallel",
        _ => "single",
    }
}

fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd_i16(b: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([b[off], b[off + 1]])
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rd_i32(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rd_f64(b: &[u8], off: usize) -> f64 {
    f64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

// ---- Minimal zero-dependency encoders ----

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn compile_yaml_str(text: &str) -> (i32, Value) {
    let entries = match yaml::read(text) {
        Ok(Document::List(a)) => a,
        Ok(Document::Empty) => Vec::new(),
        Ok(Document::Other) => {
            return (
                1,
                json!({
                    "error": "Expected a YAML list of automations (starting with `- alias: ...`)",
                    "warnings": [],
                }),
            );
        }
        Err(e) => {
            return (
                1,
                json!({
                    "error": format!("YAML parse error: {e}"),
                    "warnings": [],
                }),
            );
        }
    };

    let mut compiler = Compiler::new();
    let _ = writeln!(compiler.listing, "\\ Marge-Forth compiled automation image (MFB1)");
    let _ = writeln!(compiler.listing, "\\ Compiled in browser via real marge-core WASM\n");

    let mut used_ids: HashSet<String> = HashSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        let auto = match entry.as_ref().map_err(String::clone).and_then(Automation::parse) {
            Ok(a) => a,
            Err(e) => {
                compiler
                    .warnings
                    .push(format!("Automation #{}: {e}", idx + 1));
                continue;
            }
        };
        let base_slug = {
            let s = slugify(&auto.alias);
            if s.is_empty() { "unnamed".to_string() } else { s }
        };
        let mut eid = format!("automation.{base_slug}");
        if used_ids.contains(&eid) {
            for n in 2.. {
                let cand = format!("automation.{base_slug}_{n}");
                if !used_ids.contains(&cand) {
                    eid = cand;
                    break;
                }
            }
        }
        used_ids.insert(eid.clone());
        if let Err(e) = compiler.compile_automation(&auto, &eid) {
            compiler.warnings.push(format!("{eid}: {e}"));
        }
    }

    if !entries.is_empty() && compiler.autos.is_empty() && !compiler.warnings.is_empty() {
        return (
            1,
            json!({
                "error": compiler.warnings.join("\n"),
                "warnings": compiler.warnings,
            }),
        );
    }

    let (bin, str_pool_bytes) = match compiler.finish_binary() {
        Ok(res) => res,
        Err(e) => {
            return (
                1,
                json!({
                    "error": e,
                    "warnings": compiler.warnings,
                }),
            );
        }
    };

    let autos_bytes = compiler.autos.len() * MFB_AUTO_LEN;
    let has_trig_ids = compiler.triggers.iter().any(|t| t.trig_id_str != NO_STR);
    let trig_entry_len = if has_trig_ids { MFB_TRIG_LEN_EXT } else { MFB_TRIG_LEN };
    let triggers_bytes = compiler.triggers.len() * trig_entry_len;
    let _ = writeln!(
        compiler.listing,
        "\\ === Summary: {} automations, {} triggers, {} bytecode bytes, {} string pool bytes, {} total ROM bytes ===",
        compiler.autos.len(),
        compiler.triggers.len(),
        compiler.code.len(),
        str_pool_bytes,
        bin.len()
    );

    let entities_json = compiler.build_discovered_entities_json();
    let events_json: Vec<String> = compiler.events.iter().cloned().collect();

    let crc = cfg2::crc32(&bin);
    (
        0,
        json!({
            "error": Value::Null,
            "rom_b64": encode_base64(&bin),
            "rom_hex": encode_hex(&bin),
            "rom_total_bytes": bin.len(),
            "header_bytes": MFB_HEADER_LEN,
            "string_pool_bytes": str_pool_bytes,
            "autos_bytes": autos_bytes,
            "triggers_bytes": triggers_bytes,
            "code_bytes": compiler.code.len(),
            "cfg2_bytes": 0,
            "crc32": format!("{crc:08x}"),
            "automations": compiler.autos.len(),
            "triggers": compiler.triggers.len(),
            "devices": 0,
            "helpers": 0,
            "dst_entries": 0,
            "strings": compiler.strings.items.len(),
            "string_table": compiler.strings.items,
            "listing": compiler.listing,
            "warnings": compiler.warnings,
            "entities": entities_json,
            "events": events_json,
        }),
    )
}

fn compile_bundle_json(req_text: &str) -> (i32, Value) {
    let req: Value = match serde_json::from_str(req_text) {
        Ok(v) => v,
        Err(e) => {
            return (
                1,
                json!({ "error": format!("bundle JSON parse error: {e}"), "warnings": [] }),
            );
        }
    };
    let auto_yaml = req.get("automations_yaml").and_then(Value::as_str).unwrap_or("");
    let devices_json = req.get("devices_json").and_then(Value::as_str).unwrap_or("");
    let ib_yaml = req.get("input_boolean_yaml").and_then(Value::as_str).unwrap_or("");
    let in_yaml = req.get("input_number_yaml").and_then(Value::as_str).unwrap_or("");
    let is_yaml = req.get("input_select_yaml").and_then(Value::as_str).unwrap_or("");
    let it_yaml = req.get("input_text_yaml").and_then(Value::as_str).unwrap_or("");
    let idt_yaml = req.get("input_datetime_yaml").and_then(Value::as_str).unwrap_or("");
    let tz_name = req.get("tz").and_then(Value::as_str).unwrap_or("");

    let config_input_bytes = auto_yaml.len()
        + devices_json.len()
        + ib_yaml.len()
        + in_yaml.len()
        + is_yaml.len()
        + it_yaml.len()
        + idt_yaml.len()
        + tz_name.len();

    let entries = match yaml::read(auto_yaml) {
        Ok(Document::List(a)) => a,
        Ok(Document::Empty) => Vec::new(),
        Ok(Document::Other) => {
            return (
                1,
                json!({
                    "error": "Expected a YAML list of automations (starting with `- alias: ...`)",
                    "warnings": [],
                }),
            );
        }
        Err(e) => {
            return (
                1,
                json!({ "error": format!("YAML parse error: {e}"), "warnings": [] }),
            );
        }
    };

    let mut compiler = Compiler::new();
    let _ = writeln!(compiler.listing, "\\ Marge-Forth Config-Time Runtime Bundle (MFB1+CFG2)");
    let _ = writeln!(compiler.listing, "\\ Compiled in browser via real marge-core WASM\n");

    let mut used_ids: HashSet<String> = HashSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        let auto = match entry.as_ref().map_err(String::clone).and_then(Automation::parse) {
            Ok(a) => a,
            Err(e) => {
                compiler.warnings.push(format!("Automation #{}: {e}", idx + 1));
                continue;
            }
        };
        let base_slug = {
            let s = slugify(&auto.alias);
            if s.is_empty() { "unnamed".to_string() } else { s }
        };
        let mut eid = format!("automation.{base_slug}");
        if used_ids.contains(&eid) {
            for n in 2.. {
                let cand = format!("automation.{base_slug}_{n}");
                if !used_ids.contains(&cand) {
                    eid = cand;
                    break;
                }
            }
        }
        used_ids.insert(eid.clone());
        if let Err(e) = compiler.compile_automation(&auto, &eid) {
            compiler.warnings.push(format!("{eid}: {e}"));
        }
    }

    // Compile Config-Time CFG2 devices, helpers, and 10-year DST table
    if !devices_json.trim().is_empty() {
        let strings = &mut compiler.strings;
        let bundle = &mut compiler.bundle;
        let warnings = &mut compiler.warnings;
        if let Err(e) = cfg2::compile_devices_json(
            devices_json,
            bundle,
            |s| strings.intern(s).unwrap_or(NO_STR),
            warnings,
        ) {
            return (1, json!({ "error": e, "warnings": compiler.warnings }));
        }
    }
    {
        fn opt(s: &str) -> Option<&str> {
            if s.trim().is_empty() { None } else { Some(s) }
        }
        let strings = &mut compiler.strings;
        let bundle = &mut compiler.bundle;
        let warnings = &mut compiler.warnings;
        if let Err(e) = cfg2::compile_helpers_yaml(
            opt(ib_yaml),
            opt(in_yaml),
            opt(is_yaml),
            opt(it_yaml),
            opt(idt_yaml),
            bundle,
            |s| strings.intern(s).unwrap_or(NO_STR),
            warnings,
        ) {
            return (1, json!({ "error": e, "warnings": compiler.warnings }));
        }
    }
    if !tz_name.trim().is_empty()
        && let Err(e) = cfg2::compile_dst_table(tz_name, &mut compiler.bundle)
    {
        return (1, json!({ "error": e, "warnings": compiler.warnings }));
    }

    // Register compiled devices & helpers in simulator entity list
    let dev_eids: Vec<String> = compiler.bundle.device_eids.clone();
    for eid in &dev_eids {
        compiler.note_entity(eid, "device");
    }
    let hlp_eids: Vec<String> = compiler.bundle.helper_eids.clone();
    for eid in &hlp_eids {
        compiler.note_entity(eid, "helper");
    }

    let (bin, str_pool_bytes) = match compiler.finish_binary() {
        Ok(res) => res,
        Err(e) => {
            return (1, json!({ "error": e, "warnings": compiler.warnings }));
        }
    };
    let crc = cfg2::crc32(&bin);
    let cfg2_bytes = compiler.bundle.encoded_len();
    let autos_bytes = compiler.autos.len() * MFB_AUTO_LEN;
    let has_trig_ids = compiler.triggers.iter().any(|t| t.trig_id_str != NO_STR);
    let trig_entry_len = if has_trig_ids { MFB_TRIG_LEN_EXT } else { MFB_TRIG_LEN };
    let triggers_bytes = compiler.triggers.len() * trig_entry_len;

    compiler.bundle.write_listing(&mut compiler.listing);
    let _ = writeln!(
        compiler.listing,
        "\\ === Summary: {} automations, {} triggers, {} devices, {} helpers, {} DST entries, {} B code, {} B strings, {} B CFG2, {} B total ROM (crc32=0x{:08x}) ===",
        compiler.autos.len(),
        compiler.triggers.len(),
        compiler.bundle.devices.len(),
        compiler.bundle.helpers.len(),
        compiler.bundle.dst.len(),
        compiler.code.len(),
        str_pool_bytes,
        cfg2_bytes,
        bin.len(),
        crc
    );

    let entities_json = compiler.build_discovered_entities_json();
    let events_json: Vec<String> = compiler.events.iter().cloned().collect();

    (
        0,
        json!({
            "error": Value::Null,
            "rom_b64": encode_base64(&bin),
            "rom_hex": encode_hex(&bin),
            "rom_total_bytes": bin.len(),
            "config_input_bytes": config_input_bytes,
            "header_bytes": MFB_HEADER_LEN,
            "string_pool_bytes": str_pool_bytes,
            "autos_bytes": autos_bytes,
            "triggers_bytes": triggers_bytes,
            "code_bytes": compiler.code.len(),
            "cfg2_bytes": cfg2_bytes,
            "crc32": format!("{crc:08x}"),
            "automations": compiler.autos.len(),
            "triggers": compiler.triggers.len(),
            "devices": compiler.bundle.devices.len(),
            "helpers": compiler.bundle.helpers.len(),
            "dst_entries": compiler.bundle.dst.len(),
            "tz": compiler.bundle.tz_name,
            "device_eids": dev_eids,
            "helper_eids": hlp_eids,
            "strings": compiler.strings.items.len(),
            "string_table": compiler.strings.items,
            "listing": compiler.listing,
            "warnings": compiler.warnings,
            "entities": entities_json,
            "events": events_json,
        }),
    )
}

// =========================================================================
// 3. Raw C-ABI WASM Exports
// =========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::dangling().as_ptr();
    }
    let Ok(layout) = Layout::from_size_align(len, 1) else {
        return std::ptr::null_mut();
    };
    // SAFETY: layout has non-zero size and alignment 1.
    unsafe { alloc(layout) }
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if let Ok(layout) = Layout::from_size_align(len, 1) {
        // SAFETY: ptr was allocated by wasm_alloc with matching len and align 1.
        unsafe { dealloc(ptr, layout) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_ptr() -> *const u8 {
    with_state(|s| s.result_buf.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_result_len() -> usize {
    with_state(|s| s.result_buf.len())
}

unsafe fn read_utf8<'a>(ptr: *const u8, len: usize) -> Result<&'a str, String> {
    if len == 0 {
        return Ok("");
    }
    if ptr.is_null() {
        return Err("null input pointer".into());
    }
    // SAFETY: caller provides a valid WASM linear memory slice.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 input: {e}"))
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_compile_yaml(ptr: *const u8, len: usize) -> i32 {
    with_state(|state| {
        let text = match unsafe { read_utf8(ptr, len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e, "warnings": [] }));
                return 1;
            }
        };
        let (code, payload) = compile_yaml_str(text);
        set_result_json(state, &payload);
        code
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_compile_bundle(ptr: *const u8, len: usize) -> i32 {
    with_state(|state| {
        let text = match unsafe { read_utf8(ptr, len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e, "warnings": [] }));
                return 1;
            }
        };
        let (code, payload) = compile_bundle_json(text);
        set_result_json(state, &payload);
        code
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_vm_load(mfb_ptr: *const u8, mfb_len: usize) -> i32 {
    with_state(|state| {
        if mfb_ptr.is_null() || mfb_len == 0 {
            set_result_json(state, &json!({ "error": "empty MFB1 buffer" }));
            return 1;
        }
        // SAFETY: caller passes a valid slice from WASM linear memory.
        let bytes = unsafe { slice::from_raw_parts(mfb_ptr, mfb_len) };
        match state.vm.load_mfb(bytes) {
            Ok(()) => {
                let snap = state.vm.snapshot_json();
                set_result_json(state, &snap);
                0
            }
            Err(e) => {
                set_result_json(state, &json!({ "error": e }));
                1
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_vm_set_state(
    eid_ptr: *const u8,
    eid_len: usize,
    st_ptr: *const u8,
    st_len: usize,
) -> i32 {
    with_state(|state| {
        let eid = match unsafe { read_utf8(eid_ptr, eid_len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e }));
                return 1;
            }
        };
        let st = match unsafe { read_utf8(st_ptr, st_len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e }));
                return 1;
            }
        };
        state.vm.set_state(eid, st, true);
        let snap = state.vm.snapshot_json();
        set_result_json(state, &snap);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_vm_seed_state(
    eid_ptr: *const u8,
    eid_len: usize,
    st_ptr: *const u8,
    st_len: usize,
) -> i32 {
    with_state(|state| {
        let eid = match unsafe { read_utf8(eid_ptr, eid_len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e }));
                return 1;
            }
        };
        let st = match unsafe { read_utf8(st_ptr, st_len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e }));
                return 1;
            }
        };
        let key = eid.trim().to_lowercase();
        state.vm.entities.insert(key, st.to_string());
        let snap = state.vm.snapshot_json();
        set_result_json(state, &snap);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_vm_fire_event(ev_ptr: *const u8, ev_len: usize) -> i32 {
    with_state(|state| {
        let ev = match unsafe { read_utf8(ev_ptr, ev_len) } {
            Ok(s) => s,
            Err(e) => {
                set_result_json(state, &json!({ "error": e }));
                return 1;
            }
        };
        state.vm.fire_event(ev);
        let snap = state.vm.snapshot_json();
        set_result_json(state, &snap);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_vm_advance_ms(ms: u32) -> i32 {
    with_state(|state| {
        state.vm.advance_ms(ms);
        let snap = state.vm.snapshot_json();
        set_result_json(state, &snap);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn wasm_vm_snapshot() -> i32 {
    with_state(|state| {
        let snap = state.vm.snapshot_json();
        set_result_json(state, &snap);
        0
    })
}

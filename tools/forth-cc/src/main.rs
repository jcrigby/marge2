//! Host compiler: compiles Home Assistant `automations.yaml` (validated by
//! `marge-core`) into a compact `MFB1` token-threaded Forth binary image and a
//! readable `.fth` Forth word listing for the bare-metal-ready `marge-forth` VM.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use chrono::Timelike;
use marge_core::automation::{
    Action, Automation, Condition, NumericStateSpec, PatternField, RepeatKind, ServiceAction, Step,
    Threshold, Trigger, Variables,
};
use marge_core::mqtt::slugify;
use marge_core::scene::{SceneConfig, parse_scene};
use marge_core::script::Script;
use marge_core::yaml::{self, Document, MappingDocument};
use serde_json::{Value, json};

mod cfg2;

// Token-threaded Forth VM opcodes (1 byte each, matching forth/vm.h).
const OP_EXIT: u8 = 0x00;
const OP_LIT_I32: u8 = 0x01; // + i32 LE
const OP_AND: u8 = 0x07;
const OP_OR: u8 = 0x08;
const OP_NOT: u8 = 0x09;
const OP_BRANCH: u8 = 0x0E; // + i16 LE relative to PC after operand
const OP_0BRANCH: u8 = 0x0F; // + i16 LE relative to PC after operand
const OP_STATE_EQ: u8 = 0x10; // + u16 eid_str, u16 state_str
const OP_STATE_NUM_CMP: u8 = 0x11; // + u16 eid_str, u8 mask (1=above,2=below), f64 above, f64 below
const OP_SVC_CALL: u8 = 0x12; // + u16 domain_str, u16 service_str, u16 eid_str (0xFFFF = none/all in data)
const OP_MQTT_PUB: u8 = 0x13; // + u16 topic_str, u16 payload_str, u8 qos, u8 retain
const OP_DELAY_MS: u8 = 0x14; // + u32 ms LE
const OP_ASSERT_COND: u8 = 0x15; // pops flag; if 0 -> abort current sequence
#[allow(dead_code)]
const OP_DUP: u8 = 0x03;
const OP_DROP: u8 = 0x04;
const OP_DEC_JNZ: u8 = 0x16; // + i16 LE relative jump: TOS = TOS - 1; if TOS > 0 jump
const OP_SVC_CALL_ONE: u8 = 0x17; // + u16 domain_str, u16 service_str, u16 eid_str (scalar data.entity_id)
const OP_CALL_SUB: u8 = 0x18; // + u16 target_pc LE
const OP_RET: u8 = 0x19;
const OP_TRIG_ID_EQ: u8 = 0x1A; // + u16 expected_id_str
const OP_SVC_CALL_ARG: u8 = 0x1B; // + u16 dom, u16 svc, u16 eid, u16 arg_str
const OP_SVC_CALL_NUM: u8 = 0x1C; // + u16 dom, u16 svc, u16 eid (pops milli value)
const OP_WAIT_STATE: u8 = 0x1D; // + u16 eid, u16 to_str, u32 timeout_ms, u8 continue_on_timeout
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
const OP_GET_NUM_DEF: u8 = 0x2B; // + u16 eid_str, i32 default_milli
#[allow(dead_code)]
const OP_SET_NUM: u8 = 0x2C; // + u16 eid_str
const OP_LOAD_VAR: u8 = 0x2D; // + u8 slot
const OP_STORE_VAR: u8 = 0x2E; // + u8 slot
const OP_MOD_FP: u8 = 0x2F;

const MFB_FLAG_TRIG_ID: u32 = 0x0000_0001;
const MAX_LOCALS: usize = 8;

const NO_STR: u16 = 0xFFFF;
const NO_PC: u16 = 0xFFFF;

struct StringPool {
    map: HashMap<String, u16>,
    items: Vec<String>,
}

impl StringPool {
    fn new() -> Self {
        Self { map: HashMap::new(), items: Vec::new() }
    }

    fn intern(&mut self, s: &str) -> u16 {
        if let Some(&idx) = self.map.get(s) {
            return idx;
        }
        let idx = u16::try_from(self.items.len()).expect("string pool exceeds 65534 entries");
        self.items.push(s.to_string());
        self.map.insert(s.to_string(), idx);
        idx
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for s in &self.items {
            let bytes = s.as_bytes();
            let len = u16::try_from(bytes.len()).expect("string exceeds 65535 bytes");
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(bytes);
            out.push(0); // NUL terminator for zero-copy C access in ROM
        }
        out
    }
}

struct CompiledTrigger {
    auto_idx: u16,
    kind: u8, // 0=state, 1=event, 2=numeric_state, 3=time, 4=time_pattern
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

struct Compiler {
    strings: StringPool,
    code: Vec<u8>,
    autos: Vec<CompiledAuto>,
    triggers: Vec<CompiledTrigger>,
    script_pcs: HashMap<String, u16>,
    script_patches: Vec<(usize, String)>,
    scene_pcs: HashMap<String, u16>,
    scene_patches: Vec<(usize, String)>,
    locals: HashMap<String, u8>,
    listing: String,
    warnings: Vec<String>,
    emit_script_entries: bool,
    bundle: cfg2::CompiledBundle,
}

impl Compiler {
    fn new() -> Self {
        Self {
            strings: StringPool::new(),
            code: Vec::new(),
            autos: Vec::new(),
            triggers: Vec::new(),
            script_pcs: HashMap::new(),
            script_patches: Vec::new(),
            scene_pcs: HashMap::new(),
            scene_patches: Vec::new(),
            locals: HashMap::new(),
            listing: String::new(),
            warnings: Vec::new(),
            emit_script_entries: false,
            bundle: cfg2::CompiledBundle::default(),
        }
    }

    fn pc(&self) -> u16 {
        u16::try_from(self.code.len()).expect("Forth bytecode exceeds 64 KiB")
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

    fn patch_branch(&mut self, patch_at: usize) {
        let target = self.code.len() as isize;
        let base = (patch_at + 2) as isize;
        let rel = i16::try_from(target - base).expect("branch offset overflow");
        let bytes = rel.to_le_bytes();
        self.code[patch_at] = bytes[0];
        self.code[patch_at + 1] = bytes[1];
    }

    fn alloc_local(&mut self, name: &str) -> Result<u8, String> {
        if let Some(&slot) = self.locals.get(name) {
            return Ok(slot);
        }
        let next = self.locals.len();
        if next >= MAX_LOCALS {
            return Err(format!("exceeded max {MAX_LOCALS} local variables at `{name}`"));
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
                        return Err(format!("variable `{name}` non-numeric value `{s}` not compiled to Forth"));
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

    fn compile_scene(&mut self, scene: &SceneConfig, slug: &str) -> Result<(), String> {
        let code_mark = self.code.len();
        let listing_mark = self.listing.len();
        let start_pc = self.pc();
        let _ = writeln!(
            self.listing,
            "\\ ------------------------------------------------------------"
        );
        let _ = writeln!(self.listing, "\\ Scene word: scene.{slug} (name: {:?})", scene.name);
        let _ = writeln!(self.listing, ": scene.{slug}  \\ @pc={start_pc}");

        for ent in &scene.entities {
            let domain = ent.entity_id.split('.').next().unwrap_or("");
            let eid_s = self.strings.intern(&ent.entity_id);
            match domain {
                "switch" | "light" | "fan" | "siren" | "input_boolean" => {
                    let svc = match ent.state.as_str() {
                        "on" => "turn_on",
                        "off" => "turn_off",
                        other => {
                            self.code.truncate(code_mark);
                            self.listing.truncate(listing_mark);
                            return Err(format!("scene.{slug}: unsupported state `{other}` for {}", ent.entity_id));
                        }
                    };
                    let dom_s = self.strings.intern(domain);
                    let svc_s = self.strings.intern(svc);
                    self.emit_u8(OP_SVC_CALL_ONE);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    let _ = writeln!(self.listing, "  S\" {domain}.{svc}\" S\" {}\" SVC-CALL", ent.entity_id);
                }
                "cover" | "valve" => {
                    let svc = match (domain, ent.state.as_str()) {
                        ("cover", "open") => "open_cover",
                        ("cover", "closed") => "close_cover",
                        ("valve", "open") => "open_valve",
                        ("valve", "closed") => "close_valve",
                        (_, other) => {
                            self.code.truncate(code_mark);
                            self.listing.truncate(listing_mark);
                            return Err(format!("scene.{slug}: unsupported state `{other}` for {}", ent.entity_id));
                        }
                    };
                    let dom_s = self.strings.intern(domain);
                    let svc_s = self.strings.intern(svc);
                    self.emit_u8(OP_SVC_CALL_ONE);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    let _ = writeln!(self.listing, "  S\" {domain}.{svc}\" S\" {}\" SVC-CALL", ent.entity_id);
                }
                "lock" => {
                    let svc = match ent.state.as_str() {
                        "locked" => "lock",
                        "unlocked" => "unlock",
                        other => {
                            self.code.truncate(code_mark);
                            self.listing.truncate(listing_mark);
                            return Err(format!("scene.{slug}: unsupported lock state `{other}`"));
                        }
                    };
                    let dom_s = self.strings.intern(domain);
                    let svc_s = self.strings.intern(svc);
                    self.emit_u8(OP_SVC_CALL_ONE);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    let _ = writeln!(self.listing, "  S\" lock.{svc}\" S\" {}\" SVC-CALL", ent.entity_id);
                }
                "input_number" | "input_text" => {
                    let dom_s = self.strings.intern(domain);
                    let svc_s = self.strings.intern("set_value");
                    let arg_s = self.strings.intern(&ent.state);
                    self.emit_u8(OP_SVC_CALL_ARG);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    self.emit_u16(arg_s);
                    let _ = writeln!(self.listing, "  S\" {domain}.set_value\" S\" {}\" S\" {}\" SVC-CALL-ARG", ent.entity_id, ent.state);
                }
                "input_select" => {
                    let dom_s = self.strings.intern(domain);
                    let svc_s = self.strings.intern("select_option");
                    let arg_s = self.strings.intern(&ent.state);
                    self.emit_u8(OP_SVC_CALL_ARG);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    self.emit_u16(arg_s);
                    let _ = writeln!(self.listing, "  S\" input_select.select_option\" S\" {}\" S\" {}\" SVC-CALL-ARG", ent.entity_id, ent.state);
                }
                other => {
                    self.code.truncate(code_mark);
                    self.listing.truncate(listing_mark);
                    return Err(format!("scene.{slug}: domain `{other}` is not supported in Forth target"));
                }
            }
        }
        self.emit_u8(OP_RET);
        let _ = writeln!(self.listing, ";  \\ RET\n");
        self.scene_pcs.insert(slug.to_string(), start_pc);
        Ok(())
    }

    fn compile_script(&mut self, script: &Script) -> Result<(), String> {
        let code_mark = self.code.len();
        let listing_mark = self.listing.len();
        let patch_mark = self.script_patches.len();
        let scene_patch_mark = self.scene_patches.len();
        let start_pc = self.pc();
        self.locals.clear();

        let _ = writeln!(
            self.listing,
            "\\ ------------------------------------------------------------"
        );
        let _ = writeln!(
            self.listing,
            "\\ Script word: script.{} (alias: {:?})",
            script.object_id, script.alias
        );
        let _ = writeln!(self.listing, ": script.{}  \\ @pc={start_pc}", script.object_id);
        let res = self
            .compile_variables(&script.variables, "  ")
            .and_then(|()| self.compile_steps(&script.sequence, "  "));
        if res.is_err() {
            self.code.truncate(code_mark);
            self.listing.truncate(listing_mark);
            self.script_patches.truncate(patch_mark);
            self.scene_patches.truncate(scene_patch_mark);
            return res;
        }
        self.emit_u8(OP_RET);
        let _ = writeln!(self.listing, ";  \\ RET\n");
        self.script_pcs.insert(script.object_id.clone(), start_pc);
        if self.emit_script_entries {
            let id_str = self.strings.intern(&script.object_id);
            let alias_str = self.strings.intern(&script.alias);
            let eid_str = self.strings.intern(&format!("script.{}", script.object_id));
            let mode = match script.mode.as_str() {
                "single" => 0,
                "restart" => 1,
                "queued" => 2,
                "parallel" => 3,
                _ => 0,
            };
            let max_runs = u16::try_from(script.max.min(u16::MAX as u32)).unwrap_or(10);
            self.autos.push(CompiledAuto {
                id_str,
                alias_str,
                entity_id_str: eid_str,
                mode,
                initial_state: 0,
                max_runs,
                cond_pc: NO_PC,
                act_pc: start_pc,
            });
        }
        Ok(())
    }

    fn resolve_sub_calls(&mut self) -> Result<(), String> {
        for (patch_at, name) in &self.script_patches {
            let Some(&pc) = self.script_pcs.get(name) else {
                return Err(format!("undefined script `script.{name}` (pass --scripts <scripts.yaml>)"));
            };
            let bytes = pc.to_le_bytes();
            self.code[*patch_at] = bytes[0];
            self.code[*patch_at + 1] = bytes[1];
        }
        for (patch_at, name) in &self.scene_patches {
            let Some(&pc) = self.scene_pcs.get(name) else {
                return Err(format!("undefined scene `scene.{name}` (pass --scenes <scenes.yaml>)"));
            };
            let bytes = pc.to_le_bytes();
            self.code[*patch_at] = bytes[0];
            self.code[*patch_at + 1] = bytes[1];
        }
        Ok(())
    }

    fn compile_automation(&mut self, auto: &Automation, entity_id: &str) -> Result<(), String> {
        let trig_mark = self.triggers.len();
        let code_mark = self.code.len();
        let listing_mark = self.listing.len();
        let patch_mark = self.script_patches.len();
        let scene_patch_mark = self.scene_patches.len();
        self.locals.clear();
        let res = self.compile_automation_inner(auto, entity_id);
        if res.is_err() {
            self.triggers.truncate(trig_mark);
            self.code.truncate(code_mark);
            self.listing.truncate(listing_mark);
            self.script_patches.truncate(patch_mark);
            self.scene_patches.truncate(scene_patch_mark);
        }
        res
    }

    fn compile_automation_inner(&mut self, auto: &Automation, entity_id: &str) -> Result<(), String> {
        let auto_idx = u16::try_from(self.autos.len()).map_err(|_| "too many automations")?;
        let id_str = auto.id.as_deref().map(|s| self.strings.intern(s)).unwrap_or(NO_STR);
        let alias_str = self.strings.intern(&auto.alias);
        let entity_id_str = self.strings.intern(entity_id);
        let mode = match auto.mode.as_str() {
            "single" => 0,
            "restart" => 1,
            "queued" => 2,
            "parallel" => 3,
            other => return Err(format!("unsupported mode `{other}`")),
        };
        let initial_state = match auto.initial_state {
            Some(true) => 3,
            Some(false) => 0,
            None => 1,
        };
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

        // Compile triggers into the static trigger dispatch table.
        for (ti, trig) in auto.triggers.iter().enumerate() {
            let trig_id_str = auto
                .names
                .get(ti)
                .and_then(|n| n.id.as_deref())
                .map(|s| self.strings.intern(s))
                .unwrap_or(NO_STR);
            match trig {
                Trigger::State { entity_ids, from, to, attribute, hold } => {
                    if attribute.is_some() {
                        return Err("attribute state triggers are not yet compiled to Forth".into());
                    }
                    let hold_ms = hold.map(|d| d.as_millis().min(u32::MAX as u128) as u32).unwrap_or(0);
                    let froms: Vec<Option<&str>> = match from {
                        Some(v) if !v.is_empty() => v.iter().map(|s| Some(s.as_str())).collect(),
                        _ => vec![None],
                    };
                    let tos: Vec<Option<&str>> = match to {
                        Some(v) if !v.is_empty() => v.iter().map(|s| Some(s.as_str())).collect(),
                        _ => vec![None],
                    };
                    for eid in entity_ids {
                        let target_str = self.strings.intern(eid);
                        for &f in &froms {
                            let from_str = f.map(|s| self.strings.intern(s)).unwrap_or(NO_STR);
                            for &t in &tos {
                                let to_str = t.map(|s| self.strings.intern(s)).unwrap_or(NO_STR);
                                self.triggers.push(CompiledTrigger {
                                    auto_idx,
                                    kind: 0,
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
                        let target_str = self.strings.intern(et);
                        self.triggers.push(CompiledTrigger {
                            auto_idx,
                            kind: 1,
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
                    let hold_ms = hold.map(|d| d.as_millis().min(u32::MAX as u128) as u32).unwrap_or(0);
                    let (mask, above, below) = compile_numeric_bounds(spec)?;
                    for eid in &spec.entity_ids {
                        let target_str = self.strings.intern(eid);
                        self.triggers.push(CompiledTrigger {
                            auto_idx,
                            kind: 2,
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
                            kind: 3,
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
                        kind: 4,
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

        // Compile top-level conditions word (if any).
        let cond_pc = if auto.conditions.is_empty() {
            NO_PC
        } else {
            let start = self.pc();
            let _ = writeln!(self.listing, ": auto_{auto_idx}_cond  ( -- flag )  \\ @0x{start:04x}");
            if !auto.variables.is_empty() {
                self.compile_variables(&auto.variables, "  ")?;
            }
            self.compile_conditions(&auto.conditions, "  ")?;
            self.emit_u8(OP_EXIT);
            let _ = writeln!(self.listing, ";  \\ {} bytes", self.pc() - start);
            start
        };

        // Compile action sequence word.
        let act_pc = self.pc();
        let _ = writeln!(self.listing, ": auto_{auto_idx}_act   ( -- )       \\ @0x{act_pc:04x}");
        if !auto.variables.is_empty() {
            self.compile_variables(&auto.variables, "  ")?;
        }
        self.compile_steps(&auto.actions, "  ")?;
        self.emit_u8(OP_EXIT);
        let _ = writeln!(self.listing, ";  \\ {} bytes\n", self.pc() - act_pc);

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
                    let eid_s = self.strings.intern(eid);
                    for (si, st) in states.iter().enumerate() {
                        let st_s = self.strings.intern(st);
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
                    let eid_s = self.strings.intern(eid);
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
                    let id_s = self.strings.intern(id);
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

    /// Compiles common Home Assistant boolean condition templates directly to
    /// Forth stack operations (`is_state`, `states(...) == '...'`, `trigger.id == '...'`,
    /// `and`, `or`, `not`, `true`, `false`, fixed-point math comparisons) so zero
    /// Jinja engine is needed on the device.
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
                let eid_s = self.strings.intern(eid);
                let st_s = self.strings.intern(st);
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
                let tid_s = self.strings.intern(tid);
                self.emit_u8(OP_TRIG_ID_EQ);
                self.emit_u16(tid_s);
                let _ = writeln!(self.listing, "{indent}S\" {tid}\" TRIG-ID=");
                return Ok(());
            }
            if let Some(inner) = lhs.strip_prefix("states(").and_then(|s| s.strip_suffix(')'))
                && let (Some(eid), Some(st)) = (unquote(inner.trim()), unquote(rhs))
            {
                let eid_s = self.strings.intern(eid);
                let st_s = self.strings.intern(st);
                self.emit_u8(OP_STATE_EQ);
                self.emit_u16(eid_s);
                self.emit_u16(st_s);
                let _ = writeln!(self.listing, "{indent}S\" {eid}\" S\" {st}\" STATE=");
                return Ok(());
            }
        }
        // Numeric fixed-point comparisons: >=, <=, !=, ==, >, <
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
        // Lowest precedence: binary + / - (right-to-left scan for left-associativity)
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
        // Next precedence: binary * / / / % (right-to-left scan for left-associativity)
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
        // Unary minus
        if let Some(rest) = expr.strip_prefix('-') {
            let rest = rest.trim();
            if let Ok(v) = rest.parse::<f64>()
                && v.is_finite()
            {
                let milli = f64_to_milli(-v)?;
                self.emit_u8(OP_LIT_I32);
                self.emit_i32(milli);
                let _ = writeln!(self.listing, "{indent}{milli}  \\ -{}", rest);
                return Ok(());
            }
            self.emit_u8(OP_LIT_I32);
            self.emit_i32(0);
            self.compile_num_expr(rest, indent)?;
            self.emit_u8(OP_SUB);
            let _ = writeln!(self.listing, "{indent}NEGATE");
            return Ok(());
        }
        // min(a, b) / max(a, b)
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
        // Entity numeric lookup: states('sensor.x') | float(default) or float(states('sensor.x'), default)
        if let Some((eid, def_milli)) = parse_states_num_expr(expr)? {
            let eid_s = self.strings.intern(eid);
            self.emit_u8(OP_GET_NUM_DEF);
            self.emit_u16(eid_s);
            self.emit_i32(def_milli);
            let _ = writeln!(self.listing, "{indent}S\" {eid}\" {def_milli} GET-NUM");
            return Ok(());
        }
        // Task-local variable lookup (e.g. `target_f` or `target_f | float` / `| int`)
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
        // Plain numeric literal -> fixed-point milli-units (x1000)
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
                    self.patch_branch(jump_else);
                    let _ = writeln!(self.listing, "{indent}ELSE");
                    self.compile_steps(else_steps, &inner_indent)?;
                    self.patch_branch(jump_end);
                } else {
                    self.patch_branch(jump_else);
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
                    self.patch_branch(skip_branch);
                    let _ = writeln!(self.listing, "{indent}THEN");
                }
                if let Some(def_steps) = default {
                    let _ = writeln!(self.listing, "{indent}\\ default");
                    self.compile_steps(def_steps, &inner_indent)?;
                }
                for j in end_jumps {
                    self.patch_branch(j);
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
                    let rel = i16::try_from(loop_start as isize - base).expect("loop jump overflow");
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
                    let rel = i16::try_from(loop_start as isize - base).expect("loop jump overflow");
                    self.emit_i16(rel);
                    self.patch_branch(skip_loop);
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
                    let rel = i16::try_from(loop_start as isize - base).expect("while jump overflow");
                    self.emit_i16(rel);
                    self.patch_branch(exit_jump);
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
                    let rel = i16::try_from(loop_start as isize - base).expect("until jump overflow");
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
                        let eid_s = self.strings.intern(eid);
                        let to_str = match to {
                            Some(v) if v.len() == 1 => self.strings.intern(&v[0]),
                            None => NO_STR,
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
            let topic_s = self.strings.intern(topic);
            let payload_s = self.strings.intern(&payload);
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

        // Compile Home Assistant script calls into Forth OP_CALL_SUB words!
        if call.domain == "script" {
            if call.templated {
                return Err("templated script call is not supported in Forth target".into());
            }
            if call.service == "turn_on" {
                for k in call.data.keys() {
                    if k != "entity_id" {
                        return Err(format!("unsupported script.turn_on key `{k}` in Forth target"));
                    }
                }
                let eids = extract_eids(call.data.get("entity_id")).1;
                if eids.is_empty() || eids[0].is_empty() {
                    return Err("script.turn_on missing entity_id in Forth target".into());
                }
                for eid in eids {
                    let slug = eid
                        .strip_prefix("script.")
                        .ok_or_else(|| format!("script.turn_on target `{eid}` must start with `script.`"))?;
                    self.emit_u8(OP_CALL_SUB);
                    let patch_at = self.code.len();
                    self.emit_u16(0);
                    self.script_patches.push((patch_at, slug.to_string()));
                    let _ = writeln!(self.listing, "{indent}script.{slug}  \\ CALL");
                }
                return Ok(());
            }
            if !matches!(call.service.as_str(), "turn_off" | "toggle" | "reload") {
                if !call.data.is_empty() {
                    return Err(format!(
                        "script `{}` arguments/variables are not supported in Forth target",
                        call.service
                    ));
                }
                self.emit_u8(OP_CALL_SUB);
                let patch_at = self.code.len();
                self.emit_u16(0);
                self.script_patches.push((patch_at, call.service.clone()));
                let _ = writeln!(self.listing, "{indent}script.{}  \\ CALL", call.service);
                return Ok(());
            }
        }

        // Compile Home Assistant scene.turn_on calls into Forth OP_CALL_SUB words!
        if call.domain == "scene" && call.service == "turn_on" {
            if call.templated {
                return Err("templated scene.turn_on is not supported in Forth target".into());
            }
            for k in call.data.keys() {
                if k != "entity_id" {
                    return Err(format!("unsupported scene.turn_on key `{k}` in Forth target"));
                }
            }
            let eids = extract_eids(call.data.get("entity_id")).1;
            if eids.is_empty() || eids[0].is_empty() {
                return Err("scene.turn_on missing entity_id in Forth target".into());
            }
            for eid in eids {
                let slug = eid
                    .strip_prefix("scene.")
                    .ok_or_else(|| format!("scene.turn_on target `{eid}` must start with `scene.`"))?;
                self.emit_u8(OP_CALL_SUB);
                let patch_at = self.code.len();
                self.emit_u16(0);
                self.scene_patches.push((patch_at, slug.to_string()));
                let _ = writeln!(self.listing, "{indent}scene.{slug}  \\ CALL");
            }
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
            let dom_s = self.strings.intern(&call.domain);
            let svc_s = self.strings.intern(&call.service);

            // Check if value is a numeric Jinja template (`{{ ... }}`) for input_number.set_value
            if call.domain == "input_number"
                && let Value::String(s) = val
                && let Some(inner) = s.trim().strip_prefix("{{").and_then(|x| x.strip_suffix("}}")).map(str::trim)
            {
                for eid in eids {
                    let eid_s = if eid.is_empty() { NO_STR } else { self.strings.intern(&eid) };
                    self.compile_num_expr(inner, indent)?;
                    self.emit_u8(OP_SVC_CALL_NUM);
                    self.emit_u16(dom_s);
                    self.emit_u16(svc_s);
                    self.emit_u16(eid_s);
                    let _ = writeln!(self.listing, "{indent}S\" input_number.set_value\" S\" {eid}\" SVC-CALL-NUM");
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
                Value::Bool(b) => if *b { "true".to_string() } else { "false".to_string() },
                _ => return Err(format!("{}.{}: non-scalar `{arg_key}`", call.domain, call.service)),
            };
            let arg_s = self.strings.intern(&arg_str);
            for eid in eids {
                let eid_s = if eid.is_empty() { NO_STR } else { self.strings.intern(&eid) };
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

        let dom_s = self.strings.intern(&call.domain);
        let svc_s = self.strings.intern(&call.service);
        let (is_array, eids) = extract_eids(call.data.get("entity_id"));
        let op = if is_array { OP_SVC_CALL } else { OP_SVC_CALL_ONE };
        for eid in eids {
            let eid_s = if eid.is_empty() { NO_STR } else { self.strings.intern(&eid) };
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

    fn finish_binary(&self) -> Vec<u8> {
        let str_bytes = self.strings.encode();
        let has_trig_ids = self.triggers.iter().any(|t| t.trig_id_str != NO_STR);
        let has_cfg2 = !self.bundle.is_empty();
        let mut flags = if has_trig_ids { MFB_FLAG_TRIG_ID } else { 0u32 };
        if has_cfg2 {
            flags |= cfg2::MFB_FLAG_CFG2;
        }

        let trig_entry_len = if has_trig_ids { 32 } else { 30 };
        let cfg2_off: u32 = if has_cfg2 {
            (24 + str_bytes.len()
                + self.autos.len() * 14
                + self.triggers.len() * trig_entry_len
                + self.code.len()) as u32
        } else {
            0
        };

        let mut out = Vec::new();
        // Header (24 bytes)
        out.extend_from_slice(b"MFB1");
        out.extend_from_slice(&(self.strings.items.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.autos.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.triggers.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.code.len() as u16).to_le_bytes());
        out.extend_from_slice(&(str_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&cfg2_off.to_le_bytes()); // offset of CFG2 trailer (0 if absent)

        // String pool
        out.extend_from_slice(&str_bytes);

        // Automation table (14 bytes each)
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

        // Trigger table (30 bytes each, or 32 bytes when MFB_FLAG_TRIG_ID is set)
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

        // Token-threaded Forth bytecode
        out.extend_from_slice(&self.code);

        // Optional Config-Time Runtime Bundle (CFG2) trailer
        if has_cfg2 {
            debug_assert_eq!(out.len(), cfg2_off as usize);
            out.extend_from_slice(&self.bundle.encode());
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
    if s.len() >= 2 && ((s.starts_with('\'') && s.ends_with('\'')) || (s.starts_with('"') && s.ends_with('"'))) {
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
    if scaled > 2_147_483_000.0 || scaled < -2_147_483_000.0 {
        return Err(format!("numeric literal `{v}` exceeds fixed-point milli-unit range"));
    }
    Ok(scaled as i32)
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
                // Avoid matching single '>' or '<' inside '>=' / '<='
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
                // Binary only if preceded by a non-operator token (not unary +/-)
                let prev = s[..i].trim_end().as_bytes().last().copied();
                let is_unary = match prev {
                    None => true,
                    Some(c) => matches!(c, b'+' | b'-' | b'*' | b'/' | b'(' | b',' | b'|'),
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
    // Form 1: states('sensor.foo') | float(0)  or  states('sensor.foo') | float  or | int(0)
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
    // Form 2: float(states('sensor.foo'), 0) or float(states('sensor.foo'))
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

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: marge-forth-cc <automations.yaml> <out.bin> [--scripts <scripts.yaml>] [--scenes <scenes.yaml>] [--devices <devices.json>] [--helpers <dir>] [--tz <IANA_tz>] [--fth <out.fth>] [--json] [--allow-skip]");
        std::process::exit(2);
    }
    let input = PathBuf::from(&args[1]);
    let out_bin = PathBuf::from(&args[2]);
    let mut scripts_path: Option<PathBuf> = None;
    let mut scenes_path: Option<PathBuf> = None;
    let mut devices_path: Option<PathBuf> = None;
    let mut helpers_dir: Option<PathBuf> = None;
    let mut tz_name: Option<String> = None;
    let mut out_fth: Option<PathBuf> = None;
    let mut as_json = false;
    let mut allow_skip = false;
    let mut emit_script_entries = false;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--scripts" if i + 1 < args.len() => {
                scripts_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--scenes" if i + 1 < args.len() => {
                scenes_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--devices" if i + 1 < args.len() => {
                devices_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--helpers" if i + 1 < args.len() => {
                helpers_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--tz" if i + 1 < args.len() => {
                tz_name = Some(args[i + 1].clone());
                i += 2;
            }
            "--fth" if i + 1 < args.len() => {
                out_fth = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            "--allow-skip" => {
                allow_skip = true;
                i += 1;
            }
            "--emit-script-entries" => {
                emit_script_entries = true;
                i += 1;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let text = if input.exists() {
        fs::read_to_string(&input).unwrap_or_else(|e| {
            eprintln!("cannot read {}: {e}", input.display());
            std::process::exit(1);
        })
    } else {
        String::new()
    };

    let entries = match yaml::read(&text) {
        Ok(Document::List(a)) => a,
        Ok(Document::Empty) => Vec::new(),
        Ok(Document::Other) => {
            eprintln!("{}: expected a YAML list of automations", input.display());
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("{}: YAML parse error: {e}", input.display());
            std::process::exit(1);
        }
    };

    let mut compiler = Compiler::new();
    compiler.emit_script_entries = emit_script_entries;
    let _ = writeln!(
        compiler.listing,
        "\\ Marge-Forth compiled automation image (MFB1)"
    );
    let _ = writeln!(compiler.listing, "\\ Source: {}\n", input.display());

    // Compile optional scenes.yaml into Forth colon words (: scene.<slug> ... ;)
    if let Some(scp) = &scenes_path {
        if scp.exists() || !allow_skip {
            let sctext = fs::read_to_string(scp).unwrap_or_else(|e| {
                eprintln!("cannot read {}: {e}", scp.display());
                std::process::exit(1);
            });
            let scentries = match yaml::read(&sctext) {
                Ok(Document::List(a)) => a,
                Ok(Document::Empty) => Vec::new(),
                Ok(Document::Other) => {
                    eprintln!("{}: expected a YAML list of scenes", scp.display());
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("{}: YAML parse error: {e}", scp.display());
                    std::process::exit(1);
                }
            };
            let mut used_scenes: HashSet<String> = HashSet::new();
            for (idx, entry) in scentries.iter().enumerate() {
                match entry.as_ref().map_err(String::clone).and_then(parse_scene) {
                    Ok(scene) => {
                        let base_slug = {
                            let s = slugify(&scene.name);
                            if s.is_empty() { "unnamed".to_string() } else { s }
                        };
                        let mut slug = base_slug.clone();
                        if used_scenes.contains(&slug) {
                            for n in 2.. {
                                let cand = format!("{base_slug}_{n}");
                                if !used_scenes.contains(&cand) {
                                    slug = cand;
                                    break;
                                }
                            }
                        }
                        used_scenes.insert(slug.clone());
                        if let Err(e) = compiler.compile_scene(&scene, &slug) {
                            compiler.warnings.push(format!("scene.{slug}: compile skipped: {e}"));
                        }
                    }
                    Err(e) => {
                        compiler.warnings.push(format!("scene #{}: parse skipped: {e}", idx + 1));
                    }
                }
            }
        }
    }

    // Compile optional scripts.yaml into Forth colon words (: script.<name> ... ;)
    if let Some(sp) = &scripts_path {
        if sp.exists() || !allow_skip {
            let stext = fs::read_to_string(sp).unwrap_or_else(|e| {
                eprintln!("cannot read {}: {e}", sp.display());
                std::process::exit(1);
            });
            let sentries = match yaml::read_mapping(&stext) {
                Ok(MappingDocument::Mapping(m)) => m,
                Ok(MappingDocument::Empty) => Vec::new(),
                Ok(MappingDocument::Other) => {
                    eprintln!("{}: expected a YAML mapping of scripts", sp.display());
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("{}: YAML parse error: {e}", sp.display());
                    std::process::exit(1);
                }
            };
            for (key, val) in sentries {
                match val.and_then(|v| Script::parse(&key, &v)) {
                    Ok(script) => {
                        if let Err(e) = compiler.compile_script(&script) {
                            compiler.warnings.push(format!("script.{key}: compile skipped: {e}"));
                        }
                    }
                    Err(e) => {
                        compiler.warnings.push(format!("script.{key}: parse skipped: {e}"));
                    }
                }
            }
        }
    }

    let mut used_ids: HashSet<String> = HashSet::new();
    for (idx, entry) in entries.iter().enumerate() {
        let auto = match entry.as_ref().map_err(String::clone).and_then(Automation::parse) {
            Ok(a) => a,
            Err(e) => {
                compiler.warnings.push(format!("entry #{}: parse skipped: {e}", idx + 1));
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
            compiler.warnings.push(format!("{eid}: compile skipped: {e}"));
        }
    }

    if let Err(e) = compiler.resolve_sub_calls() {
        compiler.warnings.push(e);
    }

    // Config-Time CFG2 bundle: MQTT devices, input_* helpers, pre-computed 10-year DST table
    if let Some(dp) = &devices_path {
        if dp.exists() || !allow_skip {
            let dtext = fs::read_to_string(dp).unwrap_or_else(|e| {
                eprintln!("cannot read {}: {e}", dp.display());
                std::process::exit(1);
            });
            let strings = &mut compiler.strings;
            let bundle = &mut compiler.bundle;
            let warnings = &mut compiler.warnings;
            if let Err(e) = cfg2::compile_devices_json(&dtext, bundle, |s| strings.intern(s), warnings) {
                eprintln!("{}: {e}", dp.display());
                std::process::exit(1);
            }
        }
    }

    if let Some(hdir) = &helpers_dir {
        let read_opt = |name: &str| -> Option<String> {
            let p = hdir.join(name);
            if p.exists() {
                fs::read_to_string(&p).ok()
            } else {
                None
            }
        };
        let ib = read_opt("input_boolean.yaml");
        let inum = read_opt("input_number.yaml");
        let isel = read_opt("input_select.yaml");
        let itxt = read_opt("input_text.yaml");
        let idt = read_opt("input_datetime.yaml");
        let strings = &mut compiler.strings;
        let bundle = &mut compiler.bundle;
        let warnings = &mut compiler.warnings;
        if let Err(e) = cfg2::compile_helpers_yaml(
            ib.as_deref(),
            inum.as_deref(),
            isel.as_deref(),
            itxt.as_deref(),
            idt.as_deref(),
            bundle,
            |s| strings.intern(s),
            warnings,
        ) {
            eprintln!("helpers dir {}: {e}", hdir.display());
            std::process::exit(1);
        }
    }

    if let Some(tz) = &tz_name {
        if let Err(e) = cfg2::compile_dst_table(tz, &mut compiler.bundle) {
            eprintln!("--tz {tz}: {e}");
            std::process::exit(1);
        }
    }

    if !allow_skip && !compiler.warnings.is_empty() {
        for w in &compiler.warnings {
            eprintln!("error: {w}");
        }
        std::process::exit(1);
    }

    let bin = compiler.finish_binary();
    let crc = cfg2::crc32(&bin);
    if let Err(e) = fs::write(&out_bin, &bin) {
        eprintln!("cannot write {}: {e}", out_bin.display());
        std::process::exit(1);
    }

    let str_pool_bytes = compiler.strings.encode().len();
    let cfg2_bytes = compiler.bundle.encoded_len();
    compiler.bundle.write_listing(&mut compiler.listing);
    let _ = writeln!(
        compiler.listing,
        "\\ === Summary: {} scenes, {} scripts, {} automations, {} triggers, {} devices, {} helpers, {} DST entries, {} bytecode bytes, {} string pool bytes, {} CFG2 bytes, {} total ROM bytes (crc32=0x{:08x}) ===",
        compiler.scene_pcs.len(),
        compiler.script_pcs.len(),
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
    if let Some(fth_path) = &out_fth
        && let Err(e) = fs::write(fth_path, &compiler.listing)
    {
        eprintln!("cannot write {}: {e}", fth_path.display());
        std::process::exit(1);
    }

    if as_json {
        println!(
            "{}",
            json!({
                "scenes": compiler.scene_pcs.len(),
                "scripts": compiler.script_pcs.len(),
                "automations": compiler.autos.len(),
                "triggers": compiler.triggers.len(),
                "devices": compiler.bundle.devices.len(),
                "helpers": compiler.bundle.helpers.len(),
                "dst_entries": compiler.bundle.dst.len(),
                "tz": compiler.bundle.tz_name,
                "strings": compiler.strings.items.len(),
                "code_bytes": compiler.code.len(),
                "string_pool_bytes": str_pool_bytes,
                "cfg2_bytes": cfg2_bytes,
                "rom_total_bytes": bin.len(),
                "crc32": format!("{crc:08x}"),
                "warnings": compiler.warnings,
            })
        );
    } else {
        println!(
            "compiled {} scenes, {} scripts, {} automations ({} triggers), {} devices, {} helpers, {} DST -> {} bytes bytecode, {} bytes strings, {} bytes CFG2, {} bytes total ROM (crc32=0x{:08x})",
            compiler.scene_pcs.len(),
            compiler.script_pcs.len(),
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
        for w in &compiler.warnings {
            eprintln!("warning: {w}");
        }
    }
}

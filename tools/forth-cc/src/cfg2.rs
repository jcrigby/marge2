//! Config-Time Runtime Bundle (`CFG2`) compiler shared by `marge-forth-cc` (CLI)
//! and `marge-forth-wasm` (Browser Studio).
//!
//! Architecture split:
//!   - **Config Time (here, Rust `marge-core`)**: parses YAML helpers, expands
//!     MQTT Discovery abbreviations & `~` base topics, normalizes entity IDs,
//!     extracts Jinja `value_template` JSON paths, pre-computes fixed-point unit
//!     scaling factors, and pre-computes 10-year IANA DST transition tables.
//!   - **Runtime Only (`forth/vm_core.c` & `forth-ha`)**: zero YAML parser,
//!     zero Jinja parser, zero Discovery schema validator, zero TZDB — loads the
//!     compact `CFG2` trailer straight out of the verified ROM image.

use std::collections::HashSet;
use std::fmt::Write as _;

use chrono::{DateTime, TimeZone, Utc};
use marge_core::helper::{
    InputBooleanConfig, InputDatetimeConfig, InputNumberConfig, InputSelectConfig, InputTextConfig,
    format_ha_float,
};
use marge_core::mqtt::{normalise_discovery, parse_config_topic, slugify};
use marge_core::yaml::{self, MappingDocument};
use marge_core::zone::Zone;
use serde_json::Value;

pub const MFB_FLAG_CFG2: u32 = 0x0000_0002;
pub const CFG2_MAGIC: &[u8; 4] = b"CFG2";
pub const CFG2_HEADER_LEN: usize = 12;
pub const CFG2_DEVICE_LEN: usize = 42;
pub const CFG2_HELPER_LEN: usize = 28;
pub const CFG2_DST_LEN: usize = 12;

pub const DEV_FLAG_OPTIMISTIC: u8 = 0x01;
pub const DEV_FLAG_RETAIN_CMD: u8 = 0x02;
pub const DEV_FLAG_HAS_AVAIL: u8 = 0x04;
pub const DEV_FLAG_NUMERIC: u8 = 0x08;
pub const DEV_FLAG_LIGHT_JSON: u8 = 0x10;
pub const DEV_FLAG_HAS_SCALE: u8 = 0x20;
pub const DEV_FLAG_DATE_CLS: u8 = 0x40;

pub const HLP_KIND_BOOLEAN: u8 = 1;
pub const HLP_KIND_NUMBER: u8 = 2;
pub const HLP_KIND_SELECT: u8 = 3;
pub const HLP_KIND_TEXT: u8 = 4;
pub const HLP_KIND_DATETIME: u8 = 5;

pub const HLP_FLAG_HAS_INIT: u8 = 0x01;
pub const HLP_FLAG_HAS_DATE: u8 = 0x02;
pub const HLP_FLAG_HAS_TIME: u8 = 0x04;

const NO_STR: u16 = 0xFFFF;

#[derive(Clone, Debug)]
pub struct CompiledDevice {
    pub entity_id_str: u16,
    pub domain: u8,
    pub flags: u8,
    pub state_topic_str: u16,
    pub cmd_topic_str: u16,
    pub avail_topic_str: u16,
    pub payload_on_str: u16,
    pub payload_off_str: u16,
    pub avail_on_str: u16,
    pub avail_off_str: u16,
    pub tpl_path_str: u16,
    pub friendly_name_str: u16,
    pub unit_str: u16,
    pub dev_class_str: u16,
    pub scale_num: i16,
    pub scale_den: i16,
    pub offset_milli: i32,
    pub qos: u8,
    pub attrs_json_str: u16,
    pub state_on_str: u16,
    pub state_off_str: u16,
}

#[derive(Clone, Debug)]
pub struct CompiledHelper {
    pub entity_id_str: u16,
    pub kind: u8,
    pub flags: u8,
    pub friendly_name_str: u16,
    pub icon_str: u16,
    pub initial_str: u16,
    pub options_json_str: u16,
    pub unit_str: u16,
    pub mode_str: u16,
    pub min_milli: i32,
    pub max_milli: i32,
    pub step_milli: i32,
}

#[derive(Clone, Debug)]
pub struct CompiledDstEntry {
    pub utc_epoch_sec: i64,
    pub offset_sec: i32,
}

#[derive(Clone, Debug, Default)]
pub struct CompiledBundle {
    pub devices: Vec<CompiledDevice>,
    pub helpers: Vec<CompiledHelper>,
    pub dst: Vec<CompiledDstEntry>,
    pub tz_name: String,
    pub device_eids: Vec<String>,
    pub helper_eids: Vec<String>,
}

impl CompiledBundle {
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty() && self.helpers.is_empty() && self.dst.is_empty()
    }

    pub fn encoded_len(&self) -> usize {
        if self.is_empty() {
            return 0;
        }
        CFG2_HEADER_LEN
            + self.devices.len() * CFG2_DEVICE_LEN
            + self.helpers.len() * CFG2_HELPER_LEN
            + self.dst.len() * CFG2_DST_LEN
    }

    pub fn encode(&self) -> Vec<u8> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(self.encoded_len());
        out.extend_from_slice(CFG2_MAGIC);
        out.extend_from_slice(&(self.devices.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.helpers.len() as u16).to_le_bytes());
        out.extend_from_slice(&(self.dst.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        for d in &self.devices {
            out.extend_from_slice(&d.entity_id_str.to_le_bytes());
            out.push(d.domain);
            out.push(d.flags);
            out.extend_from_slice(&d.state_topic_str.to_le_bytes());
            out.extend_from_slice(&d.cmd_topic_str.to_le_bytes());
            out.extend_from_slice(&d.avail_topic_str.to_le_bytes());
            out.extend_from_slice(&d.payload_on_str.to_le_bytes());
            out.extend_from_slice(&d.payload_off_str.to_le_bytes());
            out.extend_from_slice(&d.avail_on_str.to_le_bytes());
            out.extend_from_slice(&d.avail_off_str.to_le_bytes());
            out.extend_from_slice(&d.tpl_path_str.to_le_bytes());
            out.extend_from_slice(&d.friendly_name_str.to_le_bytes());
            out.extend_from_slice(&d.unit_str.to_le_bytes());
            out.extend_from_slice(&d.dev_class_str.to_le_bytes());
            out.extend_from_slice(&d.scale_num.to_le_bytes());
            out.extend_from_slice(&d.scale_den.to_le_bytes());
            out.extend_from_slice(&d.offset_milli.to_le_bytes());
            out.push(d.qos);
            out.push(0u8);
            out.extend_from_slice(&d.attrs_json_str.to_le_bytes());
            out.extend_from_slice(&d.state_on_str.to_le_bytes());
            out.extend_from_slice(&d.state_off_str.to_le_bytes());
        }

        for h in &self.helpers {
            out.extend_from_slice(&h.entity_id_str.to_le_bytes());
            out.push(h.kind);
            out.push(h.flags);
            out.extend_from_slice(&h.friendly_name_str.to_le_bytes());
            out.extend_from_slice(&h.icon_str.to_le_bytes());
            out.extend_from_slice(&h.initial_str.to_le_bytes());
            out.extend_from_slice(&h.options_json_str.to_le_bytes());
            out.extend_from_slice(&h.unit_str.to_le_bytes());
            out.extend_from_slice(&h.mode_str.to_le_bytes());
            out.extend_from_slice(&h.min_milli.to_le_bytes());
            out.extend_from_slice(&h.max_milli.to_le_bytes());
            out.extend_from_slice(&h.step_milli.to_le_bytes());
        }

        for entry in &self.dst {
            out.extend_from_slice(&entry.utc_epoch_sec.to_le_bytes());
            out.extend_from_slice(&entry.offset_sec.to_le_bytes());
        }
        debug_assert_eq!(out.len(), self.encoded_len());
        out
    }

    pub fn write_listing(&self, out: &mut String) {
        if self.is_empty() {
            return;
        }
        let _ = writeln!(
            out,
            "\\ === CFG2 Config-Time Runtime Bundle ({} devices, {} helpers, {} DST entries, {} bytes) ===",
            self.devices.len(),
            self.helpers.len(),
            self.dst.len(),
            self.encoded_len()
        );
        for eid in &self.device_eids {
            let _ = writeln!(out, "\\   device : {eid}");
        }
        for eid in &self.helper_eids {
            let _ = writeln!(out, "\\   helper : {eid}");
        }
        if !self.tz_name.is_empty() {
            let _ = writeln!(
                out,
                "\\   tz     : {} ({} pre-computed UTC offset transitions)",
                self.tz_name,
                self.dst.len()
            );
        }
    }
}

fn domain_code(comp: &str) -> Option<u8> {
    match comp {
        "sensor" => Some(1),
        "binary_sensor" => Some(2),
        "switch" => Some(3),
        "light" => Some(4),
        "number" => Some(5),
        "select" => Some(6),
        "button" => Some(7),
        "fan" => Some(8),
        "cover" => Some(9),
        "climate" => Some(10),
        _ => None,
    }
}

/// Extract a simple dot/bracket JSON path from common HA Jinja `value_template`
/// strings at Config Time so the runtime never needs a Jinja parser.
///
/// Examples:
///   `{{ value_json.temp }}` -> `Some("temp")`
///   `{{ value_json.a.b | float | round(1) }}` -> `Some("a.b")`
///   `{{ value_json['pm2.5'] }}` -> `Some("pm2.5")`
pub fn extract_value_template_path(tpl: &str) -> Option<String> {
    let trimmed = tpl.trim();
    let inner = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))?
        .trim();
    // Drop trailing pipe filters like `| float` or `| round(1)`
    let core = inner.split('|').next().unwrap_or(inner).trim();
    // Direct bracket key: value_json['pm2.5'] or value_json["pm2.5"]
    if let Some(rest) = core.strip_prefix("value_json[") {
        let key = rest.strip_suffix(']')?.trim();
        let unq = key
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| key.strip_prefix('"').and_then(|s| s.strip_suffix('"')))?;
        if !unq.is_empty() {
            return Some(unq.to_string());
        }
    }
    // Dot path: value_json.a.b
    if let Some(rest) = core.strip_prefix("value_json.") {
        let path = rest.trim();
        if !path.is_empty()
            && path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        {
            return Some(path.to_string());
        }
    }
    None
}

fn precompute_unit_scale(from_unit: &str, to_unit: Option<&str>) -> (i16, i16, i32, bool) {
    let Some(dst) = to_unit else {
        return (1, 1, 0, false);
    };
    match (from_unit, dst) {
        ("°F" | "F", "°C" | "C") => (5, 9, -17_778, true),
        ("°C" | "C", "°F" | "F") => (9, 5, 32_000, true),
        ("Wh", "kWh") | ("W", "kW") | ("mV", "V") | ("mA", "A") => (1, 1000, 0, true),
        ("kWh", "Wh") | ("kW", "W") | ("V", "mV") | ("A", "mA") => (1000, 1, 0, true),
        _ => (1, 1, 0, false),
    }
}

fn f64_to_milli_clamped(v: f64) -> i32 {
    let scaled = (v * 1000.0).round();
    if scaled >= 2_147_483_000.0 {
        2_147_483_000
    } else if scaled <= -2_147_483_000.0 {
        -2_147_483_000
    } else {
        scaled as i32
    }
}

fn opt_intern<F: FnMut(&str) -> u16>(intern: &mut F, s: Option<&str>) -> u16 {
    match s {
        Some(v) if !v.is_empty() => intern(v),
        _ => NO_STR,
    }
}

/// Compile an array of MQTT Discovery device configs (`[{topic, payload, target_unit?}]`)
/// using `marge-core`'s `normalise_discovery` + `parse_config_topic`.
pub fn compile_devices_json<F>(
    devices_json: &str,
    bundle: &mut CompiledBundle,
    mut intern: F,
    warnings: &mut Vec<String>,
) -> Result<(), String>
where
    F: FnMut(&str) -> u16,
{
    let trimmed = devices_json.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let root: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("devices JSON parse error: {e}"))?;
    let items = root
        .as_array()
        .ok_or_else(|| "devices JSON must be a top-level array of {topic, payload}".to_string())?;

    let mut used_eids: HashSet<String> = HashSet::new();
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            warnings.push(format!("device #{}: expected JSON object", idx + 1));
            continue;
        };
        let Some(topic) = obj.get("topic").and_then(Value::as_str) else {
            warnings.push(format!("device #{}: missing string `topic`", idx + 1));
            continue;
        };
        let Some(payload) = obj.get("payload") else {
            warnings.push(format!("device #{}: missing `payload`", idx + 1));
            continue;
        };
        let Some(dkey) = parse_config_topic("homeassistant", topic) else {
            warnings.push(format!("device #{}: invalid discovery topic `{topic}`", idx + 1));
            continue;
        };
        let Some(dom) = domain_code(&dkey.component) else {
            warnings.push(format!(
                "device #{}: unsupported MQTT domain `{}`",
                idx + 1,
                dkey.component
            ));
            continue;
        };
        let norm = match normalise_discovery(payload) {
            Ok(m) => m,
            Err(e) => {
                warnings.push(format!("device #{}: {e}", idx + 1));
                continue;
            }
        };
        if norm.get("enabled_by_default").and_then(Value::as_bool) == Some(false) {
            continue;
        }

        let str_field = |k: &str| -> Option<String> {
            norm.get(k).and_then(Value::as_str).map(str::to_string)
        };
        let dev_name = norm
            .get("device")
            .and_then(Value::as_object)
            .and_then(|d| d.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let has_entity_name = norm
            .get("has_entity_name")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut ent_name = str_field("name");
        let dev_class = str_field("device_class");
        if ent_name.is_none() && dev_name.is_none() && dom == 7 {
            if let Some(dc) = &dev_class {
                let mut chars = dc.chars();
                ent_name = Some(match chars.next() {
                    Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                    None => "MQTT Button".to_string(),
                });
            } else {
                ent_name = Some("MQTT Button".to_string());
            }
        }

        // Exact HA entity_id derivation (default_entity_id > object_id > has_entity_name+name > name > device.name > topic object_id)
        let slug_or_unknown = |raw: &str| -> String {
            let s = slugify(raw);
            if s.is_empty() { "unknown".to_string() } else { s }
        };
        let base_eid = if let Some(def_eid) = str_field("default_entity_id") {
            let def_low = def_eid.to_lowercase();
            if let Some((d, o)) = def_low.split_once('.') {
                format!("{d}.{}", slug_or_unknown(o))
            } else {
                format!("{}.{}", dkey.component, slug_or_unknown(&def_eid))
            }
        } else if let Some(oid) = str_field("object_id") {
            format!("{}.{}", dkey.component, slug_or_unknown(&oid))
        } else if let Some(n) = &ent_name {
            if has_entity_name && let Some(dn) = &dev_name {
                let joined = format!("{dn} {n}");
                format!("{}.{}", dkey.component, slug_or_unknown(&joined))
            } else {
                format!("{}.{}", dkey.component, slug_or_unknown(n))
            }
        } else if let Some(dn) = &dev_name {
            format!("{}.{}", dkey.component, slug_or_unknown(dn))
        } else {
            format!("{}.{}", dkey.component, slug_or_unknown(&dkey.object_id))
        };

        let Some((_, obj_part)) = base_eid.split_once('.') else {
            warnings.push(format!("device #{}: invalid entity_id `{base_eid}`", idx + 1));
            continue;
        };
        if obj_part.is_empty()
            || !obj_part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            warnings.push(format!("device #{}: invalid entity_id `{base_eid}`", idx + 1));
            continue;
        }

        let state_topic = if dom == 10 {
            str_field("mode_state_topic").or_else(|| str_field("state_topic"))
        } else {
            str_field("state_topic")
        };
        let cmd_topic = if dom == 10 {
            str_field("mode_command_topic").or_else(|| str_field("command_topic"))
        } else {
            str_field("command_topic")
        };

        // Enforce HA required topic rules per MQTT domain
        if matches!(dom, 1 | 2) && state_topic.is_none() {
            warnings.push(format!("device #{}: `{}` missing required `state_topic`", idx + 1, dkey.component));
            continue;
        }
        if matches!(dom, 3 | 4 | 5 | 6 | 7 | 8) && cmd_topic.is_none() {
            warnings.push(format!("device #{}: `{}` missing required `command_topic`", idx + 1, dkey.component));
            continue;
        }

        let mut eid = base_eid.clone();
        if used_eids.contains(&eid) {
            for n in 2.. {
                let cand = format!("{base_eid}_{n}");
                if !used_eids.contains(&cand) {
                    eid = cand;
                    break;
                }
            }
        }
        used_eids.insert(eid.clone());
        let avail_topic = str_field("availability_topic").or_else(|| {
            norm.get("availability")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_object)
                .and_then(|o| o.get("topic"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });

        let mut flags = 0u8;
        let explicit_opt = norm.get("optimistic").and_then(Value::as_bool);
        let is_opt = explicit_opt
            .unwrap_or_else(|| state_topic.is_none() && matches!(dom, 3 | 4 | 5 | 6 | 8 | 9));
        if is_opt {
            flags |= DEV_FLAG_OPTIMISTIC;
        }
        if norm.get("retain").and_then(Value::as_bool).unwrap_or(false) {
            flags |= DEV_FLAG_RETAIN_CMD;
        }
        if avail_topic.is_some() {
            flags |= DEV_FLAG_HAS_AVAIL;
        }
        let state_class = str_field("state_class");
        if dom == 1 && (str_field("unit_of_measurement").is_some() || state_class.is_some()) {
            flags |= DEV_FLAG_NUMERIC;
        }
        if dom == 1 && dev_class.as_deref() == Some("date") {
            flags |= DEV_FLAG_DATE_CLS;
        }
        if dom == 4 && str_field("schema").as_deref() == Some("json") {
            flags |= DEV_FLAG_LIGHT_JSON;
        }

        let payload_on = if dom == 7 {
            str_field("payload_press").unwrap_or_else(|| "PRESS".to_string())
        } else if dom == 9 {
            str_field("payload_open").unwrap_or_else(|| "OPEN".to_string())
        } else {
            str_field("payload_on").unwrap_or_else(|| "ON".to_string())
        };
        let payload_off = if dom == 9 {
            str_field("payload_close").unwrap_or_else(|| "CLOSE".to_string())
        } else {
            str_field("payload_off").unwrap_or_else(|| "OFF".to_string())
        };
        let is_tpl_light = dom == 4 && str_field("schema").as_deref() == Some("template");
        let state_on = str_field("state_on").unwrap_or_else(|| {
            if is_tpl_light { "on".to_string() } else { payload_on.clone() }
        });
        let state_off = str_field("state_off").unwrap_or_else(|| {
            if is_tpl_light { "off".to_string() } else { payload_off.clone() }
        });
        let avail_on = str_field("payload_available").unwrap_or_else(|| "online".to_string());
        let avail_off =
            str_field("payload_not_available").unwrap_or_else(|| "offline".to_string());

        // Extract simple dot path when clean (allowing plain `| float`), otherwise preserve full value_template
        let raw_tpl = str_field("value_template").or_else(|| str_field("state_template"));
        let tpl_path = raw_tpl.as_deref().and_then(|t| {
            let inner = t.trim().strip_prefix("{{").and_then(|s| s.strip_suffix("}}")).map(str::trim);
            if let Some(inn) = inner
                && !inn.contains(" if ")
                && !inn.contains('[')
                && !inn.contains("==")
                && !inn.contains("!=")
            {
                let mut parts = inn.split('|').map(str::trim);
                let _head = parts.next();
                let simple_filters = parts.all(|f| f == "float");
                if simple_filters
                    && let Some(p) = extract_value_template_path(t)
                {
                    return Some(p);
                }
            }
            Some(t.to_string())
        });

        let friendly_name = match (&ent_name, &dev_name) {
            (Some(n), Some(dn)) if has_entity_name => Some(format!("{dn} {n}")),
            (Some(n), _) => Some(n.clone()),
            (None, Some(dn)) => Some(dn.clone()),
            (None, None) => None,
        };
        let raw_unit = str_field("unit_of_measurement");
        let target_unit = obj.get("target_unit").and_then(Value::as_str);
        let (scale_num, scale_den, offset_milli, has_scale) = raw_unit
            .as_deref()
            .map(|u| precompute_unit_scale(u, target_unit))
            .unwrap_or((1, 1, 0, false));
        if has_scale {
            flags |= DEV_FLAG_HAS_SCALE;
        }
        let final_unit = if has_scale {
            target_unit.map(str::to_string).or(raw_unit)
        } else {
            raw_unit
        };
        let qos = norm
            .get("qos")
            .and_then(Value::as_u64)
            .map(|q| q.min(1) as u8)
            .unwrap_or(0);

        // Pre-build canonical HA static entity attributes JSON at Config Time!
        let mut attrs = serde_json::Map::new();
        if let Some(sc) = &state_class {
            attrs.insert("state_class".into(), Value::String(sc.clone()));
        }
        if let Some(u) = &final_unit {
            attrs.insert("unit_of_measurement".into(), Value::String(u.clone()));
        }
        if let Some(dc) = &dev_class {
            attrs.insert("device_class".into(), Value::String(dc.clone()));
        }
        if let Some(ic) = str_field("icon") {
            attrs.insert("icon".into(), Value::String(ic));
        }
        if is_opt && matches!(dom, 3 | 4 | 5 | 6 | 8 | 9) {
            attrs.insert("assumed_state".into(), Value::Bool(true));
        }
        match dom {
            4 => {
                // light
                let has_bri = norm.get("brightness").and_then(Value::as_bool).unwrap_or(false)
                    || norm.contains_key("brightness_command_topic");
                let modes = if has_bri {
                    vec![Value::String("brightness".into())]
                } else {
                    vec![Value::String("onoff".into())]
                };
                attrs.insert("supported_color_modes".into(), Value::Array(modes));
                attrs.insert("color_mode".into(), Value::Null);
                if has_bri {
                    attrs.insert("brightness".into(), Value::Null);
                }
                let feat: u64 = if is_tpl_light { 40 } else { 0 };
                attrs.insert("supported_features".into(), Value::Number(feat.into()));
            }
            5 => {
                // number
                let min_v = norm.get("min").and_then(Value::as_f64).unwrap_or(0.0);
                let max_v = norm.get("max").and_then(Value::as_f64).unwrap_or(100.0);
                let step_v = norm.get("step").and_then(Value::as_f64).unwrap_or(1.0);
                let mode_s = str_field("mode").unwrap_or_else(|| "auto".into());
                if let Some(n) = serde_json::Number::from_f64(min_v) {
                    attrs.insert("min".into(), Value::Number(n));
                }
                if let Some(n) = serde_json::Number::from_f64(max_v) {
                    attrs.insert("max".into(), Value::Number(n));
                }
                if let Some(n) = serde_json::Number::from_f64(step_v) {
                    attrs.insert("step".into(), Value::Number(n));
                }
                attrs.insert("mode".into(), Value::String(mode_s));
            }
            6 => {
                // select
                if let Some(opts) = norm.get("options").and_then(Value::as_array) {
                    attrs.insert("options".into(), Value::Array(opts.clone()));
                }
            }
            8 => {
                // fan
                let mut feat: u64 = 48; // TURN_ON(32) | TURN_OFF(16)
                if norm.contains_key("percentage_command_topic") {
                    feat |= 1;
                    attrs.insert("percentage".into(), Value::Null);
                    let rng = norm.get("speed_range_max").and_then(Value::as_f64).unwrap_or(100.0);
                    let step = 100.0 / rng.max(1.0);
                    if let Some(n) = serde_json::Number::from_f64(step) {
                        attrs.insert("percentage_step".into(), Value::Number(n));
                    }
                }
                attrs.insert("supported_features".into(), Value::Number(feat.into()));
            }
            9 => {
                // cover
                let mut feat: u64 = 0;
                if cmd_topic.is_some() {
                    feat |= 1 | 2 | 8; // OPEN(1) | CLOSE(2) | STOP(8) = 11
                }
                if norm.contains_key("set_position_topic") {
                    feat |= 4;
                }
                attrs.insert("is_closed".into(), Value::Null);
                attrs.insert("supported_features".into(), Value::Number(feat.into()));
            }
            _ => {}
        }
        if let Some(fnm) = &friendly_name {
            attrs.insert("friendly_name".into(), Value::String(fnm.clone()));
        }
        let attrs_json = Value::Object(attrs).to_string();

        let entity_id_str = intern(&eid);
        let state_topic_str = opt_intern(&mut intern, state_topic.as_deref());
        let cmd_topic_str = opt_intern(&mut intern, cmd_topic.as_deref());
        let avail_topic_str = opt_intern(&mut intern, avail_topic.as_deref());
        let payload_on_str = intern(&payload_on);
        let payload_off_str = intern(&payload_off);
        let avail_on_str = intern(&avail_on);
        let avail_off_str = intern(&avail_off);
        let tpl_path_str = opt_intern(&mut intern, tpl_path.as_deref());
        let friendly_name_str = opt_intern(&mut intern, friendly_name.as_deref());
        let unit_str = opt_intern(&mut intern, final_unit.as_deref());
        let dev_class_str = opt_intern(&mut intern, dev_class.as_deref());
        let attrs_json_str = intern(&attrs_json);
        let state_on_str = intern(&state_on);
        let state_off_str = intern(&state_off);

        bundle.devices.push(CompiledDevice {
            entity_id_str,
            domain: dom,
            flags,
            state_topic_str,
            cmd_topic_str,
            avail_topic_str,
            payload_on_str,
            payload_off_str,
            avail_on_str,
            avail_off_str,
            tpl_path_str,
            friendly_name_str,
            unit_str,
            dev_class_str,
            scale_num,
            scale_den,
            offset_milli,
            qos,
            attrs_json_str,
            state_on_str,
            state_off_str,
        });
        bundle.device_eids.push(eid);
    }
    Ok(())
}

/// Compile `input_{boolean,number,select,text,datetime}` YAML texts using
/// `marge-core`'s exact `Input*Config::parse` validators.
pub fn compile_helpers_yaml<F>(
    input_boolean_yaml: Option<&str>,
    input_number_yaml: Option<&str>,
    input_select_yaml: Option<&str>,
    input_text_yaml: Option<&str>,
    input_datetime_yaml: Option<&str>,
    bundle: &mut CompiledBundle,
    mut intern: F,
    warnings: &mut Vec<String>,
) -> Result<(), String>
where
    F: FnMut(&str) -> u16,
{
    if let Some(txt) = input_boolean_yaml
        && !txt.trim().is_empty()
        && let MappingDocument::Mapping(entries) =
            yaml::read_mapping(txt).map_err(|e| format!("input_boolean YAML error: {e}"))?
    {
        for (key, val) in entries {
            match val.and_then(|v| InputBooleanConfig::parse(&key, &v)) {
                Ok(cfg) => {
                    let eid = format!("input_boolean.{}", cfg.object_id);
                    let init_s = if cfg.initial.unwrap_or(false) { "on" } else { "off" };
                    let flags = if cfg.initial.is_some() { HLP_FLAG_HAS_INIT } else { 0 };
                    let entity_id_str = intern(&eid);
                    let friendly_name_str = opt_intern(&mut intern, cfg.name.as_deref());
                    let icon_str = opt_intern(&mut intern, cfg.icon.as_deref());
                    let initial_str = intern(init_s);
                    bundle.helpers.push(CompiledHelper {
                        entity_id_str,
                        kind: HLP_KIND_BOOLEAN,
                        flags,
                        friendly_name_str,
                        icon_str,
                        initial_str,
                        options_json_str: NO_STR,
                        unit_str: NO_STR,
                        mode_str: NO_STR,
                        min_milli: 0,
                        max_milli: 0,
                        step_milli: 0,
                    });
                    bundle.helper_eids.push(eid);
                }
                Err(e) => warnings.push(format!("input_boolean.{key}: {e}")),
            }
        }
    }

    if let Some(txt) = input_number_yaml
        && !txt.trim().is_empty()
        && let MappingDocument::Mapping(entries) =
            yaml::read_mapping(txt).map_err(|e| format!("input_number YAML error: {e}"))?
    {
        for (key, val) in entries {
            match val.and_then(|v| InputNumberConfig::parse(&key, &v)) {
                Ok(cfg) => {
                    let eid = format!("input_number.{}", cfg.object_id);
                    let init_val = cfg.initial.unwrap_or(cfg.min);
                    let init_s = format_ha_float(init_val);
                    let flags = if cfg.initial.is_some() { HLP_FLAG_HAS_INIT } else { 0 };
                    let entity_id_str = intern(&eid);
                    let friendly_name_str = opt_intern(&mut intern, cfg.name.as_deref());
                    let icon_str = opt_intern(&mut intern, cfg.icon.as_deref());
                    let initial_str = intern(&init_s);
                    let unit_str = opt_intern(&mut intern, cfg.unit_of_measurement.as_deref());
                    let mode_str = intern(cfg.mode.as_str());
                    bundle.helpers.push(CompiledHelper {
                        entity_id_str,
                        kind: HLP_KIND_NUMBER,
                        flags,
                        friendly_name_str,
                        icon_str,
                        initial_str,
                        options_json_str: NO_STR,
                        unit_str,
                        mode_str,
                        min_milli: f64_to_milli_clamped(cfg.min),
                        max_milli: f64_to_milli_clamped(cfg.max),
                        step_milli: f64_to_milli_clamped(cfg.step),
                    });
                    bundle.helper_eids.push(eid);
                }
                Err(e) => warnings.push(format!("input_number.{key}: {e}")),
            }
        }
    }

    if let Some(txt) = input_select_yaml
        && !txt.trim().is_empty()
        && let MappingDocument::Mapping(entries) =
            yaml::read_mapping(txt).map_err(|e| format!("input_select YAML error: {e}"))?
    {
        for (key, val) in entries {
            match val.and_then(|v| InputSelectConfig::parse(&key, &v)) {
                Ok(cfg) => {
                    let eid = format!("input_select.{}", cfg.object_id);
                    let opts_json = serde_json::to_string(&cfg.options).unwrap_or_else(|_| "[]".into());
                    let init_s = cfg
                        .initial
                        .as_deref()
                        .or_else(|| cfg.options.first().map(String::as_str))
                        .unwrap_or("");
                    let flags = if cfg.initial.is_some() { HLP_FLAG_HAS_INIT } else { 0 };
                    let entity_id_str = intern(&eid);
                    let friendly_name_str = opt_intern(&mut intern, cfg.name.as_deref());
                    let icon_str = opt_intern(&mut intern, cfg.icon.as_deref());
                    let initial_str = intern(init_s);
                    let options_json_str = intern(&opts_json);
                    bundle.helpers.push(CompiledHelper {
                        entity_id_str,
                        kind: HLP_KIND_SELECT,
                        flags,
                        friendly_name_str,
                        icon_str,
                        initial_str,
                        options_json_str,
                        unit_str: NO_STR,
                        mode_str: NO_STR,
                        min_milli: 0,
                        max_milli: 0,
                        step_milli: 0,
                    });
                    bundle.helper_eids.push(eid);
                }
                Err(e) => warnings.push(format!("input_select.{key}: {e}")),
            }
        }
    }

    if let Some(txt) = input_text_yaml
        && !txt.trim().is_empty()
        && let MappingDocument::Mapping(entries) =
            yaml::read_mapping(txt).map_err(|e| format!("input_text YAML error: {e}"))?
    {
        for (key, val) in entries {
            match val.and_then(|v| InputTextConfig::parse(&key, &v)) {
                Ok(cfg) => {
                    let eid = format!("input_text.{}", cfg.object_id);
                    let init_s = cfg.initial.as_deref().unwrap_or("");
                    let flags = if cfg.initial.is_some() { HLP_FLAG_HAS_INIT } else { 0 };
                    let entity_id_str = intern(&eid);
                    let friendly_name_str = opt_intern(&mut intern, cfg.name.as_deref());
                    let icon_str = opt_intern(&mut intern, cfg.icon.as_deref());
                    let initial_str = intern(init_s);
                    let unit_str = opt_intern(&mut intern, cfg.unit_of_measurement.as_deref());
                    let mode_str = intern(cfg.mode.as_str());
                    bundle.helpers.push(CompiledHelper {
                        entity_id_str,
                        kind: HLP_KIND_TEXT,
                        flags,
                        friendly_name_str,
                        icon_str,
                        initial_str,
                        options_json_str: NO_STR,
                        unit_str,
                        mode_str,
                        min_milli: (cfg.min as i32) * 1000,
                        max_milli: (cfg.max as i32) * 1000,
                        step_milli: 0,
                    });
                    bundle.helper_eids.push(eid);
                }
                Err(e) => warnings.push(format!("input_text.{key}: {e}")),
            }
        }
    }

    if let Some(txt) = input_datetime_yaml
        && !txt.trim().is_empty()
        && let MappingDocument::Mapping(entries) =
            yaml::read_mapping(txt).map_err(|e| format!("input_datetime YAML error: {e}"))?
    {
        for (key, val) in entries {
            match val.and_then(|v| InputDatetimeConfig::parse(&key, &v)) {
                Ok(cfg) => {
                    let eid = format!("input_datetime.{}", cfg.object_id);
                    let init_s = cfg.initial.as_deref().unwrap_or("unknown");
                    let mut flags = 0u8;
                    if cfg.initial.is_some() {
                        flags |= HLP_FLAG_HAS_INIT;
                    }
                    if cfg.has_date {
                        flags |= HLP_FLAG_HAS_DATE;
                    }
                    if cfg.has_time {
                        flags |= HLP_FLAG_HAS_TIME;
                    }
                    let entity_id_str = intern(&eid);
                    let friendly_name_str = opt_intern(&mut intern, cfg.name.as_deref());
                    let icon_str = opt_intern(&mut intern, cfg.icon.as_deref());
                    let initial_str = intern(init_s);
                    bundle.helpers.push(CompiledHelper {
                        entity_id_str,
                        kind: HLP_KIND_DATETIME,
                        flags,
                        friendly_name_str,
                        icon_str,
                        initial_str,
                        options_json_str: NO_STR,
                        unit_str: NO_STR,
                        mode_str: NO_STR,
                        min_milli: 0,
                        max_milli: 0,
                        step_milli: 0,
                    });
                    bundle.helper_eids.push(eid);
                }
                Err(e) => warnings.push(format!("input_datetime.{key}: {e}")),
            }
        }
    }

    Ok(())
}

fn utc_offset_sec_at(zone: &Zone, utc_sec: i64) -> i32 {
    let dt: DateTime<Utc> = Utc.timestamp_opt(utc_sec, 0).single().unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let shown = zone.shown(dt);
    (shown.and_utc().timestamp() - utc_sec) as i32
}

/// Pre-compute an exact 10-year (2025-01-01 .. 2036-01-01) UTC-offset DST table
/// at Config Time using `marge-core`'s IANA `Zone` so the device needs zero TZDB.
pub fn compile_dst_table(tz_name: &str, bundle: &mut CompiledBundle) -> Result<(), String> {
    let tz_trimmed = tz_name.trim();
    if tz_trimmed.is_empty() {
        return Ok(());
    }
    let zone = Zone::named(tz_trimmed)
        .ok_or_else(|| format!("unknown IANA time zone `{tz_trimmed}`"))?;
    bundle.tz_name = tz_trimmed.to_string();
    bundle.dst.clear();

    // 2025-01-01T00:00:00Z .. 2036-01-01T00:00:00Z
    let start: i64 = 1_735_689_600;
    let end: i64 = 2_082_758_400;
    let step: i64 = 6 * 3600; // 6-hour probe guarantees catching every DST shift

    let mut cur_off = utc_offset_sec_at(&zone, start);
    bundle.dst.push(CompiledDstEntry {
        utc_epoch_sec: start,
        offset_sec: cur_off,
    });

    let mut t = start;
    while t < end {
        let next_t = (t + step).min(end);
        let next_off = utc_offset_sec_at(&zone, next_t);
        if next_off != cur_off {
            // Binary-search exact transition second in (t, next_t]
            let mut lo = t;
            let mut hi = next_t;
            while lo + 1 < hi {
                let mid = lo + (hi - lo) / 2;
                if utc_offset_sec_at(&zone, mid) == cur_off {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let exact_off = utc_offset_sec_at(&zone, hi);
            bundle.dst.push(CompiledDstEntry {
                utc_epoch_sec: hi,
                offset_sec: exact_off,
            });
            cur_off = exact_off;
        }
        t = next_t;
    }
    Ok(())
}

/// Standard IEEE 802.3 CRC32 matching `vmcore_crc32` in `forth/vm_core.c`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

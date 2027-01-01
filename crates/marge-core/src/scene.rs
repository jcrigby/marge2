//! Home Assistant scenes (`scenes.yaml`, `scene.turn_on`, `scene.apply`,
//! `scene.create`, `scene.delete`, `scene.reload`) and state reproduction
//! (`async_reproduce_state`) across all supported domains.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::mqtt::slugify;
use crate::number::py_float;
use crate::state::py_eq;
use crate::valid_entity_id;

/// One entity's desired state inside a scene.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneEntityState {
    pub entity_id: String,
    pub state: String,
    pub attributes: Map<String, Value>,
}

/// One parsed scene definition.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneConfig {
    pub id: Option<String>,
    pub name: String,
    pub icon: Option<String>,
    pub entities: Vec<SceneEntityState>,
}

/// One service call emitted by [`reproduce_state`].
#[derive(Clone, Debug, PartialEq)]
pub struct ReproducedCall {
    pub domain: String,
    pub service: String,
    pub data: Map<String, Value>,
}

/// HA's `cv.slug`: non-empty, ASCII lowercase letters/digits/underscores,
/// matching `slugify(s) == s`.
pub fn is_valid_slug(s: &str) -> bool {
    !s.is_empty() && slugify(s) == s
}

/// HA's `cv.icon`: `prefix:name` with no internal whitespace (leading/trailing trimmed).
fn valid_icon(s: &str) -> bool {
    let s = s.trim();
    s.contains(':') && !s.chars().any(char::is_whitespace)
}

fn scalar_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Parse an `entities:` mapping (shared by `scenes.yaml`, `scene.apply`, and `scene.create`).
/// Mirrors HA `components/homeassistant/scene.py:_convert_states`.
/// Case-insensitive duplicate entity IDs overwrite the earlier entry (matching Python's dict).
pub fn parse_entities_map(obj: &Map<String, Value>) -> Result<Vec<SceneEntityState>, String> {
    let mut out: Vec<SceneEntityState> = Vec::with_capacity(obj.len());
    let mut index: HashMap<String, usize> = HashMap::with_capacity(obj.len());
    for (raw_eid, val) in obj {
        let eid = raw_eid.to_lowercase();
        if !valid_entity_id(&eid) {
            return Err(format!("Entity ID {raw_eid} is an invalid entity ID"));
        }
        let (raw_state, attributes) = match val {
            Value::Object(map) => {
                let mut attrs = map.clone();
                let st = attrs.remove("state").unwrap_or(Value::Null);
                (st, attrs)
            }
            other => (other.clone(), Map::new()),
        };
        let state = match raw_state {
            Value::Bool(true) => "on".to_string(),
            Value::Bool(false) => "off".to_string(),
            Value::String(s) => s,
            _ => return Err(format!("State for {eid} should be a string")),
        };
        let entry = SceneEntityState { entity_id: eid.clone(), state, attributes };
        if let Some(&pos) = index.get(&eid) {
            out[pos] = entry;
        } else {
            index.insert(eid, out.len());
            out.push(entry);
        }
    }
    Ok(out)
}

/// Parse one scene entry JSON object from `scenes.yaml`.
pub fn parse_scene(v: &Value) -> Result<SceneConfig, String> {
    let obj = v.as_object().ok_or("scene entry is not a mapping")?;
    for k in obj.keys() {
        match k.as_str() {
            "id" | "name" | "icon" | "entities" | "metadata" => {}
            other => return Err(format!("extra keys not allowed @ data['{other}']")),
        }
    }
    if let Some(meta) = obj.get("metadata")
        && !meta.is_object()
    {
        return Err("expected a dictionary for dictionary value @ data['metadata']".into());
    }
    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(scalar_string(v).ok_or("id must be text")?),
    };
    let name = match obj.get("name") {
        None => return Err("required key not provided @ data['name']".into()),
        Some(v) => scalar_string(v).ok_or("name must be text")?,
    };
    let icon = match obj.get("icon") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = scalar_string(v).ok_or("icon must be text")?;
            if !valid_icon(&s) {
                return Err(format!("invalid icon {s:?}"));
            }
            Some(s.trim().to_string())
        }
    };
    let entities = match obj.get("entities") {
        None => return Err("required key not provided @ data['entities']".into()),
        Some(Value::Object(m)) => parse_entities_map(m)?,
        Some(_) => return Err("expected a dictionary for dictionary value @ data['entities']".into()),
    };
    Ok(SceneConfig { id, name, icon, entities })
}

/// Read `scenes.yaml` (list of scene entries, or empty file).
#[cfg(feature = "yaml")]
pub fn load_scenes(text: &str) -> Result<Vec<SceneConfig>, String> {
    match crate::yaml::read(text)? {
        crate::yaml::Document::Empty => Ok(Vec::new()),
        crate::yaml::Document::List(items) => {
            let mut scenes = Vec::with_capacity(items.len());
            for (idx, item) in items.into_iter().enumerate() {
                let v = item.map_err(|e| format!("scene #{}: {e}", idx + 1))?;
                let scene = parse_scene(&v).map_err(|e| format!("scene #{}: {e}", idx + 1))?;
                scenes.push(scene);
            }
            Ok(scenes)
        }
        crate::yaml::Document::Other => Err("scenes.yaml must be a list".into()),
    }
}

/// Derive a scene's entity_id from its `name`, avoiding collisions in `taken`.
pub fn scene_entity_id(name: &str, id: Option<&str>, taken: impl Fn(&str) -> bool) -> String {
    let base_slug = if name.is_empty() {
        match id {
            Some(uid) if !uid.is_empty() => slugify(&format!("homeassistant_{uid}")),
            _ => "unknown".to_string(),
        }
    } else {
        let s = slugify(name);
        if s.is_empty() { "unknown".to_string() } else { s }
    };
    let mut base = format!("scene.{base_slug}");
    if base.len() > 255 {
        base.truncate(255);
        while base.ends_with('_') {
            base.pop();
        }
    }
    if !taken(&base) {
        return base;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

fn non_null(map: &Map<String, Value>, key: &str) -> Option<Value> {
    map.get(key).filter(|v| !v.is_null()).cloned()
}

fn attr_eq(cur: &Map<String, Value>, target: &Map<String, Value>, key: &str) -> bool {
    match (cur.get(key).filter(|v| !v.is_null()), target.get(key).filter(|v| !v.is_null())) {
        (None, None) => true,
        (Some(c), Some(t)) => py_eq(c, t),
        _ => false,
    }
}

/// Compute the domain service calls needed to reproduce `target` given the
/// entity's `current` `(state, attributes)`, matching HA's `async_reproduce_state`.
pub fn reproduce_state(
    target: &SceneEntityState,
    current: Option<(&str, &Map<String, Value>)>,
    transition: Option<f64>,
) -> Vec<ReproducedCall> {
    let Some((domain, _)) = target.entity_id.split_once('.') else {
        return Vec::new();
    };
    match domain {
        "switch" => reproduce_switch_like("switch", target, current),
        "automation" => reproduce_switch_like("automation", target, current),
        "input_boolean" => reproduce_switch_like("input_boolean", target, current),
        "light" => reproduce_light(target, current, transition),
        "fan" => reproduce_fan(target, current),
        "cover" => reproduce_cover(target, current),
        "climate" => reproduce_climate(target),
        "number" => reproduce_number_like("number", target, current),
        "input_number" => reproduce_number_like("input_number", target, current),
        "select" => reproduce_select(target, current),
        "input_text" => reproduce_input_text(target, current),
        "input_select" => reproduce_input_select(target, current),
        "input_datetime" => reproduce_input_datetime(target, current),
        _ => Vec::new(),
    }
}

fn reproduce_switch_like(
    domain: &str,
    target: &SceneEntityState,
    current: Option<(&str, &Map<String, Value>)>,
) -> Vec<ReproducedCall> {
    let Some((cur_state, _)) = current else { return Vec::new() };
    if !matches!(target.state.as_str(), "on" | "off") || cur_state == target.state {
        return Vec::new();
    }
    let service = if target.state == "on" { "turn_on" } else { "turn_off" };
    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    vec![ReproducedCall { domain: domain.into(), service: service.into(), data }]
}

fn reproduce_light(
    target: &SceneEntityState,
    current: Option<(&str, &Map<String, Value>)>,
    transition: Option<f64>,
) -> Vec<ReproducedCall> {
    let Some((cur_state, cur_attrs)) = current else { return Vec::new() };
    if !matches!(target.state.as_str(), "on" | "off") {
        return Vec::new();
    }
    const CHECK_ATTRS: &[&str] = &[
        "brightness", "effect", "hs_color", "color_temp_kelvin",
        "rgb_color", "rgbw_color", "rgbww_color", "xy_color",
    ];
    let target_cm = target.attributes.get("color_mode").and_then(Value::as_str);
    let cur_cm = cur_attrs.get("color_mode").and_then(Value::as_str);
    let cm_same = match target_cm {
        None | Some("unknown") => true,
        Some(cm) => cur_cm == Some(cm),
    };
    if cur_state == target.state
        && cm_same
        && CHECK_ATTRS.iter().all(|a| attr_eq(cur_attrs, &target.attributes, a))
    {
        return Vec::new();
    }

    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    if let Some(tr) = transition {
        data.insert("transition".into(), json!(tr));
    }

    if target.state == "off" {
        return vec![ReproducedCall { domain: "light".into(), service: "turn_off".into(), data }];
    }

    if let Some(v) = non_null(&target.attributes, "brightness") {
        data.insert("brightness".into(), v);
    }
    if let Some(v) = non_null(&target.attributes, "effect") {
        data.insert("effect".into(), v);
    }

    if let Some(cm) = target_cm.filter(|&cm| cm != "unknown") {
        let mapped = match cm {
            "color_temp" => Some(("color_temp_kelvin", "color_temp_kelvin")),
            "hs" => Some(("hs_color", "hs_color")),
            "rgb" => Some(("rgb_color", "rgb_color")),
            "rgbw" => Some(("rgbw_color", "rgbw_color")),
            "rgbww" => Some(("rgbww_color", "rgbww_color")),
            "white" => Some(("brightness", "white")),
            "xy" => Some(("xy_color", "xy_color")),
            _ => None,
        };
        if let Some((src_attr, param)) = mapped {
            let Some(v) = non_null(&target.attributes, src_attr) else {
                // HA warns and aborts if color_mode requires an attribute that is None.
                return Vec::new();
            };
            data.insert(param.into(), v);
        }
    } else {
        const COLOR_GROUP: &[&str] = &[
            "hs_color", "color_temp_kelvin", "rgb_color", "rgbw_color", "rgbww_color", "xy_color",
        ];
        for key in COLOR_GROUP {
            if let Some(v) = non_null(&target.attributes, key) {
                data.insert((*key).into(), v);
                break;
            }
        }
    }

    vec![ReproducedCall { domain: "light".into(), service: "turn_on".into(), data }]
}

fn reproduce_fan(target: &SceneEntityState, current: Option<(&str, &Map<String, Value>)>) -> Vec<ReproducedCall> {
    let Some((cur_state, cur_attrs)) = current else { return Vec::new() };
    if !matches!(target.state.as_str(), "on" | "off") {
        return Vec::new();
    }
    let mut calls = Vec::new();
    if target.state == "on" {
        if cur_state != "on" {
            let mut data = Map::new();
            data.insert("entity_id".into(), json!(target.entity_id));
            if let Some(v) = non_null(&target.attributes, "percentage") {
                data.insert("percentage".into(), v);
            }
            if let Some(v) = non_null(&target.attributes, "preset_mode") {
                data.insert("preset_mode".into(), v);
            }
            calls.push(ReproducedCall { domain: "fan".into(), service: "turn_on".into(), data });
        } else {
            for (attr, svc, arg) in [
                ("percentage", "set_percentage", "percentage"),
                ("preset_mode", "set_preset_mode", "preset_mode"),
            ] {
                if let Some(v) = non_null(&target.attributes, attr)
                    && cur_attrs.get(attr).is_none_or(|c| !py_eq(c, &v))
                {
                    let mut data = Map::new();
                    data.insert("entity_id".into(), json!(target.entity_id));
                    data.insert(arg.into(), v);
                    calls.push(ReproducedCall { domain: "fan".into(), service: svc.into(), data });
                }
            }
        }
        for (attr, svc, arg) in [
            ("direction", "set_direction", "direction"),
            ("oscillating", "oscillate", "oscillating"),
        ] {
            if let Some(v) = non_null(&target.attributes, attr)
                && cur_attrs.get(attr).is_none_or(|c| !py_eq(c, &v))
            {
                let mut data = Map::new();
                data.insert("entity_id".into(), json!(target.entity_id));
                data.insert(arg.into(), v);
                calls.push(ReproducedCall { domain: "fan".into(), service: svc.into(), data });
            }
        }
    } else if cur_state != "off" {
        let mut data = Map::new();
        data.insert("entity_id".into(), json!(target.entity_id));
        calls.push(ReproducedCall { domain: "fan".into(), service: "turn_off".into(), data });
    }
    calls
}

fn reproduce_cover(target: &SceneEntityState, current: Option<(&str, &Map<String, Value>)>) -> Vec<ReproducedCall> {
    let Some((cur_state, cur_attrs)) = current else { return Vec::new() };
    let closing = matches!(target.state.as_str(), "closed" | "closing");
    let opening = matches!(target.state.as_str(), "open" | "opening");
    if !closing && !opening {
        return Vec::new();
    }
    if cur_state == target.state
        && attr_eq(cur_attrs, &target.attributes, "current_position")
        && attr_eq(cur_attrs, &target.attributes, "current_tilt_position")
    {
        return Vec::new();
    }

    const OPEN: u64 = 1;
    const CLOSE: u64 = 2;
    const SET_POSITION: u64 = 4;
    const OPEN_TILT: u64 = 16;
    const CLOSE_TILT: u64 = 32;
    const SET_TILT_POSITION: u64 = 128;

    let features = cur_attrs
        .get("supported_features")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| {
            let mut f = 0u64;
            if cur_attrs.contains_key("current_position") {
                f |= SET_POSITION | OPEN | CLOSE;
            }
            if cur_attrs.contains_key("current_tilt_position") {
                f |= SET_TILT_POSITION | OPEN_TILT | CLOSE_TILT;
            }
            if f == 0 { OPEN | CLOSE } else { f }
        });

    let mut calls = Vec::new();
    let mut push = |service: &str, extra: Option<(&str, Value)>| {
        let mut data = Map::new();
        data.insert("entity_id".into(), json!(target.entity_id));
        if let Some((k, v)) = extra {
            data.insert(k.into(), v);
        }
        calls.push(ReproducedCall { domain: "cover".into(), service: service.into(), data });
    };

    let mut set_pos = false;
    if let Some(pos) = non_null(&target.attributes, "current_position") {
        if features & SET_POSITION != 0 {
            push("set_cover_position", Some(("position", pos)));
            set_pos = true;
        } else if pos.as_f64() == Some(0.0) && features & CLOSE != 0 {
            push("close_cover", None);
            set_pos = true;
        } else if pos.as_f64() == Some(100.0) && features & OPEN != 0 {
            push("open_cover", None);
            set_pos = true;
        }
    }

    let mut set_tilt = false;
    if let Some(tilt) = non_null(&target.attributes, "current_tilt_position") {
        if features & SET_TILT_POSITION != 0 {
            push("set_cover_tilt_position", Some(("tilt_position", tilt)));
            set_tilt = true;
        } else if tilt.as_f64() == Some(0.0) && features & CLOSE_TILT != 0 {
            push("close_cover_tilt", None);
            set_tilt = true;
        } else if tilt.as_f64() == Some(100.0) && features & OPEN_TILT != 0 {
            push("open_cover_tilt", None);
            set_tilt = true;
        }
    }

    if closing {
        if !set_pos {
            if features & CLOSE != 0 {
                push("close_cover", None);
            } else if features & SET_POSITION != 0 {
                push("set_cover_position", Some(("position", json!(0))));
            }
        }
        if !set_tilt {
            if features & CLOSE_TILT != 0 {
                push("close_cover_tilt", None);
            } else if features & SET_TILT_POSITION != 0 {
                let closed_tilt = cur_attrs
                    .get("closed_tilt_positions")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .cloned()
                    .unwrap_or_else(|| json!(0));
                push("set_cover_tilt_position", Some(("tilt_position", closed_tilt)));
            }
        }
    } else {
        if !set_pos {
            if features & OPEN != 0 {
                push("open_cover", None);
            } else if features & SET_POSITION != 0 {
                push("set_cover_position", Some(("position", json!(100))));
            }
        }
        if !set_tilt {
            if features & OPEN_TILT != 0 {
                push("open_cover_tilt", None);
            } else if features & SET_TILT_POSITION != 0 {
                let open_tilt = cur_attrs
                    .get("open_tilt_position")
                    .cloned()
                    .unwrap_or_else(|| json!(100));
                push("set_cover_tilt_position", Some(("tilt_position", open_tilt)));
            }
        }
    }

    calls
}

fn reproduce_climate(target: &SceneEntityState) -> Vec<ReproducedCall> {
    const HVAC_MODES: &[&str] = &["off", "heat", "cool", "heat_cool", "auto", "dry", "fan_only"];
    let mut calls = Vec::new();
    let mut push = |service: &str, mut data: Map<String, Value>| {
        data.insert("entity_id".into(), json!(target.entity_id));
        calls.push(ReproducedCall { domain: "climate".into(), service: service.into(), data });
    };

    if HVAC_MODES.contains(&target.state.as_str()) {
        let mut data = Map::new();
        data.insert("hvac_mode".into(), json!(target.state));
        push("set_hvac_mode", data);
    }

    let mut temp_data = Map::new();
    for k in ["temperature", "target_temp_high", "target_temp_low"] {
        if let Some(v) = non_null(&target.attributes, k) {
            temp_data.insert(k.into(), v);
        }
    }
    if !temp_data.is_empty() {
        push("set_temperature", temp_data);
    }

    for (attr, svc, arg) in [
        ("preset_mode", "set_preset_mode", "preset_mode"),
        ("swing_mode", "set_swing_mode", "swing_mode"),
        ("swing_horizontal_mode", "set_swing_horizontal_mode", "swing_horizontal_mode"),
        ("fan_mode", "set_fan_mode", "fan_mode"),
        ("humidity", "set_humidity", "humidity"),
    ] {
        if let Some(v) = non_null(&target.attributes, attr) {
            let mut data = Map::new();
            data.insert(arg.into(), v);
            push(svc, data);
        }
    }

    calls
}

fn reproduce_number_like(
    domain: &str,
    target: &SceneEntityState,
    current: Option<(&str, &Map<String, Value>)>,
) -> Vec<ReproducedCall> {
    let Some((cur_state, _)) = current else { return Vec::new() };
    if py_float(&target.state).filter(|n| n.is_finite()).is_none() || cur_state == target.state {
        return Vec::new();
    }
    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    data.insert("value".into(), json!(target.state));
    vec![ReproducedCall { domain: domain.into(), service: "set_value".into(), data }]
}

fn reproduce_input_text(target: &SceneEntityState, current: Option<(&str, &Map<String, Value>)>) -> Vec<ReproducedCall> {
    let Some((cur_state, _)) = current else { return Vec::new() };
    if cur_state == target.state {
        return Vec::new();
    }
    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    data.insert("value".into(), json!(target.state));
    vec![ReproducedCall { domain: "input_text".into(), service: "set_value".into(), data }]
}

fn reproduce_input_select(target: &SceneEntityState, current: Option<(&str, &Map<String, Value>)>) -> Vec<ReproducedCall> {
    let Some((cur_state, cur_attrs)) = current else { return Vec::new() };
    if cur_state == target.state && cur_attrs.get("options") == target.attributes.get("options") {
        return Vec::new();
    }
    let mut calls = Vec::new();
    if let Some(opts) = target.attributes.get("options") {
        let mut data = Map::new();
        data.insert("entity_id".into(), json!(target.entity_id));
        data.insert("options".into(), opts.clone());
        calls.push(ReproducedCall { domain: "input_select".into(), service: "set_options".into(), data });
    }
    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    data.insert("option".into(), json!(target.state));
    calls.push(ReproducedCall { domain: "input_select".into(), service: "select_option".into(), data });
    calls
}

fn reproduce_input_datetime(target: &SceneEntityState, current: Option<(&str, &Map<String, Value>)>) -> Vec<ReproducedCall> {
    let Some((cur_state, cur_attrs)) = current else { return Vec::new() };
    let has_date = cur_attrs.get("has_date").and_then(Value::as_bool).unwrap_or(false);
    let has_time = cur_attrs.get("has_time").and_then(Value::as_bool).unwrap_or(false);
    let key = match (has_date, has_time) {
        (true, true) => {
            if crate::helper::parse_ha_datetime(&target.state).is_none() {
                return Vec::new();
            }
            "datetime"
        }
        (true, false) => {
            if crate::helper::parse_ha_date(&target.state).is_none() {
                return Vec::new();
            }
            "date"
        }
        (false, true) => {
            if crate::helper::parse_ha_time(&target.state).is_none() {
                return Vec::new();
            }
            "time"
        }
        (false, false) => return Vec::new(),
    };
    if cur_state == target.state {
        return Vec::new();
    }
    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    data.insert(key.into(), json!(target.state));
    vec![ReproducedCall { domain: "input_datetime".into(), service: "set_datetime".into(), data }]
}

fn reproduce_select(target: &SceneEntityState, current: Option<(&str, &Map<String, Value>)>) -> Vec<ReproducedCall> {
    let Some((cur_state, cur_attrs)) = current else { return Vec::new() };
    let valid = cur_attrs
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|opts| opts.iter().any(|o| o.as_str() == Some(target.state.as_str())));
    if !valid || cur_state == target.state {
        return Vec::new();
    }
    let mut data = Map::new();
    data.insert("entity_id".into(), json!(target.entity_id));
    data.insert("option".into(), json!(target.state));
    vec![ReproducedCall { domain: "select".into(), service: "select_option".into(), data }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parse_scene_validates_fields_and_yaml_bools() {
        let s = parse_scene(&json!({
            "id": "m1",
            "name": "Movie",
            "icon": "mdi:movie",
            "entities": {
                "switch.a": true,
                "light.b": {"state": false, "brightness": 100}
            },
            "metadata": {"extra": 1}
        }))
        .unwrap();
        assert_eq!(s.id.as_deref(), Some("m1"));
        assert_eq!(s.entities[0].state, "on");
        assert_eq!(s.entities[1].state, "off");

        // Extra key refused loudly.
        assert!(parse_scene(&json!({"name": "X", "entities": {}, "bogus": 1})).is_err());
        // Invalid icon refused; leading/trailing whitespace trimmed.
        assert!(parse_scene(&json!({"name": "X", "icon": "no_colon", "entities": {}})).is_err());
        let trimmed = parse_scene(&json!({"name": "X", "icon": " mdi:lamp ", "entities": {}})).unwrap();
        assert_eq!(trimmed.icon.as_deref(), Some("mdi:lamp"));
        // Non-dict metadata refused.
        assert!(parse_scene(&json!({"name": "X", "entities": {}, "metadata": 123})).is_err());
        // Non-string state refused.
        assert!(parse_scene(&json!({"name": "X", "entities": {"switch.a": 42}})).is_err());
        // Case-insensitive duplicate entities deduplicated (last wins).
        let dedup = parse_scene(&json!({"name": "X", "entities": {"switch.a": "on", "SWITCH.A": "off"}})).unwrap();
        assert_eq!(dedup.entities.len(), 1);
        assert_eq!(dedup.entities[0].state, "off");
    }

    #[test]
    fn reproduce_state_skips_noops_and_forwards_transition() {
        let target = SceneEntityState {
            entity_id: "switch.lamp".into(),
            state: "on".into(),
            attributes: Map::new(),
        };
        assert!(reproduce_state(&target, Some(("on", &Map::new())), None).is_empty());
        let calls = reproduce_state(&target, Some(("off", &Map::new())), None);
        assert_eq!(calls.len(), 1);
        assert_eq!((calls[0].domain.as_str(), calls[0].service.as_str()), ("switch", "turn_on"));

        // Automation domain reproduces on/off like switch.
        let auto_target = SceneEntityState {
            entity_id: "automation.night".into(),
            state: "off".into(),
            attributes: Map::new(),
        };
        let calls = reproduce_state(&auto_target, Some(("on", &Map::new())), None);
        assert_eq!(calls.len(), 1);
        assert_eq!((calls[0].domain.as_str(), calls[0].service.as_str()), ("automation", "turn_off"));
        assert!(reproduce_state(&auto_target, Some(("off", &Map::new())), None).is_empty());

        let light_target = SceneEntityState {
            entity_id: "light.bulb".into(),
            state: "on".into(),
            attributes: json!({"brightness": 120, "rgb_color": [255, 0, 0]}).as_object().unwrap().clone(),
        };
        let calls = reproduce_state(&light_target, Some(("off", &Map::new())), Some(1.5));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].data["transition"], json!(1.5));
        assert_eq!(calls[0].data["brightness"], json!(120));
        assert_eq!(calls[0].data["rgb_color"], json!([255, 0, 0]));

        // Python numeric equality: 200.0 == 200 skips no-op on light and fan.
        let cur_light = json!({"brightness": 200}).as_object().unwrap().clone();
        let float_light = SceneEntityState {
            entity_id: "light.bulb".into(),
            state: "on".into(),
            attributes: json!({"brightness": 200.0}).as_object().unwrap().clone(),
        };
        assert!(reproduce_state(&float_light, Some(("on", &cur_light)), None).is_empty());

        let cur_fan = json!({"percentage": 50}).as_object().unwrap().clone();
        let float_fan = SceneEntityState {
            entity_id: "fan.desk".into(),
            state: "on".into(),
            attributes: json!({"percentage": 50.0}).as_object().unwrap().clone(),
        };
        assert!(reproduce_state(&float_fan, Some(("on", &cur_fan)), None).is_empty());

        // Cover fallback for 0.0 / 100.0 when SET_POSITION is absent.
        let cur_cover = json!({"supported_features": 3}).as_object().unwrap().clone();
        let cover_close = SceneEntityState {
            entity_id: "cover.gate".into(),
            state: "closed".into(),
            attributes: json!({"current_position": 0.0}).as_object().unwrap().clone(),
        };
        let calls = reproduce_state(&cover_close, Some(("open", &cur_cover)), None);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].service, "close_cover");
    }

    proptest! {
        #[test]
        fn scene_entity_ids_are_always_valid_and_unique(name in ".{0,80}") {
            let mut seen = std::collections::HashSet::new();
            for _ in 0..3 {
                let id = scene_entity_id(&name, None, |cand| seen.contains(cand));
                prop_assert!(id.starts_with("scene."));
                prop_assert!(valid_entity_id(&id), "invalid entity_id: {id}");
                prop_assert!(seen.insert(id));
            }
        }
    }
}

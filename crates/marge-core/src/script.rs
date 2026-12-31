//! Scripts: named sequences of actions loaded from `scripts.yaml` and invoked
//! via `script.<object_id>`, `script.turn_on`, `script.turn_off`, `script.toggle`,
//! and `script.reload`.

use std::time::Duration;

use serde_json::Value;

use crate::automation::{
    AllowedVars, Sequence, ServiceAction, Variables, actions_templated, compared, has_template, list, only_keys,
    parse_max, parse_max_exceeded, parse_mode, parse_sequence, parse_variables, visit_sequence_calls,
};
use crate::template::is_template;
use crate::valid_entity_id;

/// Reserved service names under the `script` domain that cannot be used as a
/// script's `object_id`.
pub const RESERVED_SCRIPT_NAMES: [&str; 4] = ["reload", "turn_on", "turn_off", "toggle"];

#[derive(Clone, Debug)]
pub struct Script {
    /// The script's YAML mapping key (also its `unique_id` and service name).
    pub object_id: String,
    /// Display name (`alias`, defaulting to `object_id`).
    pub alias: String,
    /// Optional MDI icon string.
    pub icon: Option<String>,
    pub mode: String,
    pub max: u32,
    pub log_refused_runs: bool,
    pub variables: Variables,
    pub sequence: Sequence,
    /// Normalized configuration for `script.reload` equality checks.
    pub raw: Value,
    pub templated: bool,
}

impl Script {
    /// Parse one entry of `scripts.yaml` under key `object_id`.
    /// Anything unimplemented is rejected loudly rather than approximated.
    pub fn parse(object_id: &str, v: &Value) -> Result<Script, String> {
        let entity_id = format!("script.{object_id}");
        if !valid_entity_id(&entity_id) {
            return Err(format!("script key `{object_id}` is not a valid object_id"));
        }
        if RESERVED_SCRIPT_NAMES.contains(&object_id) {
            return Err(format!("script key `{object_id}` is reserved by the script domain"));
        }
        let obj = v.as_object().ok_or("script configuration must be a mapping")?;
        only_keys(
            obj,
            &["sequence", "alias", "description", "icon", "variables", "fields", "mode", "max", "max_exceeded"],
            "script",
        )?;
        match obj.get("sequence") {
            None => return Err("script: missing `sequence`".into()),
            Some(Value::Null) => return Err("script: `sequence` must be a list or mapping, not null".into()),
            Some(_) => {}
        }
        let alias = match obj.get("alias") {
            None | Some(Value::Null) => object_id.to_string(),
            Some(Value::String(s)) if !s.is_empty() && !is_template(s) => s.clone(),
            Some(Value::String(s)) if s.is_empty() => object_id.to_string(),
            Some(other) => return Err(format!("script alias {other} other than plain text is not implemented")),
        };
        if let Some(desc) = obj.get("description")
            && !desc.is_string()
            && !desc.is_null()
        {
            return Err(format!("script description {desc} must be text"));
        }
        let icon = match obj.get("icon") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !is_template(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.contains(':') && !trimmed.chars().any(char::is_whitespace) {
                    Some(trimmed.to_string())
                } else {
                    return Err(format!("script icon {s:?} must be in the format 'prefix:name'"));
                }
            }
            Some(other) => return Err(format!("script icon {other} other than plain text is not implemented")),
        };
        if let Some(fields) = obj.get("fields")
            && !fields.is_object()
            && !fields.is_null()
        {
            return Err("script fields must be a mapping".into());
        }
        let mut allowed = AllowedVars::script();
        let variables = match obj.get("variables") {
            None | Some(Value::Null) => Variables::new(),
            Some(v) => parse_variables(v, &mut allowed)?,
        };
        let sequence = parse_sequence(list(obj, "sequence"), 0, &mut allowed)?;
        let templated = variables.values().any(has_template) || actions_templated(&sequence);
        Ok(Script {
            object_id: object_id.to_string(),
            alias,
            icon,
            mode: parse_mode(obj.get("mode"))?,
            max: parse_max(obj.get("max"))?,
            log_refused_runs: parse_max_exceeded(obj.get("max_exceeded"))?,
            variables,
            sequence,
            raw: compared(v),
            templated,
        })
    }

    /// Visit every service call in this script's sequence, including nested branches.
    pub fn visit_calls(&self, f: &mut impl FnMut(&ServiceAction) -> Result<(), String>) -> Result<(), String> {
        visit_sequence_calls(&self.sequence, f)
    }
}

/// Format a `Duration` identically to Python's `str(datetime.timedelta(...))`
/// (used for Home Assistant's `last_action = f"delay {delay_delta}"`).
pub fn py_timedelta(d: Duration) -> String {
    let total_secs = d.as_secs();
    let micros = d.subsec_micros();
    let days = total_secs / 86_400;
    let rem = total_secs % 86_400;
    let h = rem / 3_600;
    let m = (rem % 3_600) / 60;
    let s = rem % 60;
    let mut out = String::new();
    if days == 1 {
        out.push_str("1 day, ");
    } else if days > 1 {
        out.push_str(&format!("{days} days, "));
    }
    out.push_str(&format!("{h}:{m:02}:{s:02}"));
    if micros > 0 {
        out.push_str(&format!(".{micros:06}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_minimal_and_full_scripts() {
        let min = Script::parse("hello", &json!({"sequence": [{"delay": 1}]})).unwrap();
        assert_eq!(min.object_id, "hello");
        assert_eq!(min.alias, "hello");
        assert_eq!(min.mode, "single");
        assert_eq!(min.max, 10);
        assert!(min.log_refused_runs);
        assert!(min.icon.is_none());

        let full = Script::parse(
            "greet",
            &json!({
                "alias": "Friendly Greeter",
                "description": "Greets someone",
                "icon": "mdi:hand-wave",
                "mode": "queued",
                "max": 5,
                "max_exceeded": "silent",
                "variables": {"greeting": "hi"},
                "fields": {"target": {"description": "who"}},
                "sequence": [{"action": "mqtt.publish", "data": {"topic": "t", "payload": "{{ greeting }} {{ target }}"}}]
            }),
        )
        .unwrap();
        assert_eq!(full.alias, "Friendly Greeter");
        assert_eq!(full.icon.as_deref(), Some("mdi:hand-wave"));
        assert_eq!(full.mode, "queued");
        assert_eq!(full.max, 5);
        assert!(!full.log_refused_runs);
        assert!(full.templated);
    }

    #[test]
    fn rejects_reserved_names_unknown_keys_and_unimplemented_vars() {
        for bad in RESERVED_SCRIPT_NAMES {
            assert!(Script::parse(bad, &json!({"sequence": []})).is_err());
        }
        assert!(Script::parse("Bad-Name", &json!({"sequence": []})).is_err());
        assert!(Script::parse("no_seq", &json!({"alias": "No Seq"})).is_err());
        assert!(Script::parse("null_seq", &json!({"sequence": null})).is_err());
        assert!(Script::parse("bad_icon", &json!({"icon": "not_an_icon", "sequence": []})).is_err());
        assert!(Script::parse("bad_icon_ws", &json!({"icon": "mdi:foo bar", "sequence": []})).is_err());
        assert!(Script::parse("bp", &json!({"use_blueprint": {}, "sequence": []})).is_err());
        // Internal / unimplemented variables are refused loudly in script templates.
        for expr in [
            "{{ this.entity_id }}",
            "{{ trigger.id }}",
            "{{ _home }}",
            "{{ states | count }}",
            "{{ states.script | list }}",
            "{{ context.user_id }}",
        ] {
            assert!(
                Script::parse("bad_var", &json!({
                    "sequence": [{"action": "mqtt.publish", "data": {"topic": "t", "payload": expr}}]
                })).is_err(),
                "should refuse {expr}"
            );
        }
        // Valid `states(...)` and `states.<domain>.<entity>` still work.
        assert!(Script::parse("good_states", &json!({
            "sequence": [{"action": "mqtt.publish", "data": {"topic": "t", "payload": "{{ states('sensor.a') }} {{ states.light.lamp.state }}"}}]
        })).is_ok());
        // `repeat` outside loop refused; inside loop accepted.
        assert!(Script::parse("bad_rep", &json!({
            "sequence": [{"action": "mqtt.publish", "data": {"topic": "t", "payload": "{{ repeat.index }}"}}]
        })).is_err());
        assert!(Script::parse("good_rep", &json!({
            "sequence": [{"repeat": {"count": 2, "sequence": [{"action": "mqtt.publish", "data": {"topic": "t", "payload": "{{ repeat.index }}"}}]}}]
        })).is_ok());
    }

    #[test]
    fn formats_py_timedelta_like_python() {
        assert_eq!(py_timedelta(Duration::from_secs(0)), "0:00:00");
        assert_eq!(py_timedelta(Duration::from_secs(5)), "0:00:05");
        assert_eq!(py_timedelta(Duration::from_secs(60)), "0:01:00");
        assert_eq!(py_timedelta(Duration::from_secs(3661)), "1:01:01");
        assert_eq!(py_timedelta(Duration::from_millis(55_500)), "0:00:55.500000");
        assert_eq!(py_timedelta(Duration::from_secs(86_400)), "1 day, 0:00:00");
        assert_eq!(py_timedelta(Duration::from_secs(2 * 86_400 + 3600)), "2 days, 1:00:00");
    }

    proptest::proptest! {
        #[test]
        fn py_timedelta_never_panics_and_has_hh_mm_ss(secs in 0u64..10_000_000, micros in 0u32..1_000_000) {
            let d = Duration::new(secs, micros * 1000);
            let s = py_timedelta(d);
            let time_part = s.rsplit_once(", ").map_or(s.as_str(), |(_, t)| t);
            let parts: Vec<&str> = time_part.split(':').collect();
            proptest::prop_assert_eq!(parts.len(), 3);
            proptest::prop_assert_eq!(parts[1].len(), 2);
            if micros == 0 {
                proptest::prop_assert_eq!(parts[2].len(), 2);
            } else {
                proptest::prop_assert!(parts[2].contains('.'));
            }
        }
    }
}

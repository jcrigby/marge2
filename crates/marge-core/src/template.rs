//! Templates: Jinja snippets that turn an MQTT payload into a state, an
//! availability word or a set of attributes.
//!
//! The oracle renders templates with Python's Jinja, so values print the
//! way Python prints them: `True`, `None`, `1.0`, `['a', 1]`.

use std::fmt::Write;

use minijinja::value::{Value, ValueKind};
use minijinja::{Environment, context};

use crate::number::py_repr_float;

/// Compiled templates, keyed by the entity that owns them, so a message
/// costs a render and never a parse.
pub struct Templates {
    env: Environment<'static>,
}

impl Default for Templates {
    fn default() -> Self {
        // `Environment::default()` is empty; `new()` carries the standard filters.
        let mut env = Environment::new();
        env.set_formatter(|out, _state, value| {
            let mut text = String::new();
            py_str(value, &mut text, true);
            out.write_str(&text).map_err(minijinja::Error::from)
        });
        Templates { env }
    }
}

/// Python's `repr()` of a string: single quotes unless the text has a single
/// quote and no double quote.
fn py_repr_str(s: &str, out: &mut String) {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
}

/// Python's `str()` of a value at the top level, `repr()` inside containers.
fn py_str(v: &Value, out: &mut String, top: bool) {
    match v.kind() {
        ValueKind::Undefined => {}
        ValueKind::None => out.push_str("None"),
        ValueKind::Bool => out.push_str(if v.is_true() { "True" } else { "False" }),
        ValueKind::Number if !v.is_integer() => match f64::try_from(v.clone()) {
            Ok(f) => out.push_str(&py_repr_float(f)),
            Err(_) => out.push_str(&v.to_string()),
        },
        ValueKind::String => match v.as_str() {
            Some(s) if top => out.push_str(s),
            Some(s) => py_repr_str(s, out),
            None => out.push_str(&v.to_string()),
        },
        ValueKind::Seq => {
            out.push('[');
            if let Ok(items) = v.try_iter() {
                for (i, item) in items.enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    py_str(&item, out, false);
                }
            }
            out.push(']');
        }
        ValueKind::Map => {
            out.push('{');
            if let Ok(keys) = v.try_iter() {
                for (i, key) in keys.enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    py_str(&key, out, false);
                    out.push_str(": ");
                    py_str(&v.get_item(&key).unwrap_or(Value::UNDEFINED), out, false);
                }
            }
            out.push('}');
        }
        _ => out.push_str(&v.to_string()),
    }
}

impl Templates {
    /// Compile `source` under `key`, replacing any previous template.
    pub fn set(&mut self, key: &str, source: &str) -> Result<(), String> {
        self.env.add_template_owned(key.to_string(), source.to_string()).map_err(|e| e.to_string())
    }

    /// Whether `source` compiles, without keeping it.
    pub fn check(&self, source: &str) -> Result<(), String> {
        self.env.template_from_str(source).map(|_| ()).map_err(|e| e.to_string())
    }

    /// The variables `source` reads that it does not set itself.
    pub fn variables(&self, source: &str) -> Result<std::collections::HashSet<String>, String> {
        Ok(self.env.template_from_str(source).map_err(|e| e.to_string())?.undeclared_variables(false))
    }

    /// Render a command template: `value` is what would be sent without
    /// the template, and `vars` the call's other variables, such as the
    /// entity id or a colour's channels. The result is stripped of
    /// surrounding whitespace.
    pub fn render_command(&self, key: &str, value: serde_json::Value, vars: serde_json::Map<String, serde_json::Value>) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        let mut all = vars;
        all.insert("value".into(), value);
        let out = tmpl.render(Value::from_serialize(&all)).map_err(|e| e.to_string())?;
        Ok(out.trim().to_string())
    }

    pub fn remove(&mut self, key: &str) {
        self.env.remove_template(key);
    }

    /// Render with `value` set to the payload and, only when the payload is
    /// valid JSON, `value_json` set to the parsed document. A template that
    /// reaches into `value_json` on a non-JSON payload is an error. The
    /// result is stripped of surrounding whitespace.
    pub fn render_value(&self, key: &str, payload: &str) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        let ctx = match serde_json::from_str::<serde_json::Value>(payload) {
            Ok(json) => context! { value => payload, value_json => json },
            Err(_) => context! { value => payload },
        };
        let out = tmpl.render(ctx).map_err(|e| e.to_string())?;
        let trimmed = out.trim();
        Ok(if trimmed.len() == out.len() { out } else { trimmed.to_string() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn render(src: &str, payload: &str) -> Result<String, String> {
        let mut t = Templates::default();
        t.set("k", src)?;
        t.render_value("k", payload)
    }

    #[test]
    fn json_fields() {
        assert_eq!(render("{{ value_json.temperature }}", r#"{"temperature": 18.4}"#).unwrap(), "18.4");
        assert_eq!(render("{{ value_json.missing }}", r#"{"temperature": 18.4}"#).unwrap(), "");
        assert!(render("{{ value_json.temperature }}", "garbage").is_err());
    }

    #[test]
    fn raw_value() {
        assert_eq!(render("{{ value | int + 1 }}", "7").unwrap(), "8");
        assert_eq!(render("  {{ value }}\n", " padded ").unwrap(), "padded");
    }

    /// Each expected string was seen as a sensor state on the oracle.
    #[test]
    fn values_print_the_way_python_prints_them() {
        for (json, want) in [
            ("true", "True"), ("false", "False"), ("null", "None"), ("1.0", "1.0"), ("1", "1"), ("1e21", "1e+21"),
            ("12345678901234567890", "12345678901234567890"), ("\"plain\"", "plain"),
            (r#"[1, "a", true, null, 2.5, "it's"]"#, r#"[1, 'a', True, None, 2.5, "it's"]"#),
            (r#"{"k": "v", "n": null, "list": [1.0]}"#, "{'k': 'v', 'n': None, 'list': [1.0]}"),
        ] {
            assert_eq!(render("{{ value_json.v }}", &format!("{{\"v\": {json}}}")).unwrap(), want, "{json}");
        }
    }

    #[test]
    fn tojson_gives_json_back() {
        let out = render("{{ value_json.meta | tojson }}", r#"{"meta": {"lq": 12, "ok": true, "t": "it's"}}"#).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap(), serde_json::json!({"lq": 12, "ok": true, "t": "it's"}));
    }

    #[test]
    fn check_reports_syntax_errors_and_keeps_nothing() {
        let t = Templates::default();
        assert!(t.check("{{ value }}").is_ok());
        assert!(t.check("{{ value").is_err());
    }

    proptest! {
        /// Whatever arrives, rendering returns or fails; it never panics, and
        /// the result never has surrounding whitespace.
        #[test]
        fn rendering_is_total(payload in "\\PC{0,40}|\\{\"v\": ?(-?[0-9]{1,20}(\\.[0-9]{1,5})?|true|null|\"\\PC{0,8}\"|\\[[0-9, ]{0,10}\\])\\}") {
            if let Ok(out) = render("{{ value_json.v }}", &payload) {
                prop_assert_eq!(out.trim(), out.as_str());
            }
        }
    }
}

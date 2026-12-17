//! Value templates: Jinja snippets that turn an MQTT payload into a state.

use minijinja::{Environment, context};

/// Compiled templates, keyed by the entity that owns them, so a message
/// costs a render and never a parse.
pub struct Templates {
    env: Environment<'static>,
}

impl Default for Templates {
    fn default() -> Self {
        // `Environment::default()` is empty; `new()` carries the standard filters.
        Templates { env: Environment::new() }
    }
}

impl Templates {
    /// Compile `source` under `key`, replacing any previous template.
    pub fn set(&mut self, key: &str, source: &str) -> Result<(), String> {
        self.env.add_template_owned(key.to_string(), source.to_string()).map_err(|e| e.to_string())
    }

    pub fn remove(&mut self, key: &str) {
        self.env.remove_template(key);
    }

    /// Render with `value` set to the payload and, only when the payload is
    /// valid JSON, `value_json` set to the parsed document. A template that
    /// reaches into `value_json` on a non-JSON payload is an error.
    pub fn render_value(&self, key: &str, payload: &str) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        let ctx = match serde_json::from_str::<serde_json::Value>(payload) {
            Ok(json) => context! { value => payload, value_json => json },
            Err(_) => context! { value => payload },
        };
        tmpl.render(ctx).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}

//! MQTT button (`homeassistant/button/.../config`), ported from
//! Home Assistant's `components/mqtt/button.py` and `components/button/entity.py`.

use serde_json::{Map, Value};

use super::entity::Command;
use super::fields::Fields;
use super::json_light::Crash;
use super::names::BUTTON_CLASSES;
use super::platform::{COMMAND_SUFFIX, Cx, Meta, Parsing, Platform, Tpl};
use crate::call::Call;

/// An MQTT button: stateless trigger whose shown state is the UTC ISO-8601
/// timestamp of its last press.
#[derive(Clone, Debug)]
pub struct Button {
    pub command_topic: String,
    pub command_template: Option<String>,
    pub payload_press: String,
    pub retain: bool,
    last_pressed: Option<String>,
}

impl Platform for Button {
    const META: Meta = Meta {
        domain: "button",
        default_name: "MQTT Button",
        classes: BUTTON_CLASSES,
        lowercase_class: true,
        reserved: &[],
        takes_commands: true,
    };

    fn parse(f: &Fields, p: &mut Parsing) -> Result<Button, String> {
        if p.state_topic.is_some() {
            return Err("button does not take state_topic".into());
        }
        let command_topic = f.text("command_topic")?.ok_or("discovery payload has no command_topic")?;
        let command_template = f.text("command_template")?;
        let payload_press = f.text("payload_press")?.unwrap_or_else(|| "PRESS".into());
        let retain = f.flag("retain", false)?;
        Ok(Button { command_topic, command_template, payload_press, retain, last_pressed: None })
    }

    fn state_topic(&self) -> Option<&str> {
        None
    }

    fn templates(&self) -> Vec<Tpl<'_>> {
        Tpl::command(&self.command_template).into_iter().collect()
    }

    fn assumed_state(&self) -> bool {
        false
    }

    fn carry_over(&mut self, old: &Button, _: &mut Map<String, Value>, _: &mut Map<String, Value>) {
        self.last_pressed = old.last_pressed.clone();
    }

    fn on_message(&mut self, _topic: &str, _payload: &str, _cx: &Cx) -> bool {
        false
    }

    fn shown(&self) -> Option<&str> {
        self.last_pressed.as_deref()
    }

    fn restore(&mut self, state: &str, _attributes: &Map<String, Value>) {
        if !state.is_empty() && state != "unavailable" && state != "unknown" {
            self.last_pressed = Some(state.to_string());
        }
    }

    fn command(&mut self, call: &Call, cx: &Cx) -> Result<Option<Command>, Crash> {
        if !matches!(call, Call::Press) {
            return Ok(None);
        }
        // HA's ButtonEntity._async_press_action writes the press timestamp
        // before awaiting MqttButton.async_press().
        let write_state = !cx.now.is_empty();
        if write_state {
            self.last_pressed = Some(cx.now.to_string());
        }
        let payload = if self.command_template.is_some() {
            match cx.render_command(COMMAND_SUFFIX, minijinja::Value::from(self.payload_press.as_str()), Map::new()) {
                Ok(rendered) => rendered,
                Err(e) => return Ok(Some(cx.send_raw(self.retain, vec![], write_state, Some(e)))),
            }
        } else {
            self.payload_press.clone()
        };
        Ok(Some(cx.send_raw(self.retain, vec![(self.command_topic.clone(), payload)], write_state, None)))
    }

    type Assumed = Option<String>;

    fn assumed(&self) -> Option<String> {
        self.last_pressed.clone()
    }

    fn set_assumed(&mut self, assumed: Option<String>) {
        self.last_pressed = assumed;
    }
}

#[cfg(test)]
mod tests {
    use crate::call::Call;
    use crate::mqtt::{Config, Kind, MqttEntity};
    use crate::template::Templates;
    use serde_json::{Map, json};

    #[test]
    fn button_discovery_press_template_and_restore() {
        let cfg = Config::parse(
            Kind::Button,
            &json!({
                "name": "Reboot",
                "device_class": "restart",
                "command_topic": "dev/reboot",
                "payload_press": "GO",
                "command_template": "{{ value }}:{{ entity_id }}",
                "retain": true
            }),
        )
        .unwrap();
        let mut templates = Templates::default();
        for (suffix, src) in cfg.templates() {
            templates.set(&format!("k{suffix}"), src).unwrap();
        }
        let mut e = MqttEntity::new(cfg);
        assert_eq!(e.state(), "unknown");
        assert!(!e.attributes().contains_key("assumed_state"));
        assert!(!e.attributes().contains_key("supported_features"));
        assert_eq!(e.attributes()["device_class"], json!("restart"));

        let ts = "2026-12-31T20:00:00.123456+00:00";
        let (cmd, assumed) = e
            .command_held_at(&Call::Press, &templates, "k", "button.reboot", ts)
            .unwrap()
            .unwrap();
        assert_eq!(cmd.messages, vec![("dev/reboot".into(), "GO:button.reboot".into())]);
        assert!(cmd.retain);
        assert!(cmd.write_state);
        assert_eq!(e.state(), "unknown", "held until assumed");
        e.assume(assumed.unwrap());
        assert_eq!(e.state(), ts);

        // Restore preserves timestamp across restarts, ignores unavailable/unknown.
        let mut e2 = MqttEntity::new(
            Config::parse(Kind::Button, &json!({"command_topic": "dev/reboot", "device_class": "update"})).unwrap(),
        );
        assert_eq!(e2.config.friendly_name(None), "Update");
        e2.restore("unavailable", &Map::new());
        assert_eq!(e2.state(), "unknown");
        e2.restore(ts, &Map::new());
        assert_eq!(e2.state(), ts);
    }

    #[test]
    fn button_rejects_missing_command_topic_and_bad_class() {
        assert!(Config::parse(Kind::Button, &json!({"name": "B"})).is_err());
        assert!(Config::parse(Kind::Button, &json!({"command_topic": "c", "device_class": "bogus"})).is_err());
        assert!(Config::parse(Kind::Button, &json!({"command_topic": "c", "state_topic": "s"})).is_err());
    }
}

//! MQTT discovery: the protocol devices use to announce themselves.

mod entity;
mod fields;
pub mod basic_light;
pub mod json_light;
pub mod light_entity;
mod names;
#[cfg(test)]
mod robustness_tests;
pub mod onoff;
mod platform;
pub mod number_entity;
pub mod select;
pub mod sensor;
pub mod topic;

pub use entity::{Assumed, AvailabilityMode, AvailabilityTopic, Command, Config, Device, Domain, Kind, MqttEntity};
pub use light_entity::Light;

/// MQTT topic filter matching: `+` is one level, a trailing `#` is any
/// number of levels including none, and wildcards never match a first level
/// that starts with `$`.
pub fn topic_matches(filter: &str, topic: &str) -> bool {
    if topic.starts_with('$') && (filter.starts_with('+') || filter.starts_with('#')) {
        return false;
    }
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return f.next().is_none(),
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

pub fn is_wildcard(filter: &str) -> bool {
    filter.contains(['+', '#'])
}

/// Identity of a discovered entity: `<prefix>/<component>/[<node_id>/]<object_id>/config`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DiscoveryKey {
    pub component: String,
    pub node_id: Option<String>,
    pub object_id: String,
}

impl DiscoveryKey {
    pub fn id(&self) -> String {
        format!("{}/{}/{}", self.component, self.node_id.as_deref().unwrap_or(""), self.object_id)
    }
}

pub fn parse_config_topic(prefix: &str, topic: &str) -> Option<DiscoveryKey> {
    let rest = topic.strip_prefix(prefix)?.strip_prefix('/')?.strip_suffix("/config")?;
    let parts: Vec<&str> = rest.split('/').collect();
    let (component, node_id, object_id) = match parts[..] {
        [c, o] => (c, None, o),
        [c, n, o] => (c, Some(n), o),
        _ => return None,
    };
    // The oracle's TOPIC_MATCHER: node and object ids are ASCII letters,
    // digits, underscore and hyphen; the component is a word.
    let id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
    if !word(component) || !id(object_id) || node_id.is_some_and(|n| !id(n)) {
        return None;
    }
    Some(DiscoveryKey {
        component: component.to_string(),
        node_id: node_id.map(str::to_string),
        object_id: object_id.to_string(),
    })
}

/// Turn a display name into an object id the way the oracle's slugify does
/// for text that [`slug_refusal`] accepts: lowercase ASCII letters and
/// digits, a comma between two digits dropped, and every other run of
/// characters collapsed to one underscore. Where the oracle gives
/// `unknown` for text with no letters or digits, this gives "".
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let bytes = name.as_bytes();
    for (i, c) in name.char_indices() {
        let digit_at = |j: Option<usize>| j.and_then(|j| bytes.get(j)).is_some_and(u8::is_ascii_digit);
        if c == ',' && digit_at(i.checked_sub(1)) && digit_at(Some(i + 1)) {
            continue;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Why the oracle's slugify of `text` is beyond [`slugify`]: it
/// transliterates text outside ASCII and decodes HTML entities such as
/// `&amp;` and `&#65;`. Any `&...;` of letters, digits or `#` is refused.
pub fn slug_refusal(text: &str) -> Result<(), String> {
    if !text.is_ascii() {
        return Err(format!("{text:?} is not ASCII, and transliteration is not implemented"));
    }
    let entity = text.match_indices('&').any(|(i, _)| {
        let rest = &text[i + 1..];
        rest.find(';').is_some_and(|end| end > 0 && rest[..end].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'#'))
    });
    if entity {
        return Err(format!("{text:?} holds an HTML entity, and decoding it is not implemented"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every vector computed by the oracle's slugify agrees, where Marge
    /// accepts the text.
    #[test]
    fn slugify_as_on_the_oracle() {
        let v: serde_json::Value = serde_json::from_str(include_str!("../../tests/data/slug_vectors.json")).unwrap();
        assert_eq!(v["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
        let (mut checked, mut wrong) = (0, Vec::new());
        for row in v["slugify"].as_array().unwrap() {
            let (text, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap());
            if slug_refusal(text).is_err() {
                continue;
            }
            checked += 1;
            let got = slugify(text);
            let got = if got.is_empty() && !text.is_empty() { "unknown".to_string() } else { got };
            if got != want {
                wrong.push(format!("{text:?}: oracle {want:?}, Marge {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{} of {checked} differ:\n{}", wrong.len(), wrong.join("\n"));
        assert!(checked > 3000, "only {checked} checked");
        for refused in ["&amp;", "a&#65;b", "&#x41;", "x&a;", "caf\u{e9}"] {
            assert!(slug_refusal(refused).is_err(), "{refused}");
        }
        for accepted in ["Tom & Jerry", "&", "&;", "a;b&", "100%"] {
            assert!(slug_refusal(accepted).is_ok(), "{accepted}");
        }
    }
    use proptest::prelude::*;

    #[test]
    fn filters() {
        assert!(topic_matches("a/b", "a/b"));
        assert!(!topic_matches("a/b", "a/b/c"));
        assert!(!topic_matches("a/b/c", "a/b"));
        assert!(topic_matches("a/+/c", "a/b/c"));
        assert!(!topic_matches("a/+", "a/b/c"));
        assert!(topic_matches("a/#", "a/b/c"));
        assert!(topic_matches("a/#", "a"));
        assert!(topic_matches("#", "a/b"));
        assert!(!topic_matches("#", "$SYS/x"));
        assert!(!topic_matches("+/x", "$SYS/x"));
        assert!(topic_matches("a/+", "a/"));
    }

    #[test]
    fn config_topics() {
        let k = parse_config_topic("homeassistant", "homeassistant/sensor/porch/config").unwrap();
        assert_eq!((k.component.as_str(), k.node_id.as_deref(), k.object_id.as_str()), ("sensor", None, "porch"));
        let k = parse_config_topic("homeassistant", "homeassistant/sensor/node1/attic/config").unwrap();
        assert_eq!(k.node_id.as_deref(), Some("node1"));
        assert!(parse_config_topic("homeassistant", "homeassistant/binary_sensor/node-A_9/obj-Z_0/config").is_some());
        for bad in ["homeassistant/sensor/config", "homeassistant/a/b/c/d/config", "other/sensor/x/config",
                    "homeassistant/sensor/x/state", "homeassistantx/sensor/x/config", "homeassistant/sensor//config",
                    "homeassistant/sensor/a.b/config", "homeassistant/sensor/a b/config", "homeassistant/sensor/0x:1/x/config",
                    "homeassistant/sensor/n/caf\u{e9}/config", "homeassistant/sensor/a%2F/config", "homeassistant/binary-sensor/x/config"] {
            assert!(parse_config_topic("homeassistant", bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Porch Temperature"), "porch_temperature");
        assert_eq!(slugify("  Hall -- Motion! "), "hall_motion");
        assert_eq!(slugify("oracle sync"), "oracle_sync");
    }

    fn level() -> impl Strategy<Value = String> {
        "[a-c]{0,2}"
    }

    proptest! {
        /// A filter made from a topic by generalising it always matches that topic.
        #[test]
        fn generalised_filter_matches(levels in proptest::collection::vec(level(), 1..6),
                                      plus in proptest::collection::vec(any::<bool>(), 6),
                                      cut in 0..7usize) {
            let topic = levels.join("/");
            let mut f: Vec<String> = levels.iter().enumerate()
                .map(|(i, l)| if plus[i] { "+".to_string() } else { l.clone() }).collect();
            if cut < f.len() {
                f.truncate(cut);
                f.push("#".to_string());
            }
            prop_assert!(topic_matches(&f.join("/"), &topic));
        }

        /// Without wildcards, matching is string equality.
        #[test]
        fn exact_filter_is_equality(a in proptest::collection::vec(level(), 1..5),
                                    b in proptest::collection::vec(level(), 1..5)) {
            let (a, b) = (a.join("/"), b.join("/"));
            prop_assert_eq!(topic_matches(&a, &b), a == b);
        }

        /// Slugs are always usable as the object part of an entity id, and slugify is idempotent.
        #[test]
        fn slug_is_valid_object_id(name in "\\PC{0,24}") {
            let s = slugify(&name);
            prop_assert_eq!(slugify(&s), s.clone());
            if !s.is_empty() {
                prop_assert!(crate::valid_entity_id(&format!("sensor.{s}")), "{}", s);
            }
        }
    }
}

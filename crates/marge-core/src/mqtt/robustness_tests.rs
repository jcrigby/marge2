//! No payload, template or service call that Marge accepts may panic it.
//!
//! A core task that panics stops Marge, so a panic reachable from a device
//! or an API caller is an outage. These tests drive accepted discovery
//! payloads, vetted templates and validated calls with extreme values and
//! require only that nothing panics; what the results should be is the
//! oracle's business, checked elsewhere.

use proptest::prelude::*;
use serde_json::{Map, Value, json};

use super::entity::{Config, Kind, MqttEntity};
use crate::call::Call;
use crate::light::{Params, parse_turn_off, parse_turn_on};
use crate::template::{Templates, vet};

/// Numbers at the edges of every type they might be read into.
const NUMBERS: &[&str] = &[
    "0", "1", "-1", "2", "3", "15", "255", "256", "308", "309", "400", "65535", "65536", "70000", "4294967295",
    "4294967296", "9223372036854775807", "9223372036854775808", "18446744073709551615", "18446744073709551616",
    "170141183460469231731687303715884105727", "170141183460469231731687303715884105728",
    "99999999999999999999999999999999999999999", "0.5", "1.5", "0.1", "2.0", "1e20", "1e38", "1e300", "1e308",
    "1.7976931348623157e308", "5e-324", "1e-7",
];

fn extreme_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        prop::sample::select(NUMBERS).prop_flat_map(|n| {
            let v: Value = serde_json::from_str(n).unwrap();
            prop_oneof![Just(v.clone()), Just(json!(format!("-{n}"))), Just(json!(n))]
                .prop_map(move |x| if x.is_string() { serde_json::from_str(x.as_str().unwrap()).unwrap_or(x) } else { x })
        }),
        prop::sample::select(&["", "x", "ON", "OFF", "on", "None", "nan", "inf", "-inf", "1e400", "{{ value }}", "é😀\u{0}"][..])
            .prop_map(|s| json!(s)),
    ];
    leaf.prop_recursive(3, 12, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::vec((prop::sample::select(&["a", "b", "level", "state", "x"][..]), inner), 0..4)
                .prop_map(|kv| Value::Object(kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect())),
        ]
    })
}

/// Payloads as text: the numbers, words, and JSON documents of extremes.
fn extreme_payload() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(NUMBERS).prop_map(str::to_string),
        prop::sample::select(NUMBERS).prop_map(|n| format!("-{n}")),
        Just("1".repeat(400)),
        Just("[".repeat(300)),
        extreme_json().prop_map(|v| v.to_string()),
        "[ -~]{0,12}",
    ]
}

/// A template expression from the grammar `vet` accepts, with constants
/// drawn from the extremes.
fn template_expr() -> impl Strategy<Value = String> {
    let constant = prop_oneof![
        prop::sample::select(NUMBERS).prop_map(str::to_string),
        prop::sample::select(&["'a'", "''", "'ON'", "none", "true", "false", "'x'"][..]).prop_map(str::to_string),
    ];
    let leaf = prop_oneof![Just("value".to_string()), Just("value_json".to_string()), constant.clone()];
    leaf.prop_recursive(4, 24, 3, move |e| {
        let number = prop::sample::select(NUMBERS).prop_map(str::to_string);
        let default = prop_oneof![number.clone(), Just("'d'".to_string()), Just("none".to_string())];
        let filter = prop_oneof![
            Just("int".to_string()),
            default.clone().prop_map(|d| format!("int({d})")),
            (default.clone(), prop::sample::select(&[2, 8, 10, 16, 36][..])).prop_map(|(d, b)| format!("int({d}, {b})")),
            Just("float".to_string()),
            default.clone().prop_map(|d| format!("float({d})")),
            Just("round".to_string()),
            (number.clone(), prop::sample::select(&["common", "ceil", "floor", "half"][..]), default.clone())
                .prop_map(|(p, m, d)| format!("round({p}, '{m}', {d})")),
            number.clone().prop_map(|p| format!("round({p})")),
            Just("join".to_string()),
            Just("join(', ')".to_string()),
            Just("tojson".to_string()),
            (default.clone(), any::<bool>()).prop_map(|(d, b)| format!("default({d}, {b})")),
            Just("string".to_string()),
            (number.clone(), any::<bool>(), number).prop_map(|(n, b, l)| format!("truncate({n}, {b}, '...', {l})")),
        ];
        prop_oneof![
            (e.clone(), prop::sample::select(&["a", "level", "missing", "real", "imag", "count"][..]))
                .prop_map(|(e, a)| format!("({e}).{a}")),
            (e.clone(), prop::sample::select(&["'a'", "0", "-1", "1", "'x'"][..])).prop_map(|(e, k)| format!("({e})[{k}]")),
            (e.clone(), prop::sample::select(&["+", "-", "*", "/"][..]), e.clone()).prop_map(|(a, op, b)| format!("({a} {op} {b})")),
            e.clone().prop_map(|e| format!("('a' in {e})")),
            (e.clone(), e.clone(), e.clone()).prop_map(|(a, b, c)| format!("({a} if {b} else {c})")),
            (e, filter).prop_map(|(e, f)| format!("({e} | {f})")),
        ]
    })
}

/// Long payloads: what makes a growing filter costly. The review of
/// 2026-12-18 aborted Marge with six `join`s on 1,000 characters.
fn long_payload() -> impl Strategy<Value = String> {
    let len = prop::sample::select(&[1_000usize, 10_000, 100_000, 1 << 20][..]);
    prop_oneof![
        (len.clone(), prop::sample::select(&["x", "<", "é", "\\", "\"", "😀"][..])).prop_map(|(n, c)| c.repeat(n / c.len())),
        len.clone().prop_map(|n| serde_json::to_string(&vec!["<a>"; n / 8]).unwrap()),
        len.prop_map(|n| format!("{{\"a\": {}}}", serde_json::to_string(&"<".repeat(n / 2)).unwrap())),
    ]
}

/// Long chains of the operations that grow or nest, longer than the
/// recursive grammar reaches: a mix of links, one link a few times (so a
/// growing filter compounds), or one link far past the length and depth
/// bounds. The prefix is a run of unary operators, also up to far past its
/// bound.
fn chain_template() -> impl Strategy<Value = String> {
    let link = || {
        prop::sample::select(
            &[
                " | join('aaaaaaaaaaaaaaaaaaaa')", " | join", " | tojson", " | string", ".a", "['a']", "[0]", " * 3",
                " + value", " | default('d')", " | truncate(5)", " | int(0)",
            ][..],
        )
    };
    let links = prop_oneof![
        prop::collection::vec(link(), 1..14).prop_map(|l| l.concat()),
        (link(), 2usize..14).prop_map(|(l, n)| l.repeat(n)),
        (link(), prop::sample::select(&[100usize, 2_000, 50_000, 300_000][..])).prop_map(|(l, n)| l.repeat(n)),
    ];
    // Runs both under the length bound (bare `-` and `+`) and past it.
    let unary = prop::sample::select(&["-", "+", "not "][..]);
    let prefix = prop_oneof![
        3 => Just(String::new()),
        1 => Just("(".to_string()),
        2 => (unary, prop::sample::select(&[1usize, 8, 9, 1_000, 4_000, 300_000][..])).prop_map(|(u, n)| u.repeat(n)),
    ];
    (prop::sample::select(&["value", "value_json"][..]), links, prefix).prop_map(|(head, links, prefix)| {
        let close = if prefix == "(" { ")" } else { "" };
        format!("{{{{ {prefix}{head}{links}{close} }}}}")
    })
}

fn template() -> impl Strategy<Value = String> {
    prop_oneof![
        chain_template(),
        template_expr().prop_map(|e| format!("{{{{ {e} }}}}")),
        (template_expr(), template_expr()).prop_map(|(t, e)| format!("{{% if {t} %}}{{{{ {e} }}}}{{% else %}}x{{% endif %}}")),
    ]
}

/// The template values a command template may be given.
fn command_value() -> impl Strategy<Value = minijinja::Value> {
    prop_oneof![
        prop::sample::select(NUMBERS).prop_map(|n| match n.parse::<i128>() {
            Ok(i) => minijinja::Value::from(i),
            Err(_) => minijinja::Value::from(n.parse::<f64>().unwrap_or(f64::MAX)),
        }),
        Just(minijinja::Value::from(i128::MIN)),
        Just(minijinja::Value::from(f64::NAN)),
        Just(minijinja::Value::from("text")),
    ]
}

/// A base config for each kind, which the extreme fields are laid over.
/// A wide one takes a number's whole range and a command template, so
/// that extreme values reach the template. A light is plain, a basic one
/// with brightness and colour topics, or a JSON one with colour modes.
fn base(kind: Kind, wide: bool, flavour: u8) -> Value {
    let common = json!({"name": "X", "unique_id": "u", "state_topic": "s", "json_attributes_topic": "a",
                        "availability_topic": "av"});
    let mut v = common;
    let extra = match kind {
        Kind::Sensor | Kind::BinarySensor => json!({}),
        Kind::Switch | Kind::Number | Kind::Select => json!({"command_topic": "c", "options": ["a", "b"]}),
        Kind::Button => {
            v.as_object_mut().unwrap().remove("state_topic");
            json!({"command_topic": "c"})
        }
        Kind::Fan => json!({"command_topic": "c", "percentage_command_topic": "c/p", "preset_mode_command_topic": "c/m", "preset_modes": ["a", "b"]}),
        Kind::Cover => json!({"command_topic": "c", "position_topic": "p", "set_position_topic": "p/s", "tilt_command_topic": "t/s"}),
        Kind::Climate => {
            v.as_object_mut().unwrap().remove("state_topic");
            json!({"mode_command_topic": "m/s", "mode_state_topic": "m", "temperature_command_topic": "t/s"})
        }
        Kind::Light => match flavour {
            0 => json!({"command_topic": "c"}),
            1 => json!({"command_topic": "c", "brightness_command_topic": "c/b", "rgb_command_topic": "c/rgb",
                        "effect_command_topic": "c/fx", "effect_list": ["e"]}),
            _ => json!({"schema": "json", "command_topic": "c", "supported_color_modes": ["rgb", "color_temp"],
                        "effect": true, "effect_list": ["e"]}),
        },
    };
    v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    if kind != Kind::Select {
        v.as_object_mut().unwrap().remove("options");
    }
    if wide && matches!(kind, Kind::Number | Kind::Select) {
        v["command_template"] = json!("{{ value }} {{ value * 2 }} {{ value | int }} {{ value / 3 }}");
        if kind == Kind::Number {
            v["min"] = json!(-f64::MAX);
            v["max"] = json!(f64::MAX);
        }
    }
    v
}

const FIELDS: &[&str] = &[
    "value_template", "json_attributes_template", "availability_template", "command_template", "min", "max", "step",
    "mode", "payload_reset", "unit_of_measurement", "device_class", "state_class", "options", "payload_on",
    "payload_off", "state_on", "state_off", "optimistic", "qos", "schema", "supported_color_modes", "brightness",
    "brightness_scale", "color_temp_kelvin", "min_mireds", "max_mireds", "min_kelvin", "max_kelvin", "effect",
    "effect_list", "flash", "flash_time_short", "flash_time_long", "transition", "white_scale", "on_command_type",
    "brightness_state_topic", "brightness_value_template", "brightness_command_topic", "rgb_command_topic",
    "rgb_state_topic", "color_temp_command_topic", "color_temp_state_topic", "hs_command_topic", "xy_command_topic",
    "white_command_topic", "effect_command_topic", "default_entity_id", "expire_after", "suggested_display_precision",
];

const KINDS: &[Kind] = &[
    Kind::Sensor, Kind::BinarySensor, Kind::Switch, Kind::Number, Kind::Select, Kind::Light,
    Kind::Button, Kind::Fan, Kind::Cover, Kind::Climate,
];

const SERVICES: &[&str] = &[
    "turn_on", "turn_off", "toggle", "set_value", "select_option", "select_first", "select_last", "select_next",
    "select_previous",
];

/// Service data a light call might carry, which `parse_turn_on` validates.
fn light_data() -> impl Strategy<Value = Map<String, Value>> {
    let keys = prop::sample::select(&[
        "brightness", "brightness_pct", "brightness_step", "brightness_step_pct", "color_temp_kelvin", "hs_color",
        "rgb_color", "rgbw_color", "rgbww_color", "xy_color", "white", "flash", "effect", "transition", "kelvin",
    ][..]);
    // Ordinary values too, so that calls get past validation and change
    // what a light shows.
    let value = prop_oneof![
        extreme_json(),
        (0..=255i64).prop_map(Value::from),
        prop::collection::vec(0..=255i64, 2..=5).prop_map(Value::from),
        Just(json!("e")),
    ];
    prop::collection::vec((keys, value), 0..3)
        .prop_map(|kv| kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn template_keys(templates: &mut Templates, config: &Config) -> bool {
    config.templates().iter().all(|(suffix, src)| templates.set(&format!("k{suffix}"), src).is_ok())
}

/// Counts beyond `i64` are refused, not wrapped into negative numbers.
#[test]
fn counts_beyond_i64_are_refused() {
    let mut payload = base(Kind::Light, false, 0);
    payload["brightness_scale"] = json!(9_223_372_036_854_775_808_u64);
    let refused = Config::parse(Kind::Light, &payload).err().unwrap_or_default();
    assert!(refused.contains("not implemented"), "{refused:?}");
    payload["brightness_scale"] = json!(i64::MAX);
    assert!(Config::parse(Kind::Light, &payload).is_ok());
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3000, ..ProptestConfig::default() })]

    /// A vetted template renders or fails on any payload; it never panics.
    #[test]
    fn vetted_templates_never_panic(src in template(),
                                    payloads in prop::collection::vec(prop_oneof![4 => extreme_payload(), 1 => long_payload()], 1..4),
                                    values in prop::collection::vec(command_value(), 1..3)) {
        if vet(&src, &["value", "value_json"]).is_ok() {
            let mut t = Templates::default();
            t.set("k", &src).unwrap();
            for p in &payloads {
                let _ = t.render_value("k", p);
            }
            for v in values {
                let _ = t.render_command("k", v, Map::new());
            }
        }
    }

    /// An accepted discovery payload, driven with any message and any
    /// validated call, never panics. A call whose effect is held, as an
    /// automation's is while its messages go out, sends the same messages,
    /// leaves the entity as it was, and once applied, in the two parts a
    /// light's takes, leaves it as the call made at once does.
    #[test]
    fn accepted_entities_never_panic(
        kind in prop::sample::select(KINDS),
        wide in any::<bool>(),
        // Without a state topic an entity is optimistic: it assumes its commands worked.
        stateless in any::<bool>(),
        flavour in 0..3u8,
        fields in prop::collection::vec((prop::sample::select(FIELDS), prop_oneof![extreme_json(), template().prop_map(Value::String)]), 0..4),
        messages in prop::collection::vec((prop::sample::select(&["s", "a", "av"][..]), extreme_payload()), 0..5),
        calls in prop::collection::vec((prop::sample::select(SERVICES), light_data(), prop::sample::select(NUMBERS),
                                        any::<bool>()), 0..4),
    ) {
        let mut payload = base(kind, wide, flavour);
        if stateless {
            payload.as_object_mut().unwrap().remove("state_topic");
        }
        for (k, v) in fields {
            payload[k] = v;
        }
        let Ok(config) = Config::parse(kind, &payload) else { return Ok(()) };
        let mut templates = Templates::default();
        if !template_keys(&mut templates, &config) {
            return Ok(());
        }
        let topics: Vec<String> = config.topics().iter().map(|s| s.to_string()).collect();
        let mut entity = MqttEntity::new(config);
        entity.set_broker_connected(true);
        // Available, unless a message below says otherwise.
        entity.on_message("av", "online", &templates, "k");
        for (topic, p) in &messages {
            let topic = topics.iter().find(|t| t.as_str() == *topic).cloned().unwrap_or_else(|| topic.to_string());
            entity.on_message(&topic, p, &templates, "k");
            let _ = (entity.state().to_string(), entity.attributes());
        }
        for (service, data, number, cycle) in calls {
            let call = match service {
                "turn_on" | "toggle" => match parse_turn_on(&data) { Ok(p) => Call::named(service, p), Err(_) => continue },
                "turn_off" => match parse_turn_off(&data) { Ok(p) => Call::TurnOff(p), Err(_) => continue },
                // `services.rs` coerces the value to a finite float.
                "set_value" => match number.parse::<f64>() {
                    Ok(v) if v.is_finite() => Call::SetValue(v),
                    _ => continue,
                },
                "select_option" => Call::SelectOption(number.to_string()),
                "select_first" => Call::SelectFirst,
                "select_last" => Call::SelectLast,
                "select_next" => Call::SelectNext { cycle },
                _ => Call::SelectPrevious { cycle },
            };
            let before = (entity.state().to_string(), entity.attributes());
            let mut held = entity.clone();
            let at_once = entity.command_with(&call, &templates, "k", "x.y");
            let after = (entity.state().to_string(), entity.attributes());
            match (at_once, held.command_held(&call, &templates, "k", "x.y")) {
                (Ok(Some(command)), Ok(Some((held_command, assumed)))) => {
                    prop_assert_eq!(&command, &held_command);
                    prop_assert_eq!(assumed.is_some(), command.write_state);
                    if let Some(mut assumed) = assumed {
                        prop_assert_eq!(&(held.state().to_string(), held.attributes()), &before);
                        held.assume_sent(&mut assumed);
                        held.assume(assumed);
                    }
                    prop_assert_eq!((held.state().to_string(), held.attributes()), after);
                }
                (Ok(None), Ok(None)) | (Err(_), Err(_)) => {}
                (a, b) => prop_assert!(false, "{a:?} held as {b:?}"),
            }
        }
    }
}


/// A service call an optimistic entity takes, with ordinary arguments.
fn ordinary_call() -> impl Strategy<Value = Call> {
    let light = prop_oneof![
        Just(json!({})),
        (0..=255i64).prop_map(|b| json!({"brightness": b})),
        (prop::array::uniform3(0..=255i64)).prop_map(|c| json!({"rgb_color": c})),
        (2000..=6500i64).prop_map(|k| json!({"color_temp_kelvin": k})),
        Just(json!({"effect": "e"})),
        ((0..=255i64), prop::array::uniform3(0..=255i64)).prop_map(|(b, c)| json!({"brightness": b, "rgb_color": c})),
    ];
    prop_oneof![
        (prop::sample::select(&["turn_on", "toggle"][..]), light).prop_map(|(s, data)| {
            Call::named(s, parse_turn_on(data.as_object().unwrap()).expect("ordinary light data is valid"))
        }),
        Just(Call::TurnOff(Params::default())),
        (-5..=5i64).prop_map(|v| Call::SetValue(v as f64)),
        prop::sample::select(&["a", "b"][..]).prop_map(|o| Call::SelectOption(o.into())),
        prop::sample::select(&[
            Call::SelectFirst, Call::SelectLast, Call::SelectNext { cycle: true }, Call::SelectPrevious { cycle: true },
        ][..]),
    ]
}

/// A state and its attributes.
type Showing = (String, Map<String, Value>);

/// What an entity shows, and what a light shows once turned on again,
/// which reveals the brightness and colour it remembers while off.
fn shown(entity: &MqttEntity) -> (Showing, Option<Showing>) {
    let probe = (entity.kind() == Kind::Light).then(|| {
        let mut on = entity.clone();
        let _ = on.command_with(&Call::TurnOn(Params::default()), &Templates::default(), "k", "x.y");
        (on.state().to_string(), on.attributes())
    });
    ((entity.state().to_string(), entity.attributes()), probe)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1000, ..ProptestConfig::default() })]

    /// An optimistic entity whose commands are held, as an automation's are
    /// while their messages go out, sends what it would at once, shows
    /// nothing until a command is applied, and once applied, in the two
    /// parts a light's takes, ends as the entity commanded at once does.
    #[test]
    fn held_commands_end_as_immediate_ones(
        kind in prop::sample::select(&[Kind::Switch, Kind::Number, Kind::Select, Kind::Light][..]),
        flavour in 1..3u8,
        calls in prop::collection::vec(ordinary_call(), 1..6),
    ) {
        let mut payload = base(kind, false, flavour);
        payload.as_object_mut().unwrap().remove("state_topic");
        let config = Config::parse(kind, &payload).expect("the base payloads parse");
        let templates = Templates::default();
        let mut now = MqttEntity::new(config);
        now.set_broker_connected(true);
        now.on_message("av", "online", &templates, "k");
        let mut held = now.clone();
        for call in calls {
            let before = shown(&held);
            let at_once = now.command_with(&call, &templates, "k", "x.y").expect("ordinary calls work");
            let later = held.command_held(&call, &templates, "k", "x.y").expect("ordinary calls work");
            prop_assert_eq!(at_once.is_some(), later.is_some());
            if let (Some(command), Some((held_command, assumed))) = (at_once, later) {
                prop_assert_eq!(&command, &held_command);
                prop_assert_eq!(assumed.is_some(), command.write_state);
                prop_assert_eq!(&shown(&held), &before);
                if let Some(mut assumed) = assumed {
                    held.assume_sent(&mut assumed);
                    held.assume(assumed);
                }
            }
            prop_assert_eq!(shown(&held), shown(&now));
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1000, ..ProptestConfig::default() })]

    /// What an optimistic entity shows survives a restart: the same entity
    /// set up again and given back its saved state and attributes shows the
    /// same. A light that was on, turned on again, shows what it remembered;
    /// one that was off saved nothing of it, and forgets, as on the oracle
    /// (`restart_lights_off`). A switch or light never told anything comes
    /// back off (`restart_registry_restored`).
    #[test]
    fn restoring_any_saved_state_never_panics(
        kind in prop::sample::select(&[Kind::Switch, Kind::Number, Kind::Select, Kind::Light][..]),
        flavour in 1..3u8,
        state in prop_oneof![Just("on".to_string()), Just("off".to_string()), Just("unknown".to_string()), "[ -~]{0,8}"],
        attributes in prop::collection::vec((prop::sample::select(&[
            "brightness", "color_mode", "color_temp_kelvin", "effect", "hs_color", "xy_color", "rgb_color",
            "rgbw_color", "rgbww_color", "friendly_name",
        ][..]), extreme_json()), 0..8),
        calls in prop::collection::vec(ordinary_call(), 0..4),
    ) {
        let mut payload = base(kind, false, flavour);
        payload.as_object_mut().unwrap().remove("state_topic");
        let config = Config::parse(kind, &payload).expect("the base payloads parse");
        let templates = Templates::default();
        let mut entity = MqttEntity::new(config);
        entity.on_message("av", "online", &templates, "k");
        let attributes: Map<String, Value> = attributes.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        entity.restore(&state, &attributes);
        let _ = shown(&entity);
        for call in calls {
            let _ = entity.command_with(&call, &templates, "k", "x.y");
            let _ = shown(&entity);
        }
    }

    #[test]
    fn a_restored_entity_shows_what_it_showed(
        kind in prop::sample::select(&[Kind::Switch, Kind::Number, Kind::Select, Kind::Light][..]),
        flavour in 1..3u8,
        calls in prop::collection::vec(ordinary_call(), 1..6),
    ) {
        let mut payload = base(kind, false, flavour);
        payload.as_object_mut().unwrap().remove("state_topic");
        let config = Config::parse(kind, &payload).expect("the base payloads parse");
        let templates = Templates::default();
        let mut before = MqttEntity::new(config.clone());
        before.on_message("av", "online", &templates, "k");
        for call in calls {
            let _ = before.command_with(&call, &templates, "k", "x.y").expect("ordinary calls work");
        }
        let mut after = MqttEntity::new(config);
        after.on_message("av", "online", &templates, "k");
        after.restore(before.state(), &before.attributes());
        let (now, mut then) = (shown(&after), shown(&before));
        if then.0.0 == "unknown" && matches!(kind, Kind::Switch | Kind::Light) {
            then.0.0 = "off".into();
        }
        prop_assert_eq!(&now.0, &then.0);
        if before.state() == "on" {
            prop_assert_eq!(now.1, then.1);
        }
    }
}

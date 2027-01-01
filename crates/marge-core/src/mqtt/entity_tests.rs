//! The entity's tests: discovery payloads read as on the oracle, and the
//! entity's behaviour across domains.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::*;
use crate::call::Call;
use crate::mqtt::sensor::parse_timestamp;
use crate::number::py_float;

fn py_round_f(x: f64) -> f64 {
    crate::color::py_round(x) as f64
}
use proptest::prelude::*;

fn binary() -> MqttEntity {
    let cfg = Config::parse(Kind::BinarySensor, &json!({
        "name": "Door", "state_topic": "door", "availability_topic": "door/avail"
    })).unwrap();
    MqttEntity::new(cfg)
}

#[test]
fn value_survives_unavailability() {
    let t = Templates::default();
    let mut e = binary();
    assert_eq!(e.state(), "unavailable");
    assert!(e.on_message("door", "ON", &t, "k"));
    assert_eq!(e.state(), "unavailable");
    assert!(e.on_message("door/avail", "online", &t, "k"));
    assert_eq!(e.state(), "on");
}

fn sensor(cfg: Value) -> MqttEntity {
    MqttEntity::new(Config::parse(Kind::Sensor, &cfg).unwrap())
}

#[test]
fn unverified_units_are_refused() {
    for (class, unit) in [("speed", "mph"), ("weight", "lb"), ("distance", "ft"), ("pressure", "inHg"),
                          ("temperature", "°R")] {
        let cfg = json!({"name": "S", "state_topic": "s", "device_class": class, "unit_of_measurement": unit});
        assert!(Config::parse(Kind::Sensor, &cfg).is_err(), "{class} {unit}");
    }
    assert!(Config::parse(Kind::Sensor, &json!({"name": "S", "state_topic": "s", "device_class": "enum"})).is_err());
    assert!(Config::parse(Kind::Sensor, &json!({"name": "S", "state_topic": "s", "device_class": "date"})).is_ok());
}

#[test]
fn bad_reading_blocks_writes_until_a_good_one() {
    let t = Templates::default();
    let mut e = sensor(json!({"name": "S", "state_topic": "s", "unit_of_measurement": "W",
                              "availability_topic": "a"}));
    assert!(e.on_message("a", "online", &t, "k"));
    assert!(e.on_message("s", "5", &t, "k"));
    assert!(!e.on_message("s", "abc", &t, "k"));
    assert!(e.on_message("a", "offline", &t, "k"), "going unavailable is still reported");
    assert!(!e.on_message("a", "online", &t, "k"), "nothing valid to report on return");
    assert!(e.on_message("s", "6", &t, "k"));
    assert_eq!(e.state(), "6");
}

#[test]
fn timestamps() {
    let ok = |s: &str| parse_timestamp(s).map(|(t, z)| (t.to_string(), z.map(|z| z.local_minus_utc())));
    assert_eq!(ok("2026-01-02T03:04:05+02:00"), Some(("2026-01-02 03:04:05".into(), Some(7200))));
    assert_eq!(ok("2026-01-02 03:04:05.123456Z"), Some(("2026-01-02 03:04:05.123456".into(), Some(0))));
    assert_eq!(ok("2026-01-02T03:04-0130"), Some(("2026-01-02 03:04:00".into(), Some(-5400))));
    assert_eq!(ok("2026-01-02T03:04:05"), Some(("2026-01-02 03:04:05".into(), None)));
    assert_eq!(ok("2026-01-02"), Some(("2026-01-02 00:00:00".into(), None)));
    for bad in ["", "abc", "2026-13-01T00:00:00Z", "2026-01-02T25:00:00Z", "2026-01-02X03:04:05Z",
                "2026-01-02T03:04:05+1", "2026-01-02T03:04:05+ab:cd", "2026-01-0"] {
        assert_eq!(parse_timestamp(bad), None, "{bad}");
    }
}

fn parse(kind: Kind, cfg: Value) -> Result<Config, String> {
    Config::parse(kind, &cfg)
}

/// Names and entity ids as the oracle gave them, case by case.
#[test]
fn names_follow_the_oracle() {
    let dev = json!({"identifiers": ["d"], "name": "Garden Station"});
    for (kind, cfg, name, object_id) in [
        (Kind::Sensor, json!({"state_topic": "s", "unique_id": "u"}), "MQTT Sensor", "mqtt_sensor"),
        (Kind::BinarySensor, json!({"state_topic": "s"}), "MQTT Binary sensor", "mqtt_binary_sensor"),
        (Kind::Switch, json!({"command_topic": "c"}), "MQTT Switch", "mqtt_switch"),
        (Kind::Light, json!({"command_topic": "c", "schema": "json", "supported_color_modes": ["onoff"]}),
         "MQTT JSON Light", "mqtt_json_light"),
        (Kind::Sensor, json!({"state_topic": "s", "device_class": "pm25"}), "PM2.5", "pm2_5"),
        (Kind::Sensor, json!({"state_topic": "s", "device_class": "enum", "options": ["a"]}), "MQTT Sensor", "mqtt_sensor"),
        (Kind::BinarySensor, json!({"state_topic": "s", "device_class": "battery_charging"}), "Charging", "charging"),
        (Kind::Switch, json!({"command_topic": "c", "device_class": "outlet"}), "MQTT Switch", "mqtt_switch"),
        (Kind::Sensor, json!({"name": "Cellar", "state_topic": "s", "device_class": "humidity"}), "Cellar", "cellar"),
        (Kind::Sensor, json!({"name": "Temperature", "state_topic": "s", "unique_id": "u", "device": dev}),
         "Garden Station Temperature", "garden_station_temperature"),
        (Kind::Sensor, json!({"state_topic": "s", "unique_id": "u", "device_class": "pressure", "unit_of_measurement": "hPa", "device": dev}),
         "Garden Station Pressure", "garden_station_pressure"),
        (Kind::Sensor, json!({"state_topic": "s", "unique_id": "u", "device": dev}),
         "Garden Station MQTT Sensor", "garden_station_mqtt_sensor"),
        (Kind::Switch, json!({"name": null, "command_topic": "c", "unique_id": "u", "device": dev}),
         "Garden Station", "garden_station"),
        (Kind::BinarySensor, json!({"name": "", "state_topic": "s", "unique_id": "u", "device": dev}),
         "Garden Station", "garden_station"),
        (Kind::Sensor, json!({"name": "Garden Station Power", "state_topic": "s", "unique_id": "u", "device": dev}),
         "Garden Station Garden Station Power", "garden_station_garden_station_power"),
        (Kind::Sensor, json!({"name": "Loose", "state_topic": "s", "device": dev}), "Loose", "loose"),
        (Kind::Sensor, json!({"name": "Wind", "state_topic": "s", "unique_id": "u", "device": dev,
                              "default_entity_id": "sensor.custom_wind"}), "Garden Station Wind", "custom_wind"),
        (Kind::Sensor, json!({"name": "Rain", "state_topic": "s", "default_entity_id": "light.custom_rain"}), "Rain", "custom_rain"),
        (Kind::Sensor, json!({"name": "Hail", "state_topic": "s", "default_entity_id": "sensor.GL-S-007ZS_1,000"}), "Hail", "gl_s_007zs_1000"),
        (Kind::Sensor, json!({"name": "Mist", "state_topic": "s", "default_entity_id": "no_domain"}), "Mist", "unnamed_device"),
        (Kind::Sensor, json!({"name": "Snow", "state_topic": "s", "default_entity_id": "sensor.---"}), "Snow", "unknown"),
        (Kind::Sensor, json!({"name": "Sleet", "state_topic": "s", "default_entity_id": "switch.a.b"}), "Sleet", "a_b"),
        (Kind::Sensor, json!({"name": "Dew", "state_topic": "s", "default_entity_id": ""}), "Dew", "dew"),
        (Kind::Sensor, json!({"name": "Fog", "state_topic": "s", "unique_id": "u", "object_id": "custom_fog"}), "Fog", "fog"),
    ] {
        let c = parse(kind, cfg.clone()).unwrap_or_else(|e| panic!("{cfg}: {e}"));
        let device = c.device.as_ref().map(|d| d.name.as_str());
        assert_eq!((c.friendly_name(device).as_str(), c.object_id(device).as_str()), (name, object_id), "{cfg}");
    }
}

/// Payloads the oracle refuses.
#[test]
fn refused_like_the_oracle() {
    for (kind, cfg) in [
        (Kind::Sensor, json!({"name": "S", "state_topic": "s", "device_class": "not_a_class"})),
        (Kind::BinarySensor, json!({"name": "S", "state_topic": "s", "device_class": "temperature"})),
        (Kind::Sensor, json!({"name": "S", "state_topic": "s", "entity_category": "config"})),
        (Kind::Sensor, json!({"name": "S", "state_topic": "s", "availability_topic": "a", "availability": [{"topic": "b"}]})),
    ] {
        assert!(parse(kind, cfg.clone()).is_err(), "{cfg}");
    }
}

/// Payloads the oracle accepts in ways Marge does not reproduce yet.
/// Each is refused, with a reason, rather than handled approximately.
#[test]
fn unimplemented_discovery_is_refused_not_guessed() {
    let dev = json!({"identifiers": ["d"], "name": "Dev"});
    for (cfg, why) in [
        (json!({"name": "S", "state_topic": "s", "expire_after": 60}), "expire_after"),
        (json!({"name": "S", "state_topic": "s", "bogus_key": 1}), "bogus_key"),
        (json!({"name": null, "state_topic": "s", "unique_id": "u"}), "no device"),
        (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"identifiers": ["d"]}}), "without a name"),
        (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"identifiers": ["a", "b"], "name": "D"}}), "several identifiers"),
        (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"ids": ["d"], "name": "D", "sa": "Kitchen"}}), "suggested_area"),
        (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": {"cns": [["mac", "x"]], "name": "D"}}), "connections"),
        (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a", "encoding": "x"}]}), "encoding"),
        (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a"}], "payload_available": "up"}), "beside"),
        (json!({"name": "S", "state_topic": "s", "json_attributes_template": "{{ value }}"}), "json_attributes_topic"),
        (json!({"name": "S", "state_topic": "s", "options": ["a"]}), "options"),
        (json!({"name": "S", "state_topic": "s", "qos": 3}), "qos"),
        (json!({"name": "S", "state_topic": "s", "qos": "1"}), "qos"),
        (json!({"name": "S", "state_topic": "s", "device_class": "enum", "options": []}), "non-empty"),
        (json!({"name": "S", "state_topic": "s", "device_class": "enum", "options": ["a", 1]}), "non-empty"),
        (json!({"name": "S", "state_topic": "s", "state_class": "sometimes"}), "state_class"),
        (json!({"name": "S", "state_topic": "s", "device_class": "energy", "unit_of_measurement": "MWh"}), "verified"),
        (json!({"name": "S", "state_topic": "s", "device_class": "power", "unit_of_measurement": "kW"}), "verified"),
        (json!({"name": "S", "state_topic": "s", "value_template": "{{ this.state }}"}), "`this`"),
        (json!({"name": "S", "state_topic": "s", "value_template": "{{ entity_id }}"}), "`entity_id`"),
        (json!({"name": "S", "state_topic": "s", "value_template": "{{ value | abs }}"}), "`abs`"),
        (json!({"name": "S", "state_topic": "s", "value_template": "{{ value "}), "value_template"),
        (json!({"name": "S", "state_topic": "s", "availability": [{"topic": "a", "value_template": "{{ now() }}"}]}), "calls"),
        (json!({"name": "S", "state_topic": "s", "stat_t": "t"}), "twice"),
        (json!({"name": "S", "state_topic": "s", "unique_id": "u", "device": dev, "icon": "nocolon"}), "icon"),
        (json!({"name": "S", "state_topic": "s", "encoding": "latin-1"}), "encoding"),
        (json!({"name": "S", "state_topic": "s", "encoding": ""}), "encoding"),
        (json!({"name": "S", "state_topic": "s", "encoding": null}), "encoding"),
        (json!({"name": "S", "state_topic": "s", "e": "utf-8", "encoding": "utf-8"}), "twice"),
        (json!({"name": "S", "state_topic": "s", "force_update": "yes"}), "force_update"),
        (json!({"name": "S", "state_topic": "s", "frc_upd": true, "force_update": true}), "twice"),
    ] {
        let err = parse(Kind::Sensor, cfg.clone()).expect_err(&cfg.to_string());
        assert!(err.contains(why), "{cfg}: {err}");
    }
    let light = json!({"name": "L", "schema": "json", "command_topic": "c", "supported_color_modes": ["brightness"]});
    for (key, value) in [("brightness_scale", json!(0)), ("brightness_scale", json!(2.5)), ("effect", json!("yes")),
                         ("device_class", json!("outlet")), ("supported_color_modes", json!(["purple"])),
                         ("supported_color_modes", json!(["xy", "xy"])), ("supported_color_modes", json!(["white"])),
                         ("supported_color_modes", json!(["onoff", "xy"])), ("min_kelvin", json!(0)),
                         ("effect_list", json!([1])), ("hs", json!(true))] {
        let mut cfg = light.clone();
        cfg[key] = value;
        assert!(parse(Kind::Light, cfg.clone()).is_err(), "{cfg}");
    }
}

/// What each domain accepts, field by field, pinned before the entity
/// model was split by domain. Each accepted field, added alone (with
/// any field it needs) to a minimal payload, parses; each field only
/// another domain accepts is refused.
#[test]
fn each_domain_accepts_exactly_its_fields() {
    const COMMON: &[&str] = &[
        "name", "unique_id", "object_id", "default_entity_id", "device", "device_class", "enabled_by_default",
        "encoding", "entity_category", "icon", "origin", "availability", "availability_mode", "availability_topic",
        "availability_template", "payload_available", "payload_not_available", "json_attributes_topic",
        "json_attributes_template", "qos", "state_topic",
    ];
    const SENSOR: &[&str] = &["value_template", "unit_of_measurement", "state_class", "options", "force_update"];
    const BINARY: &[&str] = &["value_template", "payload_on", "payload_off", "force_update"];
    const SWITCH: &[&str] = &[
        "value_template", "command_topic", "payload_on", "payload_off", "state_on", "state_off", "optimistic", "retain",
    ];
    const NUMBER: &[&str] = &[
        "value_template", "command_topic", "command_template", "optimistic", "retain", "min", "max", "step", "mode",
        "payload_reset", "unit_of_measurement",
    ];
    const SELECT: &[&str] = &["value_template", "command_topic", "command_template", "optimistic", "retain", "options"];
    const JSON_LIGHT: &[&str] = &[
        "command_topic", "schema", "supported_color_modes", "brightness", "brightness_scale", "optimistic", "retain",
        "color_temp_kelvin", "min_mireds", "max_mireds", "min_kelvin", "max_kelvin", "effect", "effect_list", "flash",
        "flash_time_short", "flash_time_long", "transition", "white_scale",
    ];
    let mut basic_light: Vec<String> = [
        "command_topic", "schema", "brightness_scale", "color_temp_kelvin", "effect_list", "max_mireds",
        "min_mireds", "max_kelvin", "min_kelvin", "on_command_type", "payload_on", "payload_off", "white_scale",
        "optimistic", "retain",
    ]
    .map(String::from)
    .to_vec();
    for p in ["brightness", "rgb", "rgbw", "rgbww", "color_mode", "color_temp", "effect", "hs", "xy"] {
        basic_light.extend([format!("{p}_state_topic"), format!("{p}_value_template")]);
        if p != "color_mode" {
            basic_light.extend([format!("{p}_command_topic"), format!("{p}_command_template")]);
        }
    }
    basic_light.extend(["state_value_template", "white_command_topic"].map(String::from));
    let basic_light: Vec<&str> = basic_light.iter().map(String::as_str).collect();

    let sample = |field: &str| -> Map<String, Value> {
        let v = match field {
            "name" => json!("N"),
            "unique_id" => json!("u"),
            "object_id" => json!("o"),
            "default_entity_id" => json!("x.chosen"),
            "device" => json!({"identifiers": ["d"], "name": "D"}),
            "enabled_by_default" | "force_update" | "brightness" | "color_temp_kelvin" | "effect" | "flash" | "transition" => json!(true),
            "encoding" => json!("utf-8"),
            "optimistic" | "retain" => json!(false),
            "entity_category" => json!("diagnostic"),
            "icon" => json!("mdi:x"),
            "origin" => json!({"name": "z"}),
            "availability" => json!([{"topic": "a", "payload_available": "1", "payload_not_available": "0",
                                      "value_template": "{{ value }}"}]),
            "availability_mode" => json!("any"),
            "qos" => json!(1),
            "unit_of_measurement" => json!("W"),
            "state_class" => json!("measurement"),
            "options" => json!(["a"]),
            "supported_color_modes" => json!(["rgb"]),
            "brightness_scale" | "white_scale" => json!(100),
            "min_mireds" => json!(153),
            "max_mireds" => json!(500),
            "min_kelvin" => json!(2000),
            "max_kelvin" => json!(6500),
            "effect_list" => json!(["a"]),
            "flash_time_short" | "flash_time_long" => json!(3),
            "on_command_type" => json!("last"),
            "min" => json!(0),
            "max" => json!(10),
            "step" => json!(0.5),
            "mode" => json!("box"),
            f if f.ends_with("_template") => json!("{{ value }}"),
            f if f.ends_with("topic") => json!(format!("t/{f}")),
            _ => json!("w"),
        };
        let mut m = Map::from_iter([(field.to_string(), v)]);
        let need = |m: &mut Map<String, Value>, k: &str, v: Value| {
            m.entry(k.to_string()).or_insert(v);
        };
        match field {
            "device" | "default_entity_id" => need(&mut m, "unique_id", json!("u")),
            "availability_template" => need(&mut m, "availability_topic", json!("a")),
            "json_attributes_template" => need(&mut m, "json_attributes_topic", json!("j")),
            "options" => need(&mut m, "device_class", json!("enum")),
            "white_command_topic" => need(&mut m, "rgb_command_topic", json!("t/rgb")),
            f if f.ends_with("_command_template") => {
                need(&mut m, &f.replace("_command_template", "_command_topic"), json!("t/c"))
            }
            f if f.ends_with("_value_template") && f != "state_value_template" => {
                need(&mut m, &f.replace("_value_template", "_state_topic"), json!("t/s"))
            }
            _ => {}
        }
        m
    };
    let kinds: [(Kind, Value, Vec<&str>); 7] = [
        (Kind::Sensor, json!({"state_topic": "s"}), [COMMON, SENSOR].concat()),
        (Kind::BinarySensor, json!({"state_topic": "s"}), [COMMON, BINARY].concat()),
        (Kind::Switch, json!({"command_topic": "c"}), [COMMON, SWITCH].concat()),
        (Kind::Light, json!({"command_topic": "c", "schema": "json"}), [COMMON, JSON_LIGHT].concat()),
        (Kind::Light, json!({"command_topic": "c"}), [COMMON, &basic_light].concat()),
        (Kind::Number, json!({"command_topic": "c"}), [COMMON, NUMBER].concat()),
        (Kind::Select, json!({"command_topic": "c", "options": ["a"]}), [COMMON, SELECT].concat()),
    ];
    let all: std::collections::BTreeSet<&str> = kinds.iter().flat_map(|(_, _, f)| f.iter().copied()).collect();
    for (kind, base, accepted) in &kinds {
        let with = |field: &str| {
            let mut p = base.as_object().unwrap().clone();
            for (k, v) in sample(field) {
                if k == "device_class" && *kind != Kind::Sensor {
                    continue;
                }
                p.insert(k, v);
            }
            if field == "device_class" {
                match kind {
                    Kind::Sensor => p.insert(field.into(), json!("humidity")),
                    Kind::BinarySensor => p.insert(field.into(), json!("door")),
                    Kind::Switch => p.insert(field.into(), json!("outlet")),
                    Kind::Number => p.insert(field.into(), json!("power")),
                    Kind::Button => p.insert(field.into(), json!("restart")),
                    Kind::Cover => p.insert(field.into(), json!("blind")),
                    // These domains have no device classes; Marge refuses the field.
                    Kind::Light | Kind::Select | Kind::Fan | Kind::Climate => return None,
                };
            }
            if field == "schema" && base.get("schema").is_none() {
                p.insert(field.into(), json!("basic"));
            } else if field == "schema" {
                p.insert(field.into(), json!("json"));
            }
            if *kind != Kind::Sensor && field == "unit_of_measurement" {
                p.remove("device_class");
            }
            Some(Value::Object(p))
        };
        for field in accepted {
            let Some(p) = with(field) else { continue };
            assert!(Config::parse(*kind, &p).is_ok(), "{kind:?} should accept {field}: {p} -> {:?}",
                    Config::parse(*kind, &p).err());
        }
        for field in all.iter().filter(|f| !accepted.contains(f)) {
            let Some(p) = with(field) else { continue };
            assert!(Config::parse(*kind, &p).is_err(), "{kind:?} should refuse {field}: {p}");
        }
    }
}

/// Readings and calls as the oracle took them in `mqtt_number_select`.
#[test]
fn numbers_and_selects_as_on_the_oracle() {
    let t = Templates::default();
    let mut n = MqttEntity::new(Config::parse(Kind::Number, &json!({
        "name": "Level", "state_topic": "n/1", "command_topic": "n/1/set", "min": -10, "max": 10, "step": 0.5,
    })).unwrap());
    for (payload, want) in [
        ("5", Some("5")), ("2.5", Some("2.5")), (" 7 ", Some("7.0")), ("-3", Some("-3.0")), ("11", None),
        ("abc", None), ("", None), ("None", Some("unknown")), ("nan", Some("nan")), ("\u{663}", Some("3")),
        ("\u{b2}", None), ("1e1", Some("10.0")), ("007", Some("7")), ("1_0", Some("10.0")), ("-10.5", None),
    ] {
        let before = n.state().to_string();
        let accepted = n.on_message("n/1", payload, &t, "k");
        assert_eq!(accepted.then(|| n.state()), want, "{payload:?} after {before}");
    }
    let set = |n: &mut MqttEntity, v: f64| {
        n.command_with(&Call::SetValue(v), &t, "k", "number.level").unwrap().unwrap()
    };
    assert_eq!(set(&mut n, 4.0).messages, vec![("n/1/set".to_string(), "4".to_string())]);
    assert_eq!(set(&mut n, 2.5).messages, vec![("n/1/set".to_string(), "2.5".to_string())]);
    assert_eq!(set(&mut n, 20.0).refused.as_deref(), Some("Value 20.0 for number.level is outside valid range -10.0 - 10.0"));

    // The message writes the range as Python's str() of a float.
    let mut odd = MqttEntity::new(Config::parse(Kind::Number, &json!({
        "name": "Odd", "command_topic": "c", "min": 0.30000000000000004, "max": 1})).unwrap());
    assert_eq!(set(&mut odd, 0.1).refused.as_deref(), Some("Value 0.1 for number.level is outside valid range 0.30000000000000004 - 1.0"));

    let reset = Config::parse(Kind::Number, &json!({"name": "R", "state_topic": "n", "command_topic": "c",
        "payload_reset": "RESET", "value_template": "{{ value_json.v }}"})).unwrap();
    let mut templates = Templates::default();
    templates.set("r", "{{ value_json.v }}").unwrap();
    let mut r = MqttEntity::new(reset);
    assert!(r.on_message("n", r#"{"v": 3}"#, &templates, "r"));
    assert_eq!(r.state(), "3");
    // The template fails on text that is not JSON; the payload passes through.
    assert!(r.on_message("n", "RESET", &templates, "r"));
    assert_eq!(r.state(), "unknown");
    assert!(!r.on_message("n", r#"{"v": "None"}"#, &templates, "r"));

    let cfg = Config::parse(Kind::Number, &json!({"unique_id": "u", "command_topic": "c", "device_class": "TEMPERATURE_DELTA"})).unwrap();
    assert_eq!((cfg.object_id(None).as_str(), cfg.fixed["device_class"].as_str()), ("temperature_delta", Some("temperature_delta")));

    let mut s = MqttEntity::new(Config::parse(Kind::Select, &json!({
        "name": "Speed", "state_topic": "s", "command_topic": "s/set", "options": ["low", "medium", "high"],
    })).unwrap());
    for (payload, want) in [("medium", Some("medium")), ("MEDIUM", None), ("NONE", Some("unknown")), ("high", Some("high")), ("  ", None)] {
        assert_eq!(s.on_message("s", payload, &t, "k").then(|| s.state()), want, "{payload:?}");
    }
    let mut m = MqttEntity::new(Config::parse(Kind::Select, &json!({
        "name": "Mode", "command_topic": "m/set", "options": ["a", "b", "c"],
    })).unwrap());
    let (next, previous) = (Call::SelectNext { cycle: true }, Call::SelectPrevious { cycle: true });
    for (call, want) in [
        (&next, "a"), (&next, "b"), (&Call::SelectLast, "c"), (&next, "a"),
        (&Call::SelectPrevious { cycle: false }, "a"), (&Call::SelectFirst, "a"), (&previous, "c"),
    ] {
        let cmd = m.command_with(call, &t, "k", "select.mode").unwrap().unwrap();
        assert_eq!((cmd.messages[0].1.as_str(), m.state()), (want, want), "{call:?}");
    }
    let mut fresh = MqttEntity::new(Config::parse(Kind::Select, &json!({
        "name": "Mode", "command_topic": "m/set", "options": ["a", "b", "c"]})).unwrap());
    let cmd = fresh.command_with(&previous, &t, "k", "select.mode").unwrap().unwrap();
    assert_eq!(cmd.messages[0].1, "c", "previous with no option is the last");
    let cmd = s.command_with(&Call::SelectOption("bogus".into()), &t, "k", "select.speed").unwrap().unwrap();
    assert_eq!(cmd.refused.as_deref(), Some("Option bogus is not valid for entity select.speed, valid options are: low, medium, high"));
    // An option the select no longer offers shows as unknown.
    let narrower = Config::parse(Kind::Select, &json!({"name": "Speed", "state_topic": "s", "command_topic": "s/set", "options": ["low"]})).unwrap();
    s.reconfigure(narrower);
    assert_eq!(s.state(), "unknown");
}

/// Zigbee2MQTT's own discovery payloads for real device definitions:
/// how many of those for implemented domains Marge accepts, and why it
/// refuses the rest. The count may only go up.
#[test]
#[allow(clippy::disallowed_macros)] // the test reports the count it guards
fn zigbee2mqtt_corpus() {
    let corpus: Value = serde_json::from_str(include_str!("../../tests/data/z2m_discovery.json")).unwrap();
    let (mut accepted, mut total) = (0, 0);
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    for item in corpus["discovery"].as_array().unwrap() {
        let topic = item["topic"].as_str().unwrap();
        let Some(kind) = Kind::from_component(topic.split('/').nth(1).unwrap()) else { continue };
        total += 1;
        match Config::parse(kind, &item["payload"]) {
            Ok(_) => accepted += 1,
            Err(e) => *reasons.entry(e.split(':').next().unwrap().to_string()).or_default() += 1,
        }
    }
    let mut by_count: Vec<_> = reasons.into_iter().collect();
    by_count.sort_by_key(|r| std::cmp::Reverse(r.1));
    eprintln!("zigbee2mqtt corpus: {accepted} of {total} accepted");
    for (why, n) in &by_count {
        eprintln!("  {n:4}  {why}");
    }
    assert!(accepted >= Z2M_ACCEPTED, "{accepted} accepted; at least {Z2M_ACCEPTED} were before");
}

/// Zigbee2MQTT payloads accepted when the corpus was last measured.
const Z2M_ACCEPTED: usize = 521;

/// Mireds win over kelvin when both are given; the kelvin fields are
/// still accepted, as they were before the fields were read one by one.
#[test]
fn mireds_and_kelvin_together() {
    let range = json!({"min_mireds": 200, "max_mireds": 400, "min_kelvin": 1000, "max_kelvin": 9000});
    for (schema, extra) in [("json", json!({"supported_color_modes": ["color_temp"]})),
                            ("basic", json!({"color_temp_command_topic": "t"}))] {
        let mut cfg = json!({"command_topic": "c", "schema": schema});
        cfg.as_object_mut().unwrap().extend(range.as_object().unwrap().clone());
        cfg.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let c = parse(Kind::Light, cfg).unwrap();
        let Domain::Light(l) = &c.domain else { panic!("not a light") };
        let light = &l.config;
        assert_eq!((light.min_kelvin, light.max_kelvin), (2500, 5000), "{schema}");
    }
}

#[test]
fn abbreviations_and_base_topic() {
    let c = parse(Kind::Switch, json!({
        "~": "base/plug", "name": "P", "uniq_id": "u", "stat_t": "~", "cmd_t": "~/set", "json_attr_t": "attrs/~",
        "pl_on": 1, "pl_off": false, "stat_on": "yes", "ret": true, "opt": true, "avty_mode": "all",
        "avty": [{"t": "~/availability", "pl_avail": "up"}, {"t": "bridge", "val_tpl": "{{ value_json.state }}"}],
        "dev": {"ids": "d", "name": "Dev", "mf": "Acme", "mdl": "T", "sw": "1"},
        "o": {"name": "x"}, "ent_cat": "config", "en": false, "ic": "mdi:plug", "def_ent_id": "switch.p",
    })).unwrap();
    assert_eq!(c.topics()[0], "base/plug");
    assert_eq!(c.json_attributes_topic.as_deref(), Some("attrs/base/plug"));
    let Domain::Switch(sw) = &c.domain else { panic!("not a switch") };
    assert_eq!(sw.commands.topic, "base/plug/set");
    assert_eq!((sw.payload_on.as_str(), sw.payload_off.as_str(), sw.state.on.as_str(), sw.state.off.as_str()),
               ("1", "False", "yes", "False"));
    assert!(sw.commands.retain && sw.commands.optimistic && !c.enabled_by_default);
    assert_eq!(c.availability_mode, AvailabilityMode::All);
    assert_eq!(c.availability, vec![
        AvailabilityTopic { topic: "base/plug/availability".into(), available: "up".into(),
                            not_available: "offline".into(), template: None },
        AvailabilityTopic { topic: "bridge".into(), available: "online".into(), not_available: "offline".into(),
                            template: Some("{{ value_json.state }}".into()) },
    ]);
    assert_eq!(c.device, Some(Device { id: "d".into(), name: "Dev".into() }));
    assert_eq!(c.topics(), ["base/plug", "base/plug/availability", "bridge", "attrs/base/plug"]);
    assert_eq!(c.templates().len(), 1);
    assert_eq!(c.fixed["icon"], json!("mdi:plug"));
}

/// The brightness sent to the device and shown for it, on two scales, at
/// the values where rounding decides. Every row is from the oracle,
/// which was swept over every value of both scales.
#[test]
fn brightness_scale_rounding() {
    let light = |scale: u32| MqttEntity::new(parse(Kind::Light, json!({
        "name": "L", "schema": "json", "command_topic": "l/set", "state_topic": "l", "brightness_scale": scale,
        "supported_color_modes": ["brightness"]})).unwrap());
    let t = Templates::default();
    for (scale, device, shown) in [(254, 254.0, 255), (254, 253.0, 254), (254, 127.0, 128), (254, 1.0, 1),
                                   (254, 300.0, 255), (254, 2.5, 3), (254, 0.4, 1), (254, -1.0, 1),
                                   (100, 1.0, 3), (100, 10.0, 26), (100, 30.0, 76), (100, 50.0, 128),
                                   (100, 70.0, 178), (100, 90.0, 230), (100, 97.0, 247), (100, 0.6, 2)] {
        let mut e = light(scale);
        e.on_message("l", &json!({"state": "ON", "brightness": device}).to_string(), &t, "k");
        assert_eq!(e.attributes()["brightness"], json!(shown), "scale {scale}, device {device}");
    }
    for (scale, asked, sent) in [(254, 255, Some(254)), (254, 254, Some(253)), (254, 128, Some(127)), (254, 1, Some(1)),
                                 (254, 0, None), (100, 1, Some(1)), (100, 3, Some(1)), (100, 4, Some(2)),
                                 (100, 128, Some(50)), (100, 253, Some(99)), (100, 254, Some(100)), (100, 0, None)] {
        let mut e = light(scale);
        let mut data = Map::new();
        data.insert("brightness".into(), json!(asked));
        let params = crate::light::parse_turn_on(&data).unwrap();
        let msg: Value = serde_json::from_str(&e.command(&Call::TurnOn(params)).unwrap().unwrap().messages[0].1).unwrap();
        match sent {
            Some(b) => assert_eq!(msg, json!({"state": "ON", "brightness": b}), "scale {scale}, asked {asked}"),
            None => assert_eq!(msg, json!({"state": "OFF"}), "scale {scale}, asked {asked}"),
        }
    }
    let mut e = light(254);
    e.on_message("l", r#"{"state": "ON", "brightness": 10}"#, &t, "k");
    e.on_message("l", r#"{"state": "ON", "brightness": 0}"#, &t, "k");
    assert_eq!(e.attributes()["brightness"], json!(10), "zero is ignored, not shown");
}

#[test]
fn empty_and_none_readings() {
    let t = Templates::default();
    let mut text = sensor(json!({"name": "S", "state_topic": "s"}));
    assert!(text.on_message("s", "", &t, "k"));
    assert_eq!(text.state(), "");
    assert!(text.on_message("s", "None", &t, "k"));
    assert_eq!(text.state(), "unknown");
    assert!(text.on_message("s", "none", &t, "k"));
    assert_eq!(text.state(), "none");
    let mut number = sensor(json!({"name": "S", "state_topic": "s", "unit_of_measurement": "W"}));
    assert!(number.on_message("s", "5", &t, "k"));
    assert!(!number.on_message("s", "", &t, "k"), "an empty reading is no reading");
    assert!(number.writable() && number.state() == "5");
    assert!(number.on_message("s", "None", &t, "k"));
    assert_eq!(number.state(), "unknown");
}

#[test]
fn python_rounding() {
    for (x, want) in [(127.5, 128.0), (2.5, 2.0), (3.5, 4.0), (0.5, 0.0), (1.4, 1.0), (1.6, 2.0)] {
        assert_eq!(py_round_f(x), want, "{x}");
    }
}

#[test]
fn unimplemented_lights_are_rejected_not_guessed() {
    let basic = json!({"name": "L", "command_topic": "l/set"});
    assert!(Config::parse(Kind::Light, &basic).is_ok());
    for cfg in [
        json!({"name": "L", "schema": "template", "command_topic": "l/set"}),
        // A JSON-schema key on a basic light: the oracle drops it silently.
        json!({"name": "L", "command_topic": "l/set", "brightness": true}),
        json!({"name": "L", "command_topic": "l/set", "brightness_command_topic": "b",
               "brightness_command_template": "{{ this.state }}"}),
        json!({"name": "L", "command_topic": "l/set", "state_topic": "s",
               "state_value_template": "{{ 'ON' if entity_id else 'OFF' }}"}),
        json!({"name": "L", "command_topic": "l/+"}),
        json!({"name": "L", "command_topic": "l/set", "on_command_type": "sometimes"}),
        json!({"name": "L", "command_topic": "l/set", "white_command_topic": "w"}),
    ] {
        assert!(Config::parse(Kind::Light, &cfg).is_err(), "{cfg}");
    }
}

fn basic_light(cfg: Value) -> (MqttEntity, Templates) {
    let config = Config::parse(Kind::Light, &cfg).unwrap();
    let mut t = Templates::default();
    for (suffix, source) in config.templates() {
        t.set(&format!("k{suffix}"), source).unwrap();
    }
    (MqttEntity::new(config), t)
}

/// Each case was seen on the oracle (the mqtt_light_basic scenario).
#[test]
fn basic_lights_read_their_topics_as_the_oracle_does() {
    let (mut e, t) = basic_light(json!({"name": "D", "command_topic": "d/set", "state_topic": "d",
        "brightness_state_topic": "d/b", "brightness_command_topic": "d/b/set", "brightness_scale": 100,
        "payload_on": "1", "payload_off": "0"}));
    assert!(e.on_message("d", "1", &t, "k"));
    for (payload, shown, changed) in [("50", 128, true), ("0", 128, false), ("", 128, false), ("150", 255, true),
                                      ("12.5", 32, true), ("abc", 32, false)] {
        assert_eq!(e.on_message("d/b", payload, &t, "k"), changed, "{payload}");
        assert_eq!(e.attributes()["brightness"], json!(shown), "{payload}");
    }
    assert!(!e.on_message("d", "ON", &t, "k"), "only the configured payloads count");
    assert!(e.on_message("d", "None", &t, "k"));
    assert_eq!(e.state(), "unknown");

    // Without a brightness topic, a colour carries the brightness.
    let (mut e, t) = basic_light(json!({"name": "R", "command_topic": "r/set", "state_topic": "r",
        "rgb_state_topic": "r/rgb", "rgb_command_topic": "r/rgb/set"}));
    e.on_message("r", "ON", &t, "k");
    assert!(e.on_message("r/rgb", "100,50,0", &t, "k"));
    assert_eq!(e.attributes()["brightness"], json!(100));
    assert_eq!(e.attributes()["rgb_color"], json!([255, 128, 0]));
    let cmd = e.command(&Call::TurnOn(crate::light::parse_turn_on(&json!({"brightness": 128}).as_object().unwrap().clone()).unwrap()))
        .unwrap().unwrap();
    assert_eq!(cmd.messages, vec![("r/rgb/set".into(), "128,64,0".into()), ("r/set".into(), "ON".into())]);

    // A handler that fails keeps what it changed but writes nothing: a
    // zero-mired reading has already switched the mode to colour
    // temperature, which the next write shows.
    let (mut e, t) = basic_light(json!({"name": "M", "command_topic": "m/set", "state_topic": "m",
        "hs_state_topic": "m/hs", "hs_command_topic": "m/hs/set", "color_temp_state_topic": "m/ct",
        "color_temp_command_topic": "m/ct/set"}));
    e.on_message("m", "ON", &t, "k");
    e.on_message("m/hs", "30,50", &t, "k");
    assert!(!e.on_message("m/ct", "0", &t, "k"));
    assert_eq!(e.attributes()["color_mode"], json!("color_temp"));
}

/// A basic light takes on brightness as that message goes out, and on or
/// off once all are out, as the oracle's does: a call that lands between
/// another's messages keeps the brightness it set when the first finishes.
#[test]
fn a_call_between_anothers_messages_keeps_its_brightness() {
    let (mut e, t) = basic_light(json!({"name": "B", "command_topic": "b/set", "brightness_command_topic": "b/bri"}));
    let on = |b: u8| Call::TurnOn(crate::light::parse_turn_on(&json!({"brightness": b}).as_object().unwrap().clone()).unwrap());
    let (cmd, a) = e.command_held(&on(100), &t, "k", "light.b").unwrap().unwrap();
    assert_eq!(cmd.messages.len(), 2);
    let mut a = a.expect("an optimistic light assumes");
    assert_eq!(e.state(), "unknown", "nothing is taken on before a message is out");
    e.assume_sent(&mut a);
    let (_, b) = e.command_held(&on(200), &t, "k", "light.b").unwrap().unwrap();
    let mut b = b.unwrap();
    e.assume_sent(&mut b);
    e.assume(b);
    e.assume(a);
    assert_eq!((e.state(), &e.attributes()["brightness"]), ("on", &json!(200)));
}

/// A command template that fails stops the call where it fails: what
/// went before is sent, the state is not written, and the call fails.
/// The oracle does the same (seen with `{{ value / 0 }}`, which MiniJinja
/// does not fail on; an unknown function fails on both).
#[test]
fn a_failing_command_template_fails_the_call_part_way() {
    let (mut e, t) = basic_light(json!({"name": "B", "command_topic": "b/set", "on_command_type": "first",
        "brightness_command_topic": "b/bri", "brightness_command_template": "{{ value.no.such.attribute }}"}));
    let p = crate::light::parse_turn_on(&json!({"brightness": 10}).as_object().unwrap().clone()).unwrap();
    let cmd = e.command_with(&Call::TurnOn(p.clone()), &t, "k", "light.b").unwrap().unwrap();
    assert_eq!(cmd.messages, vec![("b/set".into(), "ON".into())]);
    assert!(cmd.error.is_some());
    assert!(!cmd.write_state);
    let p = crate::light::parse_turn_on(&Map::new()).unwrap();
    let cmd = e.command_with(&Call::TurnOn(p.clone()), &t, "k", "light.b").unwrap().unwrap();
    assert!(cmd.error.is_none() && cmd.write_state);
}

/// Everything on one topic, read through templates, as Tasmota sends it.
#[test]
fn one_topic_feeds_every_attribute_that_listens_on_it() {
    let (mut e, t) = basic_light(json!({"name": "T", "command_topic": "c", "state_topic": "s",
        "state_value_template": "{{ value_json.POWER }}", "brightness_state_topic": "s",
        "brightness_value_template": "{{ value_json.Dimmer }}", "brightness_command_topic": "c/d",
        "brightness_scale": 100, "rgb_state_topic": "s", "rgb_value_template": "{{ value_json.Color | join(',') }}",
        "rgb_command_topic": "c/rgb", "rgb_command_template": "{{ red }} {{ green }} {{ blue }} {{ entity_id }}",
        "on_command_type": "brightness"}));
    assert!(e.on_message("s", r#"{"POWER": "ON", "Dimmer": 40, "Color": [255, 128, 0]}"#, &t, "k"));
    assert_eq!(e.attributes()["brightness"], json!(102));
    assert_eq!(e.attributes()["rgb_color"], json!([255, 128, 0]));
    assert!(!e.on_message("s", r#"{"POWER": "ON", "Dimmer": 40, "Color": [255, 128, 0]}"#, &t, "k"));
    assert!(!e.on_message("s", "offline", &t, "k"));
    let p = crate::light::parse_turn_on(&json!({"rgb_color": [10, 20, 30]}).as_object().unwrap().clone()).unwrap();
    let cmd = e.command_with(&Call::TurnOn(p.clone()), &t, "k", "light.t").unwrap().unwrap();
    assert_eq!(cmd.messages, vec![("c/rgb".into(), "10 20 30 light.t".into()), ("c/d".into(), "40".into())]);
}

proptest! {
    /// Whatever a basic light's topics carry, in whatever order, it never
    /// panics, is on, off or unknown, and a state it accepts is one the
    /// oracle could show.
    #[test]
    fn basic_lights_take_any_message(msgs in proptest::collection::vec(
        (proptest::sample::select(vec!["s", "b", "rgb", "rgbw", "hs", "xy", "ct", "fx", "mode"]),
         "ON|OFF|None|[0-9]{1,3}(,[0-9]{1,3}){0,5}|-?[0-9]{1,3}\\.[0-9]|hs|xy|rgb|onoff|brightness|unknown|white|off|nan|inf|"),
        1..40)) {
        let (mut e, t) = basic_light(json!({"name": "L", "command_topic": "c", "state_topic": "s",
            "brightness_state_topic": "b", "brightness_command_topic": "bc", "rgb_state_topic": "rgb",
            "rgb_command_topic": "rgbc", "rgbw_state_topic": "rgbw", "rgbw_command_topic": "rgbwc",
            "hs_state_topic": "hs", "hs_command_topic": "hsc", "xy_state_topic": "xy", "xy_command_topic": "xyc",
            "color_temp_state_topic": "ct", "color_temp_command_topic": "ctc", "effect_state_topic": "fx",
            "effect_command_topic": "fxc", "effect_list": ["a"], "color_mode_state_topic": "mode"}));
        for (topic, payload) in msgs {
            let accepted = e.on_message(topic, &payload, &t, "k");
            prop_assert!(["on", "off", "unknown"].contains(&e.state()));
            if accepted {
                prop_assert!(e.writable());
                let a = e.attributes();
                if let Some(b) = a.get("brightness").and_then(Value::as_i64) {
                    prop_assert!(b <= 255, "{}", b);
                }
            }
        }
    }

    /// Whatever is asked of a basic light, messages go only to its own
    /// command topics, and the on payload goes first, last or not at all
    /// as its on_command_type says.
    #[test]
    fn basic_commands_go_where_configured(on_type in proptest::sample::select(vec!["first", "last", "brightness"]),
                                          calls in proptest::collection::vec((
                                              proptest::sample::select(vec!["turn_on", "turn_off", "toggle"]),
                                              proptest::sample::select(vec![
                                                  json!({}), json!({"brightness": 10}), json!({"hs_color": [1, 2]}),
                                                  json!({"rgb_color": [1, 2, 3]}), json!({"color_temp_kelvin": 3000}),
                                                  json!({"effect": "a"}), json!({"white": 100}), json!({"xy_color": [0.1, 0.2]}),
                                                  json!({"brightness": 0})])), 1..20)) {
        let (mut e, t) = basic_light(json!({"name": "L", "command_topic": "c", "on_command_type": on_type,
            "brightness_command_topic": "bc", "rgb_command_topic": "rgbc", "hs_command_topic": "hsc",
            "color_temp_command_topic": "ctc", "effect_command_topic": "fxc", "effect_list": ["a"],
            "white_command_topic": "wc", "xy_command_topic": "xyc"}));
        for (service, data) in calls {
            let p = crate::light::parse_turn_on(data.as_object().unwrap()).unwrap();
            let was_on = e.state() == "on";
            let Ok(Some(cmd)) = e.command_with(&Call::named(service, p), &t, "k", "light.l") else { continue };
            prop_assert!(cmd.error.is_none());
            for (topic, _) in &cmd.messages {
                prop_assert!(["c", "bc", "rgbc", "hsc", "ctc", "fxc", "wc", "xyc"].contains(&topic.as_str()), "{}", topic);
            }
            let on = cmd.messages.iter().position(|m| m == &("c".to_string(), "ON".to_string()));
            let off = service == "turn_off" || (service == "toggle" && was_on) || data == json!({"brightness": 0});
            if off {
                prop_assert_eq!(&cmd.messages, &vec![("c".to_string(), "OFF".to_string())]);
            } else {
                match on_type {
                    "first" => prop_assert_eq!(on, Some(0)),
                    "last" => prop_assert_eq!(on, Some(cmd.messages.len() - 1)),
                    _ => prop_assert_eq!(on, None),
                }
            }
            prop_assert_eq!(e.state(), if off { "off" } else { "on" }, "optimistic, so it follows the call");
        }
    }

    /// Whatever arrives, a binary sensor is only ever in one of four
    /// states, rejected messages change nothing, and it is `unavailable`
    /// exactly when the last availability message said offline.
    #[test]
    fn binary_sensor_state_space(msgs in proptest::collection::vec(
        (any::<bool>(), prop_oneof!["ON", "OFF", "online", "offline", "\\PC{0,6}"]), 0..40)) {
        let t = Templates::default();
        let mut e = binary();
        let mut online = false;
        for (to_state, payload) in msgs {
            let before = e.state().to_string();
            let topic = if to_state { "door" } else { "door/avail" };
            let accepted = e.on_message(topic, &payload, &t, "k");
            if !to_state && payload == "online" { online = true; }
            if !to_state && payload == "offline" { online = false; }
            prop_assert!(["on", "off", "unknown", "unavailable"].contains(&e.state()));
            prop_assert_eq!(e.state() == "unavailable", !online);
            if !accepted { prop_assert_eq!(e.state(), before); }
        }
    }

    /// The timestamp parser never panics, and anything it accepts with
    /// an offset is a real instant.
    #[test]
    fn timestamp_parser_is_total(text in "[0-9T:Z+. -]{0,30}|\\PC{0,20}") {
        if let Some((local, Some(offset))) = parse_timestamp(&text) {
            prop_assert!(local.and_local_timezone(offset).single().is_some());
        }
    }

    /// A numeric sensor's state is always a number the parser accepts,
    /// whatever text the device sends; without conversion it is the
    /// device's own text, unchanged.
    #[test]
    fn numeric_sensor_only_shows_numbers(convert in any::<bool>(),
                                         readings in proptest::collection::vec(
                                             prop_oneof!["-?[0-9]{1,4}(\\.[0-9]{0,3})?", "\\PC{0,5}", "[0-9e._+-]{0,6}"], 0..30)) {
        let t = Templates::default();
        let unit = if convert { "°F" } else { "°C" };
        let mut e = sensor(json!({"name": "S", "state_topic": "s", "device_class": "temperature",
                                  "unit_of_measurement": unit}));
        for r in readings {
            let before = e.state().to_string();
            let accepted = e.on_message("s", &r, &t, "k");
            if accepted {
                prop_assert!(py_float(e.state()).is_some_and(f64::is_finite), "{:?} -> {:?}", r, e.state());
                if !convert { prop_assert_eq!(e.state(), r.as_str()); }
            } else {
                prop_assert_eq!(e.state(), before);
            }
        }
    }

    /// A light that reports its own state never changes state because of
    /// a command; an optimistic one always ends where the command says.
    /// Either way the command sent to the device is valid JSON with the
    /// requested state, asking for zero brightness means off, and the
    /// brightness sent stays within the device's scale and above zero.
    #[test]
    fn light_commands(optimistic in any::<bool>(), scale in 1..1000u32,
                      calls in proptest::collection::vec(
                          (prop_oneof!["turn_on", "turn_off", "toggle"], proptest::option::of(0.0..=100.0f64)),
                          1..30)) {
        let mut cfg = json!({"name": "L", "schema": "json", "command_topic": "l/set", "brightness_scale": scale,
                             "supported_color_modes": ["brightness"]});
        if !optimistic {
            cfg["state_topic"] = json!("l");
        }
        let mut e = MqttEntity::new(Config::parse(Kind::Light, &cfg).unwrap());
        for (service, pct) in calls {
            let before = e.state().to_string();
            let was_on = before == "on";
            let mut data = Map::new();
            if let Some(p) = pct { data.insert("brightness_pct".into(), json!(p)); }
            let params = crate::light::parse_turn_on(&data).unwrap();
            let cmd = e.command(&Call::named(&service, params)).unwrap().unwrap();
            let msg: Value = serde_json::from_str(&cmd.messages[0].1).unwrap();
            let zero = pct.is_some_and(|p| py_round_f(255.0 * p / 100.0) == 0.0);
            // Toggle is turn_off when on and turn_on when off, zero rule included.
            let want_on = match service.as_str() { "turn_on" => !zero, "turn_off" => false, _ => !was_on && !zero };
            prop_assert_eq!(&msg["state"], &json!(if want_on { "ON" } else { "OFF" }));
            let sends_brightness = want_on && pct.is_some();
            match msg.get("brightness") {
                Some(b) => prop_assert!(sends_brightness && b.as_u64().is_some_and(|b| (1..=scale as u64).contains(&b)), "{}", b),
                None => prop_assert!(!sends_brightness),
            }
            prop_assert_eq!(cmd.write_state, optimistic);
            if optimistic {
                prop_assert_eq!(e.state(), if want_on { "on" } else { "off" });
            } else {
                prop_assert_eq!(e.state(), before);
            }
        }
    }

    /// Whatever brightness a device reports, on whatever scale, the
    /// light shows nothing or a whole number from 1 to 255; full scale
    /// is 255; and a brighter report never shows as dimmer.
    #[test]
    fn reported_brightness_stays_in_range(scale in 1..1000u32, a in -10.0..2000.0f64, b in -10.0..2000.0f64) {
        let shown = |x: f64| {
            let mut e = MqttEntity::new(Config::parse(Kind::Light, &json!({
                "name": "L", "schema": "json", "command_topic": "l/set", "state_topic": "l",
                "brightness_scale": scale, "supported_color_modes": ["brightness"]})).unwrap());
            e.on_message("l", &json!({"state": "ON", "brightness": x}).to_string(), &Templates::default(), "k");
            e.attributes()["brightness"].as_u64()
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        for x in [lo, hi] {
            prop_assert!(shown(x).is_none_or(|v| (1..=255).contains(&v)));
            prop_assert_eq!(shown(x).is_none(), x == 0.0);
        }
        prop_assert_eq!(shown(scale as f64), Some(255));
        if lo > 0.0 { prop_assert!(shown(lo) <= shown(hi)); }
    }

    /// Availability follows the rule for its mode, whatever order the
    /// topics speak in and whatever else they say.
    #[test]
    fn availability_modes(mode in prop_oneof!["all", "any", "latest"],
                          msgs in proptest::collection::vec((0..3usize, prop_oneof!["online", "offline", "\\PC{0,4}"]), 0..40)) {
        let t = Templates::default();
        let mut e = MqttEntity::new(Config::parse(Kind::Sensor, &json!({
            "name": "S", "state_topic": "s", "availability_mode": mode,
            "availability": [{"topic": "a/0"}, {"topic": "a/1"}, {"topic": "a/2"}]})).unwrap());
        let mut said = [false; 3];
        let mut last = false;
        prop_assert!(!e.available());
        for (i, payload) in msgs {
            let before = e.available();
            let accepted = e.on_message(&format!("a/{i}"), &payload, &t, "k");
            match payload.as_str() {
                "online" => { said[i] = true; last = true; }
                "offline" => { said[i] = false; last = false; }
                _ => prop_assert!(!accepted),
            }
            let want = match mode.as_str() {
                "all" => said.iter().all(|s| *s),
                "any" => said.iter().any(|s| *s),
                _ => last,
            };
            prop_assert_eq!(e.available(), want);
            if !accepted { prop_assert_eq!(e.available(), before); }
            prop_assert_eq!(e.state() == "unavailable", !want);
        }
    }

    /// A device cannot use its JSON attributes to change what the
    /// configuration fixes, and what it sends disappears while it is
    /// unavailable and returns with it.
    #[test]
    fn device_attributes_never_override_fixed_ones(
        sent in proptest::collection::btree_map(
            prop_oneof![proptest::sample::select(RESERVED_ATTRIBUTES).prop_map(str::to_string),
                        proptest::sample::select(Kind::Sensor.meta().reserved).prop_map(str::to_string),
                        "[a-z_]{1,12}"],
            prop_oneof![Just(json!("X")), Just(json!(1)), Just(json!(null)), Just(json!([1, {"a": 2}]))], 0..12)) {
        let t = Templates::default();
        let mut e = sensor(json!({"name": "S", "state_topic": "s", "device_class": "temperature", "icon": "mdi:x",
                                  "unit_of_measurement": "°C", "state_class": "measurement",
                                  "availability_topic": "a", "json_attributes_topic": "j"}));
        e.on_message("a", "online", &t, "k");
        let bare = e.attributes();
        e.on_message("j", &serde_json::to_string(&sent).unwrap(), &t, "k");
        let with = e.attributes();
        for (k, v) in &bare { prop_assert_eq!(with.get(k), Some(v), "{}", k); }
        for (k, v) in &sent {
            if !bare.contains_key(k) && !RESERVED_ATTRIBUTES.contains(&k.as_str()) && k != "last_reset" {
                prop_assert_eq!(with.get(k), Some(v), "{}", k);
            }
        }
        prop_assert!(with.keys().all(|k| bare.contains_key(k) || sent.contains_key(k)));
        e.on_message("a", "offline", &t, "k");
        prop_assert_eq!(e.attributes(), bare);
        e.on_message("a", "online", &t, "k");
        prop_assert_eq!(e.attributes(), with);
    }

    /// No discovery payload, however malformed, makes the parser panic;
    /// and one it accepts always yields a usable entity id and name.
    #[test]
    fn parser_is_total(kind in proptest::sample::select(vec![Kind::Sensor, Kind::BinarySensor, Kind::Switch, Kind::Light]),
                       fields in proptest::collection::btree_map(
                           proptest::sample::select(vec!["name", "uniq_id", "unique_id", "stat_t", "state_topic", "cmd_t",
                               "dev", "device", "dev_cla", "avty", "avty_t", "availability_mode", "~", "schema", "sup_clrm",
                               "brightness", "bri_scl", "en", "ic", "def_ent_id", "ops", "json_attr_t", "json_attr_tpl",
                               "pl_on", "ent_cat", "unit_of_meas", "bogus"]),
                           prop_oneof![Just(json!(null)), Just(json!(true)), Just(json!(0)), Just(json!(2.5)), Just(json!("")),
                               Just(json!("x")), Just(json!("~/t")), Just(json!("json")), Just(json!("temperature")),
                               Just(json!("sensor.x_1")), Just(json!("Kitchen Lamp")), Just(json!("Küche")), Just(json!("mdi:x")),
                               Just(json!(["brightness"])), Just(json!([{"t": "~/a"}])), Just(json!([1])), Just(json!({})),
                               Just(json!({"ids": ["d"], "name": "Dev"})), Just(json!({"ids": "d"}))], 0..10)) {
        let payload = Value::Object(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
        if let Ok(config) = Config::parse(kind, &payload) {
            let device = config.device.as_ref().map(|d| d.name.as_str());
            prop_assert!(!config.friendly_name(device).is_empty());
            let entity_id = format!("{}.{}", kind.domain(), config.object_id(device));
            prop_assert!(crate::valid_entity_id(&entity_id), "{}", entity_id);
            prop_assert!(config.device.is_none() || config.unique_id.is_some());
        }
    }
}

#[test]
fn discovery_fingerprint_normalises_abbreviations_and_key_order() {
    let full = normalise_discovery(&json!({
        "name": "Forced",
        "unique_id": "u1",
        "state_topic": "a/b/state",
        "availability_topic": "a/b/avail",
        "force_update": true,
        "encoding": "utf-8",
    }))
    .unwrap();
    let abbrev = normalise_discovery(&json!({
        "e": "utf-8",
        "frc_upd": true,
        "avty_t": "~/avail",
        "stat_t": "~/state",
        "uniq_id": "u1",
        "name": "Forced",
        "~": "a/b",
    }))
    .unwrap();
    let changed = normalise_discovery(&json!({
        "name": "Forced",
        "unique_id": "u1",
        "state_topic": "a/b/state",
        "availability_topic": "a/b/avail",
        "force_update": false,
        "encoding": "utf-8",
    }))
    .unwrap();
    assert_eq!(discovery_fingerprint(&full), discovery_fingerprint(&abbrev));
    assert_ne!(discovery_fingerprint(&full), discovery_fingerprint(&changed));
}

#[test]
fn registry_metadata_differs_tracks_only_ha_registry_fields() {
    let base = MqttEntity::new(
        parse(
            Kind::Sensor,
            json!({"name": "S", "unique_id": "u1", "state_topic": "s", "icon": "mdi:a", "unit_of_measurement": "W", "force_update": true}),
        )
        .unwrap(),
    );
    let icon_unit_changed = parse(
        Kind::Sensor,
        json!({"name": "S", "unique_id": "u1", "state_topic": "s", "icon": "mdi:b", "unit_of_measurement": "kW", "force_update": true}),
    )
    .unwrap();
    let renamed = parse(
        Kind::Sensor,
        json!({"name": "S2", "unique_id": "u1", "state_topic": "s", "icon": "mdi:a", "unit_of_measurement": "W", "force_update": true}),
    )
    .unwrap();
    let cap_changed = parse(
        Kind::Sensor,
        json!({"name": "S", "unique_id": "u1", "state_topic": "s", "state_class": "measurement", "force_update": true}),
    )
    .unwrap();
    assert!(!base.registry_metadata_differs(&icon_unit_changed));
    assert!(base.registry_metadata_differs(&renamed));
    assert!(base.registry_metadata_differs(&cap_changed));
}


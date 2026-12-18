"""Write oracle/scenarios/mqtt_number_select.yaml."""
import json, sys
corpus, out = sys.argv[1], sys.argv[2]
d = json.load(open(corpus))
want = {"homeassistant/number/0x0017880104e44559/local_temperature_calibration/config",
        "homeassistant/select/0x000b57fffec6a5b2/effect/config",
        "homeassistant/select/0x000b57fffec6a5b2/power_on_behavior/config"}
corpus_steps, seen = [], set()
for i in d["discovery"]:
    if i["topic"] in want and i["topic"] not in seen:
        seen.add(i["topic"])
        corpus_steps.append({"id": "discover_corpus_" + i["topic"].split("/")[3], "mqtt": {"topic": i["topic"], "payload": i["payload"], "retain": True}})

def disc(comp, oid, **p):
    return {"id": f"discover_{oid}", "mqtt": {"topic": f"homeassistant/{comp}/{oid}/config", "payload": p}}
def msg(sid, topic, payload):
    return {"id": sid, "mqtt": {"topic": topic, "payload": payload}}
def call(sid, domain, service, **data):
    return {"id": sid, "rest": {"method": "POST", "path": f"/api/services/{domain}/{service}", "body": data}}

steps = [
    {"id": "bridge_online", "mqtt": {"topic": "zigbee2mqtt/bridge/state", "payload": {"state": "online"}, "retain": True}},
    *corpus_steps,
    disc("number", "n1", name="Level", unique_id="n1", state_topic="n/1", command_topic="n/1/set", min=-10, max=10, step=0.5, unit_of_measurement="%"),
    disc("number", "n2", name="Target", unique_id="n2", command_topic="n/2/set", mode="box", command_template='{"v": {{ value }}}'),
    disc("number", "n3", unique_id="n3", state_topic="n/3", command_topic="n/3/set", device_class="TEMPERATURE_DELTA", unit_of_measurement="°C"),
    disc("number", "n4", name="Resettable", state_topic="n/4", command_topic="n/4/set", payload_reset="RESET", value_template="{{ value_json.v }}", min=0, max=1000000),
    disc("select", "s1", name="Speed", unique_id="s1", state_topic="s/1", command_topic="s/1/set", options=["low", "medium", "high"]),
    disc("select", "s2", name="Mode", unique_id="s2", command_topic="s/2/set", options=["a", "b", "c"], command_template='{"mode": "{{ value }}", "by": "{{ entity_id }}"}'),
    disc("select", "s4", name="Direction", unique_id="s4", command_topic="s/4/set", options=["up", "down"]),
    disc("select", "s3", name="Scene", state_topic="s/3", command_topic="s/3/set", options=["low", "high"], value_template="{{ value_json.mode }}"),
]
for i, p in enumerate(["5", "2.5", " 7 ", "-3", "11", "abc", "", "None", "nan", "\u0663", "\u00b2", "1e1", "007", "1_0", "-10", "10.0", "-10.5"]):
    steps.append(msg(f"n1_{i}", "n/1", p))
steps += [
    msg("n3_reading", "n/3", "1.5"),
    msg("n4_json", "n/4", {"v": 3}),
    msg("n4_reset_passes_through", "n/4", "RESET"),
    msg("n4_none_text", "n/4", {"v": "None"}),
    msg("n4_big", "n/4", {"v": 123456}),
    msg("n4_reset_from_json", "n/4", {"v": "RESET"}),
    msg("s1_medium", "s/1", "medium"),
    msg("s1_upper", "s/1", "MEDIUM"),
    msg("s1_none", "s/1", "NONE"),
    msg("s1_high", "s/1", "high"),
    msg("s1_blank", "s/1", "  "),
    msg("s3_json", "s/3", {"mode": "low"}),
    msg("s3_not_json_passes_through", "s/3", "high"),
    msg("s3_missing_key", "s/3", {"other": 1}),
    msg("corpus_power_on", "zigbee2mqtt/bulb", {"power_on_behavior": "previous"}),
    msg("corpus_calibration", "zigbee2mqtt/3157100_thermostat", {"local_temperature_calibration": -1.5}),
    msg("corpus_calibration_out_of_range", "zigbee2mqtt/3157100_thermostat", {"local_temperature_calibration": 3}),
    call("set_n1_int", "number", "set_value", entity_id="number.level", value=4),
    call("set_n1_float", "number", "set_value", entity_id="number.level", value=2.5),
    call("set_n1_text", "number", "set_value", entity_id="number.level", value="3"),
    call("set_n1_bool", "number", "set_value", entity_id="number.level", value=True),
    call("set_n1_out_of_range", "number", "set_value", entity_id="number.level", value=20),
    call("set_n1_missing", "number", "set_value", entity_id="number.level"),
    call("set_n1_not_a_number", "number", "set_value", entity_id="number.level", value="x"),
    call("set_n2_optimistic", "number", "set_value", entity_id="number.target", value=7),
    call("set_n2_fraction", "number", "set_value", entity_id="number.target", value=7.25),
    call("set_corpus_number", "number", "set_value", entity_id="number.3157100_thermostat_local_temperature_calibration", value=-0.5),
    call("select_s1", "select", "select_option", entity_id="select.speed", option="high"),
    call("select_s1_bogus", "select", "select_option", entity_id="select.speed", option="bogus"),
    call("select_s1_missing", "select", "select_option", entity_id="select.speed"),
    call("s2_next_from_none", "select", "select_next", entity_id="select.mode"),
    call("s2_next", "select", "select_next", entity_id="select.mode"),
    call("s2_last", "select", "select_last", entity_id="select.mode"),
    call("s2_next_cycles", "select", "select_next", entity_id="select.mode"),
    call("s2_previous_no_cycle", "select", "select_previous", entity_id="select.mode", cycle=False),
    call("s2_previous_no_cycle_again", "select", "select_previous", entity_id="select.mode", cycle=False),
    call("s2_first", "select", "select_first", entity_id="select.mode"),
    call("s4_previous_from_none", "select", "select_previous", entity_id="select.direction"),
    call("s2_bad_cycle", "select", "select_next", entity_id="select.mode", cycle="yes"),
    call("corpus_effect", "select", "select_option", entity_id="select.bulb_effect", option="blink"),
    call("corpus_power_on_behavior", "select", "select_option", entity_id="select.bulb_power_on_behavior", option="toggle"),
    {"id": "bridge_offline", "mqtt": {"topic": "zigbee2mqtt/bridge/state", "payload": {"state": "offline"}, "retain": True}},
]
doc = {"description": "MQTT numbers and selects: discovery, readings, set_value and the select services, "
       "with three of Zigbee2MQTT 2.14.4's own payloads", "steps": steps}
with open(out, "w") as f:
    f.write("# Generated; the Zigbee2MQTT payloads are verbatim from the corpus.\n")
    json.dump(doc, f, indent=1, ensure_ascii=False)
    f.write("\n")
print(len(steps), "steps")

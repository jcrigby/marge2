"""Write oracle/scenarios/mqtt_zigbee2mqtt_corpus.yaml from the corpus."""
import json, sys
corpus, out = sys.argv[1], sys.argv[2]
d = json.load(open(corpus))
devices = {"0x0017880104e44559": "thermostat", "0x000b57fffec6a5b2": "bulb"}
seen, steps = set(), [{"id": "bridge_online", "mqtt": {"topic": "zigbee2mqtt/bridge/state", "payload": {"state": "online"}, "retain": True}}]
for item in d["discovery"]:
    _, comp, node, obj, _ = item["topic"].split("/")
    if item["topic"] in seen or node not in devices or comp not in ("sensor", "binary_sensor", "switch", "light"):
        continue
    seen.add(item["topic"])
    steps.append({"id": f"discover_{devices[node]}_{obj}", "mqtt": {"topic": item["topic"], "payload": item["payload"], "retain": True}})
t, b = "zigbee2mqtt/3157100_thermostat", "zigbee2mqtt/bulb"
steps += [
    {"id": "thermostat_reading", "mqtt": {"topic": t, "payload": {"battery": 87, "linkquality": 120, "local_temperature": 21.5, "running_state": "idle", "temperature_setpoint_hold": True}}},
    {"id": "thermostat_battery_only", "mqtt": {"topic": t, "payload": {"battery": 80}}},
    {"id": "thermostat_hold_off", "mqtt": {"topic": t, "payload": {"local_temperature": 20, "temperature_setpoint_hold": False}}},
    {"id": "thermostat_hold_null", "mqtt": {"topic": t, "payload": {"temperature_setpoint_hold": None}}},
    {"id": "thermostat_not_json", "mqtt": {"topic": t, "payload": "garbage"}},
    {"id": "thermostat_json_list", "mqtt": {"topic": t, "payload": ["battery", "linkquality"]}},
    {"id": "hold_on_command", "rest": {"method": "POST", "path": "/api/services/switch/turn_on", "body": {"entity_id": "switch.3157100_thermostat_temperature_setpoint_hold"}}},
    {"id": "bulb_reading", "mqtt": {"topic": b, "payload": {"brightness": 200, "color_mode": "color_temp", "color_options": {"execute_if_off": True}, "color_temp": 300, "linkquality": 90, "state": "ON"}}},
    {"id": "bulb_color_options_empty", "mqtt": {"topic": b, "payload": {"color_options": None, "state": "ON"}}},
    {"id": "bulb_color_options_text", "mqtt": {"topic": b, "payload": {"color_options": "x" * 300}}},
    {"id": "bridge_offline", "mqtt": {"topic": "zigbee2mqtt/bridge/state", "payload": {"state": "offline"}, "retain": True}},
]
doc = {"description": "Zigbee2MQTT 2.14.4's own discovery payloads for two devices, a thermostat and a bulb, from "
       "crates/marge-core/tests/data/z2m_discovery.json; readings exercise the guarded value templates", "steps": steps}
with open(out, "w") as f:
    f.write("# Generated from the Zigbee2MQTT corpus; the payloads are verbatim.\n")
    json.dump(doc, f, indent=1, ensure_ascii=False)
    f.write("\n")
print(len(steps), "steps")

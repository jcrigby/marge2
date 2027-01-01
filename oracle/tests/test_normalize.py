"""The checker gets checked too: these pin down what normalisation keeps and drops."""
import copy

from oracle.diff import diff
from oracle.normalize import normalize


def state(eid, value, changed, updated, ctx, attrs=None):
    return {"entity_id": eid, "state": value, "attributes": attrs or {},
            "last_changed": changed, "last_reported": updated, "last_updated": updated,
            "context": {"id": ctx, "parent_id": None, "user_id": None}}


def change(old, new):
    eid = (new or old)["entity_id"]
    ctx = (new or old)["context"]
    return {"event_type": "state_changed", "data": {"entity_id": eid, "old_state": old, "new_state": new},
            "origin": "LOCAL", "time_fired": "2026-01-01T00:00:00.000001+00:00", "context": ctx}


T = "2026-01-01T00:00:0{}.000000+00:00".format


def raw(events, final=None, mqtt=None):
    return {"boot_mqtt": [], "final_states": final or [],
            "steps": [{"id": "s", "action": {}, "response": None, "events": events, "mqtt": mqtt or []}]}


def test_clock_and_ids_do_not_matter():
    a1, a2 = state("light.a", "on", T(1), T(1), "AAA"), state("light.a", "off", T(2), T(2), "BBB")
    b1, b2 = state("light.a", "on", T(5), T(5), "XXX"), state("light.a", "off", T(7), T(7), "YYY")
    one = normalize(raw([change(None, a1), change(a1, a2)], [a2]))
    two = normalize(raw([change(None, b1), change(b1, b2)], [b2]))
    assert diff(one, two) == []


def test_last_changed_moving_is_detected():
    a1 = state("light.a", "on", T(1), T(1), "A")
    kept = state("light.a", "on", T(1), T(2), "B", {"x": 1})
    moved = state("light.a", "on", T(2), T(2), "B", {"x": 1})
    d = diff(normalize(raw([change(None, a1), change(a1, kept)])), normalize(raw([change(None, a1), change(a1, moved)])))
    assert [x["path"].rsplit(".", 1)[-1] for x in d] == ["last_changed"]


def test_shared_context_is_detected():
    a, b = state("light.a", "on", T(1), T(1), "SAME"), state("light.b", "on", T(1), T(1), "SAME")
    b_other = copy.deepcopy(b)
    b_other["context"]["id"] = "DIFFERENT"
    shared = normalize(raw([change(None, a), change(None, b)]))
    split = normalize(raw([change(None, a), change(None, b_other)]))
    assert diff(shared, split) != []


def test_cross_entity_order_is_ignored_but_per_entity_order_is_kept():
    a1, a2 = state("light.a", "on", T(1), T(1), "A"), state("light.a", "off", T(2), T(2), "B")
    b1 = state("light.b", "on", T(1), T(1), "C")
    base = normalize(raw([change(None, a1), change(a1, a2), change(None, b1)]))
    interleaved = normalize(raw([change(None, a1), change(None, b1), change(a1, a2)]))
    assert [c["entity_id"] for c in interleaved["steps"][0]["state_changes"]] == ["light.a", "light.a", "light.b"]
    assert [c["new_state"]["state"] for c in base["steps"][0]["state_changes"]] == ["on", "off", "on"]


def test_sentinel_and_out_of_scope_entities_are_dropped():
    keep = state("light.a", "on", T(1), T(1), "A")
    sync = state("sensor.oracle_sync", "1", T(1), T(1), "B")
    zone = state("zone.home", "0", T(1), T(1), "C")
    n = normalize(raw([change(None, sync), change(None, zone), change(None, keep)], [zone, sync, keep]))
    assert [c["entity_id"] for c in n["steps"][0]["state_changes"]] == ["light.a"]
    assert [s["entity_id"] for s in n["final_states"]] == ["light.a"]


def test_mqtt_json_payloads_compare_structurally():
    m = lambda p: [{"topic": "x/set", "payload": p, "qos": 0, "retain": False}]
    assert diff(normalize(raw([], mqtt=m(b'{"state":"ON","brightness":5}'))),
                normalize(raw([], mqtt=m(b'{"brightness": 5, "state": "ON"}')))) == []
    assert diff(normalize(raw([], mqtt=m(b"ON"))), normalize(raw([], mqtt=m(b"on")))) != []


def test_diff_reports_missing_and_extra_items():
    d = diff({"steps": [{"id": "a", "v": 1}, {"id": "b"}]}, {"steps": [{"id": "a", "v": 2}]})
    assert [(x["path"], x["actual"]) for x in d] == [("steps[0:a].v", "2"), ("steps[1:b]", "<missing>")]


def test_timestamp_values_are_data_but_clock_fields_are_not():
    a = state("sensor.seen", "2026-01-02T03:04:05+00:00", T(1), T(1), "A", {"last_triggered": T(3)})
    b = state("sensor.seen", "2026-01-02T03:04:06+00:00", T(1), T(1), "A", {"last_triggered": T(4)})
    d = diff(normalize(raw([change(None, a)])), normalize(raw([change(None, b)])))
    assert [x["path"].rsplit(".", 1)[-1] for x in d] == ["state"]


def test_button_and_scene_timestamp_states_are_scrubbed():
    for eid in ("button.reboot", "scene.movie"):
        a = state(eid, "2026-01-02T03:04:05.123456+00:00", T(1), T(1), "A")
        b = state(eid, "2026-01-02T03:04:09.654321+00:00", T(1), T(1), "B")
        na, nb = normalize(raw([change(None, a)], [a])), normalize(raw([change(None, b)], [b]))
        assert diff(na, nb) == []
        assert na["final_states"][0]["state"] == "<ts>"


def test_the_outbound_marker_leaves_no_trace():
    """The driver's sentinel switch, its service call, its command and its
    state are dropped; a real switch's are kept, and contexts number the same."""
    light = state("light.a", "on", T(1), T(1), "L")
    marker = state("switch.oracle_sync_out", "on", T(2), T(2), "M")
    call = {"event_type": "call_service", "origin": "LOCAL", "context": marker["context"],
            "data": {"domain": "switch", "service": "turn_on", "service_data": {"entity_id": "switch.oracle_sync_out"}}}
    real = {**call, "data": {"domain": "switch", "service": "turn_on", "service_data": {"entity_id": "switch.fan"}}}
    command = {"topic": "oracle/sync/out", "payload": b"ON", "qos": 0, "retain": False}
    fan = {"topic": "fan/set", "payload": b"ON", "qos": 0, "retain": False}
    with_marker = normalize(raw([call, change(None, marker), change(None, light), real], [light, marker], [command, fan]))
    without = normalize(raw([change(None, light), real], [light], [fan]))
    assert diff(with_marker, without) == []
    assert [e["data"]["service_data"]["entity_id"] for e in without["steps"][0]["events"]] == ["switch.fan"]


def test_the_targets_config_directory_is_not_compared():
    def run(path):
        r = raw([])
        r["steps"][0]["response"] = {"status": 400, "body": {"message": f"Unable to read file {path}/automations.yaml"}}
        r["config_dir"] = path
        return normalize(r)
    one, two = run("/tmp/oracle-ha-x-abc/ha-config"), run("/tmp/oracle-marge-x-def/marge-config")
    assert diff(one, two) == []
    assert one["steps"][0]["response"]["body"]["message"] == "Unable to read file <config>/automations.yaml"

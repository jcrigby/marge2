"""Turn a raw trace into a canonical one that two systems can be compared on.

Removed or tokenised, because they legitimately differ between runs:
  - timestamps: replaced per entity by their rank (t0, t1, ...), which keeps
    "did last_changed move?" comparable without comparing clocks
  - context ids: replaced by first-appearance tokens (ctx0, ctx1, ...), which
    keeps "do these two changes share a cause?" comparable
  - user ids: replaced by <user>
  - ordering across entities inside one step: sorted by entity_id; ordering
    of changes to the same entity is preserved
"""
from __future__ import annotations

import fnmatch
import json
import re
from pathlib import Path

import yaml

from .driver import SYNC_ENTITY, SYNC_EVENT, SYNC_OUT_ENTITY, SYNC_TOPIC

ISO = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?([+-]\d{2}:\d{2}|Z)$")
STATE_TS = ("last_changed", "last_reported", "last_updated")

# Bus events that are behaviour, as opposed to HA-internal bookkeeping.
RECORDED_EVENTS = {"call_service", "automation_triggered", "script_started"}


_SCOPE_FILE = Path(__file__).resolve().parents[2] / "out-of-scope.yaml"
IGNORED = [e["pattern"] for e in (yaml.safe_load(_SCOPE_FILE.read_text()) or {}).get("entities") or []]


def in_scope(entity_id: str) -> bool:
    return entity_id not in (SYNC_ENTITY, SYNC_OUT_ENTITY) and not any(fnmatch.fnmatch(entity_id, p) for p in IGNORED)


def _marks_outbound(data: dict) -> bool:
    """A service call that is the driver's outbound marker."""
    target = (data.get("service_data") or {}).get("entity_id")
    return data.get("domain") == "switch" and target in (SYNC_OUT_ENTITY, [SYNC_OUT_ENTITY])


def _state_lists(o):
    """Filter and sort every list of state objects (GET /api/states, WS get_states)."""
    if isinstance(o, dict):
        return {k: _state_lists(v) for k, v in o.items()}
    if isinstance(o, list):
        if o and all(_is_state(v) for v in o):
            return sorted((v for v in o if in_scope(v["entity_id"])), key=lambda v: v["entity_id"])
        return [_state_lists(v) for v in o]
    return o


def _is_state(o) -> bool:
    return isinstance(o, dict) and "entity_id" in o and "state" in o and "last_updated" in o


def _walk(o, fn):
    """Depth-first, in a deterministic order, calling fn on every dict."""
    if isinstance(o, dict):
        fn(o)
        for k in sorted(o):
            _walk(o[k], fn)
    elif isinstance(o, list):
        for v in o:
            _walk(v, fn)


# Fields whose value is the wall clock at the moment something happened.
# Everything else that looks like a timestamp is data and is compared as is;
# a clock field missing from this list shows up as a recording that does not
# reproduce.
CLOCK_FIELDS = {"last_triggered"}
CLOCK_STATE_DOMAINS = ("button.", "scene.")


def _scrub_clocks(o):
    if isinstance(o, dict):
        is_clock_state = isinstance(o.get("entity_id"), str) and o["entity_id"].startswith(CLOCK_STATE_DOMAINS)
        return {
            k: "<ts>"
            if ((k in CLOCK_FIELDS or (k == "state" and is_clock_state)) and isinstance(v, str) and ISO.match(v))
            else _scrub_clocks(v)
            for k, v in o.items()
        }
    if isinstance(o, list):
        return [_scrub_clocks(v) for v in o]
    return o


def _scrub_path(o, path: str | None):
    """Write the target's config directory, which each run makes afresh,
    as `<config>` wherever a text names it, such as in an error message."""
    if not path:
        return o
    if isinstance(o, str):
        return o.replace(path, "<config>")
    if isinstance(o, dict):
        return {k: _scrub_path(v, path) for k, v in o.items()}
    if isinstance(o, list):
        return [_scrub_path(v, path) for v in o]
    return o


def _payload(raw: bytes):
    text = raw.decode("utf-8", errors="replace")
    try:
        parsed = json.loads(text)
    except ValueError:
        return text
    return {"json": parsed} if isinstance(parsed, (dict, list)) else text


def normalize(raw: dict, extra_events: set[str] | None = None) -> dict:
    recorded = RECORDED_EVENTS | (extra_events or set())

    def mqtt_list(msgs):
        out = [
            {"topic": m["topic"], "payload": _payload(m["payload"]), "qos": m["qos"], "retain": m["retain"]}
            for m in msgs if not m["topic"].startswith(SYNC_TOPIC)
        ]
        return sorted(out, key=lambda m: m["topic"])

    steps = []
    for s in raw["steps"]:
        changes, other = [], []
        for e in s["events"]:
            et = e.get("event_type")
            if et == "state_changed":
                if in_scope(e["data"].get("entity_id", "")):
                    changes.append({"entity_id": e["data"]["entity_id"],
                                    "old_state": e["data"].get("old_state"),
                                    "new_state": e["data"].get("new_state"),
                                    "context": e.get("context")})
            elif et == "call_service" and _marks_outbound(e.get("data") or {}):
                continue
            elif et in recorded and et != SYNC_EVENT:
                other.append({"event_type": et, "data": e.get("data"), "origin": e.get("origin"),
                              "context": e.get("context")})
        changes.sort(key=lambda c: c["entity_id"])
        steps.append({"id": s["id"], "action": s["action"], "response": _state_lists(s["response"]),
                      "events": other, "state_changes": changes, "mqtt": mqtt_list(s["mqtt"])})

    trace = {"boot_mqtt": mqtt_list(raw["boot_mqtt"]), "steps": steps,
             "final_states": _state_lists(raw["final_states"])}

    # The passes below rewrite in place; a JSON round trip guarantees no object
    # is shared between two places in the trace and rewritten twice.
    trace = json.loads(json.dumps(trace))

    # Pass 1: collect every timestamp per entity so they can be ranked.
    stamps: dict[str, set[str]] = {}

    def collect(d):
        if _is_state(d):
            for k in STATE_TS:
                if isinstance(d.get(k), str):
                    stamps.setdefault(d["entity_id"], set()).add(d[k])

    _walk(trace, collect)
    rank = {eid: {ts: f"t{i}" for i, ts in enumerate(sorted(vals))} for eid, vals in stamps.items()}

    # Pass 2: tokenise in place.
    ctx: dict[str, str] = {}

    def token(cid):
        if cid is None:
            return None
        return ctx.setdefault(cid, f"ctx{len(ctx)}")

    def rewrite(d):
        if _is_state(d):
            for k in STATE_TS:
                if isinstance(d.get(k), str):
                    d[k] = rank[d["entity_id"]][d[k]]
        c = d.get("context")
        if isinstance(c, dict) and "id" in c:
            d["context"] = {"id": token(c.get("id")), "parent_id": token(c.get("parent_id")),
                            "user_id": "<user>" if c.get("user_id") else None}
        d.pop("time_fired", None)
        if isinstance(d.get("run_id"), str):
            d["run_id"] = "<run_id>"

    for part in ("boot_mqtt", "steps", "final_states"):  # number contexts in the order they happened
        _walk(trace[part], rewrite)
    return _scrub_clocks(_scrub_path(trace, raw.get("config_dir")))

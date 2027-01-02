#!/usr/bin/env python3
"""
On-the-fly Config-Time vs. Runtime-Only Oracle Projector & Runner.

Reads untouched `oracle/scenarios/*.yaml` and `oracle/golden/*.json` directly
(zero taint to `oracle/`, zero checked-in duplicate YAML, zero drift) plus
`tools/split-oracle/hints.yaml` for ambiguous/dynamic scenarios.

For every scenario, projects it on the fly into:
  1. Config-Time half: extracts YAML (`automations`, `scripts`, `scenes`,
     `input_*`, `time_zone`) + static MQTT Discovery payloads, compiles via
     `marge-forth-cc` into an `MFB1+CFG2` binary bundle, and checks static
     compilation / entity-ID normalization against the official HA golden.
  2. Runtime-Only half: boots `forth-ha` strictly via `MARGE_BUNDLE=<bundle.mfb>`
     with an EMPTY `MARGE_CONFIG_DIR` (0 YAML files, 0 MQTT Discovery messages
     on the wire, 0 TZDB on device!), replays all runtime steps (projecting
     hinted `config`+`reload` pairs into Config-Time recompile + `POST /api/rom`),
     and diffs observables directly against the official HA `2026.12.2` golden
     using `oracle.normalize` and `oracle.diff`.

Usage:
  uv --directory oracle run python ../tools/split-oracle/split_oracle.py
  uv --directory oracle run python ../tools/split-oracle/split_oracle.py -j 4
  uv --directory oracle run python ../tools/split-oracle/split_oracle.py states_api automation_motion_light
"""
from __future__ import annotations

import argparse
import asyncio
import copy
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import yaml

REPO = Path(__file__).resolve().parents[2]
ORACLE_DIR = REPO / "oracle"
SCENARIOS_DIR = ORACLE_DIR / "scenarios"
GOLDEN_DIR = ORACLE_DIR / "golden"
HINTS_FILE = Path(__file__).resolve().parent / "hints.yaml"
FORTH_CC = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"
FORTH_HA = REPO / "forth-ha" / "forth-ha"

sys.path.insert(0, str(ORACLE_DIR / "src"))
from oracle import diff as oracle_diff  # noqa: E402
from oracle import driver as oracle_driver  # noqa: E402
from oracle import normalize as oracle_normalize  # noqa: E402
from oracle import procs as oracle_procs  # noqa: E402
from oracle import targets as oracle_targets  # noqa: E402

SYNC_DEVICES = [
    {
        "topic": oracle_driver.SYNC_CONFIG_TOPIC,
        "payload": {
            "name": "oracle sync",
            "unique_id": "oracle_sync",
            "state_topic": oracle_driver.SYNC_TOPIC,
        },
    },
    {
        "topic": oracle_driver.SYNC_OUT_CONFIG_TOPIC,
        "payload": {
            "name": "oracle sync out",
            "unique_id": "oracle_sync_out",
            "command_topic": oracle_driver.SYNC_OUT_TOPIC,
        },
    },
]

HELPER_KEYS = ("input_boolean", "input_number", "input_select", "input_text", "input_datetime")
CTX_RE = re.compile(r"^ctx\d+$")
TS_RE = re.compile(r"^t\d+$")


def load_hints() -> dict[str, dict]:
    if not HINTS_FILE.exists():
        return {}
    raw = yaml.safe_load(HINTS_FILE.read_text()) or {}
    return raw.get("scenarios") or {}


def is_discovery_step(step: dict) -> bool:
    m = step.get("mqtt")
    if not isinstance(m, dict):
        return False
    topic = m.get("topic", "")
    return isinstance(topic, str) and topic.startswith("homeassistant/") and topic.endswith("/config")


def is_reload_step(step: dict) -> bool:
    r = step.get("rest")
    if isinstance(r, dict) and "/reload" in str(r.get("path", "")):
        return True
    w = step.get("ws")
    if isinstance(w, dict) and w.get("type") == "call_service" and w.get("service") == "reload":
        return True
    return False


def classify_scenario(name: str, sc: dict, hints: dict[str, dict]) -> tuple[str, dict, str]:
    """Return (mode, hint_dict, reason) without silently guessing on ambiguous scenarios."""
    if name in hints:
        h = hints[name]
        return h["mode"], h, h.get("reason", "hinted")

    steps = sc.get("steps") or []
    disc = [s for s in steps if is_discovery_step(s)]
    topics = [s["mqtt"]["topic"] for s in disc]
    has_dup = len(topics) != len(set(topics))
    has_del = any(s["mqtt"].get("payload") in ("", None) for s in disc)
    has_bad = any(isinstance(s["mqtt"].get("payload"), str) and s["mqtt"].get("payload") != "" for s in disc)
    has_rel = any(is_reload_step(s) for s in steps)
    has_rw = any("config" in s for s in steps)

    if has_dup or has_del or has_bad or has_rel or has_rw:
        reasons = []
        if has_dup:
            reasons.append("duplicate discovery topics")
        if has_del:
            reasons.append("discovery delete")
        if has_bad:
            reasons.append("raw/malformed discovery payload")
        if has_rel:
            reasons.append("live reload")
        if has_rw:
            reasons.append("mid-run config rewrite")
        return "needs_hint", {}, "ambiguous dynamic behavior: " + ", ".join(reasons)

    return "split", {}, "mechanical projection (static config + static discovery)"


def dump_cfg_yaml(val) -> str:
    if val is None:
        return ""
    if isinstance(val, str):
        return val
    return yaml.safe_dump(val, sort_keys=False, allow_unicode=True)


def parse_cfg2_entity_ids(rom: bytes) -> tuple[list[str], list[str], int]:
    """Read compiled CFG2 device & helper entity_ids directly from an MFB1+CFG2 ROM."""
    if len(rom) < 24 or rom[0:4] != b"MFB1":
        raise ValueError("invalid MFB1 header")
    n_str, n_auto, n_trig, code_len, str_bytes, flags, cfg2_off = struct.unpack_from("<HHHHIII", rom, 4)
    off = 24
    strings: list[str] = []
    for _ in range(n_str):
        (slen,) = struct.unpack_from("<H", rom, off)
        off += 2
        strings.append(rom[off : off + slen].decode("utf-8", errors="replace"))
        off += slen + 1
    if (flags & 2) == 0:
        return [], [], 0
    if rom[cfg2_off : cfg2_off + 4] != b"CFG2":
        raise ValueError("invalid CFG2 magic")
    n_dev, n_hlp, n_dst, _ = struct.unpack_from("<HHHH", rom, cfg2_off + 4)
    p = cfg2_off + 12
    dev_eids = []
    for _ in range(n_dev):
        (eid_s,) = struct.unpack_from("<H", rom, p)
        dev_eids.append(strings[eid_s])
        p += 42
    hlp_eids = []
    for _ in range(n_hlp):
        (eid_s,) = struct.unpack_from("<H", rom, p)
        hlp_eids.append(strings[eid_s])
        p += 28
    return dev_eids, hlp_eids, n_dst


def compile_bundle(
    work: Path,
    tag: str,
    cfg: dict,
    devices: list[dict],
    allow_skip: bool = False,
) -> tuple[bool, Path, dict, str]:
    """Run Config-Time `marge-forth-cc` to build an MFB1+CFG2 binary bundle."""
    bdir = work / f"cfg_{tag}"
    bdir.mkdir(parents=True, exist_ok=True)
    auto_p = bdir / "automations.yaml"
    auto_p.write_text(dump_cfg_yaml(cfg.get("automations")))
    rom_p = bdir / f"{tag}.mfb"

    cmd = [str(FORTH_CC), str(auto_p), str(rom_p), "--emit-script-entries", "--json"]
    if cfg.get("scripts") is not None:
        sp = bdir / "scripts.yaml"
        sp.write_text(dump_cfg_yaml(cfg["scripts"]))
        cmd += ["--scripts", str(sp)]
    if cfg.get("scenes") is not None:
        scp = bdir / "scenes.yaml"
        scp.write_text(dump_cfg_yaml(cfg["scenes"]))
        cmd += ["--scenes", str(scp)]

    has_helpers = False
    hdir = bdir / "helpers"
    for hk in HELPER_KEYS:
        if cfg.get(hk) is not None:
            hdir.mkdir(exist_ok=True)
            (hdir / f"{hk}.yaml").write_text(dump_cfg_yaml(cfg[hk]))
            has_helpers = True
    if has_helpers:
        cmd += ["--helpers", str(hdir)]

    if devices:
        dp = bdir / "devices.json"
        dp.write_text(json.dumps(devices, indent=2))
        cmd += ["--devices", str(dp)]

    tz = cfg.get("time_zone") or "UTC"
    cmd += ["--tz", str(tz)]
    if allow_skip:
        cmd.append("--allow-skip")

    res = subprocess.run(cmd, capture_output=True, text=True)
    if res.returncode != 0:
        err = (res.stderr or res.stdout).strip().splitlines()
        return False, rom_p, {}, err[0] if err else "compile failed"
    meta = json.loads(res.stdout)
    return True, rom_p, meta, ""


def recanonicalize_tokens(trace: dict) -> dict:
    """Re-number ctxN globally and tN per entity_id so comparing a projected subset
    of runtime steps preserves every causal & timestamp relationship identically."""
    out = copy.deepcopy(trace)
    ctx_map: dict[str, str] = {}
    ts_maps: dict[str, dict[str, str]] = {}

    def map_ctx(v: str) -> str:
        if v not in ctx_map:
            ctx_map[v] = f"ctx{len(ctx_map)}"
        return ctx_map[v]

    def map_ts(eid: str, v: str) -> str:
        m = ts_maps.setdefault(eid, {})
        if v not in m:
            m[v] = f"t{len(m)}"
        return m[v]

    def walk(o):
        if isinstance(o, dict):
            if isinstance(o.get("entity_id"), str):
                eid = o["entity_id"]
                for tk in ("last_changed", "last_reported", "last_updated"):
                    v = o.get(tk)
                    if isinstance(v, str) and TS_RE.match(v):
                        o[tk] = map_ts(eid, v)
            if isinstance(o.get("context"), dict):
                for ck in ("id", "parent_id"):
                    v = o["context"].get(ck)
                    if isinstance(v, str) and CTX_RE.match(v):
                        o["context"][ck] = map_ctx(v)
            for k in sorted(o):
                if k == "context":
                    continue
                walk(o[k])
        elif isinstance(o, list):
            for v in o:
                walk(v)

    walk(out)
    return out


class RuntimeOnlySession(oracle_driver.Session):
    """Exact oracle driver Session, except barrier sentinels are pre-compiled in CFG2
    (zero MQTT discovery messages ever published on the wire at runtime!)."""

    async def _mqtt_ready(self, since: int, sync: str, timeout: float) -> None:
        await self._until(
            lambda: any(
                m["topic"] == oracle_driver.BIRTH_TOPIC and m["payload"] == b"online"
                for m in self.mqtt_seen[since:]
            ),
            f"birth message on {oracle_driver.BIRTH_TOPIC}",
            timeout,
        )
        if "mqtt" in self.barriers:
            await self._sync_until_seen(sync, timeout)
            self.out_on = False


async def wait_ready(url: str, token: str, proc: subprocess.Popen, log: Path, timeout: float = 15.0) -> None:
    import aiohttp

    deadline = time.monotonic() + timeout
    hdr = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=hdr) as s:
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"forth-ha exited early ({proc.returncode}):\n{oracle_procs.log_tail(log)}")
            try:
                async with s.get(f"{url}/api/config") as r:
                    if r.status == 200 and (await r.json()).get("state") == "RUNNING":
                        return
            except Exception:
                pass
            await asyncio.sleep(0.02)
    raise TimeoutError(f"{url} did not reach RUNNING")


async def start_runtime_only_forth(
    workdir: Path,
    mqtt_port: int,
    bundle_path: Path,
    clock: bool,
    forth_bin: Path,
) -> oracle_targets.Target:
    empty_cfg = workdir / "empty_config"
    sto_dir = workdir / "storage"
    empty_cfg.mkdir(parents=True, exist_ok=True)
    sto_dir.mkdir(parents=True, exist_ok=True)
    port = oracle_procs.free_port()
    token = "split-runtime-token"
    log = workdir / "forth_runtime.log"
    env = {
        **os.environ,
        "MARGE_TOKEN": token,
        "MARGE_HTTP_HOST": "127.0.0.1",
        "MARGE_HTTP_PORT": str(port),
        "MARGE_MQTT_HOST": "127.0.0.1",
        "MARGE_MQTT_PORT": str(mqtt_port),
        "MARGE_CONFIG_DIR": str(empty_cfg),
        "MARGE_STORAGE_DIR": str(sto_dir),
        "MARGE_BUNDLE": str(bundle_path),
        "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1:abort_on_error=1",
        "UBSAN_OPTIONS": "print_stacktrace=1:halt_on_error=1",
    }
    if clock:
        env["MARGE_TEST_CLOCK"] = "advanceable"
    t0 = time.monotonic()
    cmd = [str(forth_bin)]
    proc = oracle_procs.spawn(cmd, log, env=env)
    base_url = f"http://127.0.0.1:{port}"
    await wait_ready(base_url, token, proc, log, 15)
    boot_s = round(time.monotonic() - t0, 3)

    return oracle_targets.Target(
        name="forth-runtime-only",
        base_url=base_url,
        token=token,
        proc=proc,
        log=log,
        boot_s=boot_s,
        cmd=cmd,
        env=env,
        ready_timeout=15.0,
        config_dir=empty_cfg,
    )


def filter_pre_discovery_states(step_obj: dict, hidden_eids: set[str]) -> None:
    if not hidden_eids:
        return
    resp = step_obj.get("response")
    if not isinstance(resp, dict):
        return
    body = resp.get("body")
    if isinstance(body, list) and body and all(isinstance(x, dict) and "entity_id" in x for x in body):
        resp["body"] = [x for x in body if x["entity_id"] not in hidden_eids]
    elif isinstance(resp.get("result"), list):
        res = resp["result"]
        if res and all(isinstance(x, dict) and "entity_id" in x for x in res):
            resp["result"] = [x for x in res if x["entity_id"] not in hidden_eids]


async def evaluate_config_time_only(name: str, sc: dict, golden: dict, work: Path) -> dict:
    """Verify a Config-Time discovery scenario directly against `marge-forth-cc --devices`."""
    steps = sc.get("steps") or []
    devices = []
    for st in steps:
        if is_discovery_step(st):
            pay = st["mqtt"].get("payload")
            if isinstance(pay, dict):
                devices.append({"topic": st["mqtt"]["topic"], "payload": pay})

    ok, rom_p, meta, err = compile_bundle(work, "cfgonly", sc.get("config") or {}, devices, allow_skip=True)
    if not ok:
        return {"name": name, "status": "CONFIG_OUT_OF_SCOPE", "detail": err}

    dev_eids, _, _ = parse_cfg2_entity_ids(rom_p.read_bytes())
    expected_eids = sorted(
        s["entity_id"]
        for s in (golden.get("final_states") or [])
        if oracle_normalize.in_scope(s["entity_id"])
        and not s["entity_id"].startswith(("automation.", "script.", "scene.", "input_"))
    )
    got_eids = sorted(dev_eids)
    if got_eids == expected_eids:
        return {
            "name": name,
            "status": "CONFIG_TIME_PASS",
            "detail": f"{len(got_eids)}/{len(expected_eids)} entity_ids exact match ({meta['rom_total_bytes']} B ROM)",
            "rom_bytes": meta["rom_total_bytes"],
        }
    missing = sorted(set(expected_eids) - set(got_eids))
    extra = sorted(set(got_eids) - set(expected_eids))
    return {
        "name": name,
        "status": "CONFIG_TIME_GAP",
        "detail": f"entity_ids mismatch: missing={missing[:4]} extra={extra[:4]}",
    }


async def evaluate_split(
    name: str,
    sc: dict,
    golden: dict,
    mode: str,
    hint: dict,
    work: Path,
    forth_bin: Path,
    config_only: bool,
) -> dict:
    """Project scenario on the fly into Config Time (`MFB1+CFG2`) + Runtime Only (`MARGE_BUNDLE`)."""
    cfg = copy.deepcopy(sc.get("config") or {})
    steps = sc.get("steps") or []
    expect_rej = set(hint.get("expect_rejected_discovery") or [])

    # 1. Extract static MQTT Discovery steps to hoist into Config-Time CFG2
    hoisted_ids: set[str] = set()
    hoisted_devices: list[dict] = []
    # Map step index -> discovery step id for tracking pre-discovery GET /api/states
    disc_step_order: list[tuple[int, str, dict]] = []
    for idx, st in enumerate(steps):
        if is_discovery_step(st):
            sid = st["id"]
            if sid in expect_rej:
                hoisted_ids.add(sid)
                continue
            pay = st["mqtt"].get("payload")
            if isinstance(pay, dict):
                hoisted_ids.add(sid)
                dev = {"topic": st["mqtt"]["topic"], "payload": pay}
                hoisted_devices.append(dev)
                disc_step_order.append((idx, sid, dev))

    # Verify any expected-rejected discovery payloads actually fail Config-Time normalise
    for st in steps:
        if st.get("id") in expect_rej:
            pay = st["mqtt"].get("payload")
            if isinstance(pay, dict):
                ok_r, _, meta_r, _ = compile_bundle(
                    work, f"rej_{st['id']}", {}, [{"topic": st["mqtt"]["topic"], "payload": pay}], allow_skip=True
                )
                if ok_r and meta_r.get("devices", 0) > 0:
                    return {
                        "name": name,
                        "status": "CONFIG_TIME_GAP",
                        "detail": f"expected Config Time to reject `{st['id']}`, but it compiled",
                    }

    # 2. Config-Time compilation (strict: NO --allow-skip!)
    all_devs = list(SYNC_DEVICES) + hoisted_devices
    ok, rom_p, meta, err = compile_bundle(work, "v1", cfg, all_devs, allow_skip=False)
    if not ok:
        return {"name": name, "status": "CONFIG_OUT_OF_SCOPE", "detail": err}

    dev_eids_all, _, _ = parse_cfg2_entity_ids(rom_p.read_bytes())
    # Skip the 2 SYNC_DEVICES at indices 0, 1
    hoisted_eids = dev_eids_all[len(SYNC_DEVICES) :]
    step_idx_to_eid = {idx: eid for (idx, _, _), eid in zip(disc_step_order, hoisted_eids)}

    if config_only:
        return {
            "name": name,
            "status": "CONFIG_COMPILED",
            "detail": f"{meta['rom_total_bytes']} B ROM ({meta['devices']} devs, {meta['helpers']} helpers, {meta['dst_entries']} DST)",
            "rom_bytes": meta["rom_total_bytes"],
        }

    # 3. Runtime-Only execution via MARGE_BUNDLE (0 YAML files, 0 MQTT Discovery on wire!)
    rt_steps: list[dict] = []
    skipped_golden_ids: set[str] = set(hoisted_ids)
    pending_cfg = copy.deepcopy(cfg)
    swap_idx = 0

    for idx, st in enumerate(steps):
        sid = st["id"]
        if sid in hoisted_ids:
            continue
        if mode == "split_with_rom_swap" and "config" in st:
            # Recompile at Config Time, stage for next reload or restart
            for k, v in st["config"].items():
                pending_cfg[k] = v
            swap_idx += 1
            ok2, rom2_p, _, err2 = compile_bundle(work, f"v{swap_idx + 1}", pending_cfg, all_devs, allow_skip=False)
            if not ok2:
                return {"name": name, "status": "CONFIG_OUT_OF_SCOPE", "detail": f"swap v{swap_idx+1}: {err2}"}
            rt_steps.append({"id": sid, "_stage_bundle": rom2_p})
            skipped_golden_ids.add(sid)
            continue
        if mode == "split_with_rom_swap" and is_reload_step(st):
            rt_steps.append({"id": sid, "_rom_swap": True})
            skipped_golden_ids.add(sid)
            continue
        rt_steps.append(st)

    # Boot private Mosquitto + Runtime-Only forth-ha
    bdir = work / "broker"
    bdir.mkdir(exist_ok=True)
    broker, mqtt_port = await oracle_procs.start_broker(bdir)
    clock = any("advance" in s or "away" in (s.get("restart") or {}) for s in steps)
    rt_sc = copy.deepcopy(sc)
    rt_sc["steps"] = rt_steps
    session = RuntimeOnlySession(None, mqtt_port, rt_sc, work)
    session.broker = broker
    active_bundle = rom_p
    staged_bundle: Path | None = None
    try:
        await session.connect_observer()
        session.target = await start_runtime_only_forth(work / "rt", mqtt_port, active_bundle, clock, forth_bin)
        await session.open()

        # Execute runtime steps using the exact oracle Session mechanics
        from datetime import UTC, datetime, timedelta
        from zoneinfo import ZoneInfo

        zone = ZoneInfo(sc.get("config", {}).get("time_zone", "UTC"))
        moved_by = timedelta()
        boot_mqtt = session._drain_mqtt()
        session._drain_events()
        raw_steps = []

        for st in rt_steps:
            sid = st["id"]
            response = None
            quiet = 0.0
            if "_stage_bundle" in st:
                staged_bundle = st["_stage_bundle"]
                continue
            elif st.get("_rom_swap"):
                if staged_bundle is not None:
                    active_bundle = staged_bundle
                    staged_bundle = None
                async with session.http.post(
                    session.target.base_url + "/api/rom",
                    data=active_bundle.read_bytes(),
                    headers={"Content-Type": "application/octet-stream"},
                ) as r:
                    if r.status != 200:
                        return {
                            "name": name,
                            "status": "RUNTIME_GAP",
                            "detail": f"step {sid}: POST /api/rom returned HTTP {r.status}",
                        }
                await session.barrier(0.05)
                session._drain_events()
                session._drain_mqtt()
                continue
            elif "broker" in st:
                if st["broker"] == "down":
                    await session.broker_down()
                else:
                    await session.broker_back()
            elif "restart" in st:
                how = st["restart"] or {}
                if staged_bundle is not None:
                    # Copy staged bundle onto active_bundle path so restarted target boots with v2
                    shutil.copyfile(staged_bundle, active_bundle)
                    staged_bundle = None
                if "away" in how:
                    moved_by += timedelta(
                        seconds=oracle_driver.seconds_to_advance(
                            sid, how["away"], (datetime.now(UTC) + moved_by).astimezone(zone)
                        )
                    )
                await session.restart_target(how.get("kill", False), moved_by.total_seconds())
                quiet = 0.5
            elif "mqtt" in st:
                m = st["mqtt"]
                await session.publish(m["topic"], m.get("payload", ""), m.get("retain", False), m.get("qos", 0))
            elif "rest" in st:
                r = st["rest"]
                response = await session.rest(r.get("method", "GET"), r["path"], r.get("body"))
            elif "ws" in st:
                res = await session.ws_command(st["ws"])
                response = {k: v for k, v in res.items() if k not in ("id", "type")}
            elif "wait" in st:
                await asyncio.sleep(float(st["wait"]))
            elif "advance" in st:
                secs = oracle_driver.seconds_to_advance(
                    sid, st["advance"], (datetime.now(UTC) + moved_by).astimezone(zone)
                )
                moved_by += timedelta(seconds=secs)
                moved = await session.rest("POST", "/api/oracle_clock/advance", {"seconds": secs})
                if moved["status"] != 200:
                    return {
                        "name": name,
                        "status": "RUNTIME_GAP",
                        "detail": f"step {sid}: clock advance failed: {moved}",
                    }
            await session.barrier(quiet)
            raw_steps.append({
                "id": sid,
                "action": {k: v for k, v in st.items() if k != "id"},
                "response": response,
                "events": session._drain_events(),
                "mqtt": session._drain_mqtt(),
            })

        final = await session.rest("GET", "/api/states")
        raw_trace = {
            "boot_mqtt": boot_mqtt,
            "steps": raw_steps,
            "final_states": final["body"],
            "config_dir": str(session.target.config_dir),
        }
    except Exception as exc:
        return {"name": name, "status": "RUNTIME_GAP", "detail": f"runtime error: {exc}"}
    finally:
        await session.close()
        await session.disconnect_observer()
        if session.target is not None:
            await session.target.stop()
        if session.broker is not None:
            await oracle_procs.stop(session.broker)

    # 4. Normalize actual trace using exact official oracle.normalize
    extra_events = set(sc.get("record_events") or [])
    actual = oracle_normalize.normalize(raw_trace, extra_events)

    # Project official golden trace by dropping hoisted Config-Time steps only
    proj_golden = copy.deepcopy(golden)
    proj_golden["steps"] = [s for s in golden["steps"] if s["id"] not in skipped_golden_ids]

    # For any GET /api/states step that occurred BEFORE a hoisted discovery step in
    # the original non-split timeline, hide only those not-yet-discovered entities.
    orig_pos = {st["id"]: i for i, st in enumerate(steps)}
    for g_st, a_st in zip(proj_golden["steps"], actual["steps"]):
        pos = orig_pos.get(g_st["id"], 999999)
        not_yet = {eid for d_idx, eid in step_idx_to_eid.items() if d_idx > pos}
        if not_yet:
            filter_pre_discovery_states(g_st, not_yet)
            filter_pre_discovery_states(a_st, not_yet)

    proj_golden = recanonicalize_tokens(proj_golden)
    actual = recanonicalize_tokens(actual)

    diffs = oracle_diff.diff(proj_golden, actual)
    if not diffs:
        return {
            "name": name,
            "status": "SPLIT_PASS",
            "detail": f"0 diffs vs HA 2026.12.2 golden ({meta['rom_total_bytes']} B MFB1+CFG2, 0 YAML on device)",
            "rom_bytes": meta["rom_total_bytes"],
        }
    d0 = diffs[0]
    return {
        "name": name,
        "status": "RUNTIME_GAP",
        "detail": f"{len(diffs)} diffs; first: {d0['path']} exp={d0['expected'][:80]} got={d0['actual'][:80]}",
        "rom_bytes": meta["rom_total_bytes"],
    }


async def run_one(name: str, hints: dict, forth_bin: Path, config_only: bool) -> dict:
    sc_path = SCENARIOS_DIR / f"{name}.yaml"
    g_path = GOLDEN_DIR / f"{name}.json"
    if not sc_path.exists() or not g_path.exists():
        return {"name": name, "status": "MISSING", "detail": "scenario or golden missing"}

    sc = yaml.safe_load(sc_path.read_text())
    golden_doc = json.loads(g_path.read_text())
    golden = golden_doc.get("trace", golden_doc)
    mode, hint, reason = classify_scenario(name, sc, hints)

    if mode == "needs_hint":
        return {"name": name, "status": "NEEDS_HINT", "detail": reason}
    if mode == "dynamic_out_of_scope":
        return {"name": name, "status": "DYNAMIC_OUT_OF_SCOPE", "detail": reason}

    work = Path(tempfile.mkdtemp(prefix=f"oracle-split-{name}-"))
    work.chmod(0o755)
    try:
        if mode == "config_time_only":
            return await evaluate_config_time_only(name, sc, golden, work)
        return await evaluate_split(name, sc, golden, mode, hint, work, forth_bin, config_only)
    finally:
        shutil.rmtree(work, ignore_errors=True)


async def main_async(args: argparse.Namespace) -> int:
    hints = load_hints()
    forth_bin = Path(args.forth_bin)
    if args.scenarios:
        names = args.scenarios
    else:
        names = sorted(p.stem for p in SCENARIOS_DIR.glob("*.yaml"))

    sem = asyncio.Semaphore(args.jobs)

    async def bounded(n: str) -> dict:
        async with sem:
            return await run_one(n, hints, forth_bin, args.config_only)

    t0 = time.monotonic()
    results = await asyncio.gather(*(bounded(n) for n in names))
    elapsed = time.monotonic() - t0

    if args.json:
        print(json.dumps({"elapsed_s": round(elapsed, 2), "results": results}, indent=2))
    else:
        counts: dict[str, int] = {}
        for r in results:
            st = r["status"]
            counts[st] = counts.get(st, 0) + 1
            print(f"{st:<21} {r['name']:<38} {r['detail']}")
        print("-" * 92)
        summary = "  ".join(f"{k}={v}" for k, v in sorted(counts.items()))
        print(f"Split Oracle Scoreboard ({len(results)} scenarios in {elapsed:.1f}s): {summary}")

    needs_hint = [r for r in results if r["status"] == "NEEDS_HINT"]
    if needs_hint:
        return 2
    if args.require_pass:
        bad = [r for r in results if r["status"] not in ("SPLIT_PASS", "CONFIG_TIME_PASS")]
        return 1 if bad else 0
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="On-the-fly Config-Time vs. Runtime-Only oracle projector & runner")
    ap.add_argument("scenarios", nargs="*", help="Optional subset of scenario names (default: all 100 active)")
    ap.add_argument("-j", "--jobs", type=int, default=4, help="Parallel jobs (default: 4)")
    ap.add_argument("--forth-bin", default=str(FORTH_HA), help="Path to forth-ha binary")
    ap.add_argument("--config-only", action="store_true", help="Only run Config-Time compilation & classification")
    ap.add_argument("--require-pass", action="store_true", help="Exit non-zero unless every selected scenario passes")
    ap.add_argument("--json", action="store_true", help="Emit machine-readable JSON")
    return asyncio.run(main_async(ap.parse_args()))


if __name__ == "__main__":
    raise SystemExit(main())

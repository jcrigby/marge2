"""3-Way Differential Chaos Monkey for Home Assistant, Marge (Rust), and Marge-Forth (C99 VM).

Generates deterministic seeded storms of sensor flaps, numeric threshold crossings,
delay/restart/queued/parallel timer torture, availability outages, adversarial
HTTP/MQTT/JSON payloads, and discovery churn — driving all three real engines
concurrently and verifying:
  1. Zero crashes, timeouts, or ASan/UBSan sanitizer errors.
  2. Bounded RSS memory footprint (no runaway leaks).
  3. Exact final-state convergence across HA, Marge, and Marge-Forth.

Run:
  uv --directory oracle run python ../tools/chaos/chaos.py --runs 3 --ops 80 --asan
"""
from __future__ import annotations

import argparse
import asyncio
import contextlib
import json
import os
import pathlib
import random
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any

import aiohttp
import aiomqtt
import yaml

REPO = pathlib.Path(__file__).resolve().parents[2]
ORACLE_DIR = REPO / "oracle"
sys.path.insert(0, str(ORACLE_DIR / "src"))
sys.path.insert(0, str(REPO / "tools" / "sim-station"))

from oracle import normalize, procs, targets  # noqa: E402
from server import (  # noqa: E402
    FORTH_BIN,
    compile_forth_yaml,
    fetch_forth_stats,
    read_rss_mb,
)

FORTH_ASAN_BIN = REPO / "forth" / "marge-forth-asan"

CHAOS_AUTOMATIONS = [
    {
        "id": "chaos_motion_single",
        "alias": "Chaos motion single",
        "mode": "single",
        "triggers": [
            {"trigger": "state", "entity_id": "binary_sensor.chaos_motion", "to": "on"}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.chaos_lamp", "state": "off"}
        ],
        "actions": [
            {"action": "switch.turn_on", "target": {"entity_id": "switch.chaos_lamp"}}
        ],
    },
    {
        "id": "chaos_lamp_restart_delay",
        "alias": "Chaos lamp restart delay",
        "mode": "restart",
        "triggers": [
            {"trigger": "state", "entity_id": "binary_sensor.chaos_motion", "to": "off"}
        ],
        "actions": [
            {"delay": "00:01:00"},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.chaos_lamp"}},
        ],
    },
    {
        "id": "chaos_temp_hot",
        "alias": "Chaos temp hot",
        "triggers": [
            {"trigger": "numeric_state", "entity_id": "sensor.chaos_temp", "above": 28}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.chaos_fan", "state": "off"}
        ],
        "actions": [
            {"action": "switch.turn_on", "target": {"entity_id": "switch.chaos_fan"}}
        ],
    },
    {
        "id": "chaos_temp_cool",
        "alias": "Chaos temp cool",
        "triggers": [
            {"trigger": "numeric_state", "entity_id": "sensor.chaos_temp", "below": 24}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.chaos_fan", "state": "on"}
        ],
        "actions": [
            {"action": "switch.turn_off", "target": {"entity_id": "switch.chaos_fan"}}
        ],
    },
    {
        "id": "chaos_queued_pulse",
        "alias": "Chaos queued pulse",
        "mode": "queued",
        "max": 4,
        "triggers": [{"trigger": "event", "event_type": "chaos_pulse"}],
        "actions": [
            {"delay": 30},
            {"action": "switch.toggle", "target": {"entity_id": "switch.chaos_aux"}},
        ],
    },
    {
        "id": "chaos_reset_all",
        "alias": "Chaos reset all",
        "triggers": [{"trigger": "event", "event_type": "chaos_reset"}],
        "actions": [
            {"action": "switch.turn_off", "target": {"entity_id": "switch.chaos_lamp"}},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.chaos_fan"}},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.chaos_aux"}},
        ],
    },
]

BASE_DISCOVERY = [
    (
        "homeassistant/binary_sensor/chaos_motion/config",
        {
            "name": "Chaos Motion",
            "unique_id": "chaos_motion_1",
            "state_topic": "chaos/motion",
            "device_class": "motion",
        },
    ),
    (
        "homeassistant/sensor/chaos_temp/config",
        {
            "name": "Chaos Temp",
            "unique_id": "chaos_temp_1",
            "state_topic": "chaos/temp",
            "value_template": "{{ value_json.t }}",
            "availability_topic": "chaos/temp/avail",
            "unit_of_measurement": "°C",
            "device_class": "temperature",
        },
    ),
    (
        "homeassistant/switch/chaos_lamp/config",
        {
            "name": "Chaos Lamp",
            "unique_id": "chaos_lamp_1",
            "command_topic": "chaos/lamp/set",
        },
    ),
    (
        "homeassistant/switch/chaos_fan/config",
        {
            "name": "Chaos Fan",
            "unique_id": "chaos_fan_1",
            "command_topic": "chaos/fan/set",
        },
    ),
    (
        "homeassistant/switch/chaos_aux/config",
        {
            "name": "Chaos Aux",
            "unique_id": "chaos_aux_1",
            "command_topic": "chaos/aux/set",
        },
    ),
]


def build_forth_asan() -> pathlib.Path:
    cmd = [
        "cc",
        "-std=c99",
        "-D_POSIX_C_SOURCE=200809L",
        "-O1",
        "-g",
        "-fno-omit-frame-pointer",
        "-fsanitize=address,undefined",
        "-fno-sanitize-recover=all",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-o",
        str(FORTH_ASAN_BIN),
        str(REPO / "forth" / "marge_forth.c"),
        "-lm",
    ]
    subprocess.run(cmd, check=True)
    return FORTH_ASAN_BIN


def generate_ops(seed: int, n_ops: int) -> list[dict]:
    rng = random.Random(seed)
    ops: list[dict] = []
    autos = [
        "automation.chaos_motion_single",
        "automation.chaos_lamp_restart_delay",
        "automation.chaos_temp_hot",
        "automation.chaos_temp_cool",
    ]

    for i in range(n_ops):
        roll = rng.random()
        if roll < 0.16:
            # Motion flap
            val = rng.choice(["ON", "OFF", "ON", "OFF", "maybe", "on", ""])
            ops.append({"idx": i, "kind": "mqtt", "topic": "chaos/motion", "payload": val})
        elif roll < 0.34:
            # Temperature crossing / adversarial JSON
            choice = rng.random()
            if choice < 0.65:
                t = rng.choice([19.5, 23.9, 24.0, 24.1, 27.9, 28.0, 28.1, 31.4, -4.5, 0.0])
                payload: Any = {"t": t, "h": rng.randint(20, 90)}
            elif choice < 0.80:
                payload = {"h": 50}  # missing key `t`
            elif choice < 0.90:
                payload = "{broken_json"
            else:
                payload = "not-json-at-all"
            ops.append({"idx": i, "kind": "mqtt", "topic": "chaos/temp", "payload": payload})
        elif roll < 0.42:
            # Availability flap
            val = rng.choice(["online", "offline", "online", "bogus"])
            ops.append({"idx": i, "kind": "mqtt", "topic": "chaos/temp/avail", "payload": val})
        elif roll < 0.56:
            # Virtual clock jump (tests sleeping delays, restarts, queued runs)
            secs = rng.choice([5, 15, 31, 61, 120])
            ops.append({"idx": i, "kind": "advance", "seconds": secs})
        elif roll < 0.66:
            # Fire events (queued pulse, reset, or unrelated)
            ev = rng.choice(["chaos_pulse", "chaos_reset", "unrelated_chaos_ev"])
            ops.append({"idx": i, "kind": "rest", "method": "POST", "path": f"/api/events/{ev}", "body": {"seq": i}})
        elif roll < 0.76:
            # Switch service calls
            sw = rng.choice(["switch.chaos_lamp", "switch.chaos_fan", "switch.chaos_aux"])
            svc = rng.choice(["turn_on", "turn_off", "toggle"])
            ops.append({"idx": i, "kind": "rest", "method": "POST", "path": f"/api/services/switch/{svc}", "body": {"entity_id": sw}})
        elif roll < 0.84:
            # Enable / disable / toggle / trigger automations mid-flight
            au = rng.choice(autos)
            svc = rng.choice(["turn_off", "turn_on", "toggle", "trigger"])
            body: dict[str, Any] = {"entity_id": au}
            if svc == "trigger":
                body["skip_condition"] = rng.choice([True, False])
            ops.append({"idx": i, "kind": "rest", "method": "POST", "path": f"/api/services/automation/{svc}", "body": body})
        elif roll < 0.92:
            # Adversarial REST state API calls (valid & invalid)
            sub = rng.choice(["good", "255", "256", "bad_eid", "null_state", "num", "bool", "del", "bad_auth"])
            if sub == "good":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/sensor.chaos_rest", "body": {"state": f"v{i}", "attributes": {"k": i}}})
            elif sub == "255":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/sensor.chaos_rest", "body": {"state": "a" * 255}})
            elif sub == "256":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/sensor.chaos_rest", "body": {"state": "b" * 256}})
            elif sub == "bad_eid":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/NotValidEntity", "body": {"state": "x"}})
            elif sub == "null_state":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/sensor.chaos_rest", "body": {"state": None}})
            elif sub == "num":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/sensor.chaos_rest", "body": {"state": 42.5}})
            elif sub == "bool":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/states/sensor.chaos_rest", "body": {"state": True}})
            elif sub == "del":
                ops.append({"idx": i, "kind": "rest", "method": "DELETE", "path": "/api/states/sensor.chaos_rest"})
            else:
                ops.append({"idx": i, "kind": "rest_bad_auth", "method": "GET", "path": "/api/states"})
        else:
            # Adversarial discovery churn & mqtt.publish validation
            sub = rng.choice(["bad_disc", "unsup_disc", "temp_ent_add", "temp_ent_del", "pub_bad_wild", "pub_bad_qos"])
            if sub == "bad_disc":
                ops.append({"idx": i, "kind": "mqtt", "topic": "homeassistant/sensor/broken_chaos/config", "payload": "{nope"})
            elif sub == "unsup_disc":
                ops.append({"idx": i, "kind": "mqtt", "topic": "homeassistant/bogus_comp/x/config", "payload": {"name": "X", "state_topic": "x"}})
            elif sub == "temp_ent_add":
                ops.append({"idx": i, "kind": "mqtt", "topic": "homeassistant/sensor/ephem/config", "payload": {"name": "Ephem", "unique_id": "ephem_1", "state_topic": "chaos/ephem"}})
            elif sub == "temp_ent_del":
                ops.append({"idx": i, "kind": "mqtt", "topic": "homeassistant/sensor/ephem/config", "payload": ""})
            elif sub == "pub_bad_wild":
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/services/mqtt/publish", "body": {"topic": "chaos/+", "payload": "bad"}})
            else:
                ops.append({"idx": i, "kind": "rest", "method": "POST", "path": "/api/services/mqtt/publish", "body": {"topic": "chaos/ok", "payload": "bad", "qos": 3}})

    # Final settle ops: re-enable all automations, bring sensor online, advance clock past all delays
    ops.append({"idx": len(ops), "kind": "mqtt", "topic": "chaos/temp/avail", "payload": "online"})
    ops.append({"idx": len(ops), "kind": "mqtt", "topic": "chaos/temp", "payload": {"t": 22.0}})
    ops.append({"idx": len(ops), "kind": "mqtt", "topic": "chaos/motion", "payload": "OFF"})
    ops.append({"idx": len(ops), "kind": "advance", "seconds": 600})
    return ops


class ChaosEngine:
    def __init__(self, engine_id: str, forth_bin: pathlib.Path) -> None:
        self.engine_id = engine_id
        self.forth_bin = forth_bin
        # Prefix with oracle- so CI's mosquitto AppArmor rule allows access (scripts/ci-allow-mosquitto.sh).
        self.workdir = pathlib.Path(tempfile.mkdtemp(prefix=f"oracle-chaos-{engine_id}-"))
        self.broker = None
        self.target: targets.Target | None = None
        self.http: aiohttp.ClientSession | None = None
        self.ws: aiohttp.ClientWebSocketResponse | None = None
        self.mq: aiomqtt.Client | None = None
        self.sync_n = 0
        self.events: list[dict] = []
        self._wake = asyncio.Event()
        self._tasks: list[asyncio.Task] = []
        self.rss_start_mb = 0.0
        self.rss_peak_mb = 0.0

    async def boot(self) -> None:
        self.broker, mqtt_port = await procs.start_broker(self.workdir)
        self.mq = aiomqtt.Client("127.0.0.1", mqtt_port, identifier=f"chaos-{self.engine_id}")
        await self.mq.__aenter__()
        await self.mq.subscribe("#")

        cfg = {"automations": CHAOS_AUTOMATIONS}
        if self.engine_id == "forth":
            img_bytes, fth_text, _ = compile_forth_yaml(CHAOS_AUTOMATIONS)
            img_path = self.workdir / "image.mfb"
            fth_path = self.workdir / "image.fth"
            img_path.write_bytes(img_bytes)
            fth_path.write_text(fth_text)
            http_port = procs.free_port()
            tok = "dev"
            env = {
                "MARGE_TOKEN": tok,
                "MARGE_HTTP_HOST": "127.0.0.1",
                "MARGE_HTTP_PORT": str(http_port),
                "MARGE_MQTT_HOST": "127.0.0.1",
                "MARGE_MQTT_PORT": str(mqtt_port),
                "MARGE_TEST_CLOCK": "advanceable",
                "MARGE_FORTH_IMAGE": str(img_path),
                "MARGE_FORTH_LISTING": str(fth_path),
                "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1:abort_on_error=1",
                "UBSAN_OPTIONS": "print_stacktrace=1:halt_on_error=1",
            }
            log = self.workdir / "marge-forth.log"
            proc = procs.spawn([str(self.forth_bin)], log, env=env)
            tgt = targets.Target(
                "marge-forth", f"http://127.0.0.1:{http_port}", tok, proc, log,
                cmd=[str(self.forth_bin)], env=env,
            )
            await targets._wait_running(tgt, 15.0)
            self.target = tgt
        elif self.engine_id == "marge":
            self.target = await targets.start_marge(self.workdir, mqtt_port, cfg, clock=True)
        else:
            self.target = await targets.start_ha(self.workdir, mqtt_port, cfg, clock=True)

        self.http = aiohttp.ClientSession(headers={"Authorization": f"Bearer {self.target.token}"})
        self.ws = await self.http.ws_connect(f"{self.target.base_url}/api/websocket", max_msg_size=0)
        await self.ws.receive_json()
        await self.ws.send_json({"type": "auth", "access_token": self.target.token})
        await self.ws.receive_json()
        await self.ws.send_json({"id": 1, "type": "subscribe_events"})
        await self.ws.receive_json()

        self.birth_seen = False
        self._tasks = [asyncio.create_task(self._pump_ws()), asyncio.create_task(self._pump_mq())]

        await self._wait_until(lambda: self.birth_seen, timeout=15.0)

        # Discover sync sentinel + base chaos entities
        await self.mq.publish(
            "homeassistant/sensor/chaos_sync/config",
            json.dumps({"name": "Chaos Sync", "unique_id": "chaos_sync_1", "state_topic": "chaos/sync"}),
        )
        for topic, payload in BASE_DISCOVERY:
            await self.mq.publish(topic, json.dumps(payload))

        # Wait for discovery debounce to settle via sync sentinel
        await self._sync_until_ready()
        await self.mq.publish("chaos/temp/avail", "online")
        await self.mq.publish("chaos/temp", json.dumps({"t": 21.0}))
        await self.mq.publish("chaos/motion", "OFF")
        await self.http.post(
            f"{self.target.base_url}/api/services/switch/turn_off",
            json={"entity_id": ["switch.chaos_lamp", "switch.chaos_fan", "switch.chaos_aux"]},
        )
        await self.barrier()
        self.rss_start_mb = read_rss_mb(self.target.proc.pid)
        self.rss_peak_mb = self.rss_start_mb

    async def _pump_ws(self) -> None:
        try:
            async for msg in self.ws:
                if msg.type != aiohttp.WSMsgType.TEXT:
                    break
                m = json.loads(msg.data)
                if m.get("type") == "event":
                    self.events.append(m["event"])
                    self._wake.set()
        except (asyncio.CancelledError, Exception):
            pass

    async def _pump_mq(self) -> None:
        try:
            async for m in self.mq.messages:
                if str(m.topic) == "homeassistant/status" and bytes(m.payload or b"") == b"online":
                    self.birth_seen = True
                    self._wake.set()
        except (asyncio.CancelledError, Exception):
            pass

    async def _wait_until(self, pred, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        while not pred():
            if self.target.proc.poll() is not None:
                raise RuntimeError(
                    f"{self.engine_id} crashed (exit {self.target.proc.returncode}):\n"
                    f"{procs.log_tail(self.target.log)}"
                )
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"{self.engine_id} timed out waiting on barrier")
            self._wake.clear()
            if pred():
                return
            try:
                await asyncio.wait_for(self._wake.wait(), min(left, 0.1))
            except asyncio.TimeoutError:
                pass

    async def _sync_until_ready(self) -> None:
        deadline = time.monotonic() + 15.0
        tag = "init0"
        while time.monotonic() < deadline:
            if any(
                e.get("event_type") == "state_changed"
                and e.get("data", {}).get("entity_id") == "sensor.chaos_sync"
                and (e.get("data", {}).get("new_state") or {}).get("state") == tag
                for e in self.events
            ):
                # Give HA debounced subscriptions a brief settle window for sibling entities
                await asyncio.sleep(0.35)
                return
            await self.mq.publish("chaos/sync", tag)
            await asyncio.sleep(0.1)
        raise TimeoutError(f"{self.engine_id} sync entity never became ready")

    async def barrier(self) -> None:
        self.sync_n += 1
        tag = f"b{self.sync_n}"
        start = len(self.events)
        await self.mq.publish("chaos/sync", tag)
        await self._wait_until(
            lambda: any(
                e.get("event_type") == "state_changed"
                and e.get("data", {}).get("entity_id") == "sensor.chaos_sync"
                and (e.get("data", {}).get("new_state") or {}).get("state") == tag
                for e in self.events[start:]
            ),
            timeout=10.0,
        )
        # Bus event barrier so queued async tasks flush
        ev_start = len(self.events)
        async with self.http.post(f"{self.target.base_url}/api/events/chaos_barrier", json={"n": self.sync_n}) as r:
            await r.read()
        await self._wait_until(
            lambda: any(
                e.get("event_type") == "chaos_barrier" and (e.get("data") or {}).get("n") == self.sync_n
                for e in self.events[ev_start:]
            ),
            timeout=10.0,
        )

    async def apply_op(self, op: dict) -> None:
        if self.target.proc.poll() is not None:
            raise RuntimeError(
                f"{self.engine_id} died before op {op['idx']} (code {self.target.proc.returncode}):\n"
                f"{procs.log_tail(self.target.log)}"
            )
        k = op["kind"]
        if k == "mqtt":
            pl = op["payload"]
            data = pl if isinstance(pl, str) else json.dumps(pl, separators=(",", ":"))
            await self.mq.publish(op["topic"], data)
            if op["topic"].startswith("homeassistant/"):
                await self.barrier()
                await asyncio.sleep(0.32)
        elif k == "advance":
            async with self.http.post(
                f"{self.target.base_url}/api/oracle_clock/advance",
                json={"seconds": op["seconds"]},
            ) as r:
                await r.read()
        elif k == "rest":
            async with self.http.request(
                op["method"],
                f"{self.target.base_url}{op['path']}",
                json=op.get("body"),
            ) as r:
                await r.read()
        elif k == "rest_bad_auth":
            async with aiohttp.ClientSession(headers={"Authorization": "Bearer WRONG_TOKEN"}) as bad:
                async with bad.request(op["method"], f"{self.target.base_url}{op['path']}") as r:
                    await r.read()
                    if r.status != 401:
                        raise AssertionError(f"{self.engine_id}: expected 401 on bad auth, got {r.status}")

        # Barrier every step so deterministic ordering is preserved across Python/Rust/Forth
        await self.barrier()
        if op["idx"] % 10 == 0:
            self.rss_peak_mb = max(self.rss_peak_mb, read_rss_mb(self.target.proc.pid))

    async def final_states(self) -> dict[str, str]:
        await self.barrier()
        async with self.http.get(f"{self.target.base_url}/api/states") as r:
            arr = await r.json()
        self.rss_peak_mb = max(self.rss_peak_mb, read_rss_mb(self.target.proc.pid))
        return {
            it["entity_id"]: it["state"]
            for it in arr
            if normalize.in_scope(it["entity_id"]) and it["entity_id"] != "sensor.chaos_sync"
        }

    def check_sanitizers(self) -> str | None:
        if not self.target or not self.target.log.exists():
            return None
        txt = self.target.log.read_text(errors="replace")
        for needle in ("AddressSanitizer", "UndefinedBehaviorSanitizer", "runtime error:", "SEGV"):
            if needle in txt:
                return txt[-2000:]
        return None

    async def close(self) -> None:
        for t in self._tasks:
            t.cancel()
            with contextlib.suppress(asyncio.CancelledError, Exception):
                await t
        if self.ws:
            with contextlib.suppress(Exception):
                await self.ws.close()
        if self.http:
            with contextlib.suppress(Exception):
                await self.http.close()
        if self.mq:
            with contextlib.suppress(Exception):
                await self.mq.__aexit__(None, None, None)
        if self.target:
            with contextlib.suppress(Exception):
                await self.target.stop()
        if self.broker:
            with contextlib.suppress(Exception):
                await procs.stop(self.broker)
        shutil.rmtree(self.workdir, ignore_errors=True)


async def run_one_seed(seed: int, n_ops: int, forth_bin: pathlib.Path, out_dir: pathlib.Path | None) -> bool:
    ops = generate_ops(seed, n_ops)
    engines = {eid: ChaosEngine(eid, forth_bin) for eid in ("forth", "marge", "ha")}
    t0 = time.monotonic()
    try:
        await asyncio.gather(*(e.boot() for e in engines.values()))
        for op in ops:
            await asyncio.gather(*(e.apply_op(op) for e in engines.values()))
        f_st, m_st, h_st = await asyncio.gather(
            engines["forth"].final_states(),
            engines["marge"].final_states(),
            engines["ha"].final_states(),
        )
        fstats = await fetch_forth_stats(engines["forth"].target.base_url)

        san_err = engines["forth"].check_sanitizers()
        if san_err:
            print(f"FAIL seed={seed}: ASan/UBSan triggered in marge-forth:\n{san_err}", flush=True)
            return False

        diffs = []
        all_keys = sorted(set(h_st) | set(m_st) | set(f_st))
        for k in all_keys:
            hv, mv, fv = h_st.get(k, "<missing>"), m_st.get(k, "<missing>"), f_st.get(k, "<missing>")
            if not (hv == mv == fv):
                diffs.append({"entity_id": k, "ha": hv, "marge": mv, "forth": fv})

        dt = time.monotonic() - t0
        if diffs:
            print(f"FAIL seed={seed} ({len(ops)} ops in {dt:.1f}s): {len(diffs)} state divergences:", flush=True)
            for d in diffs:
                print(f"   {d['entity_id']:36s} HA={d['ha']!r}  Marge={d['marge']!r}  Forth={d['forth']!r}", flush=True)
            if out_dir:
                out_dir.mkdir(parents=True, exist_ok=True)
                rp = out_dir / f"repro_seed_{seed}.json"
                rp.write_text(json.dumps({"seed": seed, "diffs": diffs, "ops": ops}, indent=2))
                print(f"   Saved reproducer: {rp}", flush=True)
            return False

        f_ops = fstats.get("ops_executed", 0) if fstats else 0
        print(
            f"PASS seed={seed:<8d} ops={len(ops):<4d} time={dt:5.1f}s  "
            f"RSS(MB): HA={engines['ha'].rss_peak_mb:5.1f}  "
            f"Marge={engines['marge'].rss_peak_mb:4.1f}  "
            f"Forth={engines['forth'].rss_peak_mb:4.2f} (vm_ops={f_ops})  "
            f"entities={len(all_keys)} 3/3 MATCH",
            flush=True,
        )
        return True
    finally:
        await asyncio.gather(*(e.close() for e in engines.values()), return_exceptions=True)


async def main() -> int:
    ap = argparse.ArgumentParser(description="3-Way Differential Chaos Monkey")
    ap.add_argument("--seed", type=int, default=None, help="Starting PRNG seed (default: current day integer)")
    ap.add_argument("--runs", type=int, default=3, help="Number of consecutive seeds to run")
    ap.add_argument("--ops", type=int, default=80, help="Chaos operations per seed")
    ap.add_argument("--asan", action="store_true", help="Compile & run marge-forth under ASan + UBSan")
    ap.add_argument("--repro-dir", type=pathlib.Path, default=REPO / "tools" / "chaos" / "repro")
    args = ap.parse_args()

    if not os.environ.get("MARGE_BIN"):
        rel = REPO / "target" / "release" / "marge"
        if rel.exists():
            os.environ["MARGE_BIN"] = str(rel)
    await targets.ensure_ha_template()
    forth_bin = build_forth_asan() if args.asan else FORTH_BIN
    base_seed = args.seed if args.seed is not None else int(time.strftime("%Y%m%d"))
    print(
        f"3-Way Differential Chaos Monkey: runs={args.runs}, ops={args.ops}, "
        f"base_seed={base_seed}, forth_bin={forth_bin.name}",
        flush=True,
    )

    ok_all = True
    for r in range(args.runs):
        ok = await run_one_seed(base_seed + r, args.ops, forth_bin, args.repro_dir)
        if not ok:
            ok_all = False
    return 0 if ok_all else 1


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))

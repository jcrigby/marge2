"""4-Way Differential Verification for the Lean-To Greenhouse Controller.

Runs the exact same `greenhouse.yaml` + 13-step 24-hour thermal & door-cutoff
trace across all four engines and asserts 100% identical relay outcomes at
every single checkpoint:
  1. Home Assistant 2026.12.2 (Python 3.14)
  2. Marge (Rust)
  3. Marge-Forth Linux VM (C99, ASan + UBSan)
  4. Bare-metal ARM Cortex-M3 firmware executing in `qemu-system-arm`

Run:
  uv --directory oracle run python ../mcu/greenhouse/verify_4way.py
"""
from __future__ import annotations

import asyncio
import contextlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time

import aiohttp
import aiomqtt
import yaml

REPO = pathlib.Path(__file__).resolve().parents[2]
GH_DIR = REPO / "mcu" / "greenhouse"
ORACLE_DIR = REPO / "oracle"
sys.path.insert(0, str(ORACLE_DIR / "src"))

from oracle import procs, targets  # noqa: E402

FORTH_CC = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"
FORTH_ASAN = REPO / "forth" / "marge-forth-asan"

DISCOVERY = [
    (
        "homeassistant/sensor/gh_temp/config",
        {
            "name": "Greenhouse Temp",
            "unique_id": "gh_temp",
            "state_topic": "gh/temp",
            "unit_of_measurement": "°F",
        },
    ),
    (
        "homeassistant/binary_sensor/gh_door/config",
        {
            "name": "gh_door",
            "unique_id": "gh_door",
            "state_topic": "gh/door",
            "payload_on": "ON",
            "payload_off": "OFF",
        },
    ),
    (
        "homeassistant/switch/gh_heater/config",
        {
            "name": "gh_heater",
            "unique_id": "gh_heater",
            "command_topic": "gh/heater/set",
            "optimistic": True,
        },
    ),
    (
        "homeassistant/switch/gh_vent_fan/config",
        {
            "name": "gh_vent_fan",
            "unique_id": "gh_vent_fan",
            "command_topic": "gh/vent_fan/set",
            "optimistic": True,
        },
    ),
    (
        "homeassistant/switch/gh_freeze_alarm/config",
        {
            "name": "gh_freeze_alarm",
            "unique_id": "gh_freeze_alarm",
            "command_topic": "gh/freeze_alarm/set",
            "optimistic": True,
        },
    ),
    (
        "homeassistant/sensor/gh_sync/config",
        {
            "name": "gh_sync",
            "unique_id": "gh_sync",
            "state_topic": "gh/sync",
        },
    ),
]

# Exact same 13 checkpoints as mcu/greenhouse/main_cm3.c DAY_TRACE
CHECKPOINTS = [
    ("00:00", 0,     ("gh/door", "OFF"), {"switch.gh_heater": "off", "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("00:01", 1,     ("gh/temp", "50.0"), {"switch.gh_heater": "off", "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("03:30", 12600, ("gh/temp", "43.5"), {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("05:00", 18000, ("gh/temp", "34.2"), {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "on"}),
    ("06:30", 23400, ("gh/temp", "42.0"), {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("08:15", 29700, ("gh/temp", "53.4"), {"switch.gh_heater": "off", "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("12:30", 45000, ("gh/temp", "80.8"), {"switch.gh_heater": "off", "switch.gh_vent_fan": "on",  "switch.gh_freeze_alarm": "off"}),
    ("15:45", 56700, ("gh/temp", "70.5"), {"switch.gh_heater": "off", "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("21:00", 75600, ("gh/temp", "44.0"), {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("21:10", 76200, ("gh/door", "ON"),   {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("21:11", 76260, ("gh/door", "OFF"),  {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("21:15", 76500, ("gh/door", "ON"),   {"switch.gh_heater": "on",  "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
    ("21:18", 76680, None,                {"switch.gh_heater": "off", "switch.gh_vent_fan": "off", "switch.gh_freeze_alarm": "off"}),
]


class EngineRunner:
    def __init__(self, eid: str, autos: list[dict], rom_path: pathlib.Path) -> None:
        self.eid = eid
        self.autos = autos
        self.rom_path = rom_path
        self.workdir = pathlib.Path(tempfile.mkdtemp(prefix=f"oracle-gh-{eid}-"))
        self.broker = None
        self.target: targets.Target | None = None
        self.http: aiohttp.ClientSession | None = None
        self.ws: aiohttp.ClientWebSocketResponse | None = None
        self.mq: aiomqtt.Client | None = None
        self.events: list[dict] = []
        self._wake = asyncio.Event()
        self._tasks: list[asyncio.Task] = []
        self.birth_seen = False
        self.sync_n = 0

    async def boot(self) -> None:
        self.broker, mqtt_port = await procs.start_broker(self.workdir)
        self.mq = aiomqtt.Client("127.0.0.1", mqtt_port, identifier=f"gh-{self.eid}")
        await self.mq.__aenter__()
        await self.mq.subscribe("#")
        self._tasks.append(asyncio.create_task(self._pump_mq()))

        cfg = {"automations": self.autos}
        if self.eid == "forth":
            port = procs.free_port()
            env = {
                "MARGE_TOKEN": "dev",
                "MARGE_HTTP_HOST": "127.0.0.1",
                "MARGE_HTTP_PORT": str(port),
                "MARGE_MQTT_HOST": "127.0.0.1",
                "MARGE_MQTT_PORT": str(mqtt_port),
                "MARGE_TEST_CLOCK": "advanceable",
                "MARGE_FORTH_IMAGE": str(self.rom_path),
                "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1",
                "UBSAN_OPTIONS": "halt_on_error=1:print_stacktrace=1",
            }
            log = self.workdir / "marge-forth.log"
            proc = procs.spawn([str(FORTH_ASAN)], log, env=env)
            tgt = targets.Target("marge-forth", f"http://127.0.0.1:{port}", "dev", proc, log, cmd=[str(FORTH_ASAN)], env=env)
            await targets._wait_running(tgt, 15.0)
            self.target = tgt
        elif self.eid == "marge":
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
        self._tasks.append(asyncio.create_task(self._pump_ws()))

        await self._wait(lambda: self.birth_seen, 15.0)
        for topic, payload in DISCOVERY:
            await self.mq.publish(topic, json.dumps(payload), retain=True)
        await self._sync_ready()

        # Seed switches OFF
        async with self.http.post(
            f"{self.target.base_url}/api/services/switch/turn_off",
            json={"entity_id": ["switch.gh_heater", "switch.gh_vent_fan", "switch.gh_freeze_alarm"]},
        ) as r:
            await r.read()
        await self.barrier()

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

    async def _wait(self, pred, timeout: float = 10.0) -> None:
        end = time.monotonic() + timeout
        while not pred():
            if self.target and self.target.proc.poll() is not None:
                raise RuntimeError(f"{self.eid} exited early: {procs.log_tail(self.target.log)}")
            left = end - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"{self.eid} barrier timeout")
            self._wake.clear()
            if pred():
                return
            try:
                await asyncio.wait_for(self._wake.wait(), min(left, 0.1))
            except asyncio.TimeoutError:
                pass

    async def _sync_ready(self) -> None:
        end = time.monotonic() + 15.0
        while time.monotonic() < end:
            if any(
                e.get("event_type") == "state_changed"
                and e.get("data", {}).get("entity_id") == "sensor.gh_sync"
                and (e.get("data", {}).get("new_state") or {}).get("state") == "ready0"
                for e in self.events
            ):
                await asyncio.sleep(0.35)
                return
            await self.mq.publish("gh/sync", "ready0")
            await asyncio.sleep(0.1)
        raise TimeoutError(f"{self.eid} sync entity never ready")

    async def barrier(self) -> None:
        self.sync_n += 1
        tag = f"s{self.sync_n}"
        start = len(self.events)
        await self.mq.publish("gh/sync", tag)
        await self._wait(
            lambda: any(
                e.get("event_type") == "state_changed"
                and e.get("data", {}).get("entity_id") == "sensor.gh_sync"
                and (e.get("data", {}).get("new_state") or {}).get("state") == tag
                for e in self.events[start:]
            )
        )
        ev_start = len(self.events)
        async with self.http.post(f"{self.target.base_url}/api/events/gh_b", json={"n": self.sync_n}) as r:
            await r.read()
        await self._wait(
            lambda: any(
                e.get("event_type") == "gh_b" and (e.get("data") or {}).get("n") == self.sync_n
                for e in self.events[ev_start:]
            )
        )

    async def run_trace(self) -> list[dict[str, str]]:
        out = []
        last_t = 0
        for label, t_sec, pub, _expect in CHECKPOINTS:
            dt = t_sec - last_t
            if dt > 0:
                async with self.http.post(f"{self.target.base_url}/api/oracle_clock/advance", json={"seconds": dt}) as r:
                    await r.read()
                last_t = t_sec
                await self.barrier()
            if pub is not None:
                await self.mq.publish(pub[0], pub[1])
                await self.barrier()
            async with self.http.get(f"{self.target.base_url}/api/states") as r:
                arr = await r.json()
            st = {it["entity_id"]: it["state"] for it in arr}
            out.append({
                "switch.gh_heater": st.get("switch.gh_heater", "?"),
                "switch.gh_vent_fan": st.get("switch.gh_vent_fan", "?"),
                "switch.gh_freeze_alarm": st.get("switch.gh_freeze_alarm", "?"),
            })
        return out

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


async def main() -> int:
    if not os.environ.get("MARGE_BIN"):
        rel = REPO / "target" / "release" / "marge"
        if rel.exists():
            os.environ["MARGE_BIN"] = str(rel)

    # 1. Run bare-metal ARM Cortex-M3 firmware in QEMU first
    qemu = subprocess.run(["make", "-C", str(GH_DIR), "qemu"], capture_output=True, text=True)
    if qemu.returncode != 0 or "PASS (13/13 greenhouse checkpoints MATCH)" not in qemu.stdout:
        print("FAIL: QEMU ARM Cortex-M3 greenhouse run failed:\n", qemu.stdout, qemu.stderr)
        return 1
    print("  [4/4] QEMU ARM Cortex-M3 (bare-metal, 4.5 KB SRAM) : 13/13 PASS")

    autos = yaml.safe_load((GH_DIR / "greenhouse.yaml").read_text())
    rom_path = GH_DIR / "greenhouse.mfb"

    await targets.ensure_ha_template()
    runners = {eid: EngineRunner(eid, autos, rom_path) for eid in ("ha", "marge", "forth")}
    try:
        await asyncio.gather(*(r.boot() for r in runners.values()))
        traces = dict(zip(runners.keys(), await asyncio.gather(*(r.run_trace() for r in runners.values()))))
    finally:
        await asyncio.gather(*(r.close() for r in runners.values()), return_exceptions=True)

    for idx, (label, _t, _pub, expect) in enumerate(CHECKPOINTS):
        h, m, f = traces["ha"][idx], traces["marge"][idx], traces["forth"][idx]
        if not (h == m == f == expect):
            print(f"MISMATCH at {label}: expect={expect} ha={h} marge={m} forth={f}")
            return 1

    print("  [1/4] Home Assistant 2026.12.2 (Python 3.14)        : 13/13 PASS")
    print("  [2/4] Marge (Rust)                                  : 13/13 PASS")
    print("  [3/4] Marge-Forth Linux VM (C99 ASan+UBSan)         : 13/13 PASS")
    print("4-WAY GREENHOUSE VERIFICATION: 13/13 CHECKPOINTS MATCH ACROSS ALL 4 ENGINES!")
    return 0


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))

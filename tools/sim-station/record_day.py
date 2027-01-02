"""Record a real 24-hour smart-house scenario concurrently across all 4 engines
(Home Assistant Python, Marge Rust, Forth Hub Runtime-Only MFB1+CFG2, and
Forth Rules C99 VM) into a static JSON file (`docs/house/recording.json`)
for interactive GitHub Pages playback.

Every boot time, RSS sample, reaction latency, state snapshot, and Forth VM
counter is measured live from the actual running processes.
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
from typing import Any

import aiohttp
import aiomqtt
import yaml

REPO = pathlib.Path(__file__).resolve().parents[2]
ORACLE_DIR = REPO / "oracle"
sys.path.insert(0, str(ORACLE_DIR / "src"))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from oracle import normalize, procs, targets  # noqa: E402
from server import (  # noqa: E402
    FORTH_BIN,
    FORTH_CC,
    MARGE_BIN,
    compile_forth_yaml,
    compute_ha_venv_bytes,
    fetch_forth_stats,
    read_rss_mb,
    start_forth_target,
)

FORTH_HUB_BIN = REPO / "forth-ha" / "forth-ha"
OUT_PATH = REPO / "docs" / "house" / "recording.json"

DAY_AUTOMATIONS = [
    {
        "id": "hall_motion_lamp",
        "alias": "Hall motion lamp",
        "triggers": [
            {"trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "on"}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.hall_lamp", "state": "off"}
        ],
        "actions": [
            {"action": "switch.turn_on", "target": {"entity_id": "switch.hall_lamp"}}
        ],
    },
    {
        "id": "hall_lamp_auto_off",
        "alias": "Hall lamp auto-off",
        "mode": "restart",
        "triggers": [
            {"trigger": "state", "entity_id": "binary_sensor.hall_motion", "to": "off"}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.hall_lamp", "state": "on"}
        ],
        "actions": [
            {"delay": "00:05:00"},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.hall_lamp"}},
        ],
    },
    {
        "id": "porch_overheat_fan",
        "alias": "Porch overheat fan",
        "triggers": [
            {"trigger": "numeric_state", "entity_id": "sensor.porch_temp", "above": 28}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.porch_fan", "state": "off"}
        ],
        "actions": [
            {"action": "switch.turn_on", "target": {"entity_id": "switch.porch_fan"}}
        ],
    },
    {
        "id": "porch_cool_fan",
        "alias": "Porch cool fan off",
        "triggers": [
            {"trigger": "numeric_state", "entity_id": "sensor.porch_temp", "below": 24}
        ],
        "conditions": [
            {"condition": "state", "entity_id": "switch.porch_fan", "state": "on"}
        ],
        "actions": [
            {"action": "switch.turn_off", "target": {"entity_id": "switch.porch_fan"}}
        ],
    },
    {
        "id": "morning_routine",
        "alias": "Morning routine",
        "triggers": [{"trigger": "event", "event_type": "morning_wake"}],
        "actions": [
            {"action": "switch.turn_on", "target": {"entity_id": "switch.coffee_maker"}},
            {"action": "switch.turn_on", "target": {"entity_id": "switch.living_lamp"}},
        ],
    },
    {
        "id": "goodnight_sweep",
        "alias": "Goodnight sweep",
        "triggers": [{"trigger": "event", "event_type": "goodnight"}],
        "actions": [
            {"action": "switch.turn_off", "target": {"entity_id": "switch.hall_lamp"}},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.living_lamp"}},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.coffee_maker"}},
            {"action": "switch.turn_off", "target": {"entity_id": "switch.porch_fan"}},
        ],
    },
]

DISCOVERY = [
    ("homeassistant/binary_sensor/hall_motion/config", {"name": "Hall Motion", "unique_id": "day_hall_motion", "state_topic": "house/hall/motion", "device_class": "motion"}),
    ("homeassistant/binary_sensor/front_door/config", {"name": "Front Door", "unique_id": "day_front_door", "state_topic": "house/front/door", "device_class": "door"}),
    ("homeassistant/sensor/porch_temp/config", {"name": "Porch Temp", "unique_id": "day_porch_temp", "state_topic": "house/porch/temp", "unit_of_measurement": "°C", "device_class": "temperature"}),
    ("homeassistant/switch/hall_lamp/config", {"name": "Hall Lamp", "unique_id": "day_hall_lamp", "command_topic": "house/hall/lamp/set"}),
    ("homeassistant/switch/porch_fan/config", {"name": "Porch Fan", "unique_id": "day_porch_fan", "command_topic": "house/porch/fan/set"}),
    ("homeassistant/switch/coffee_maker/config", {"name": "Coffee Maker", "unique_id": "day_coffee_maker", "command_topic": "house/kitchen/coffee/set"}),
    ("homeassistant/switch/living_lamp/config", {"name": "Living Lamp", "unique_id": "day_living_lamp", "command_topic": "house/living/lamp/set"}),
]

# Virtual 24-hour script (sim_min = minutes since 00:00)
DAY_EVENTS = [
    {
        "id": "morning_wake",
        "sim_min": 6 * 60 + 30,
        "title": "Morning Wake Routine",
        "room": "kitchen",
        "detail": "Event `morning_wake` fires — coffee maker and living room lamp switch ON.",
        "kind": "event",
        "event_type": "morning_wake",
        "expect": {"switch.coffee_maker": "on", "switch.living_lamp": "on"},
    },
    {
        "id": "morning_hall_motion",
        "sim_min": 6 * 60 + 42,
        "title": "Morning Walk Down Hallway",
        "room": "hallway",
        "detail": "Hall motion sensor detects movement — `hall_motion_lamp` turns Hall Lamp ON.",
        "kind": "mqtt",
        "topic": "house/hall/motion",
        "payload": "ON",
        "expect": {"binary_sensor.hall_motion": "on", "switch.hall_lamp": "on"},
    },
    {
        "id": "morning_hall_clear",
        "sim_min": 6 * 60 + 44,
        "title": "Hallway Clears (5m Timer Armed)",
        "room": "hallway",
        "detail": "Motion clears — `hall_lamp_auto_off` enters 5-minute Forth `OP_DELAY_MS` sleep.",
        "kind": "mqtt",
        "topic": "house/hall/motion",
        "payload": "OFF",
        "expect": {"binary_sensor.hall_motion": "off"},
    },
    {
        "id": "morning_hall_timeout",
        "sim_min": 6 * 60 + 49,
        "title": "5-Min Timer Expires → Hall Lamp OFF",
        "room": "hallway",
        "detail": "Virtual clock advances +305s — delayed task wakes up and switches Hall Lamp OFF.",
        "kind": "advance",
        "seconds": 305,
        "expect": {"switch.hall_lamp": "off"},
    },
    {
        "id": "leave_door_open",
        "sim_min": 8 * 60 + 10,
        "title": "Heading Out for the Day",
        "room": "entry",
        "detail": "Front door opens; kitchen coffee maker and living lamp are switched OFF.",
        "kind": "multi",
        "ops": [
            {"kind": "mqtt", "topic": "house/front/door", "payload": "ON"},
            {"kind": "service", "domain": "switch", "service": "turn_off", "entity_id": ["switch.coffee_maker", "switch.living_lamp"]},
        ],
        "expect": {"binary_sensor.front_door": "on", "switch.coffee_maker": "off", "switch.living_lamp": "off"},
    },
    {
        "id": "leave_door_closed",
        "sim_min": 8 * 60 + 11,
        "title": "Front Door Latches — House Quiet",
        "room": "entry",
        "detail": "Front door closes. Quiet away hours ahead — adaptive clock fast-forwards to afternoon.",
        "kind": "mqtt",
        "topic": "house/front/door",
        "payload": "OFF",
        "expect": {"binary_sensor.front_door": "off"},
    },
    {
        "id": "midday_warm",
        "sim_min": 12 * 60 + 15,
        "title": "Midday Sun Warming Porch",
        "room": "porch",
        "detail": "Porch rises to 26.4°C — still below 28°C threshold so Porch Fan stays OFF.",
        "kind": "mqtt",
        "topic": "house/porch/temp",
        "payload": "26.4",
        "expect": {"sensor.porch_temp": "26.4"},
    },
    {
        "id": "afternoon_overheat",
        "sim_min": 14 * 60 + 38,
        "title": "Afternoon Heat Wave (29.4°C > 28°C)",
        "room": "porch",
        "detail": "Porch crosses 28°C — `porch_overheat_fan` automatically starts the Porch Fan.",
        "kind": "mqtt",
        "topic": "house/porch/temp",
        "payload": "29.4",
        "expect": {"sensor.porch_temp": "29.4", "switch.porch_fan": "on"},
    },
    {
        "id": "afternoon_peak",
        "sim_min": 16 * 60 + 10,
        "title": "Peak Afternoon Heat (32.1°C)",
        "room": "porch",
        "detail": "Porch hits 32.1°C — fan is already running; condition prevents redundant command.",
        "kind": "mqtt",
        "topic": "house/porch/temp",
        "payload": "32.1",
        "expect": {"sensor.porch_temp": "32.1"},
    },
    {
        "id": "evening_cooldown",
        "sim_min": 17 * 60 + 48,
        "title": "Sunset Cool-Down (23.2°C < 24°C)",
        "room": "porch",
        "detail": "Temperature drops under 24°C — `porch_cool_fan` turns Porch Fan OFF.",
        "kind": "mqtt",
        "topic": "house/porch/temp",
        "payload": "23.2",
        "expect": {"sensor.porch_temp": "23.2", "switch.porch_fan": "off"},
    },
    {
        "id": "arrive_home",
        "sim_min": 18 * 60 + 5,
        "title": "Evening Arrival Home",
        "room": "entry",
        "detail": "Front door opens, hallway motion fires → Hall Lamp snaps ON; Living Room Lamp ON.",
        "kind": "multi",
        "ops": [
            {"kind": "mqtt", "topic": "house/front/door", "payload": "ON"},
            {"kind": "mqtt", "topic": "house/hall/motion", "payload": "ON"},
            {"kind": "service", "domain": "switch", "service": "turn_on", "entity_id": "switch.living_lamp"},
        ],
        "expect": {"binary_sensor.front_door": "on", "binary_sensor.hall_motion": "on", "switch.hall_lamp": "on", "switch.living_lamp": "on"},
    },
    {
        "id": "evening_hall_clear_1",
        "sim_min": 18 * 60 + 7,
        "title": "Door Closed & Hall Clears (5m Timer #1)",
        "room": "hallway",
        "detail": "Motion clears — 5-minute auto-off timer starts ticking.",
        "kind": "multi",
        "ops": [
            {"kind": "mqtt", "topic": "house/front/door", "payload": "OFF"},
            {"kind": "mqtt", "topic": "house/hall/motion", "payload": "OFF"},
        ],
        "expect": {"binary_sensor.front_door": "off", "binary_sensor.hall_motion": "off"},
    },
    {
        "id": "evening_retrigger_restart",
        "sim_min": 18 * 60 + 10,
        "title": "Second Hall Pass (+3m) — Restart Mode",
        "room": "hallway",
        "detail": "Advance +180s then motion fires & clears again — `mode: restart` cancels Timer #1 and starts fresh 5-min Timer #2!",
        "kind": "multi",
        "ops": [
            {"kind": "advance", "seconds": 180},
            {"kind": "mqtt", "topic": "house/hall/motion", "payload": "ON"},
            {"kind": "mqtt", "topic": "house/hall/motion", "payload": "OFF"},
        ],
        "expect": {"binary_sensor.hall_motion": "off", "switch.hall_lamp": "on"},
    },
    {
        "id": "evening_timer_2_expires",
        "sim_min": 18 * 60 + 15,
        "title": "Restarted Timer #2 Expires → Lamp OFF",
        "room": "hallway",
        "detail": "Advance +305s — Hall Lamp turns OFF right on schedule after the restarted countdown.",
        "kind": "advance",
        "seconds": 305,
        "expect": {"switch.hall_lamp": "off"},
    },
    {
        "id": "late_evening_temp",
        "sim_min": 21 * 60 + 15,
        "title": "Cool Night Air (19.6°C)",
        "room": "porch",
        "detail": "Nighttime porch temperature settles at 19.6°C while living room lamp stays cozy.",
        "kind": "mqtt",
        "topic": "house/porch/temp",
        "payload": "19.6",
        "expect": {"sensor.porch_temp": "19.6"},
    },
    {
        "id": "goodnight",
        "sim_min": 22 * 60 + 45,
        "title": "Goodnight Sweep — All Off",
        "room": "living",
        "detail": "Event `goodnight` fires — coordinated automation sweeps all house switches OFF.",
        "kind": "event",
        "event_type": "goodnight",
        "expect": {"switch.living_lamp": "off", "switch.hall_lamp": "off", "switch.coffee_maker": "off", "switch.porch_fan": "off"},
    },
    {
        "id": "midnight_hall_trip",
        "sim_min": 23 * 60 + 28,
        "title": "Late-Night Hallway Motion",
        "room": "hallway",
        "detail": "Quick midnight trip down the hall — Hall Lamp wakes immediately.",
        "kind": "mqtt",
        "topic": "house/hall/motion",
        "payload": "ON",
        "expect": {"binary_sensor.hall_motion": "on", "switch.hall_lamp": "on"},
    },
    {
        "id": "midnight_hall_clear",
        "sim_min": 23 * 60 + 30,
        "title": "Back to Sleep (5m Auto-Off)",
        "room": "hallway",
        "detail": "Motion clears and +305s later the Hall Lamp shuts off — quiet house through midnight.",
        "kind": "multi",
        "ops": [
            {"kind": "mqtt", "topic": "house/hall/motion", "payload": "OFF"},
            {"kind": "advance", "seconds": 305},
        ],
        "expect": {"binary_sensor.hall_motion": "off", "switch.hall_lamp": "off"},
    },
]


def compile_forth_hub_bundle(workdir: pathlib.Path) -> tuple[pathlib.Path, dict]:
    """Compile automations + 7 MQTT Discovery devices + DST table into MFB1+CFG2."""
    auto_p = workdir / "automations.yaml"
    dev_p = workdir / "devices.json"
    rom_p = workdir / "day_hub.mfb"
    auto_p.write_text(yaml.safe_dump(DAY_AUTOMATIONS, sort_keys=False))
    devs = [{"topic": topic, "payload": payload} for topic, payload in DISCOVERY]
    dev_p.write_text(json.dumps(devs, indent=2))
    res = subprocess.run(
        [
            str(FORTH_CC),
            str(auto_p),
            str(rom_p),
            "--devices",
            str(dev_p),
            "--tz",
            "America/Denver",
            "--json",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    return rom_p, json.loads(res.stdout)


async def _wait_http_ready(base_url: str, token: str, proc: subprocess.Popen, log: pathlib.Path, timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout
    headers = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=headers) as sess:
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"forth-ha exited early ({proc.returncode}):\n{procs.log_tail(log)}")
            try:
                async with sess.get(f"{base_url}/api/", timeout=aiohttp.ClientTimeout(total=1.0)) as r:
                    if r.status == 200:
                        return
            except Exception:
                pass
            await asyncio.sleep(0.02)
    raise RuntimeError(f"forth-ha not ready after {timeout}s:\n{procs.log_tail(log)}")


async def start_forth_hub_target(workdir: pathlib.Path, mqtt_port: int, rom_path: pathlib.Path) -> targets.Target:
    """Boot forth-ha in strict Runtime-Only MARGE_BUNDLE mode (0 YAML, 0 TZDB)."""
    http_port = procs.free_port()
    token = "dev"
    cfg_dir = workdir / "empty_cfg"
    cfg_dir.mkdir(parents=True, exist_ok=True)
    log_path = workdir / "forth_hub.log"
    env = dict(os.environ)
    env.update(
        {
            "MARGE_TOKEN": token,
            "MARGE_HTTP_PORT": str(http_port),
            "MARGE_MQTT_HOST": "127.0.0.1",
            "MARGE_MQTT_PORT": str(mqtt_port),
            "MARGE_CONFIG_DIR": str(cfg_dir),
            "MARGE_BUNDLE": str(rom_path),
            "MARGE_TEST_CLOCK": "advanceable",
        }
    )
    proc = procs.spawn([str(FORTH_HUB_BIN)], log_path, env=env)
    base_url = f"http://127.0.0.1:{http_port}"
    await _wait_http_ready(base_url, token, proc, log_path)
    return targets.Target(
        "forth_hub",
        base_url,
        token,
        proc,
        log_path,
        cmd=[str(FORTH_HUB_BIN)],
        env=env,
    )


class DayRunner:
    def __init__(self, engine_id: str, hub_bundle: pathlib.Path | None = None) -> None:
        self.engine_id = engine_id
        self.hub_bundle = hub_bundle
        self.workdir = pathlib.Path(tempfile.mkdtemp(prefix=f"oracle-day-rec-{engine_id}-"))
        self.workdir.chmod(0o755)
        self.broker = None
        self.target = None
        self.http: aiohttp.ClientSession | None = None
        self.ws: aiohttp.ClientWebSocketResponse | None = None
        self.mq: aiomqtt.Client | None = None
        self.states: dict[str, str] = {}
        self.mqtt_out: list[dict] = []
        self._own: list[tuple[str, bytes]] = []
        self._wake = asyncio.Event()
        self._tasks: list[asyncio.Task] = []
        self.boot_ms: float = 0.0
        self.peak_rss_mb: float = 0.0

    async def boot(self) -> None:
        self.broker, mqtt_port = await procs.start_broker(self.workdir)
        self.mq = aiomqtt.Client("127.0.0.1", mqtt_port, identifier=f"day-rec-{self.engine_id}")
        await self.mq.__aenter__()
        await self.mq.subscribe("#")

        cfg = {"automations": DAY_AUTOMATIONS}
        t0 = time.perf_counter()
        if self.engine_id == "forth":
            self.target = await start_forth_target(self.workdir, mqtt_port, cfg, clock=True)
        elif self.engine_id == "forth_hub":
            assert self.hub_bundle is not None
            self.target = await start_forth_hub_target(self.workdir, mqtt_port, self.hub_bundle)
        elif self.engine_id == "marge":
            self.target = await targets.start_marge(self.workdir, mqtt_port, cfg, clock=True)
        else:
            self.target = await targets.start_ha(self.workdir, mqtt_port, cfg, clock=True)
        self.boot_ms = round((time.perf_counter() - t0) * 1000.0, 2)

        self.http = aiohttp.ClientSession(headers={"Authorization": f"Bearer {self.target.token}"})
        self.ws = await self.http.ws_connect(f"{self.target.base_url}/api/websocket", max_msg_size=0)
        await self.ws.receive_json()
        await self.ws.send_json({"type": "auth", "access_token": self.target.token})
        await self.ws.receive_json()
        await self.ws.send_json({"id": 1, "type": "subscribe_events"})
        await self.ws.receive_json()

        self._tasks = [asyncio.create_task(self._pump_ws()), asyncio.create_task(self._pump_mq())]
        await self.wait_until(
            lambda: any(m["topic"] == "homeassistant/status" and m["payload"] == "online" for m in self.mqtt_out),
            15.0,
        )

        expected = {
            "binary_sensor.hall_motion",
            "binary_sensor.front_door",
            "sensor.porch_temp",
            "switch.hall_lamp",
            "switch.porch_fan",
            "switch.coffee_maker",
            "switch.living_lamp",
        }
        if self.engine_id == "forth_hub":
            # Runtime-Only Forth Hub ALREADY loaded all 7 devices from CFG2 (0 MQTT Discovery on wire!)
            await self.refresh_states()
            if not expected.issubset(self.states.keys()):
                raise RuntimeError(f"forth_hub missing CFG2 entities: {expected - set(self.states.keys())}")
        else:
            # Discover all 7 entities over MQTT
            for topic, payload in DISCOVERY:
                await self.publish(topic, payload)
            await self.wait_until(lambda: expected.issubset(self.states.keys()), 10.0)

        # Seed initial 06:00 states (retained so debounced subscribers always catch up)
        await self.publish("house/hall/motion", "OFF", retain=True)
        await self.publish("house/front/door", "OFF", retain=True)
        await self.publish("house/porch/temp", "18.8", retain=True)
        await self.http.post(
            f"{self.target.base_url}/api/services/switch/turn_off",
            json={"entity_id": ["switch.hall_lamp", "switch.porch_fan", "switch.coffee_maker", "switch.living_lamp"]},
        )
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if (
                self.states.get("binary_sensor.hall_motion") == "off"
                and self.states.get("binary_sensor.front_door") == "off"
                and self.states.get("sensor.porch_temp") == "18.8"
                and self.states.get("switch.hall_lamp") == "off"
                and self.states.get("switch.porch_fan") == "off"
                and self.states.get("switch.coffee_maker") == "off"
                and self.states.get("switch.living_lamp") == "off"
            ):
                break
            await self.publish("house/hall/motion", "OFF")
            await self.publish("house/front/door", "OFF")
            await self.publish("house/porch/temp", "18.8")
            await asyncio.sleep(0.15)
        await self.refresh_states()

    async def _pump_ws(self) -> None:
        try:
            async for msg in self.ws:
                if msg.type != aiohttp.WSMsgType.TEXT:
                    break
                m = json.loads(msg.data)
                if m.get("type") == "event":
                    ev = m["event"]
                    if ev.get("event_type") == "state_changed":
                        eid = ev["data"].get("entity_id")
                        ns = ev["data"].get("new_state")
                        if eid and ns and normalize.in_scope(eid):
                            self.states[eid] = ns.get("state", "")
                    self._wake.set()
        except (asyncio.CancelledError, Exception):
            pass

    async def _pump_mq(self) -> None:
        try:
            async for m in self.mq.messages:
                t, p = str(m.topic), bytes(m.payload or b"")
                if (t, p) in self._own:
                    self._own.remove((t, p))
                    continue
                self.mqtt_out.append({"topic": t, "payload": p.decode("utf-8", "replace")})
                self._wake.set()
        except (asyncio.CancelledError, Exception):
            pass

    async def publish(self, topic: str, payload: Any, retain: bool = False) -> None:
        data = payload if isinstance(payload, str) else json.dumps(payload, separators=(",", ":"))
        self._own.append((topic, data.encode()))
        await self.mq.publish(topic, data, retain=retain)

    async def wait_until(self, pred, timeout: float = 5.0) -> bool:
        deadline = time.monotonic() + timeout
        while not pred():
            left = deadline - time.monotonic()
            if left <= 0:
                return False
            self._wake.clear()
            if pred():
                return True
            try:
                await asyncio.wait_for(self._wake.wait(), min(left, 0.05))
            except asyncio.TimeoutError:
                pass
        return True

    async def refresh_states(self) -> None:
        async with self.http.get(f"{self.target.base_url}/api/states") as r:
            if r.status == 200:
                arr = await r.json()
                self.states = {
                    it["entity_id"]: it["state"]
                    for it in arr
                    if normalize.in_scope(it["entity_id"])
                }
        rss = read_rss_mb(self.target.proc.pid)
        self.peak_rss_mb = max(self.peak_rss_mb, rss)

    async def _exec_op(self, op: dict) -> None:
        k = op["kind"]
        if k == "mqtt":
            await self.publish(op["topic"], op["payload"])
            # Ensure sequential MQTT ops in a multi-op step settle before next op
            if op["topic"] == "house/hall/motion":
                want = "on" if op["payload"] == "ON" else "off"
                await self.wait_until(lambda w=want: self.states.get("binary_sensor.hall_motion") == w, 5.0)
        elif k == "service":
            async with self.http.post(
                f"{self.target.base_url}/api/services/{op['domain']}/{op['service']}",
                json={"entity_id": op["entity_id"]},
            ) as r:
                await r.read()
        elif k == "event":
            async with self.http.post(f"{self.target.base_url}/api/events/{op['event_type']}", json={}) as r:
                await r.read()
        elif k == "advance":
            async with self.http.post(
                f"{self.target.base_url}/api/oracle_clock/advance",
                json={"seconds": op["seconds"]},
            ) as r:
                await r.read()

    async def run_event(self, ev: dict) -> dict:
        mq_before = len(self.mqtt_out)
        t0 = time.perf_counter()
        if ev["kind"] == "multi":
            for op in ev["ops"]:
                await self._exec_op(op)
        else:
            await self._exec_op(ev)
        expect = ev.get("expect", {})
        ok = await self.wait_until(
            lambda: all(self.states.get(k) == v for k, v in expect.items()),
            timeout=6.0,
        )
        lat_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        rss = read_rss_mb(self.target.proc.pid)
        self.peak_rss_mb = max(self.peak_rss_mb, rss)
        fstats = await fetch_forth_stats(self.target.base_url) if self.engine_id in ("forth", "forth_hub") else None
        return {
            "ok": ok,
            "latency_ms": lat_ms,
            "rss_mb": rss,
            "states": dict(self.states),
            "mqtt_out": self.mqtt_out[mq_before:],
            "forth_stats": fstats,
        }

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


async def main() -> None:
    await targets.ensure_ha_template()
    _, forth_listing, forth_compile = compile_forth_yaml(DAY_AUTOMATIONS)
    bundle_dir = pathlib.Path(tempfile.mkdtemp(prefix="oracle-day-bundle-"))
    hub_bundle_path, forth_hub_compile = compile_forth_hub_bundle(bundle_dir)
    sha = subprocess.check_output(["git", "rev-parse", "--short", "HEAD"], cwd=REPO, text=True).strip()

    runners = {
        "forth": DayRunner("forth"),
        "forth_hub": DayRunner("forth_hub", hub_bundle=hub_bundle_path),
        "marge": DayRunner("marge"),
        "ha": DayRunner("ha"),
    }
    try:
        print("Booting all 4 real engines concurrently (HA, Marge Rust, Forth Hub CFG2, Forth Rules)...", flush=True)
        await asyncio.gather(*(r.boot() for r in runners.values()))

        initial_states = {}
        engine_meta = {}
        for eid, r in runners.items():
            fstats = await fetch_forth_stats(r.target.base_url) if eid in ("forth", "forth_hub") else None
            rss = read_rss_mb(r.target.proc.pid)
            initial_states[eid] = dict(r.states)
            if eid == "forth":
                bin_bytes = FORTH_BIN.stat().st_size
            elif eid == "forth_hub":
                bin_bytes = FORTH_HUB_BIN.stat().st_size
            elif eid == "marge":
                bin_bytes = MARGE_BIN.stat().st_size
            else:
                bin_bytes = compute_ha_venv_bytes()
            engine_meta[eid] = {
                "boot_ms": r.boot_ms,
                "initial_rss_mb": rss,
                "binary_bytes": bin_bytes,
                "forth_stats": fstats,
            }
            print(f"  {eid:10s}: boot={r.boot_ms:7.1f} ms  rss={rss:6.2f} MB", flush=True)

        recorded_events = []
        for ev in DAY_EVENTS:
            f_res, fh_res, m_res, h_res = await asyncio.gather(
                runners["forth"].run_event(ev),
                runners["forth_hub"].run_event(ev),
                runners["marge"].run_event(ev),
                runners["ha"].run_event(ev),
            )
            match = (
                (f_res["states"] == h_res["states"])
                and (fh_res["states"] == h_res["states"])
                and (m_res["states"] == h_res["states"])
            )
            hh, mm = divmod(ev["sim_min"], 60)
            print(
                f"  {hh:02d}:{mm:02d} {ev['id']:28s} "
                f"HA={h_res['latency_ms']:5.2f}ms  Marge={m_res['latency_ms']:5.2f}ms  "
                f"Hub={fh_res['latency_ms']:5.2f}ms  Rules={f_res['latency_ms']:5.2f}ms  "
                f"match={'YES' if match else 'NO'}",
                flush=True,
            )
            if not match:
                print(f"    MISMATCH ha={h_res['states']}", flush=True)
                print(f"    MISMATCH fh={fh_res['states']}", flush=True)
                print(f"    MISMATCH f ={f_res['states']}", flush=True)
            recorded_events.append({
                "id": ev["id"],
                "sim_min": ev["sim_min"],
                "time_str": f"{hh:02d}:{mm:02d}",
                "title": ev["title"],
                "room": ev["room"],
                "detail": ev["detail"],
                "match": match,
                "engines": {
                    "ha": h_res,
                    "marge": m_res,
                    "forth_hub": fh_res,
                    "forth": f_res,
                },
            })

        for eid, r in runners.items():
            engine_meta[eid]["peak_rss_mb"] = r.peak_rss_mb
            if eid in ("forth", "forth_hub"):
                engine_meta[eid]["final_forth_stats"] = await fetch_forth_stats(r.target.base_url)

        payload = {
            "recorded_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "git_sha": sha,
            "ha_version": targets.HA_VERSION,
            "yaml": yaml.safe_dump({"automations": DAY_AUTOMATIONS}, sort_keys=False),
            "forth_listing": forth_listing,
            "forth_compile": forth_compile,
            "forth_hub_compile": forth_hub_compile,
            "engines": engine_meta,
            "initial_states": initial_states,
            "events": recorded_events,
        }
        OUT_PATH.parent.mkdir(parents=True, exist_ok=True)
        OUT_PATH.write_text(json.dumps(payload, indent=1))
        print(f"Wrote {OUT_PATH} ({OUT_PATH.stat().st_size:,} bytes)", flush=True)
    finally:
        await asyncio.gather(*(r.close() for r in runners.values()), return_exceptions=True)
        shutil.rmtree(bundle_dir, ignore_errors=True)


if __name__ == "__main__":
    asyncio.run(main())

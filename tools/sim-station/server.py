"""Marge 3-Way Simulation Station backend.

Runs Home Assistant (Python), Marge (Rust), and Marge-Forth (C99 VM) side by
side against isolated Mosquitto brokers, streaming live reaction times, memory
usage, Forth VM telemetry, and Home Assistant oracle equivalence verdicts over
SSE/REST to the browser dashboard.
"""
from __future__ import annotations

import asyncio
import contextlib
import json
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from typing import Any

import aiohttp
from aiohttp import web
import aiomqtt
import yaml

REPO = pathlib.Path(__file__).resolve().parents[2]
ORACLE_DIR = REPO / "oracle"
sys.path.insert(0, str(ORACLE_DIR / "src"))

from oracle import diff as odiff  # noqa: E402
from oracle import driver, normalize, procs, targets  # noqa: E402

STATIC_DIR = pathlib.Path(__file__).resolve().parent / "static"
FORTH_BIN = REPO / "forth" / "marge-forth"
FORTH_CC = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"
MARGE_BIN = REPO / "target" / "release" / "marge"

SHOWCASE_SCENARIOS = [
    ("automation_motion_light", "Motion Sensor -> Hall Lamp"),
    ("automation_delay", "Delayed Automations (Single & Restart)"),
    ("mqtt_sensors", "MQTT Sensors, Templates & Availability"),
    ("mqtt_switch", "MQTT Switches (Confirmed & Optimistic)"),
    ("states_api", "REST & WebSocket State Machine"),
]

SANDBOX_AUTOMATIONS = [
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
]

SANDBOX_DISCOVERY = [
    (
        "homeassistant/binary_sensor/hall_motion/config",
        {
            "name": "Hall Motion",
            "unique_id": "sim_hall_motion",
            "state_topic": "house/hall/motion",
            "device_class": "motion",
        },
    ),
    (
        "homeassistant/binary_sensor/front_door/config",
        {
            "name": "Front Door",
            "unique_id": "sim_front_door",
            "state_topic": "house/front/door",
            "device_class": "door",
        },
    ),
    (
        "homeassistant/sensor/porch_temp/config",
        {
            "name": "Porch Temp",
            "unique_id": "sim_porch_temp",
            "state_topic": "house/porch/temp",
            "unit_of_measurement": "°C",
            "device_class": "temperature",
        },
    ),
    (
        "homeassistant/switch/hall_lamp/config",
        {
            "name": "Hall Lamp",
            "unique_id": "sim_hall_lamp",
            "command_topic": "house/hall/lamp/set",
        },
    ),
    (
        "homeassistant/switch/porch_fan/config",
        {
            "name": "Porch Fan",
            "unique_id": "sim_porch_fan",
            "command_topic": "house/porch/fan/set",
        },
    ),
]


def read_rss_mb(pid: int) -> float:
    try:
        for line in pathlib.Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return round(int(line.split()[1]) / 1024.0, 2)
    except Exception:
        pass
    return 0.0


def fmt_bytes(n: int) -> str:
    if n >= 1024 * 1024:
        return f"{n / (1024 * 1024):.1f} MB"
    if n >= 1024:
        return f"{n / 1024:.1f} KB"
    return f"{n} B"


def compile_forth_yaml(automations: list[dict]) -> tuple[bytes, str, dict]:
    with tempfile.TemporaryDirectory(prefix="forth-cc-") as tmp:
        d = pathlib.Path(tmp)
        ay = d / "automations.yaml"
        img = d / "image.mfb"
        fth = d / "image.fth"
        ay.write_text(yaml.safe_dump(automations, sort_keys=False))
        r = subprocess.run(
            [str(FORTH_CC), str(ay), str(img), "--fth", str(fth), "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        stats = json.loads(r.stdout.strip())
        return img.read_bytes(), fth.read_text(), stats


def compute_ha_venv_bytes() -> int:
    ha_venv = ORACLE_DIR / ".cache" / f"ha-{targets.HA_VERSION}" / "venv"
    if not ha_venv.exists():
        return 440_000_000
    try:
        out = subprocess.check_output(["du", "-sb", str(ha_venv)], text=True)
        return int(out.split()[0])
    except Exception:
        return 440_000_000


def load_approved_paths(scenario_name: str) -> list[str]:
    p = ORACLE_DIR / "approved-differences.yaml"
    if not p.exists():
        return []
    raw = yaml.safe_load(p.read_text()) or {}
    out = []
    for item in raw.get("approved", []):
        if item.get("scenario") in (None, "*", scenario_name):
            out.append(item.get("path", ""))
    return out


def filter_diffs(diffs: list[dict], approved_patterns: list[str]) -> list[dict]:
    import fnmatch
    kept = []
    for d in diffs:
        path = d["path"]
        if any(fnmatch.fnmatch(path, pat) for pat in approved_patterns if pat):
            continue
        kept.append(d)
    return kept


async def start_forth_target(
    workdir: pathlib.Path, mqtt_port: int, config: dict, clock: bool = False
) -> targets.Target:
    autos = config.get("automations", [])
    img_path = workdir / "image.mfb"
    fth_path = workdir / "image.fth"
    if autos:
        img_bytes, fth_text, _ = compile_forth_yaml(autos)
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
    }
    if clock:
        env["MARGE_TEST_CLOCK"] = "advanceable"
    if img_path.exists():
        env["MARGE_FORTH_IMAGE"] = str(img_path)
        env["MARGE_FORTH_LISTING"] = str(fth_path)
    log = workdir / "marge-forth.log"
    t0 = time.monotonic()
    proc = procs.spawn([str(FORTH_BIN)], log, env=env)
    tgt = targets.Target(
        "marge-forth",
        f"http://127.0.0.1:{http_port}",
        tok,
        proc,
        log,
        cmd=[str(FORTH_BIN)],
        env=env,
    )
    await targets._wait_running(tgt, 15.0)
    tgt.boot_s = round(time.monotonic() - t0, 4)
    return tgt


async def fetch_forth_stats(base_url: str, token: str = "dev") -> dict | None:
    try:
        headers = {"Authorization": f"Bearer {token}"}
        async with aiohttp.ClientSession(headers=headers) as s:
            async with s.get(f"{base_url}/api/forth/stats", timeout=aiohttp.ClientTimeout(total=2)) as r:
                if r.status == 200:
                    return await r.json()
    except Exception:
        pass
    return None


class InstrumentedSession(driver.Session):
    """Subclass of oracle.driver.Session that reports per-step telemetry live."""

    def __init__(self, target, mqtt_port, scenario, workdir, engine_id, on_step):
        super().__init__(target, mqtt_port, scenario, workdir)
        self.engine_id = engine_id
        self.on_step = on_step
        self.step_records: list[dict] = []
        self.peak_rss_mb: float = 0.0

    async def play(self) -> dict:
        from datetime import UTC, datetime, timedelta
        from zoneinfo import ZoneInfo

        boot_mqtt = self._drain_mqtt()
        self._drain_events()
        idle = procs.usage(self.target.proc.pid)
        steps = []
        total_steps = len(self.scenario["steps"])
        self.peak_rss_mb = max(self.peak_rss_mb, idle["rss_mb"])
        zone = ZoneInfo(self.scenario.get("config", {}).get("time_zone", "UTC"))
        moved_by = timedelta(0)
        begun = None

        for i, step in enumerate(self.scenario["steps"]):
            sid = step.get("id", f"step{i}")
            quiet = 0.06
            response = None
            started = time.monotonic()
            if begun is None and not step.get("mqtt", {}).get("topic", "").startswith("homeassistant/"):
                begun = started

            kind = "other"
            for k in ("mqtt", "rest", "ws", "advance", "wait", "restart", "config", "broker"):
                if k in step:
                    kind = k
                    break

            if "mqtt" in step:
                m = step["mqtt"]
                await self.publish(m["topic"], m.get("payload", ""), m.get("retain", False), m.get("qos", 0))
                if m["topic"].startswith("homeassistant/"):
                    quiet = 0.3
            elif "rest" in step:
                r = step["rest"]
                response = await self.rest(r.get("method", "GET"), r["path"], r.get("body"))
            elif "ws" in step:
                res = await self.ws_command(step["ws"])
                response = {k: v for k, v in res.items() if k not in ("id", "type")}
            elif "wait" in step:
                await asyncio.sleep(float(step["wait"]))
            elif "advance" in step:
                seconds = driver.seconds_to_advance(sid, step["advance"], (datetime.now(UTC) + moved_by).astimezone(zone))
                moved_by += timedelta(seconds=seconds)
                moved = await self.rest("POST", "/api/oracle_clock/advance", {"seconds": seconds})
                if moved["status"] != 200:
                    raise RuntimeError(f"step {sid}: target did not move clock: {moved}")
            elif "config" in step:
                targets.rewrite_config(self.target.config_dir, step["config"])
            else:
                raise ValueError(f"step {sid}: unsupported step {sorted(step)}")

            acked = await self.barrier(quiet)
            if "advance" in step:
                driver.check_margin(sid, acked - begun)
            # Reaction latency is time from sending step until target acked the barrier
            # (excluding the post-ack quiet window!).
            lat_ms = round((acked - started) * 1000.0, 2)
            if not {"wait", "advance", "broker", "restart", "config"} & set(step):
                self.latencies.append(lat_ms)

            ev_list = self._drain_events()
            mq_list = self._drain_mqtt()
            rss = read_rss_mb(self.target.proc.pid)
            self.peak_rss_mb = max(self.peak_rss_mb, rss)

            sc_count = sum(1 for e in ev_list if e.get("event_type") == "state_changed" and normalize.in_scope(e.get("data", {}).get("entity_id", "")))
            mq_count = sum(1 for m in mq_list if not m["topic"].startswith(driver.SYNC_TOPIC))

            step_info = {
                "engine": self.engine_id,
                "step_index": i,
                "step_count": total_steps,
                "step_id": sid,
                "kind": kind,
                "latency_ms": lat_ms,
                "rss_mb": rss,
                "state_changes": sc_count,
                "mqtt_out": mq_count,
            }
            self.step_records.append(step_info)
            steps.append({
                "id": sid,
                "action": {k: v for k, v in step.items() if k != "id"},
                "response": response,
                "events": ev_list,
                "mqtt": mq_list,
            })
            if self.on_step:
                await self.on_step(step_info)

        final = await self.rest("GET", "/api/states")
        use = procs.usage(self.target.proc.pid)
        self.peak_rss_mb = max(self.peak_rss_mb, use["peak_rss_mb"])
        metrics = {
            "boot_s": self.target.boot_s,
            "idle_rss_mb": idle["rss_mb"],
            "peak_rss_mb": self.peak_rss_mb,
            "cpu_s": use["cpu_s"],
            "step_median_ms": round(statistics.median(self.latencies), 2) if self.latencies else 0.0,
            "step_max_ms": round(max(self.latencies), 2) if self.latencies else 0.0,
        }
        return {
            "boot_mqtt": boot_mqtt,
            "steps": steps,
            "final_states": final["body"],
            "metrics": metrics,
            "config_dir": str(self.target.config_dir) if self.target.config_dir else None,
        }


# =========================================================================
# Live 3-Engine House Sandbox
# =========================================================================


@dataclass
class SandboxEngine:
    engine_id: str
    workdir: pathlib.Path
    broker: subprocess.Popen
    mqtt_port: int
    target: targets.Target
    http: aiohttp.ClientSession
    ws: aiohttp.ClientWebSocketResponse
    mq: aiomqtt.Client
    boot_ms: float = 0.0
    last_latency_ms: float = 0.0
    rss_mb: float = 0.0
    states: dict[str, str] = field(default_factory=dict)
    forth_stats: dict | None = None
    _ws_task: asyncio.Task | None = None
    _mq_task: asyncio.Task | None = None
    _events: list[dict] = field(default_factory=list)
    _mqtt_out: list[dict] = field(default_factory=list)
    _own_mqtt: list[tuple[str, bytes]] = field(default_factory=list)
    _wake: asyncio.Event = field(default_factory=asyncio.Event)

    async def start_pumps(self) -> None:
        self._ws_task = asyncio.create_task(self._pump_ws())
        self._mq_task = asyncio.create_task(self._pump_mq())

    async def _pump_ws(self) -> None:
        try:
            async for msg in self.ws:
                if msg.type != aiohttp.WSMsgType.TEXT:
                    break
                m = json.loads(msg.data)
                if m.get("type") == "event":
                    ev = m["event"]
                    self._events.append(ev)
                    if ev.get("event_type") == "state_changed":
                        eid = ev["data"].get("entity_id")
                        ns = ev["data"].get("new_state")
                        if eid and ns and normalize.in_scope(eid):
                            self.states[eid] = ns.get("state", "")
                    self._wake.set()
        except asyncio.CancelledError:
            pass
        except Exception:
            pass

    async def _pump_mq(self) -> None:
        try:
            async for m in self.mq.messages:
                t, p = str(m.topic), bytes(m.payload or b"")
                if (t, p) in self._own_mqtt:
                    self._own_mqtt.remove((t, p))
                    continue
                self._mqtt_out.append({"topic": t, "payload": p.decode("utf-8", "replace")})
                self._wake.set()
        except asyncio.CancelledError:
            pass
        except Exception:
            pass

    async def publish(self, topic: str, payload: Any, retain: bool = False) -> None:
        data = payload if isinstance(payload, str) else json.dumps(payload, separators=(",", ":"))
        self._own_mqtt.append((topic, data.encode()))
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
        try:
            async with self.http.get(f"{self.target.base_url}/api/states") as r:
                if r.status == 200:
                    arr = await r.json()
                    self.states = {
                        item["entity_id"]: item["state"]
                        for item in arr
                        if normalize.in_scope(item["entity_id"])
                    }
        except Exception:
            pass
        self.rss_mb = read_rss_mb(self.target.proc.pid)
        if self.engine_id == "forth":
            self.forth_stats = await fetch_forth_stats(self.target.base_url)

    async def stop(self) -> None:
        for t in (self._ws_task, self._mq_task):
            if t:
                t.cancel()
                with contextlib.suppress(asyncio.CancelledError, Exception):
                    await t
        with contextlib.suppress(Exception):
            await self.ws.close()
        with contextlib.suppress(Exception):
            await self.http.close()
        with contextlib.suppress(Exception):
            await self.mq.__aexit__(None, None, None)
        with contextlib.suppress(Exception):
            await self.target.stop()
        with contextlib.suppress(Exception):
            await procs.stop(self.broker)
        shutil.rmtree(self.workdir, ignore_errors=True)


class SandboxManager:
    def __init__(self) -> None:
        self.status: str = "stopped"
        self.engines: dict[str, SandboxEngine] = {}
        self.log: list[dict] = []
        self._lock = asyncio.Lock()
        self.yaml_text = yaml.safe_dump(SANDBOX_AUTOMATIONS, sort_keys=False)
        _, self.forth_listing, self.forth_compile = compile_forth_yaml(SANDBOX_AUTOMATIONS)

    async def _boot_one(self, engine_id: str) -> SandboxEngine:
        workdir = pathlib.Path(tempfile.mkdtemp(prefix=f"oracle-sim-sandbox-{engine_id}-"))
        broker, mqtt_port = await procs.start_broker(workdir)
        mq = aiomqtt.Client("127.0.0.1", mqtt_port, identifier=f"sim-sb-{engine_id}")
        await mq.__aenter__()
        await mq.subscribe("#")

        cfg = {"automations": SANDBOX_AUTOMATIONS}
        t0 = time.perf_counter()
        if engine_id == "forth":
            tgt = await start_forth_target(workdir, mqtt_port, cfg, clock=False)
        elif engine_id == "marge":
            tgt = await targets.start_marge(workdir, mqtt_port, cfg, clock=False)
        else:
            tgt = await targets.start_ha(workdir, mqtt_port, cfg, clock=False)
        boot_ms = round((time.perf_counter() - t0) * 1000.0, 1)

        http = aiohttp.ClientSession(headers={"Authorization": f"Bearer {tgt.token}"})
        ws = await http.ws_connect(f"{tgt.base_url}/api/websocket", max_msg_size=0)
        await ws.receive_json()  # auth_required
        await ws.send_json({"type": "auth", "access_token": tgt.token})
        await ws.receive_json()  # auth_ok
        await ws.send_json({"id": 1, "type": "subscribe_events"})
        await ws.receive_json()  # result

        eng = SandboxEngine(
            engine_id=engine_id,
            workdir=workdir,
            broker=broker,
            mqtt_port=mqtt_port,
            target=tgt,
            http=http,
            ws=ws,
            mq=mq,
            boot_ms=boot_ms,
        )
        await eng.start_pumps()

        # Wait for birth message
        await eng.wait_until(
            lambda: any(m["topic"] == "homeassistant/status" and m["payload"] == "online" for m in eng._mqtt_out),
            timeout=15.0,
        )
        # Discover all 5 house entities
        for topic, payload in SANDBOX_DISCOVERY:
            await eng.publish(topic, payload)

        # Wait until all 5 entities exist
        expected = {
            "binary_sensor.hall_motion",
            "binary_sensor.front_door",
            "sensor.porch_temp",
            "switch.hall_lamp",
            "switch.porch_fan",
        }
        await eng.wait_until(lambda: expected.issubset(eng.states.keys()), timeout=10.0)

        # Wait briefly for HA's debounced MQTT discovery subscriptions, then publish
        # initial sensor states (retained so late subscribers still receive them).
        await eng.publish("house/hall/motion", "OFF", retain=True)
        await eng.publish("house/front/door", "OFF", retain=True)
        await eng.publish("house/porch/temp", "21.5", retain=True)
        await eng.http.post(
            f"{tgt.base_url}/api/services/switch/turn_off",
            json={"entity_id": ["switch.hall_lamp", "switch.porch_fan"]},
        )
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if (
                eng.states.get("binary_sensor.hall_motion") == "off"
                and eng.states.get("binary_sensor.front_door") == "off"
                and eng.states.get("sensor.porch_temp") == "21.5"
                and eng.states.get("switch.hall_lamp") == "off"
                and eng.states.get("switch.porch_fan") == "off"
            ):
                break
            await eng.publish("house/hall/motion", "OFF")
            await eng.publish("house/front/door", "OFF")
            await eng.publish("house/porch/temp", "21.5")
            await asyncio.sleep(0.15)
        await eng.refresh_states()
        return eng

    async def start(self) -> dict:
        async with self._lock:
            if self.status == "running" and len(self.engines) == 3:
                return self.snapshot()
            await self._stop_unlocked()
            self.status = "starting"
            self.log.clear()
            try:
                forth_e, marge_e, ha_e = await asyncio.gather(
                    self._boot_one("forth"),
                    self._boot_one("marge"),
                    self._boot_one("ha"),
                )
                self.engines = {"forth": forth_e, "marge": marge_e, "ha": ha_e}
                self.status = "running"
            except Exception:
                await self._stop_unlocked()
                raise
            return self.snapshot()

    async def _stop_unlocked(self) -> None:
        if self.engines:
            await asyncio.gather(*(e.stop() for e in self.engines.values()), return_exceptions=True)
            self.engines.clear()
        self.status = "stopped"

    async def stop(self) -> dict:
        async with self._lock:
            await self._stop_unlocked()
            return self.snapshot()

    async def reboot(self) -> dict:
        async with self._lock:
            await self._stop_unlocked()
            self.status = "starting"
            forth_e, marge_e, ha_e = await asyncio.gather(
                self._boot_one("forth"),
                self._boot_one("marge"),
                self._boot_one("ha"),
            )
            self.engines = {"forth": forth_e, "marge": marge_e, "ha": ha_e}
            self.status = "running"
            res = {
                eid: {
                    "boot_ms": e.boot_ms,
                    "rss_mb": e.rss_mb,
                    "states": dict(e.states),
                    "forth_stats": e.forth_stats,
                }
                for eid, e in self.engines.items()
            }
            self.log.insert(
                0,
                {
                    "ts": time.strftime("%H:%M:%S"),
                    "action": "cold_reboot",
                    "label": "Cold Reboot All 3 Engines",
                    "ha_ms": res["ha"]["boot_ms"],
                    "marge_ms": res["marge"]["boot_ms"],
                    "forth_ms": res["forth"]["boot_ms"],
                },
            )
            self.log = self.log[:40]
            return {"results": res, "state": self.snapshot()}

    async def _do_action_one(self, e: SandboxEngine, action: str, value: Any) -> dict:
        ev_start = len(e._events)
        mq_start = len(e._mqtt_out)
        t0 = time.perf_counter()

        if action == "motion_on":
            expect_lamp = e.states.get("switch.hall_lamp") == "off"
            await e.publish("house/hall/motion", "ON")
            if expect_lamp:
                await e.wait_until(
                    lambda: e.states.get("binary_sensor.hall_motion") == "on"
                    and e.states.get("switch.hall_lamp") == "on",
                    timeout=5.0,
                )
            else:
                await e.wait_until(lambda: e.states.get("binary_sensor.hall_motion") == "on", timeout=5.0)
        elif action == "motion_off":
            await e.publish("house/hall/motion", "OFF")
            await e.wait_until(lambda: e.states.get("binary_sensor.hall_motion") == "off", timeout=5.0)
        elif action == "door_open":
            await e.publish("house/front/door", "ON")
            await e.wait_until(lambda: e.states.get("binary_sensor.front_door") == "on", timeout=5.0)
        elif action == "door_close":
            await e.publish("house/front/door", "OFF")
            await e.wait_until(lambda: e.states.get("binary_sensor.front_door") == "off", timeout=5.0)
        elif action == "temp":
            tval = f"{float(value):.1f}"
            try:
                prev_t: float | None = float(e.states.get("sensor.porch_temp", ""))
            except (TypeError, ValueError):
                prev_t = None
            new_t = float(tval)
            expect_fan_on = (prev_t is None or prev_t <= 28.0) and new_t > 28.0 and e.states.get("switch.porch_fan") == "off"
            expect_fan_off = (prev_t is None or prev_t >= 24.0) and new_t < 24.0 and e.states.get("switch.porch_fan") == "on"
            await e.publish("house/porch/temp", tval)
            if expect_fan_on:
                await e.wait_until(
                    lambda: e.states.get("sensor.porch_temp") == tval
                    and e.states.get("switch.porch_fan") == "on",
                    timeout=5.0,
                )
            elif expect_fan_off:
                await e.wait_until(
                    lambda: e.states.get("sensor.porch_temp") == tval
                    and e.states.get("switch.porch_fan") == "off",
                    timeout=5.0,
                )
            else:
                await e.wait_until(lambda: e.states.get("sensor.porch_temp") == tval, timeout=5.0)
        elif action in ("lamp_on", "lamp_off", "lamp_toggle", "fan_on", "fan_off", "fan_toggle"):
            eid = "switch.hall_lamp" if action.startswith("lamp_") else "switch.porch_fan"
            svc = "turn_on" if action.endswith("_on") else ("turn_off" if action.endswith("_off") else "toggle")
            prev = e.states.get(eid)
            async with e.http.post(
                f"{e.target.base_url}/api/services/switch/{svc}", json={"entity_id": eid}
            ) as r:
                await r.read()
            if svc == "toggle" or (svc == "turn_on" and prev != "on") or (svc == "turn_off" and prev != "off"):
                await e.wait_until(lambda: e.states.get(eid) != prev, timeout=5.0)

        dt_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        e.last_latency_ms = dt_ms
        e.rss_mb = read_rss_mb(e.target.proc.pid)
        if e.engine_id == "forth":
            e.forth_stats = await fetch_forth_stats(e.target.base_url)

        return {
            "latency_ms": dt_ms,
            "rss_mb": e.rss_mb,
            "states": dict(e.states),
            "events_count": len(e._events) - ev_start,
            "mqtt_out": e._mqtt_out[mq_start:],
            "forth_stats": e.forth_stats,
        }

    async def action(self, action: str, value: Any = None) -> dict:
        async with self._lock:
            if self.status != "running":
                raise web.HTTPBadRequest(text="Sandbox is not running")
            f_res, m_res, h_res = await asyncio.gather(
                self._do_action_one(self.engines["forth"], action, value),
                self._do_action_one(self.engines["marge"], action, value),
                self._do_action_one(self.engines["ha"], action, value),
            )
            results = {"forth": f_res, "marge": m_res, "ha": h_res}
            label = f"{action} ({value}°C)" if action == "temp" else action
            self.log.insert(
                0,
                {
                    "ts": time.strftime("%H:%M:%S"),
                    "action": action,
                    "label": label,
                    "ha_ms": h_res["latency_ms"],
                    "marge_ms": m_res["latency_ms"],
                    "forth_ms": f_res["latency_ms"],
                },
            )
            self.log = self.log[:40]
            return {"action": action, "value": value, "results": results}

    async def _burst_one(self, e: SandboxEngine, count: int) -> dict:
        lats: list[float] = []
        peak_rss = e.rss_mb
        t_start = time.perf_counter()
        for i in range(count):
            # Alternate cleanly so every message produces a distinct state & triggers automations
            temp = f"{20.0 + (i % 13) * 1.0 + (0.1 if (i // 13) % 2 else 0.0):.1f}"
            t0 = time.perf_counter()
            await e.publish("house/porch/temp", temp)
            await e.wait_until(lambda tv=temp: e.states.get("sensor.porch_temp") == tv, timeout=5.0)
            lats.append((time.perf_counter() - t0) * 1000.0)
            if i % 20 == 0:
                peak_rss = max(peak_rss, read_rss_mb(e.target.proc.pid))
        total_ms = round((time.perf_counter() - t_start) * 1000.0, 2)
        # Allow any trailing threshold automation on the final reading to settle
        await asyncio.sleep(0.08)
        await e.refresh_states()
        peak_rss = max(peak_rss, e.rss_mb)
        s_lats = sorted(lats)
        p95 = s_lats[min(len(s_lats) - 1, int(len(s_lats) * 0.95))] if s_lats else 0.0
        return {
            "total_ms": total_ms,
            "throughput": round(count / (total_ms / 1000.0), 1) if total_ms > 0 else 0.0,
            "median_ms": round(statistics.median(lats), 2) if lats else 0.0,
            "p95_ms": round(p95, 2),
            "peak_rss_mb": peak_rss,
            "states": dict(e.states),
            "forth_stats": e.forth_stats,
        }

    async def burst(self, count: int) -> dict:
        count = max(10, min(300, int(count)))
        async with self._lock:
            if self.status != "running":
                raise web.HTTPBadRequest(text="Sandbox is not running")
            f_res, m_res, h_res = await asyncio.gather(
                self._burst_one(self.engines["forth"], count),
                self._burst_one(self.engines["marge"], count),
                self._burst_one(self.engines["ha"], count),
            )
            results = {"forth": f_res, "marge": m_res, "ha": h_res}
            self.log.insert(
                0,
                {
                    "ts": time.strftime("%H:%M:%S"),
                    "action": "burst",
                    "label": f"Burst {count} Sensor Readings",
                    "ha_ms": h_res["total_ms"],
                    "marge_ms": m_res["total_ms"],
                    "forth_ms": f_res["total_ms"],
                },
            )
            self.log = self.log[:40]
            return {"count": count, "results": results}

    def snapshot(self) -> dict:
        engs = {}
        for eid in ("ha", "marge", "forth"):
            e = self.engines.get(eid)
            if e:
                engs[eid] = {
                    "status": "running",
                    "boot_ms": e.boot_ms,
                    "rss_mb": e.rss_mb,
                    "last_latency_ms": e.last_latency_ms,
                    "states": dict(e.states),
                    "forth_stats": e.forth_stats,
                }
            else:
                engs[eid] = {
                    "status": self.status,
                    "boot_ms": 0.0,
                    "rss_mb": 0.0,
                    "last_latency_ms": 0.0,
                    "states": {},
                    "forth_stats": None,
                }
        return {
            "status": self.status,
            "engines": engs,
            "yaml": self.yaml_text,
            "forth_listing": self.forth_listing,
            "forth_compile": self.forth_compile,
            "log": self.log,
        }


# =========================================================================
# Web Server & SSE Scenario Race
# =========================================================================


class SimStationApp:
    def __init__(self) -> None:
        self.race_cache: dict[str, dict] = {}
        self.race_lock = asyncio.Lock()
        self.sandbox = SandboxManager()
        self.ha_venv_bytes = compute_ha_venv_bytes()
        self.marge_bytes = MARGE_BIN.stat().st_size if MARGE_BIN.exists() else 0
        self.forth_bytes = FORTH_BIN.stat().st_size if FORTH_BIN.exists() else 0
        self.scenarios_meta = self._load_scenarios()

    def _load_scenarios(self) -> dict[str, dict]:
        out = {}
        for sid, title in SHOWCASE_SCENARIOS:
            sp = ORACLE_DIR / "scenarios" / f"{sid}.yaml"
            sc = yaml.safe_load(sp.read_text())
            autos = sc.get("config", {}).get("automations", [])
            if autos:
                _, listing, comp = compile_forth_yaml(autos)
                yaml_preview = yaml.safe_dump({"automations": autos}, sort_keys=False)
            else:
                listing = "\\ No automations in this scenario — pure state machine & MQTT entity runtime.\n"
                comp = {
                    "automations": 0,
                    "triggers": 0,
                    "strings": 0,
                    "code_bytes": 0,
                    "string_pool_bytes": 0,
                    "rom_total_bytes": 0,
                }
                yaml_preview = sp.read_text()[:1800]
            out[sid] = {
                "id": sid,
                "title": title,
                "description": sc.get("description", ""),
                "step_count": len(sc.get("steps", [])),
                "yaml": yaml_preview,
                "forth_listing": listing,
                "forth_compile": comp,
                "_raw": sc,
            }
        return out

    async def handle_index(self, request: web.Request) -> web.StreamResponse:
        return web.FileResponse(STATIC_DIR / "index.html")

    async def handle_scenarios(self, request: web.Request) -> web.Response:
        items = []
        for sid, meta in self.scenarios_meta.items():
            items.append(
                {
                    "id": meta["id"],
                    "title": meta["title"],
                    "description": meta["description"],
                    "step_count": meta["step_count"],
                    "yaml": meta["yaml"],
                    "forth_listing": meta["forth_listing"],
                    "forth_compile": meta["forth_compile"],
                    "cached": self.race_cache.get(sid),
                }
            )
        return web.json_response(
            {
                "ha_version": targets.HA_VERSION,
                "binary_sizes": {
                    "ha": {"label": f"{fmt_bytes(self.ha_venv_bytes)} venv", "bytes": self.ha_venv_bytes},
                    "marge": {"label": f"{fmt_bytes(self.marge_bytes)} ELF", "bytes": self.marge_bytes},
                    "forth": {"label": f"{fmt_bytes(self.forth_bytes)} ELF", "bytes": self.forth_bytes},
                },
                "scenarios": items,
            }
        )

    async def handle_race_sse(self, request: web.Request) -> web.StreamResponse:
        sid = request.query.get("scenario", "automation_motion_light")
        if sid not in self.scenarios_meta:
            raise web.HTTPNotFound(text=f"Unknown scenario {sid}")
        meta = self.scenarios_meta[sid]
        sc = meta["_raw"]
        golden = json.loads((ORACLE_DIR / "golden" / f"{sid}.json").read_text())
        approved = load_approved_paths(sid)

        resp = web.StreamResponse(
            status=200,
            headers={
                "Content-Type": "text/event-stream",
                "Cache-Control": "no-cache",
                "Connection": "keep-alive",
                "X-Accel-Buffering": "no",
            },
        )
        await resp.prepare(request)

        write_lock = asyncio.Lock()

        async def send_sse(event: str, payload: dict) -> None:
            data = f"event: {event}\ndata: {json.dumps(payload)}\n\n".encode()
            async with write_lock:
                with contextlib.suppress(ConnectionResetError, RuntimeError):
                    await resp.write(data)

        await send_sse(
            "start",
            {
                "scenario": sid,
                "step_count": meta["step_count"],
                "engines": ["forth", "marge", "ha"],
            },
        )

        # Ensure HA template is cached before racing (no-op after first run)
        await targets.ensure_ha_template()

        clock = any("advance" in s or "away" in (s.get("restart") or {}) for s in sc["steps"])
        results: dict[str, dict] = {}
        step_timings: dict[str, list[dict]] = {}

        async def run_engine(engine_id: str) -> None:
            workdir = pathlib.Path(tempfile.mkdtemp(prefix=f"oracle-sim-race-{sid}-{engine_id}-"))
            broker = None
            session = None
            try:
                await send_sse(
                    "engine_status",
                    {"engine": engine_id, "phase": "booting", "message": "Booting engine & broker..."},
                )
                broker, mqtt_port = await procs.start_broker(workdir)
                session = InstrumentedSession(
                    None,
                    mqtt_port,
                    sc,
                    workdir,
                    engine_id,
                    on_step=lambda info: send_sse("step", info),
                )
                session.broker = broker
                await session.connect_observer()

                if engine_id == "forth":
                    tgt = await start_forth_target(workdir, mqtt_port, sc.get("config", {}), clock)
                    bin_bytes = self.forth_bytes
                elif engine_id == "marge":
                    tgt = await targets.start_marge(workdir, mqtt_port, sc.get("config", {}), clock)
                    bin_bytes = self.marge_bytes
                else:
                    tgt = await targets.start_ha(workdir, mqtt_port, sc.get("config", {}), clock)
                    bin_bytes = self.ha_venv_bytes

                session.target = tgt
                boot_ms = round(tgt.boot_s * 1000.0, 1)
                rss_boot = read_rss_mb(tgt.proc.pid)
                await send_sse(
                    "engine_status",
                    {
                        "engine": engine_id,
                        "phase": "running",
                        "boot_ms": boot_ms,
                        "rss_mb": rss_boot,
                        "message": f"Booted in {boot_ms} ms ({rss_boot} MB RSS)",
                    },
                )

                await session.open()
                t_play = time.perf_counter()
                raw = await session.play()
                total_ms = round((time.perf_counter() - t_play) * 1000.0, 2)

                forth_stats = None
                if engine_id == "forth":
                    forth_stats = await fetch_forth_stats(tgt.base_url)

                extra = set(sc.get("record_events", []))
                norm = normalize.normalize(raw, extra)
                raw_diffs = odiff.diff(golden["trace"], norm)
                diffs = filter_diffs(raw_diffs, approved)
                verdict = "MATCH" if len(diffs) == 0 else "DIFF"

                lats = [s["latency_ms"] for s in session.step_records]
                s_lats = sorted(lats)
                p95 = s_lats[min(len(s_lats) - 1, int(len(s_lats) * 0.95))] if s_lats else 0.0
                res = {
                    "engine": engine_id,
                    "verdict": verdict,
                    "diff_count": len(diffs),
                    "diff_summary": [
                        f"{d['path']}: exp {d['expected']} != act {d['actual']}" for d in diffs[:5]
                    ],
                    "boot_ms": boot_ms,
                    "rss_mb": raw["metrics"]["idle_rss_mb"],
                    "peak_rss_mb": raw["metrics"]["peak_rss_mb"],
                    "median_ms": raw["metrics"]["step_median_ms"],
                    "p95_ms": round(p95, 2),
                    "max_ms": raw["metrics"]["step_max_ms"],
                    "total_ms": total_ms,
                    "binary_bytes": bin_bytes,
                    "forth_stats": forth_stats,
                }
                results[engine_id] = res
                step_timings[engine_id] = session.step_records
                await send_sse("engine_done", res)
            except Exception as exc:
                err_res = {
                    "engine": engine_id,
                    "verdict": "ERROR",
                    "diff_count": 1,
                    "diff_summary": [str(exc)],
                    "boot_ms": 0.0,
                    "rss_mb": 0.0,
                    "peak_rss_mb": 0.0,
                    "median_ms": 0.0,
                    "p95_ms": 0.0,
                    "max_ms": 0.0,
                    "total_ms": 0.0,
                    "binary_bytes": 0,
                    "forth_stats": None,
                }
                results[engine_id] = err_res
                await send_sse("engine_done", err_res)
            finally:
                async def _cleanup() -> None:
                    if session is not None:
                        with contextlib.suppress(Exception):
                            await session.close()
                        with contextlib.suppress(Exception):
                            await session.disconnect_observer()
                        if session.target is not None:
                            with contextlib.suppress(Exception):
                                await session.target.stop()
                    if broker is not None:
                        with contextlib.suppress(Exception):
                            await procs.stop(broker)
                    shutil.rmtree(workdir, ignore_errors=True)
                with contextlib.suppress(Exception):
                    await asyncio.shield(_cleanup())

        async with self.race_lock:
            await asyncio.gather(
                run_engine("forth"),
                run_engine("marge"),
                run_engine("ha"),
            )

        # Merge per-step table
        merged_steps = []
        for idx, step in enumerate(sc["steps"]):
            kind = "other"
            for k in ("mqtt", "rest", "ws", "advance", "wait", "restart", "config", "broker"):
                if k in step:
                    kind = k
                    break
            row = {"step_index": idx, "step_id": step["id"], "kind": kind}
            for eid in ("ha", "marge", "forth"):
                recs = step_timings.get(eid, [])
                row[f"{eid}_ms"] = recs[idx]["latency_ms"] if idx < len(recs) else None
            merged_steps.append(row)

        summary = {"scenario": sid, "results": results, "steps": merged_steps}
        self.race_cache[sid] = summary
        await send_sse("complete", summary)
        with contextlib.suppress(Exception):
            await resp.write_eof()
        return resp

    async def handle_sandbox_state(self, request: web.Request) -> web.Response:
        return web.json_response(self.sandbox.snapshot())

    async def handle_sandbox_start(self, request: web.Request) -> web.Response:
        return web.json_response(await self.sandbox.start())

    async def handle_sandbox_action(self, request: web.Request) -> web.Response:
        data = await request.json()
        return web.json_response(await self.sandbox.action(data.get("action", ""), data.get("value")))

    async def handle_sandbox_burst(self, request: web.Request) -> web.Response:
        data = await request.json()
        return web.json_response(await self.sandbox.burst(data.get("count", 100)))

    async def handle_sandbox_reboot(self, request: web.Request) -> web.Response:
        return web.json_response(await self.sandbox.reboot())

    async def handle_sandbox_stop(self, request: web.Request) -> web.Response:
        return web.json_response(await self.sandbox.stop())

    async def on_shutdown(self, app: web.Application) -> None:
        await self.sandbox.stop()


def create_app() -> web.Application:
    sim = SimStationApp()
    app = web.Application()
    app.on_shutdown.append(sim.on_shutdown)
    app.router.add_get("/", sim.handle_index)
    app.router.add_get("/favicon.ico", lambda _req: web.Response(status=204))
    app.router.add_get("/api/scenarios", sim.handle_scenarios)
    app.router.add_get("/api/race", sim.handle_race_sse)
    app.router.add_get("/api/sandbox/state", sim.handle_sandbox_state)
    app.router.add_post("/api/sandbox/start", sim.handle_sandbox_start)
    app.router.add_post("/api/sandbox/action", sim.handle_sandbox_action)
    app.router.add_post("/api/sandbox/burst", sim.handle_sandbox_burst)
    app.router.add_post("/api/sandbox/reboot", sim.handle_sandbox_reboot)
    app.router.add_post("/api/sandbox/stop", sim.handle_sandbox_stop)
    app.router.add_static("/static", STATIC_DIR)
    return app


def main() -> None:
    host = os.environ.get("MARGE_SIM_HOST", "127.0.0.1")
    port = int(os.environ.get("MARGE_SIM_PORT", "8765"))
    print(f"Marge 3-Way Simulation Station listening on http://{host}:{port}", flush=True)
    web.run_app(create_app(), host=host, port=port, print=None)


if __name__ == "__main__":
    main()

"""Play one scenario against one target and capture everything observable.

Observation points: REST/WS responses, events on the WebSocket bus, MQTT
messages the target publishes, and the final /api/states snapshot.

Steps are separated by barriers rather than sleeps. After each step the
driver sends a marker through the same channels the step used (an MQTT
message to a sentinel sensor, then a bus event) and waits to see both come
back on the WebSocket, so the target has taken in everything the step sent.
Then it turns a sentinel switch on or off and waits to see the command on
the broker: that command leaves the target by the same queue as any
message the step caused, so those have reached the observer too.

A `restart` step stops the target with SIGTERM and starts it again with the
same configuration and storage, as a service manager would; `restart:
{kill: true}` ends it with SIGKILL instead, as a crash would, and `away:`
(what `advance` takes) is how much time passes while it is down. The WebSocket
is opened afresh once the target reports RUNNING; what it put on the bus
while booting is not observed, so the step's events and state changes are
only those after it settled. Its MQTT messages, which the driver sees
throughout, are kept, and the states it came back with show in later
steps and in the final snapshot.

A `config` step rewrites the named configuration files (`automations`,
`scripts`, `scenes`) in the target's configuration directory, as a user
editing them would; nothing reads them until a reload or a restart.

A `broker: down` step stops the broker, and `broker: up` starts it again on
the same port. While it is down only the event barrier runs, and steps that
need MQTT are refused. Coming back up waits for the target's birth message
and for the sync sensor to answer again, as when the session opened. A
restart while the broker is down waits only for RUNNING; the birth message
and the sync entities' discovery wait until the broker is back.
"""
from __future__ import annotations

import asyncio
import json
import statistics
import time
from datetime import UTC, datetime, timedelta
from datetime import time as dt_time
from pathlib import Path
from zoneinfo import ZoneInfo

import contextlib

import aiohttp
import aiomqtt

from . import procs
from .targets import STARTERS, Target, rewrite_config

# The real seconds a scenario that moves the clock may take, from its first
# step that is not discovery to its last `advance`. Real time adds to the
# moved clock, so scenarios keep each timer at least this far beyond an
# `advance` that must not reach it.
REAL_MARGIN = 10.0
WEEKDAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
CHANGES = ["clocks_forward", "clocks_back"]


SYNC_ENTITY = "sensor.oracle_sync"
SYNC_EVENT = "oracle_sync"
SYNC_TOPIC = "oracle/sync"
SYNC_CONFIG_TOPIC = "homeassistant/sensor/oracle_sync/config"
# The outbound marker: an optimistic switch whose commands go out on a topic
# under SYNC_TOPIC, so normalisation drops them with the inbound markers.
SYNC_OUT_ENTITY = "switch.oracle_sync_out"
SYNC_OUT_TOPIC = SYNC_TOPIC + "/out"
SYNC_OUT_CONFIG_TOPIC = "homeassistant/switch/oracle_sync_out/config"
BIRTH_TOPIC = "homeassistant/status"


class BarrierTimeout(Exception):
    pass


class Session:
    def __init__(self, target: Target | None, mqtt_port: int, scenario: dict, workdir: Path | None = None):
        self.target = target
        self.mqtt_port = mqtt_port
        self.workdir = workdir
        self.broker = None             # the broker process, while this session owns it
        self.broker_up = True
        self.mqtt_ready = True         # birth seen and sync entities discovered since the last start
        self._pump: asyncio.Task | None = None
        self.scenario = scenario
        self.barriers = scenario.get("barriers", ["mqtt", "event"])
        self.events: list[dict] = []       # bus events from the main subscription
        self.ws_other: list[dict] = []     # events for subscriptions opened by ws steps
        self.ws_results: dict[int, dict] = {}
        self.mqtt_seen: list[dict] = []
        self.own: list[tuple[str, bytes]] = []
        self.last_activity = time.monotonic()
        self.wake = asyncio.Event()  # set whenever anything arrives, so waits are not polls
        self.latencies: list[float] = []
        self.ws_id = 0
        self.sync_n = 0
        self.out_on = False  # what the outbound marker was last turned to
        self.http: aiohttp.ClientSession | None = None
        self.ws: aiohttp.ClientWebSocketResponse | None = None
        self.mq: aiomqtt.Client | None = None

    # ---- plumbing -------------------------------------------------------

    async def _pump_ws(self) -> None:
        async for msg in self.ws:
            if msg.type != aiohttp.WSMsgType.TEXT:
                break
            m = json.loads(msg.data)
            self.last_activity = time.monotonic()
            self.wake.set()
            if m.get("type") == "result":
                self.ws_results[m["id"]] = m
            elif m.get("type") == "event":
                if m["id"] == self.main_sub:
                    self.events.append(m["event"])
                else:
                    self.ws_other.append(m)

    async def _pump_mqtt(self) -> None:
        async for m in self.mq.messages:
            topic, payload = str(m.topic), bytes(m.payload or b"")
            if (topic, payload) in self.own:
                self.own.remove((topic, payload))
                continue
            self.last_activity = time.monotonic()
            self.wake.set()
            self.mqtt_seen.append({"topic": topic, "payload": payload, "qos": m.qos, "retain": bool(m.retain)})

    async def _until(self, pred, what: str, timeout: float = 10.0) -> None:
        deadline = time.monotonic() + timeout
        while not pred():
            if self.target.proc.poll() is not None:
                raise RuntimeError(f"target exited (code {self.target.proc.returncode}) while waiting for {what}")
            left = deadline - time.monotonic()
            if left <= 0:
                raise BarrierTimeout(f"timed out after {timeout}s waiting for {what}")
            self.wake.clear()
            if pred():
                break
            try:
                await asyncio.wait_for(self.wake.wait(), min(left, 0.25))
            except asyncio.TimeoutError:
                pass

    async def connect_observer(self) -> None:
        """Subscribe to everything on the broker, and start reading it."""
        self.mq = aiomqtt.Client("127.0.0.1", self.mqtt_port, identifier="oracle-driver")
        await self.mq.__aenter__()
        await self.mq.subscribe("#")
        self._pump = asyncio.create_task(self._pump_mqtt())

    async def disconnect_observer(self) -> None:
        if self._pump is not None:
            self._pump.cancel()
            with contextlib.suppress(asyncio.CancelledError, aiomqtt.MqttError):
                await self._pump
            self._pump = None
        if self.mq is not None:
            with contextlib.suppress(aiomqtt.MqttError):
                await self.mq.__aexit__(None, None, None)
            self.mq = None

    async def broker_down(self) -> None:
        await self.disconnect_observer()
        await procs.stop(self.broker)
        self.broker_up = False

    async def broker_back(self) -> None:
        self.broker, _ = await procs.start_broker(self.workdir, self.mqtt_port)
        self.broker_up = True
        await self.connect_observer()
        if not self.mqtt_ready:
            # Restarted while the broker was down: as when the session opened.
            await self._mqtt_ready(len(self.mqtt_seen), f"up{self.sync_n}", 30)
            return
        await self._until(
            lambda: any(m["topic"] == BIRTH_TOPIC and m["payload"] == b"online" for m in self.mqtt_seen),
            f"birth message on {BIRTH_TOPIC} after the broker came back", 30)
        if "mqtt" in self.barriers:
            await self._sync_until_seen(f"up{self.sync_n}", 30)

    async def _sync_until_seen(self, value: str, timeout: float) -> None:
        """Send the sync sensor a value until it shows: the target may not
        have subscribed yet, and a message sent before then is lost."""
        deadline = time.monotonic() + timeout
        while not self._sync_state_seen(value):
            if time.monotonic() > deadline:
                raise BarrierTimeout(f"{SYNC_ENTITY} never showed {value!r}")
            await self.publish(SYNC_TOPIC, value)
            await asyncio.sleep(0.1)

    async def publish(self, topic: str, payload, retain: bool = False, qos: int = 0) -> None:
        data = payload if isinstance(payload, str) else json.dumps(payload, separators=(",", ":"))
        self.own.append((topic, data.encode()))
        await self.mq.publish(topic, data, retain=retain, qos=qos)

    async def ws_command(self, body: dict) -> dict:
        self.ws_id += 1
        wid = self.ws_id
        await self.ws.send_json({**body, "id": wid})
        await self._until(lambda: wid in self.ws_results, f"WebSocket result for {body.get('type')}")
        return self.ws_results[wid]

    async def rest(self, method: str, path: str, body=None) -> dict:
        async with self.http.request(method, self.target.base_url + path, json=body) as r:
            text = await r.text()
            try:
                parsed = json.loads(text)
            except ValueError:
                parsed = text
            return {"status": r.status, "body": parsed}

    # ---- lifecycle ------------------------------------------------------

    async def open(self, since: int = 0, sync: str = "init") -> None:
        """Connect to the target and wait until it is ready. `since` is how
        many MQTT messages seen so far precede the birth message to wait for."""
        self.http = aiohttp.ClientSession(headers={"Authorization": f"Bearer {self.target.token}"})
        self.ws = await self.http.ws_connect(self.target.base_url + "/api/websocket", max_msg_size=0)
        hello = await self.ws.receive_json()
        if hello.get("type") != "auth_required":
            raise RuntimeError(f"expected auth_required on WebSocket, got {hello}")
        await self.ws.send_json({"type": "auth", "access_token": self.target.token})
        ok = await self.ws.receive_json()
        if ok.get("type") != "auth_ok":
            raise RuntimeError(f"WebSocket auth failed: {ok}")
        self.main_sub = 1
        self.ws_id = 1
        self._tasks = [asyncio.create_task(self._pump_ws())]
        await self.ws.send_json({"id": 1, "type": "subscribe_events"})
        await self._until(lambda: 1 in self.ws_results, "subscribe_events result")
        if not self.ws_results[1].get("success"):
            raise RuntimeError(f"subscribe_events refused: {self.ws_results[1]}")

        if self.broker_up:
            await self._mqtt_ready(since, sync, 15)
        else:
            self.mqtt_ready = False
        await self.barrier(quiet=0.3)

    async def _mqtt_ready(self, since: int, sync: str, timeout: float) -> None:
        """Wait for the target's birth message, then discover the sync entities."""
        # Devices rely on the birth message, so it is part of readiness for
        # every scenario. Waiting for it also keeps it from landing in the
        # middle of a short scenario.
        await self._until(
            lambda: any(m["topic"] == BIRTH_TOPIC and m["payload"] == b"online" for m in self.mqtt_seen[since:]),
            f"birth message on {BIRTH_TOPIC}", timeout)
        if "mqtt" in self.barriers:
            since_events = len(self.events)
            await self.publish(SYNC_OUT_CONFIG_TOPIC, {
                "name": "oracle sync out", "unique_id": "oracle_sync_out", "command_topic": SYNC_OUT_TOPIC})
            await self._until(
                lambda: any(e.get("event_type") == "state_changed" and e["data"].get("entity_id") == SYNC_OUT_ENTITY
                            and (e["data"].get("new_state") or {}).get("state") not in (None, "unavailable")
                            for e in self.events[since_events:]),
                f"{SYNC_OUT_ENTITY}: target must support MQTT discovery of a switch", timeout)
            await self.publish(SYNC_CONFIG_TOPIC, {
                "name": "oracle sync", "unique_id": "oracle_sync", "state_topic": SYNC_TOPIC})
            try:
                await self._sync_until_seen(sync, timeout)
            except BarrierTimeout:
                raise BarrierTimeout(
                    f"{SYNC_ENTITY} never appeared: target must support MQTT discovery of a sensor") from None
        self.mqtt_ready = True

    def _sync_state_seen(self, value: str) -> bool:
        return any(
            e.get("event_type") == "state_changed"
            and e["data"].get("entity_id") == SYNC_ENTITY
            and (e["data"].get("new_state") or {}).get("state") == value
            for e in self.events)

    async def barrier(self, quiet: float) -> float:
        """Returns the time at which the target had acknowledged everything sent so far."""
        self.sync_n += 1
        n = str(self.sync_n)
        if "mqtt" in self.barriers and self.broker_up:
            await self.publish(SYNC_TOPIC, n)
            await self._until(lambda: self._sync_state_seen(n), f"MQTT barrier {n}")
        r = await self.rest("POST", f"/api/events/{SYNC_EVENT}", {"n": n})
        if r["status"] != 200:
            raise RuntimeError(f"POST /api/events/{SYNC_EVENT} returned {r}")
        await self._until(
            lambda: any(e.get("event_type") == SYNC_EVENT and e["data"].get("n") == n for e in self.events),
            f"event barrier {n}")
        if "mqtt" in self.barriers and self.broker_up:
            self.out_on = not self.out_on
            service, expect = ("turn_on", b"ON") if self.out_on else ("turn_off", b"OFF")
            since = len(self.mqtt_seen)
            r = await self.rest("POST", f"/api/services/switch/{service}", {"entity_id": SYNC_OUT_ENTITY})
            if r["status"] != 200:
                raise RuntimeError(f"POST /api/services/switch/{service} for {SYNC_OUT_ENTITY} returned {r}")
            await self._until(
                lambda: any(m["topic"] == SYNC_OUT_TOPIC and m["payload"] == expect for m in self.mqtt_seen[since:]),
                f"outbound barrier {n}")
        acked = time.monotonic()
        while time.monotonic() - self.last_activity < quiet:
            await asyncio.sleep(0.005)
        return acked

    async def restart_target(self, kill: bool, ahead: float) -> None:
        await self.close()
        self.ws, self.http, self.ws_results = None, None, {}
        since = len(self.mqtt_seen)
        await self.target.restart(kill=kill, ahead=ahead)
        await self.open(since, sync=f"restart{self.sync_n}")
        self._drain_events()

    async def close(self) -> None:
        for t in getattr(self, "_tasks", []):
            t.cancel()
        if self.ws is not None:
            await self.ws.close()
        if self.http is not None:
            await self.http.close()

    # ---- scenario -------------------------------------------------------

    async def play(self) -> dict:
        boot_mqtt = self._drain_mqtt()
        self._drain_events()
        idle = procs.usage(self.target.proc.pid)
        steps = []
        zone = ZoneInfo(self.scenario.get("config", {}).get("time_zone", "UTC"))
        moved_by = timedelta(0)  # how far the target's clock is ahead
        begun = None  # when the first step that may set a timer started
        for i, step in enumerate(self.scenario["steps"]):
            sid = step.get("id", f"step{i}")
            quiet = 0.06
            response = None
            started = time.monotonic()
            if begun is None and not step.get("mqtt", {}).get("topic", "").startswith("homeassistant/"):
                begun = started
            if "mqtt" in step and not self.broker_up:
                raise ValueError(f"step {sid}: an MQTT step while the broker is down")
            if "broker" in step:
                if step["broker"] == "down" and self.broker_up:
                    await self.broker_down()
                elif step["broker"] == "up" and not self.broker_up:
                    await self.broker_back()
                else:
                    raise ValueError(f"step {sid}: broker {step['broker']!r} when it is {'up' if self.broker_up else 'down'}")
                quiet = 1.0  # the target notices the outage on its own clock
            elif "restart" in step:
                how = step["restart"] or {}
                if not isinstance(how, dict) or set(how) - {"kill", "away"} or not isinstance(how.get("kill", False), bool):
                    raise ValueError(f"step {sid}: restart takes only {{kill: true|false, away: seconds}}, not {how!r}")
                if "away" in how:
                    moved_by += timedelta(seconds=seconds_to_advance(sid, how["away"], (datetime.now(UTC) + moved_by).astimezone(zone)))
                await self.restart_target(how.get("kill", False), moved_by.total_seconds())
                begun = None  # no timer outlives a restart
                quiet = 1.0
            elif "mqtt" in step:
                m = step["mqtt"]
                await self.publish(m["topic"], m.get("payload", ""), m.get("retain", False), m.get("qos", 0))
                if m["topic"].startswith("homeassistant/"):
                    quiet = 0.3  # discovery subscribes to the new topics on a debounce
            elif "rest" in step:
                r = step["rest"]
                response = await self.rest(r.get("method", "GET"), r["path"], r.get("body"))
            elif "ws" in step:
                res = await self.ws_command(step["ws"])
                response = {k: v for k, v in res.items() if k not in ("id", "type")}
            elif "wait" in step:
                await asyncio.sleep(float(step["wait"]))
            elif "advance" in step:
                seconds = seconds_to_advance(sid, step["advance"], (datetime.now(UTC) + moved_by).astimezone(zone))
                moved_by += timedelta(seconds=seconds)
                moved = await self.rest("POST", "/api/oracle_clock/advance", {"seconds": seconds})
                if moved["status"] != 200:
                    raise RuntimeError(f"step {sid}: the target did not move its clock: {moved}")
            elif "config" in step:
                rewrite_config(self.target.config_dir, step["config"])
            else:
                raise ValueError(f"step {sid}: unknown action {sorted(step)}")
            acked = await self.barrier(quiet)
            if "advance" in step:
                check_margin(sid, acked - begun)
            if not {"wait", "advance", "broker", "restart", "config"} & set(step):
                self.latencies.append((acked - started) * 1000)
            steps.append({
                "id": sid,
                "action": {k: v for k, v in step.items() if k != "id"},
                "response": response,
                "events": self._drain_events(),
                "mqtt": self._drain_mqtt(),
            })
        if not self.broker_up:
            raise ValueError("the scenario ends with the broker down")
        final = await self.rest("GET", "/api/states")
        use = procs.usage(self.target.proc.pid)
        metrics = {
            "boot_s": self.target.boot_s,
            "idle_rss_mb": idle["rss_mb"],
            "peak_rss_mb": use["peak_rss_mb"],
            "cpu_s": use["cpu_s"],
            "step_median_ms": round(statistics.median(self.latencies), 2) if self.latencies else 0.0,
            "step_max_ms": round(max(self.latencies), 2) if self.latencies else 0.0,
        }
        return {"boot_mqtt": boot_mqtt, "steps": steps, "final_states": final["body"], "metrics": metrics,
                "config_dir": str(self.target.config_dir) if self.target.config_dir else None}

    def _drain_events(self) -> list[dict]:
        out, self.events = self.events, []
        return out

    def _drain_mqtt(self) -> list[dict]:
        out, self.mqtt_seen = self.mqtt_seen, []
        return out


def seconds_to_advance(sid: str, step, now: datetime) -> float:
    """How far an `advance` step moves a clock showing `now`, a time in the
    scenario's time zone: a number of seconds, or `{to: "[day] HH:MM:SS"}`,
    the next such time there. A time makes a scenario independent of when
    it is run. The day is a weekday, or `clocks_forward` or `clocks_back`,
    the next day at whose end the zone's offset differs from its start's."""
    if isinstance(step, dict) and set(step) == {"to"} and isinstance(step["to"], str):
        *day, clock = step["to"].split(" ")
        try:
            at = datetime.strptime(clock, "%H:%M:%S").time()
        except ValueError:
            at = None
        if at is not None and (not day or (len(day) == 1 and day[0] in [*WEEKDAYS, *CHANGES])):
            for ahead in range(370):
                date = now.date() + timedelta(days=ahead)
                to = datetime.combine(date, at, now.tzinfo)
                # By way of UTC: within one zone Python subtracts what
                # the clocks show, not the time that passes.
                away = (to.astimezone(UTC) - now.astimezone(UTC)).total_seconds()
                if away > 0 and (not day or day[0] in (WEEKDAYS[date.weekday()], change_on(date, now.tzinfo))):
                    return away
    elif not isinstance(step, bool) and isinstance(step, (int, float)) and step > 0:
        return float(step)
    raise ValueError(f"step {sid}: advance takes a positive number of seconds or {{to: '[day] HH:MM:SS'}}, not {step!r}")


def change_on(date, zone) -> str | None:
    """Whether the zone's clocks change on this day, and which way."""
    start, end = (datetime.combine(d, dt_time(), zone).utcoffset() for d in (date, date + timedelta(days=1)))
    return None if start == end else CHANGES[end < start]


def check_margin(sid: str, took: float) -> None:
    """Refuse a run slow enough for real time to carry a timer across an
    `advance`: its trace would be wrong for a reason of the machine's."""
    if took >= REAL_MARGIN:
        raise RuntimeError(f"step {sid}: the steps so far took {took:.1f}s of real time, past the {REAL_MARGIN:g}s margin "
                           "timers keep from an advance; the machine is too slow for this trace to be trusted")


async def run_scenario(scenario: dict, target_name: str, workdir: Path) -> dict:
    """Boot a private broker and target, play the scenario, return the raw trace."""
    workdir.mkdir(parents=True, exist_ok=True)
    broker, mqtt_port = await procs.start_broker(workdir)
    session = Session(None, mqtt_port, scenario, workdir)
    session.broker = broker
    try:
        # The observer must be subscribed before the target boots or the
        # birth message is missed.
        await session.connect_observer()
        # Only a scenario that moves the clock gets the clock control.
        clock = any("advance" in step or "away" in (step.get("restart") or {}) for step in scenario["steps"])
        session.target = await STARTERS[target_name](workdir, mqtt_port, scenario.get("config", {}), clock)
        await session.open()
        return await session.play()
    finally:
        await session.close()
        await session.disconnect_observer()
        if session.target is not None:
            await session.target.stop()
        if session.broker is not None:
            await procs.stop(session.broker)

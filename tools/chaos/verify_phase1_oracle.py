"""3-Way Live Oracle Verification for Phase 1 Forth Bytecode Extensions.

Proves identical observable switch/relay outcomes across:
  1. Home Assistant 2026.12.2 (Python 3.14)
  2. Marge (Rust)
  3. Marge-Forth (C99 ASan + UBSan)

Exercises:
  - Home Assistant `scripts.yaml` compiled to Forth colon words (`OP_CALL_SUB` / `OP_RET`),
    including nested script calls (`script.safe_shutdown` -> `script.vent_boost`) and
    `script.turn_on`.
  - Compiled fixed-point Jinja math (`OP_GET_NUM_DEF`, `OP_MUL_FP`, `OP_DIV_FP`, `OP_ADD`,
    `OP_CMP_GT`/`LT`):
      1. Live Celsius-to-Fahrenheit conversion: `states('sensor.temp_c') | float(0) * 9 / 5 + 32 > 78`
      2. Two-sensor differential comparison: `states('sensor.inside_temp') | float(0) > states('sensor.outside_temp') | float(0) + 5`
      3. Unavailable-sensor fallback safety cutoff: `states('sensor.probe_a') | float(50) < 45`
      4. Offline hybrid fallback rule: `is_state('binary_sensor.upstream_connected', 'off')`

Run:
  uv --directory oracle run python ../tools/chaos/verify_phase1_oracle.py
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

import aiohttp
import aiomqtt
import yaml

REPO = pathlib.Path(__file__).resolve().parents[2]
ORACLE_DIR = REPO / "oracle"
sys.path.insert(0, str(ORACLE_DIR / "src"))

from oracle import procs, targets  # noqa: E402

FORTH_CC = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"
FORTH_ASAN = REPO / "forth" / "marge-forth-asan"

SCRIPTS_YAML = """\
vent_boost:
  alias: "Vent Boost"
  sequence:
    - service: switch.turn_on
      target:
        entity_id: switch.vent_fan

safe_shutdown:
  alias: "Safe Shutdown"
  sequence:
    - service: switch.turn_off
      target:
        entity_id: switch.heater
    - service: script.vent_boost
"""

AUTOMATIONS_YAML = """\
- id: c_to_f_overheat
  alias: "Celsius to Fahrenheit Overheat Shutdown"
  mode: single
  trigger:
    - platform: state
      entity_id: sensor.temp_c
  condition:
    - condition: template
      value_template: "{{ states('sensor.temp_c') | float(0) * 9 / 5 + 32 > 78 }}"
  action:
    - service: script.safe_shutdown

- id: differential_vent
  alias: "Differential Inside vs Outside Vent"
  mode: single
  trigger:
    - platform: state
      entity_id: sensor.inside_temp
  condition:
    - condition: template
      value_template: "{{ states('sensor.inside_temp') | float(0) > states('sensor.outside_temp') | float(0) + 5 }}"
  action:
    - service: script.turn_on
      target:
        entity_id: script.vent_boost

- id: probe_cold_or_fallback
  alias: "Cold Probe Heater with Safe Fallback Default"
  mode: single
  trigger:
    - platform: state
      entity_id: sensor.probe_a
  condition:
    - condition: template
      value_template: "{{ states('sensor.probe_a') | float(50) < 45 }}"
  action:
    - service: switch.turn_on
      target:
        entity_id: switch.heater

- id: offline_button_fallback
  alias: "Offline Local Button Fallback"
  mode: single
  trigger:
    - platform: state
      entity_id: binary_sensor.local_btn
      to: "on"
  condition:
    - condition: template
      value_template: "{{ is_state('binary_sensor.upstream_connected', 'off') }}"
  action:
    - service: switch.toggle
      target:
        entity_id: switch.local_relay
"""

DISCOVERY = [
    ("homeassistant/sensor/temp_c/config", {"name": "temp_c", "unique_id": "p1_temp_c", "state_topic": "p1/temp_c"}),
    ("homeassistant/sensor/inside_temp/config", {"name": "inside_temp", "unique_id": "p1_in", "state_topic": "p1/in"}),
    ("homeassistant/sensor/outside_temp/config", {"name": "outside_temp", "unique_id": "p1_out", "state_topic": "p1/out"}),
    ("homeassistant/sensor/probe_a/config", {"name": "probe_a", "unique_id": "p1_probe", "state_topic": "p1/probe"}),
    ("homeassistant/binary_sensor/local_btn/config", {"name": "local_btn", "unique_id": "p1_btn", "state_topic": "p1/btn", "payload_on": "ON", "payload_off": "OFF"}),
    ("homeassistant/binary_sensor/upstream_connected/config", {"name": "upstream_connected", "unique_id": "p1_up", "state_topic": "p1/up", "payload_on": "ON", "payload_off": "OFF"}),
    ("homeassistant/switch/heater/config", {"name": "heater", "unique_id": "p1_heater", "command_topic": "p1/heater/set", "optimistic": True}),
    ("homeassistant/switch/vent_fan/config", {"name": "vent_fan", "unique_id": "p1_vent", "command_topic": "p1/vent/set", "optimistic": True}),
    ("homeassistant/switch/local_relay/config", {"name": "local_relay", "unique_id": "p1_relay", "command_topic": "p1/relay/set", "optimistic": True}),
    ("homeassistant/sensor/p1_sync/config", {"name": "p1_sync", "unique_id": "p1_sync", "state_topic": "p1/sync"}),
]

WATCHED = ["switch.heater", "switch.vent_fan", "switch.local_relay"]

# (label, topic, payload, expected switch states)
STEPS = [
    # 1. Seed upstream=ON, outside=70, inside=72 (72 not > 75), probe=unavailable -> float(50) not < 45 -> heater stays OFF!
    ("seed_upstream_on", "p1/up", "ON", {"switch.heater": "off", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    ("seed_outside_70", "p1/out", "70", {"switch.heater": "off", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    ("probe_unavail_safe_default", "p1/probe", "unavailable", {"switch.heater": "off", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    # 2. Cold probe 41.2 (< 45) -> heater ON
    ("probe_cold_41_2", "p1/probe", "41.2", {"switch.heater": "on", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    # 3. temp_c = 25.0°C (77°F, NOT > 78°F) -> heater stays ON, vent stays OFF
    ("temp_c_25_is_77f", "p1/temp_c", "25.0", {"switch.heater": "on", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    # 4. temp_c = 26.5°C (79.7°F > 78°F) -> calls script.safe_shutdown -> heater OFF + nested script.vent_boost -> vent ON!
    ("temp_c_26_5_triggers_nested_script", "p1/temp_c", "26.5", {"switch.heater": "off", "switch.vent_fan": "on", "switch.local_relay": "off"}),
    # 5. Reset vent OFF via REST, then test two-sensor differential: inside 74 (not > 75) -> stays OFF; inside 76.2 (> 75) -> script.turn_on(vent_boost) -> vent ON!
    ("reset_vent_off", "__REST_VENT_OFF__", "", {"switch.heater": "off", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    ("inside_74_no_trigger", "p1/in", "74.0", {"switch.heater": "off", "switch.vent_fan": "off", "switch.local_relay": "off"}),
    ("inside_76_2_triggers_script_turn_on", "p1/in", "76.2", {"switch.heater": "off", "switch.vent_fan": "on", "switch.local_relay": "off"}),
    # 6. Online button press -> upstream_connected=ON so offline fallback does NOT toggle local_relay
    ("btn_online_ignored", "p1/btn", "ON", {"switch.heater": "off", "switch.vent_fan": "on", "switch.local_relay": "off"}),
    ("btn_release", "p1/btn", "OFF", {"switch.heater": "off", "switch.vent_fan": "on", "switch.local_relay": "off"}),
    # 7. Upstream drops OFF -> button press toggles local_relay ON!
    ("upstream_drops_off", "p1/up", "OFF", {"switch.heater": "off", "switch.vent_fan": "on", "switch.local_relay": "off"}),
    ("btn_offline_fallback_fires", "p1/btn", "ON", {"switch.heater": "off", "switch.vent_fan": "on", "switch.local_relay": "on"}),
]


class Runner:
    def __init__(self, eid: str, autos: list[dict], scripts: dict, rom_path: pathlib.Path) -> None:
        self.eid = eid
        self.autos = autos
        self.scripts = scripts
        self.rom_path = rom_path
        self.workdir = pathlib.Path(tempfile.mkdtemp(prefix=f"oracle-p1-{eid}-"))
        self.broker = None
        self.target: targets.Target | None = None
        self.http: aiohttp.ClientSession | None = None
        self.ws: aiohttp.ClientWebSocketResponse | None = None
        self.mq: aiomqtt.Client | None = None
        self._tasks: list[asyncio.Task] = []
        self._wake = asyncio.Event()
        self._birth = asyncio.Event()
        self.sync_n = 0

    async def boot(self) -> None:
        self.broker, mqtt_port = await procs.start_broker(self.workdir)
        self.mq = aiomqtt.Client("127.0.0.1", mqtt_port, identifier=f"p1-{self.eid}")
        await self.mq.__aenter__()
        await self.mq.subscribe("#")
        self._tasks.append(asyncio.create_task(self._pump_mq()))

        cfg = {"automations": self.autos, "scripts": self.scripts}
        if self.eid == "forth":
            port = procs.free_port()
            env = {
                "MARGE_TOKEN": "dev",
                "MARGE_HTTP_HOST": "127.0.0.1",
                "MARGE_HTTP_PORT": str(port),
                "MARGE_MQTT_HOST": "127.0.0.1",
                "MARGE_MQTT_PORT": str(mqtt_port),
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
            self.target = await targets.start_marge(self.workdir, mqtt_port, cfg)
        else:
            self.target = await targets.start_ha(self.workdir, mqtt_port, cfg)

        await asyncio.wait_for(self._birth.wait(), timeout=15.0)

        self.http = aiohttp.ClientSession(headers={"Authorization": f"Bearer {self.target.token}"})
        self.ws = await self.http.ws_connect(self.target.base_url.replace("http://", "ws://") + "/api/websocket")
        await self.ws.receive_json()
        await self.ws.send_json({"type": "auth", "access_token": self.target.token})
        assert (await self.ws.receive_json())["type"] == "auth_ok"
        await self.ws.send_json({"id": 1, "type": "subscribe_events"})
        assert (await self.ws.receive_json())["success"]
        self._tasks.append(asyncio.create_task(self._pump_ws()))

        for topic, payload in DISCOVERY:
            await self.mq.publish(topic, json.dumps(payload), retain=True)
        # Wait until all 10 discovered entities have subscribed & registered
        want_eids = {
            "sensor.temp_c", "sensor.inside_temp", "sensor.outside_temp",
            "sensor.probe_a", "binary_sensor.local_btn", "binary_sensor.upstream_connected",
            "switch.heater", "switch.vent_fan", "switch.local_relay", "sensor.p1_sync",
        }
        deadline = asyncio.get_running_loop().time() + 15.0
        while asyncio.get_running_loop().time() < deadline:
            await self.mq.publish("p1/sync", "ready0")
            async with self.http.get(f"{self.target.base_url}/api/states") as r:
                smap = {e["entity_id"]: e["state"] for e in await r.json()}
            if want_eids.issubset(smap.keys()) and smap.get("sensor.p1_sync") == "ready0":
                break
            self._wake.clear()
            with contextlib.suppress(asyncio.TimeoutError):
                await asyncio.wait_for(self._wake.wait(), timeout=0.1)
        await self.barrier()

        for sw in WATCHED:
            async with self.http.post(f"{self.target.base_url}/api/services/switch/turn_off", json={"entity_id": sw}) as r:
                await r.read()
        await self.barrier()

    async def _pump_mq(self) -> None:
        assert self.mq is not None
        try:
            async for msg in self.mq.messages:
                if str(msg.topic) == "homeassistant/status" and msg.payload in (b"online", "online"):
                    self._birth.set()
        except asyncio.CancelledError:
            pass

    async def _pump_ws(self) -> None:
        assert self.ws is not None
        try:
            async for msg in self.ws:
                if msg.type == aiohttp.WSMsgType.TEXT:
                    self._wake.set()
        except asyncio.CancelledError:
            pass

    async def barrier(self) -> None:
        assert self.mq is not None and self.http is not None and self.target is not None
        self.sync_n += 1
        val = f"sync-{self.sync_n}"
        await self.mq.publish("p1/sync", val)
        deadline = asyncio.get_running_loop().time() + 10.0
        while asyncio.get_running_loop().time() < deadline:
            async with self.http.get(f"{self.target.base_url}/api/states/sensor.p1_sync") as r:
                if r.status == 200 and (await r.json()).get("state") == val:
                    return
            self._wake.clear()
            with contextlib.suppress(asyncio.TimeoutError):
                await asyncio.wait_for(self._wake.wait(), timeout=0.05)
        raise TimeoutError(f"{self.eid}: barrier timed out")

    async def snapshot(self) -> dict[str, str]:
        assert self.http is not None and self.target is not None
        async with self.http.get(f"{self.target.base_url}/api/states") as r:
            states = {e["entity_id"]: e["state"] for e in await r.json()}
        return {k: states.get(k, "missing") for k in WATCHED}

    async def close(self) -> None:
        for t in self._tasks:
            t.cancel()
        with contextlib.suppress(Exception):
            if self.ws:
                await self.ws.close()
        with contextlib.suppress(Exception):
            if self.http:
                await self.http.close()
        with contextlib.suppress(Exception):
            if self.mq:
                await self.mq.__aexit__(None, None, None)
        if self.target:
            await procs.stop(self.target.proc)
        if self.broker:
            await procs.stop(self.broker)
        shutil.rmtree(self.workdir, ignore_errors=True)


async def main() -> int:
    os.environ.setdefault("MARGE_BIN", str(REPO / "target" / "release" / "marge"))
    autos = yaml.safe_load(AUTOMATIONS_YAML)
    scripts = yaml.safe_load(SCRIPTS_YAML)

    tmp = pathlib.Path(tempfile.mkdtemp(prefix="oracle-p1-cc-"))
    try:
        auto_p = tmp / "automations.yaml"
        script_p = tmp / "scripts.yaml"
        rom_p = tmp / "phase1.mfb"
        fth_p = tmp / "phase1.fth"
        auto_p.write_text(AUTOMATIONS_YAML)
        script_p.write_text(SCRIPTS_YAML)

        cc = subprocess.run(
            [str(FORTH_CC), str(auto_p), str(rom_p), "--scripts", str(script_p), "--fth", str(fth_p)],
            capture_output=True, text=True, check=True,
        )
        print(f"[forth-cc] {cc.stdout.strip()}")

        runners = [Runner(eid, autos, scripts, rom_p) for eid in ("ha", "marge", "forth")]
        try:
            await asyncio.gather(*(r.boot() for r in runners))
            failures = 0
            for idx, (label, topic, payload, expect) in enumerate(STEPS, 1):
                for r in runners:
                    if topic == "__REST_VENT_OFF__":
                        assert r.http and r.target
                        async with r.http.post(
                            f"{r.target.base_url}/api/services/switch/turn_off",
                            json={"entity_id": "switch.vent_fan"},
                        ) as resp:
                            await resp.read()
                    else:
                        assert r.mq
                        await r.mq.publish(topic, payload)
                await asyncio.gather(*(r.barrier() for r in runners))
                # Second barrier ensures cascaded script/service calls finish before snapshot
                await asyncio.gather(*(r.barrier() for r in runners))
                snaps = {r.eid: await r.snapshot() for r in runners}
                ok = all(snaps[e] == expect for e in ("ha", "marge", "forth"))
                mark = "MATCH" if ok else "DIFF!"
                print(f"  [{idx:02d}/{len(STEPS)}] {mark} {label:36s} ha={snaps['ha']} forth={snaps['forth']}")
                if not ok:
                    print(f"          expect={expect} marge={snaps['marge']}")
                    failures += 1
            print(f"\nPhase 1 3-Way Oracle Result: {len(STEPS) - failures}/{len(STEPS)} PASS")
            return 0 if failures == 0 else 1
        finally:
            await asyncio.gather(*(r.close() for r in runners))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))

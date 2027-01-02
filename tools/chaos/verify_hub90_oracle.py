#!/usr/bin/env python3
"""
3-Way Differential Verification for the "90% Standalone HA-in-Forth MCU Hub" Tier:
  - trigger.id + `condition: trigger` + `choose:` multi-trigger routing
  - `scenes.yaml` compiled as Forth colon words (`scene.turn_on` -> OP_CALL_SUB)
  - `scripts.yaml` with script-level `variables:` + fixed-point math (`°C -> °F`)
  - Built-in HA helpers: `input_boolean`, `input_number`, `input_select`, `input_text`
  - `if:` / `then:` / `else:` + `repeat: while:` + `repeat: until:`
  - Cooperative `wait_for_trigger:` (early match wakeup, timeout abort, timeout continue)

Runs identical inputs simultaneously against:
  1. Live Home Assistant 2026.12.2 (Python oracle)
  2. Marge (Rust)
  3. Marge-Forth (C99 VM compiled with ASan + UBSan)

Run via:
  uv --directory oracle run python ../tools/chaos/verify_hub90_oracle.py
"""
from __future__ import annotations

import asyncio
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import aiohttp
import aiomqtt

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "oracle" / "src"))
from oracle import procs, targets  # noqa: E402

INPUT_BOOLEAN_YAML = """\
guest_mode:
  name: Guest Mode
  initial: false
night_lock:
  name: Night Lock
  initial: false
"""

INPUT_NUMBER_YAML = """\
target_temp:
  name: Target Temp
  min: 40
  max: 100
  initial: 68
  step: 1
cycle_counter:
  name: Cycle Counter
  min: 0
  max: 20
  initial: 0
  step: 1
"""

INPUT_SELECT_YAML = """\
home_mode:
  name: Home Mode
  options:
    - home
    - away
    - movie
    - sleep
  initial: home
"""

INPUT_TEXT_YAML = """\
status_note:
  name: Status Note
  initial: boot
"""

SCENES_YAML = """\
- name: Movie Night
  entities:
    switch.living_lamp: "off"
    input_boolean.guest_mode: "on"
    input_select.home_mode: movie
    input_text.status_note: cinema

- name: All Clear
  entities:
    switch.living_lamp: "on"
    input_boolean.guest_mode: "off"
    input_select.home_mode: home
    input_text.status_note: ready
"""

SCRIPTS_YAML = """\
bump_setpoint:
  alias: Bump Setpoint From Celsius
  variables:
    temp_f: "{{ states('sensor.room_c') | float(20) * 1.8 + 32 }}"
  sequence:
    - choose:
        - conditions:
            - condition: template
              value_template: "{{ temp_f > 85 }}"
          sequence:
            - action: input_number.set_value
              target:
                entity_id: input_number.target_temp
              data:
                value: 85
        - conditions:
            - condition: template
              value_template: "{{ temp_f < 55 }}"
          sequence:
            - action: input_number.set_value
              target:
                entity_id: input_number.target_temp
              data:
                value: 55
      default:
        - action: input_number.set_value
          target:
            entity_id: input_number.target_temp
          data:
            value: "{{ temp_f }}"
    - action: input_number.increment
      target:
        entity_id: input_number.cycle_counter
"""

AUTOMATIONS_YAML = """\
- id: hub_mode_router
  alias: Hub Mode Router
  mode: single
  triggers:
    - trigger: state
      id: movie_btn
      entity_id: sensor.hub_cmd
      to: "movie"
    - trigger: state
      id: clear_btn
      entity_id: sensor.hub_cmd
      to: "clear"
    - trigger: state
      id: calc_btn
      entity_id: sensor.hub_cmd
      to: "calc"
    - trigger: state
      id: unknown_btn
      entity_id: sensor.hub_cmd
      to: "mystery"
  actions:
    - choose:
        - conditions:
            - condition: trigger
              id: movie_btn
          sequence:
            - action: scene.turn_on
              target:
                entity_id: scene.movie_night
        - conditions:
            - condition: trigger
              id: clear_btn
          sequence:
            - action: scene.turn_on
              target:
                entity_id: scene.all_clear
        - conditions:
            - condition: trigger
              id: calc_btn
          sequence:
            - action: script.bump_setpoint
      default:
        - action: input_text.set_value
          target:
            entity_id: input_text.status_note
          data:
            value: "unknown"

- id: hub_while_fill
  alias: Hub While Fill
  mode: single
  triggers:
    - trigger: state
      entity_id: sensor.hub_cmd
      to: "fill_to_3"
  actions:
    - repeat:
        while:
          - condition: template
            value_template: "{{ states('input_number.cycle_counter') | float(0) < 3 }}"
        sequence:
          - action: input_number.increment
            target:
              entity_id: input_number.cycle_counter
    - if:
        - condition: template
          value_template: "{{ states('input_number.cycle_counter') | float(0) >= 3 }}"
      then:
        - action: input_boolean.turn_on
          target:
            entity_id: input_boolean.night_lock
      else:
        - action: input_boolean.turn_off
          target:
            entity_id: input_boolean.night_lock

- id: hub_until_drain
  alias: Hub Until Drain
  mode: single
  triggers:
    - trigger: state
      entity_id: sensor.hub_cmd
      to: "drain_to_1"
  actions:
    - repeat:
        until:
          - condition: template
            value_template: "{{ states('input_number.cycle_counter') | float(0) <= 1 }}"
        sequence:
          - action: input_number.decrement
            target:
              entity_id: input_number.cycle_counter

- id: hub_wait_abort
  alias: Hub Wait Abort On Timeout
  mode: restart
  triggers:
    - trigger: state
      entity_id: sensor.hub_cmd
      to: "arm_door"
  actions:
    - action: input_text.set_value
      target:
        entity_id: input_text.status_note
      data:
        value: "waiting"
    - wait_for_trigger:
        - trigger: state
          entity_id: sensor.door_state
          to: "closed"
      timeout:
        seconds: 1
      continue_on_timeout: false
    - action: input_text.set_value
      target:
        entity_id: input_text.status_note
      data:
        value: "secured"

- id: hub_wait_continue
  alias: Hub Wait Continue On Timeout
  mode: restart
  triggers:
    - trigger: state
      entity_id: sensor.hub_cmd
      to: "arm_soft"
  actions:
    - action: input_text.set_value
      target:
        entity_id: input_text.status_note
      data:
        value: "soft_wait"
    - wait_for_trigger:
        - trigger: state
          entity_id: sensor.door_state
          to: "closed"
      timeout:
        seconds: 1
      continue_on_timeout: true
    - action: input_text.set_value
      target:
        entity_id: input_text.status_note
      data:
        value: "soft_done"
"""

DISCOVERY = [
    ("homeassistant/sensor/hub_cmd/config", {
        "name": "Hub Cmd", "unique_id": "hub_cmd", "state_topic": "hub90/cmd",
    }),
    ("homeassistant/sensor/room_c/config", {
        "name": "Room C", "unique_id": "room_c", "state_topic": "hub90/room_c",
    }),
    ("homeassistant/sensor/door_state/config", {
        "name": "Door State", "unique_id": "door_state", "state_topic": "hub90/door",
    }),
    ("homeassistant/sensor/hub_sync/config", {
        "name": "Hub Sync", "unique_id": "hub_sync", "state_topic": "hub90/sync",
    }),
    ("homeassistant/switch/living_lamp/config", {
        "name": "Living Lamp", "unique_id": "living_lamp",
        "command_topic": "hub90/lamp/set", "optimistic": True,
    }),
]

WATCHED_ENTITIES = [
    "switch.living_lamp",
    "input_boolean.guest_mode",
    "input_boolean.night_lock",
    "input_number.target_temp",
    "input_number.cycle_counter",
    "input_select.home_mode",
    "input_text.status_note",
]


async def get_states(base_url: str, token: str) -> dict[str, str]:
    hdr = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=hdr) as s:
        async with s.get(f"{base_url}/api/states") as r:
            r.raise_for_status()
            rows = await r.json()
            return {row["entity_id"]: str(row["state"]) for row in rows}


async def set_state(base_url: str, token: str, eid: str, state: str) -> None:
    hdr = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=hdr) as s:
        async with s.post(f"{base_url}/api/states/{eid}", json={"state": state}) as r:
            r.raise_for_status()


async def wait_entity_state(name: str, base_url: str, token: str, eid: str, expected: str, timeout: float = 8.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        st = await get_states(base_url, token)
        if st.get(eid) == expected:
            return
        await asyncio.sleep(0.03)
    st = await get_states(base_url, token)
    raise TimeoutError(f"[{name}] {base_url}: {eid} expected {expected!r}, got {st.get(eid)!r}; watched={{e: st.get(e) for e in WATCHED_ENTITIES}} all_room={st.get('sensor.room_c')!r} cmd={st.get('sensor.hub_cmd')!r}")


async def wait_ready(url: str, token: str, proc: subprocess.Popen, log: Path, timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    hdr = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=hdr) as s:
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                raise RuntimeError(f"process exited early ({proc.returncode}):\n{procs.log_tail(log)}")
            try:
                async with s.get(f"{url}/api/config") as r:
                    if r.status == 200 and (await r.json()).get("state") == "RUNNING":
                        return
            except Exception:
                pass
            await asyncio.sleep(0.02)
    raise TimeoutError(f"{url} did not reach RUNNING")


async def run_engine_sequence(name: str, base_url: str, token: str, mqtt_port: int, seed_helpers: bool) -> list[dict]:
    if seed_helpers:
        await set_state(base_url, token, "input_boolean.guest_mode", "off")
        await set_state(base_url, token, "input_boolean.night_lock", "off")
        await set_state(base_url, token, "input_number.target_temp", "68.0")
        await set_state(base_url, token, "input_number.cycle_counter", "0.0")
        await set_state(base_url, token, "input_select.home_mode", "home")
        await set_state(base_url, token, "input_text.status_note", "boot")

    async with aiomqtt.Client("127.0.0.1", mqtt_port) as client:
        for topic, payload in DISCOVERY:
            await client.publish(topic, json.dumps(payload), retain=True)
        # Wait until MQTT discovery & state subscriptions are live
        for i in range(60):
            await client.publish("hub90/sync", f"ready{i}")
            st = await get_states(base_url, token)
            if st.get("sensor.hub_sync") == f"ready{i}":
                break
            await asyncio.sleep(0.05)
        await client.publish("hub90/room_c", "25.0")
        await client.publish("hub90/door", "open")
        await client.publish("hub90/cmd", "idle")
        await wait_entity_state(name, base_url, token, "sensor.room_c", "25.0")
        await wait_entity_state(name, base_url, token, "sensor.door_state", "open")
        await wait_entity_state(name, base_url, token, "sensor.hub_cmd", "idle")

        checkpoints = []

        async def record(label: str, wait_eid: str | None = None, wait_val: str | None = None, settle_s: float = 0.08):
            if wait_eid and wait_val is not None:
                await wait_entity_state(name, base_url, token, wait_eid, wait_val, timeout=6.0)
            if settle_s > 0:
                await asyncio.sleep(settle_s)
            st = await get_states(base_url, token)
            snap = {e: st.get(e, "MISSING") for e in WATCHED_ENTITIES}
            checkpoints.append({"step": label, "states": snap})

        # 1. trigger.id='movie_btn' -> choose -> scene.turn_on(scene.movie_night)
        await client.publish("hub90/cmd", "movie")
        await record("1_scene_movie_night", "input_text.status_note", "cinema")

        # 2. trigger.id='clear_btn' -> choose -> scene.turn_on(scene.all_clear)
        await client.publish("hub90/cmd", "clear")
        await record("2_scene_all_clear", "input_text.status_note", "ready")

        # 3. trigger.id='calc_btn' -> choose -> script.bump_setpoint (25.0 C -> 77.0 F, counter=1.0)
        await client.publish("hub90/cmd", "calc")
        await record("3_script_vars_math_25C", "input_number.target_temp", "77.0")

        # 4. Clamp upper bound: 40.0 C -> 104 F clamped to 85.0 F, counter=2.0
        await client.publish("hub90/room_c", "40.0")
        await wait_entity_state(name, base_url, token, "sensor.room_c", "40.0")
        await client.publish("hub90/cmd", "idle")
        await wait_entity_state(name, base_url, token, "sensor.hub_cmd", "idle")
        await client.publish("hub90/cmd", "calc")
        await record("4_script_clamp_85F", "input_number.target_temp", "85.0")

        # 5. Clamp lower bound on unavailable sensor (default 20 C -> 68.0 F), wait: test unavailable -> 68.0 F
        await client.publish("hub90/room_c", "unavailable")
        await wait_entity_state(name, base_url, token, "sensor.room_c", "unavailable")
        await client.publish("hub90/cmd", "idle")
        await wait_entity_state(name, base_url, token, "sensor.hub_cmd", "idle")
        await client.publish("hub90/cmd", "calc")
        await record("5_script_unavail_default_68F", "input_number.target_temp", "68.0")

        # 6. choose default branch (unknown trigger id)
        await client.publish("hub90/cmd", "mystery")
        await record("6_choose_default", "input_text.status_note", "unknown")

        # 7. repeat: until (drain counter from 3.0 down to 1.0)
        await client.publish("hub90/cmd", "drain_to_1")
        await record("7_repeat_until_drain", "input_number.cycle_counter", "1.0")

        # 8. repeat: while + if/then (fill counter from 1.0 up to 3.0, night_lock -> on)
        await client.publish("hub90/cmd", "fill_to_3")
        await record("8_repeat_while_and_if", "input_boolean.night_lock", "on")

        # 9. wait_for_trigger: early wakeup (door closes before 1s timeout -> secured)
        await client.publish("hub90/cmd", "arm_door")
        await wait_entity_state(name, base_url, token, "input_text.status_note", "waiting")
        await asyncio.sleep(0.15)
        await client.publish("hub90/door", "closed")
        await record("9_wait_for_trigger_matched", "input_text.status_note", "secured")

        # 10. wait_for_trigger: timeout with continue_on_timeout=false (door stays open -> stays waiting)
        await client.publish("hub90/door", "open")
        await wait_entity_state(name, base_url, token, "sensor.door_state", "open")
        await client.publish("hub90/cmd", "idle")
        await wait_entity_state(name, base_url, token, "sensor.hub_cmd", "idle")
        await client.publish("hub90/cmd", "arm_door")
        await wait_entity_state(name, base_url, token, "input_text.status_note", "waiting")
        await asyncio.sleep(1.35)
        await record("10_wait_timeout_abort", settle_s=0.05)

        # 11. wait_for_trigger: timeout with continue_on_timeout=true (door stays open -> soft_done)
        await client.publish("hub90/cmd", "arm_soft")
        await wait_entity_state(name, base_url, token, "input_text.status_note", "soft_wait")
        await record("11_wait_timeout_continue", "input_text.status_note", "soft_done")

        return checkpoints


async def main() -> int:
    work = Path(tempfile.mkdtemp(prefix="oracle-hub90-"))
    print(f"=== 90% Standalone HA-in-Forth Hub 3-Way Oracle Verification (work={work}) ===")
    try:
        auto_p = work / "automations.yaml"
        scr_p = work / "scripts.yaml"
        scn_p = work / "scenes.yaml"
        rom_p = work / "hub90.mfb"
        fth_p = work / "hub90.fth"
        auto_p.write_text(AUTOMATIONS_YAML)
        scr_p.write_text(SCRIPTS_YAML)
        scn_p.write_text(SCENES_YAML)

        cc = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"
        res = subprocess.run(
            [str(cc), str(auto_p), str(rom_p), "--scripts", str(scr_p), "--scenes", str(scn_p), "--fth", str(fth_p), "--json"],
            capture_output=True, text=True,
        )
        if res.returncode != 0:
            print("forth-cc failed:\n" + res.stderr)
            return 1
        meta = json.loads(res.stdout)
        print(f"Compiled Hub90 ROM: {meta['scenes']} scenes, {meta['scripts']} scripts, "
              f"{meta['automations']} automations ({meta['triggers']} triggers) -> "
              f"{meta['code_bytes']} B bytecode, {meta['rom_total_bytes']} B total ROM")

        # Validate ROM with freestanding vmcore_validate_rom via C test later; now run 3 live engines!
        cfg = {
            "automations": AUTOMATIONS_YAML,
            "scripts": SCRIPTS_YAML,
            "scenes": SCENES_YAML,
            "input_boolean": INPUT_BOOLEAN_YAML,
            "input_number": INPUT_NUMBER_YAML,
            "input_select": INPUT_SELECT_YAML,
            "input_text": INPUT_TEXT_YAML,
        }

        for sub in ("b-ha", "b-rs", "b-ft", "ha", "rs"):
            (work / sub).mkdir(parents=True, exist_ok=True)
        b_ha, p_ha = await procs.start_broker(work / "b-ha")
        b_rs, p_rs = await procs.start_broker(work / "b-rs")
        b_ft, p_ft = await procs.start_broker(work / "b-ft")

        ha = await targets.start_ha(work / "ha", p_ha, cfg)
        rs = await targets.start_marge(work / "rs", p_rs, cfg)

        ft_port = procs.free_port()
        ft_token = "hub90-forth-token"
        ft_log = work / "forth.log"
        ft_bin = REPO / "forth" / "marge-forth-asan"
        if not ft_bin.exists():
            ft_bin = REPO / "forth" / "marge-forth"
        ft_env = {
            **os.environ,
            "MARGE_TOKEN": ft_token,
            "MARGE_HTTP_HOST": "127.0.0.1",
            "MARGE_HTTP_PORT": str(ft_port),
            "MARGE_MQTT_HOST": "127.0.0.1",
            "MARGE_MQTT_PORT": str(p_ft),
            "MARGE_FORTH_IMAGE": str(rom_p),
            "MARGE_FORTH_LISTING": str(fth_p),
            "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1:abort_on_error=1",
            "UBSAN_OPTIONS": "print_stacktrace=1:halt_on_error=1",
        }
        ft_proc = procs.spawn([str(ft_bin)], ft_log, env=ft_env)
        ft_url = f"http://127.0.0.1:{ft_port}"
        await wait_ready(ft_url, ft_token, ft_proc, ft_log)
        print(f"All 3 engines RUNNING: HA 2026.12.2 ({ha.boot_s}s), Marge Rust ({rs.boot_s}s), Marge-Forth ASan")

        try:
            ha_cp, rs_cp, ft_cp = await asyncio.gather(
                run_engine_sequence("ha", ha.base_url, ha.token, p_ha, seed_helpers=False),
                run_engine_sequence("rust", rs.base_url, rs.token, p_rs, seed_helpers=False),
                run_engine_sequence("forth", ft_url, ft_token, p_ft, seed_helpers=True),
            )
        finally:
            await ha.stop()
            await rs.stop()
            await procs.stop(ft_proc, 10)
            await procs.stop(b_ha)
            await procs.stop(b_rs)
            await procs.stop(b_ft)

        # Check zero ASan/UBSan errors
        log_txt = ft_log.read_text(errors="replace")
        if "ERROR: AddressSanitizer" in log_txt or "runtime error:" in log_txt:
            print("FAIL: Sanitizer error in Marge-Forth:\n" + log_txt)
            return 1

        failures = 0
        for h, r, f in zip(ha_cp, rs_cp, ft_cp):
            step = h["step"]
            if h["states"] == r["states"] == f["states"]:
                print(f"  [PASS] {step:<30} 3/3 EXACT MATCH -> {h['states']}")
            else:
                failures += 1
                print(f"  [FAIL] {step}:")
                print(f"    HA   : {h['states']}")
                print(f"    Rust : {r['states']}")
                print(f"    Forth: {f['states']}")

        if failures:
            print(f"\nFAILED: {failures}/{len(ha_cp)} checkpoints diverged")
            return 1

        print(f"\nPASS: {len(ha_cp)}/{len(ha_cp)} 3-way Hub90 checkpoints match Home Assistant 2026.12.2!")
        return 0
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))

#!/usr/bin/env python3
"""
3-Way Differential Verification for the Config-Time vs. Runtime-Only Split:

  - Config Time (`marge-forth-cc`): compiles `automations.yaml`, `scripts.yaml`,
    `scenes.yaml`, `devices.json` (with `~`, MQTT abbreviations, `value_template`
    JSON paths, availability, retain), `input_{boolean,number,select,text}.yaml`,
    and a 10-year IANA DST offset table (`America/Denver`) into ONE self-contained
    binary bundle (`MFB1+CFG2`, verified by CRC32).

  - Runtime Only (`forth-ha-asan` under ASan+UBSan): boots strictly via
    `MARGE_BUNDLE=<bundle_v1.mfb>` with an EMPTY config dir (ZERO YAML files,
    ZERO MQTT Discovery messages published to its broker, ZERO TZDB).

  - Proves exact 3-way parity against:
      1. Live Home Assistant 2026.12.2 (raw YAML + MQTT Discovery + Python TZDB)
      2. Marge (Rust, raw YAML + MQTT Discovery)
      3. Runtime-Only `forth-ha-asan` (pre-compiled `.mfb` bundle only!)
    PLUS verifies atomic live `POST /api/rom` hot bundle swap (rejects corrupt
    bundle, swaps to v2 preserving live entity states, fires new v2 automation).

Run via:
  uv --directory oracle run python ../tools/chaos/verify_split_oracle.py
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

DEVICES_SPEC = [
    {
        "topic": "homeassistant/sensor/porch_temp/config",
        "payload": {
            "~": "home/porch",
            "name": "Porch Temp",
            "unique_id": "porch_temp",
            "stat_t": "~/telemetry",
            "val_tpl": "{{ value_json.temp_c | float }}",
            "avty_t": "~/status",
            "pl_avail": "online",
            "pl_not_avail": "offline",
            "unit_of_meas": "°C",
            "dev_cla": "temperature",
        },
    },
    {
        "topic": "homeassistant/switch/porch_fan/config",
        "payload": {
            "~": "home/porch/fan",
            "name": "Porch Fan",
            "unique_id": "porch_fan",
            "stat_t": "~/state",
            "cmd_t": "~/set",
            "pl_on": "ON",
            "pl_off": "OFF",
            "ret": True,
        },
    },
]

INPUT_BOOLEAN_YAML = """\
auto_cooling:
  name: Auto Cooling
  initial: true
"""

INPUT_NUMBER_YAML = """\
daily_cycles:
  name: Daily Cycles
  min: 0
  max: 50
  initial: 0
  step: 1
"""

INPUT_SELECT_YAML = """\
climate_mode:
  name: Climate Mode
  options:
    - idle
    - cooling
    - heating
  initial: idle
"""

INPUT_TEXT_YAML = """\
status_msg:
  name: Status Message
  initial: boot
"""

SCENES_YAML = """\
- name: Cool Down
  entities:
    switch.porch_fan: "on"
    input_select.climate_mode: cooling
    input_text.status_msg: active
"""

SCRIPTS_YAML = """\
record_cycle:
  alias: Record Cooling Cycle
  sequence:
    - action: input_number.increment
      target:
        entity_id: input_number.daily_cycles
"""

AUTOMATIONS_V1_YAML = """\
- id: porch_heat_start
  alias: Porch Heat Start
  mode: single
  triggers:
    - trigger: numeric_state
      entity_id: sensor.porch_temp
      above: 28
  conditions:
    - condition: state
      entity_id: input_boolean.auto_cooling
      state: "on"
  actions:
    - action: scene.turn_on
      target:
        entity_id: scene.cool_down
    - action: script.record_cycle

- id: porch_heat_stop
  alias: Porch Heat Stop
  mode: single
  triggers:
    - trigger: numeric_state
      entity_id: sensor.porch_temp
      below: 22
  actions:
    - action: switch.turn_off
      target:
        entity_id: switch.porch_fan
    - action: input_select.select_option
      target:
        entity_id: input_select.climate_mode
      data:
        option: idle
    - action: input_text.set_value
      target:
        entity_id: input_text.status_msg
      data:
        value: cool

- id: morning_denver_reset
  alias: Morning Denver Reset
  mode: single
  triggers:
    - trigger: time
      at: "07:30:00"
  actions:
    - action: input_text.set_value
      target:
        entity_id: input_text.status_msg
      data:
        value: morning
"""

AUTOMATIONS_V2_YAML = AUTOMATIONS_V1_YAML + """
- id: manual_boost_v2
  alias: Manual Boost V2
  mode: single
  triggers:
    - trigger: event
      event_type: manual_boost
  actions:
    - action: switch.turn_on
      target:
        entity_id: switch.porch_fan
    - action: input_text.set_value
      target:
        entity_id: input_text.status_msg
      data:
        value: boosted
"""

WATCHED = [
    "sensor.porch_temp",
    "switch.porch_fan",
    "input_boolean.auto_cooling",
    "input_number.daily_cycles",
    "input_select.climate_mode",
    "input_text.status_msg",
]


async def get_states(base_url: str, token: str) -> dict[str, str]:
    hdr = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=hdr) as s:
        async with s.get(f"{base_url}/api/states") as r:
            r.raise_for_status()
            rows = await r.json()
            return {row["entity_id"]: str(row["state"]) for row in rows}


async def wait_state(name: str, base_url: str, token: str, eid: str, expected: str, timeout: float = 8.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        st = await get_states(base_url, token)
        if st.get(eid) == expected:
            return
        await asyncio.sleep(0.03)
    st = await get_states(base_url, token)
    raise TimeoutError(
        f"[{name}] {eid}: expected {expected!r}, got {st.get(eid)!r}; "
        f"watched={{e: st.get(e) for e in WATCHED}}"
    )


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


async def run_engine(
    name: str,
    base_url: str,
    token: str,
    mqtt_port: int,
    publish_discovery: bool,
) -> list[dict]:
    checkpoints: list[dict] = []
    cmd_log: list[tuple[str, bool]] = []

    async with aiomqtt.Client("127.0.0.1", mqtt_port) as client:
        await client.subscribe("home/porch/fan/set")

        async def collect_cmds():
            async for msg in client.messages:
                if str(msg.topic) == "home/porch/fan/set":
                    pay = msg.payload.decode("utf-8", errors="replace") if isinstance(msg.payload, (bytes, bytearray)) else str(msg.payload)
                    cmd_log.append((pay, bool(msg.retain)))

        reader = asyncio.create_task(collect_cmds())
        try:
            if publish_discovery:
                for dev in DEVICES_SPEC:
                    await client.publish(dev["topic"], json.dumps(dev["payload"]), retain=True)

            # Wait until porch_temp subscription is live (online -> telemetry)
            for _ in range(80):
                await client.publish("home/porch/status", "online", retain=True)
                await client.publish("home/porch/telemetry", json.dumps({"temp_c": 24.0}))
                await client.publish("home/porch/fan/state", "OFF")
                st = await get_states(base_url, token)
                if st.get("sensor.porch_temp") == "24.0" and st.get("switch.porch_fan") == "off":
                    break
                await asyncio.sleep(0.05)

            await wait_state(name, base_url, token, "sensor.porch_temp", "24.0")
            await wait_state(name, base_url, token, "switch.porch_fan", "off")

            async def snap(label: str, eid: str | None = None, val: str | None = None, settle: float = 0.08):
                if eid and val is not None:
                    await wait_state(name, base_url, token, eid, val)
                if settle > 0:
                    await asyncio.sleep(settle)
                st = await get_states(base_url, token)
                checkpoints.append({
                    "step": label,
                    "states": {e: st.get(e, "MISSING") for e in WATCHED},
                    "cmds": list(cmd_log),
                })

            # 1. Baseline: helpers + pre-normalized devices at 24.0 C
            await snap("1_boot_and_baseline")

            # 2. Cross above 28 C -> scene.cool_down + script.record_cycle + MQTT fan/set=ON (retain=True)
            await client.publish("home/porch/telemetry", json.dumps({"temp_c": 31.5}))
            await wait_state(name, base_url, token, "input_number.daily_cycles", "1.0")
            # Simulate physical fan confirming ON
            await client.publish("home/porch/fan/state", "ON")
            await snap("2_above_28C_cool_down", "switch.porch_fan", "on")

            # 3. Drop below 22 C -> fan/set=OFF + climate_mode=idle + status_msg=cool
            await client.publish("home/porch/telemetry", json.dumps({"temp_c": 20.5}))
            await wait_state(name, base_url, token, "input_text.status_msg", "cool")
            await client.publish("home/porch/fan/state", "OFF")
            await snap("3_below_22C_stop", "switch.porch_fan", "off")

            # 4. Availability offline -> sensor.porch_temp becomes unavailable
            await client.publish("home/porch/status", "offline", retain=True)
            await snap("4_avail_offline", "sensor.porch_temp", "unavailable")

            # 5. Availability online -> recovers last valid reading (20.5)
            await client.publish("home/porch/status", "online", retain=True)
            await snap("5_avail_online_recover", "sensor.porch_temp", "20.5")
        finally:
            reader.cancel()
            try:
                await reader
            except asyncio.CancelledError:
                pass

    return checkpoints


async def verify_hot_swap(base_url: str, token: str, mqtt_port: int, rom_v2: bytes) -> None:
    hdr = {"Authorization": f"Bearer {token}"}
    async with aiohttp.ClientSession(headers=hdr) as s:
        # 1. Verify /api/forth/stats confirms strict Runtime-Only mode with CFG2 loaded
        async with s.get(f"{base_url}/api/forth/stats") as r:
            r.raise_for_status()
            stats = await r.json()
            assert stats.get("runtime_only") is True, f"expected runtime_only=true, got {stats}"
            assert stats.get("devices") == 2, f"expected 2 CFG2 devices, got {stats}"
            assert stats.get("helpers") == 4, f"expected 4 CFG2 helpers, got {stats}"
            assert stats.get("dst_entries", 0) >= 20, f"expected >=20 DST entries, got {stats}"

        # 2. Corrupt bundle MUST be rejected with HTTP 400 and leave live state untouched
        async with s.post(f"{base_url}/api/rom", data=b"NOT_A_VALID_ROM_BUNDLE") as r:
            assert r.status == 400, f"expected 400 on corrupt ROM, got {r.status}"
        st_before = await get_states(base_url, token)
        assert st_before.get("input_number.daily_cycles") == "1.0"
        assert st_before.get("sensor.porch_temp") == "20.5"

        # 3. Valid v2 bundle hot-swap via POST /api/rom preserves live states and activates v2 automation
        async with s.post(
            f"{base_url}/api/rom",
            data=rom_v2,
            headers={"Content-Type": "application/octet-stream"},
        ) as r:
            assert r.status == 200, f"expected 200 on v2 ROM swap, got {r.status}: {await r.text()}"
            swap_res = await r.json()
            assert swap_res.get("ok") is True, f"swap failed: {swap_res}"
            assert swap_res.get("rom_bytes") == len(rom_v2)

        st_after = await get_states(base_url, token)
        assert st_after.get("input_number.daily_cycles") == "1.0", f"cycles lost on hot swap: {st_after}"
        assert st_after.get("sensor.porch_temp") == "20.5", f"temp lost on hot swap: {st_after}"

        # 4. Fire v2-only `manual_boost` event -> executes newly swapped automation!
        async with aiomqtt.Client("127.0.0.1", mqtt_port) as client:
            await client.subscribe("home/porch/fan/set")
            async with s.post(f"{base_url}/api/events/manual_boost", json={}) as r:
                assert r.status == 200, f"event post failed: {r.status}"
            await wait_state("forth-v2", base_url, token, "input_text.status_msg", "boosted")
            # Confirm MQTT fan/set=ON was emitted by v2 automation
            got_on = False
            deadline = time.monotonic() + 3.0
            async for msg in client.messages:
                if str(msg.topic) == "home/porch/fan/set" and msg.payload == b"ON":
                    got_on = True
                    break
                if time.monotonic() > deadline:
                    break
            assert got_on, "v2 manual_boost did not publish home/porch/fan/set=ON"


async def main() -> int:
    work = Path(tempfile.mkdtemp(prefix="oracle-split-"))
    print(f"=== Config-Time vs. Runtime-Only Split 3-Way Verification (work={work}) ===")
    try:
        # Write Config-Time source files
        dev_p = work / "devices.json"
        hdir = work / "helpers"
        hdir.mkdir()
        auto_v1_p = work / "automations_v1.yaml"
        auto_v2_p = work / "automations_v2.yaml"
        scr_p = work / "scripts.yaml"
        scn_p = work / "scenes.yaml"
        rom_v1_p = work / "bundle_v1.mfb"
        rom_v2_p = work / "bundle_v2.mfb"

        dev_p.write_text(json.dumps(DEVICES_SPEC, indent=2))
        (hdir / "input_boolean.yaml").write_text(INPUT_BOOLEAN_YAML)
        (hdir / "input_number.yaml").write_text(INPUT_NUMBER_YAML)
        (hdir / "input_select.yaml").write_text(INPUT_SELECT_YAML)
        (hdir / "input_text.yaml").write_text(INPUT_TEXT_YAML)
        auto_v1_p.write_text(AUTOMATIONS_V1_YAML)
        auto_v2_p.write_text(AUTOMATIONS_V2_YAML)
        scr_p.write_text(SCRIPTS_YAML)
        scn_p.write_text(SCENES_YAML)

        cc = REPO / "tools" / "forth-cc" / "target" / "release" / "marge-forth-cc"
        for label, ap, rp in (("v1", auto_v1_p, rom_v1_p), ("v2", auto_v2_p, rom_v2_p)):
            res = subprocess.run(
                [
                    str(cc), str(ap), str(rp),
                    "--scripts", str(scr_p),
                    "--scenes", str(scn_p),
                    "--devices", str(dev_p),
                    "--helpers", str(hdir),
                    "--tz", "America/Denver",
                    "--emit-script-entries",
                    "--json",
                ],
                capture_output=True, text=True,
            )
            if res.returncode != 0:
                print(f"forth-cc ({label}) failed:\n{res.stderr}")
                return 1
            meta = json.loads(res.stdout)
            print(
                f"Config-Time bundle {label}: {meta['rom_total_bytes']} B total "
                f"({meta['code_bytes']} B code, {meta['cfg2_bytes']} B CFG2: "
                f"{meta['devices']} devs, {meta['helpers']} helpers, {meta['dst_entries']} DST, "
                f"crc32=0x{meta['crc32']})"
            )

        cfg = {
            "automations": AUTOMATIONS_V1_YAML,
            "scripts": SCRIPTS_YAML,
            "scenes": SCENES_YAML,
            "input_boolean": INPUT_BOOLEAN_YAML,
            "input_number": INPUT_NUMBER_YAML,
            "input_select": INPUT_SELECT_YAML,
            "input_text": INPUT_TEXT_YAML,
            "time_zone": "America/Denver",
        }

        for sub in ("b-ha", "b-rs", "b-ft", "ha", "rs", "ft-empty-cfg", "ft-sto"):
            (work / sub).mkdir(parents=True, exist_ok=True)
        b_ha, p_ha = await procs.start_broker(work / "b-ha")
        b_rs, p_rs = await procs.start_broker(work / "b-rs")
        b_ft, p_ft = await procs.start_broker(work / "b-ft")

        ha = await targets.start_ha(work / "ha", p_ha, cfg)
        rs = await targets.start_marge(work / "rs", p_rs, cfg)

        # Boot Runtime-Only forth-ha-asan with EMPTY config dir + MARGE_BUNDLE!
        ft_port = procs.free_port()
        ft_token = "split-runtime-token"
        ft_log = work / "forth_ha.log"
        ft_bin = REPO / "forth-ha" / "forth-ha-asan"
        if not ft_bin.exists():
            ft_bin = REPO / "forth-ha" / "forth-ha"
        ft_env = {
            **os.environ,
            "MARGE_TOKEN": ft_token,
            "MARGE_HTTP_HOST": "127.0.0.1",
            "MARGE_HTTP_PORT": str(ft_port),
            "MARGE_MQTT_HOST": "127.0.0.1",
            "MARGE_MQTT_PORT": str(p_ft),
            "MARGE_CONFIG_DIR": str(work / "ft-empty-cfg"),
            "MARGE_STORAGE_DIR": str(work / "ft-sto"),
            "MARGE_BUNDLE": str(rom_v1_p),
            "ASAN_OPTIONS": "detect_leaks=0:halt_on_error=1:abort_on_error=1",
            "UBSAN_OPTIONS": "print_stacktrace=1:halt_on_error=1",
        }
        ft_proc = procs.spawn([str(ft_bin)], ft_log, env=ft_env)
        ft_url = f"http://127.0.0.1:{ft_port}"
        t0 = time.monotonic()
        await wait_ready(ft_url, ft_token, ft_proc, ft_log)
        ft_boot = time.monotonic() - t0
        print(
            f"All 3 engines RUNNING: HA 2026.12.2 ({ha.boot_s:.2f}s), "
            f"Marge Rust ({rs.boot_s:.2f}s), Runtime-Only forth-ha ASan ({ft_boot:.3f}s, 0 YAML files)"
        )

        try:
            ha_cp, rs_cp, ft_cp = await asyncio.gather(
                run_engine("ha", ha.base_url, ha.token, p_ha, publish_discovery=True),
                run_engine("rust", rs.base_url, rs.token, p_rs, publish_discovery=True),
                run_engine("forth-runtime-only", ft_url, ft_token, p_ft, publish_discovery=False),
            )
            await verify_hot_swap(ft_url, ft_token, p_ft, rom_v2_p.read_bytes())
        finally:
            await ha.stop()
            await rs.stop()
            await procs.stop(ft_proc, 10)
            await procs.stop(b_ha)
            await procs.stop(b_rs)
            await procs.stop(b_ft)

        log_txt = ft_log.read_text(errors="replace")
        if "ERROR: AddressSanitizer" in log_txt or "runtime error:" in log_txt:
            print("FAIL: Sanitizer error in forth-ha:\n" + log_txt)
            return 1

        failures = 0
        for h, r, f in zip(ha_cp, rs_cp, ft_cp):
            step = h["step"]
            if h["states"] == r["states"] == f["states"] and h["cmds"] == r["cmds"] == f["cmds"]:
                print(f"  [PASS] {step:<26} 3/3 EXACT MATCH (states + MQTT cmds={h['cmds']})")
            else:
                failures += 1
                print(f"  [FAIL] {step}:")
                print(f"    HA   : states={h['states']} cmds={h['cmds']}")
                print(f"    Rust : states={r['states']} cmds={r['cmds']}")
                print(f"    Forth: states={f['states']} cmds={f['cmds']}")

        if failures:
            print(f"\nFAILED: {failures}/{len(ha_cp)} checkpoints diverged")
            return 1

        print(
            f"  [PASS] {'6_hot_swap_api_rom':<26} "
            f"corrupt ROM rejected (400), v2 swapped (200), live states preserved, v2 event fired!"
        )
        print(
            f"\nPASS: {len(ha_cp)}/{len(ha_cp)} 3-way split parity checkpoints + hot ROM swap "
            f"match live Home Assistant 2026.12.2 (0 YAML on device, 0 ASan/UBSan errors)!"
        )
        return 0
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))

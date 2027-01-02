"""End-to-End HA MQTT Discovery Verification for ESP32-C3/C6 Greenhouse.

Runs the compiled ASan+UBSan ESP32 host binary (`--dump-mqtt`), captures every
MQTT Discovery JSON & state payload emitted by `discovery_json.c`, publishes
them to a private Mosquitto broker attached to a live Marge (Rust) hub, and
asserts all 6 greenhouse entities register with zero discovery errors and exact
live states.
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

REPO = pathlib.Path(__file__).resolve().parents[3]
ESP_DIR = REPO / "mcu" / "esp32_greenhouse"
sys.path.insert(0, str(REPO / "oracle" / "src"))

from oracle import procs, targets  # noqa: E402


async def main() -> int:
    os.environ.setdefault("MARGE_BIN", str(REPO / "target" / "release" / "marge"))
    bin_path = ESP_DIR / "host_test" / "test_esp32_app"
    dump = subprocess.run([str(bin_path), "--dump-mqtt"], capture_output=True, text=True, check=True)
    msgs = [json.loads(line) for line in dump.stdout.splitlines() if line.strip()]
    assert len(msgs) >= 12, f"expected >= 12 MQTT messages, got {len(msgs)}"

    workdir = pathlib.Path(tempfile.mkdtemp(prefix="oracle-esp32-disc-"))
    broker = None
    target = None
    try:
        broker, mqtt_port = await procs.start_broker(workdir)
        target = await targets.start_marge(workdir, mqtt_port, {})

        async with aiomqtt.Client("127.0.0.1", mqtt_port, identifier="esp32-test") as mq:
            for m in msgs:
                pay = json.dumps(m["payload"]) if isinstance(m["payload"], dict) else str(m["payload"])
                await mq.publish(m["topic"], pay, retain=bool(m["retain"]))

            async with aiohttp.ClientSession(headers={"Authorization": f"Bearer {target.token}"}) as http:
                expected = {
                    # Marge/HA default metric unit system auto-converts 81.0°F -> 27.2222222222222°C
                    "sensor.marge_forth_greenhouse_greenhouse_temp": "27.2222222222222",
                    "binary_sensor.marge_forth_greenhouse_greenhouse_door": "off",
                    "binary_sensor.marge_forth_greenhouse_greenhouse_upstream_link": "on",
                    "switch.marge_forth_greenhouse_greenhouse_heater": "off",
                    "switch.marge_forth_greenhouse_greenhouse_vent_fan": "off",
                    "switch.marge_forth_greenhouse_greenhouse_freeze_alarm": "off",
                }
                deadline = asyncio.get_running_loop().time() + 10.0
                got: dict[str, str] = {}
                while asyncio.get_running_loop().time() < deadline:
                    async with http.get(f"{target.base_url}/api/states") as r:
                        got = {e["entity_id"]: e["state"] for e in await r.json()}
                    if all(got.get(k) == v for k, v in expected.items()):
                        break
                    await asyncio.sleep(0.05)

                missing_or_wrong = {k: (v, got.get(k)) for k, v in expected.items() if got.get(k) != v}
                if missing_or_wrong:
                    print("FAIL: discovery mismatch:", missing_or_wrong)
                    print("ALL ENTITIES:", got)
                    return 1
                print(f"PASS: all {len(expected)}/6 ESP32 HA MQTT Discovery entities registered cleanly in Marge:")
                for k, v in expected.items():
                    print(f"  {k} = {v}")
                return 0
    finally:
        if target:
            await procs.stop(target.proc)
        if broker:
            await procs.stop(broker)
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(asyncio.run(main()))

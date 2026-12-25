"""Load test: the same workload against both systems, live, on this machine.

Workload: discover N MQTT sensors (each with a JSON value template), then
send M readings to every one of them, then read all states over REST.
Nothing is subscribed to the event bus, so the harness is not the bottleneck
more than it has to be. The final states are checked, so a system cannot
look fast by dropping messages.
"""
from __future__ import annotations

import asyncio
import json
import os
import statistics
import tempfile
import time
from pathlib import Path

import aiohttp
import aiomqtt

from . import procs
from .driver import BIRTH_TOPIC, SYNC_CONFIG_TOPIC, SYNC_ENTITY, SYNC_TOPIC
from .targets import STARTERS


class Load:
    def __init__(self, target, http, mq):
        self.t, self.http, self.mq, self.n = target, http, mq, 0

    async def state(self, entity_id: str) -> str | None:
        async with self.http.get(f"{self.t.base_url}/api/states/{entity_id}") as r:
            return (await r.json()).get("state") if r.status == 200 else None

    async def wait_state(self, entity_id: str, want: str, timeout: float, republish=None) -> None:
        deadline = time.monotonic() + timeout
        last_pub = 0.0
        while await self.state(entity_id) != want:
            if time.monotonic() > deadline:
                raise TimeoutError(f"{self.t.name}: {entity_id} never reached {want!r} within {timeout}s")
            if republish and time.monotonic() - last_pub > 0.1:
                await self.mq.publish(*republish)
                last_pub = time.monotonic()
            await asyncio.sleep(0.001)

    async def barrier(self, timeout: float = 120) -> None:
        """Everything published before this call has been processed when it returns."""
        self.n += 1
        await self.mq.publish(SYNC_TOPIC, str(self.n))
        await self.wait_state(SYNC_ENTITY, str(self.n), timeout)


async def run_load(target_name: str, entities: int, readings: int) -> dict:
    work = Path(tempfile.mkdtemp(prefix=f"oracle-perf-{target_name}-"))
    broker, port = await procs.start_broker(work)
    target = None
    try:
        async with aiomqtt.Client("127.0.0.1", port, identifier="perf-watch") as watch, \
                   aiomqtt.Client("127.0.0.1", port, identifier="perf-load") as mq:
            await watch.subscribe(BIRTH_TOPIC)
            target = await STARTERS[target_name](work, port, {})
            async with asyncio.timeout(30):
                async for m in watch.messages:
                    if bytes(m.payload) == b"online":
                        break
            async with aiohttp.ClientSession(headers={"Authorization": f"Bearer {target.token}"}) as http:
                load = Load(target, http, mq)
                await mq.publish(SYNC_CONFIG_TOPIC, json.dumps(
                    {"name": "oracle sync", "unique_id": "oracle_sync", "state_topic": SYNC_TOPIC}))
                await load.wait_state(SYNC_ENTITY, "init", 15, republish=(SYNC_TOPIC, "init"))
                idle = procs.usage(target.proc.pid)

                t0 = time.monotonic()
                for i in range(entities):
                    await mq.publish(f"homeassistant/sensor/load_{i}/config", json.dumps({
                        "name": f"Load {i}", "unique_id": f"load_{i}", "state_topic": f"load/{i}",
                        "value_template": "{{ value_json.v }}", "unit_of_measurement": "W"}))
                await load.barrier()
                # A system may subscribe to the new topics on a delay; wait until the
                # first and last sensors demonstrably receive messages.
                for i in (0, entities - 1):
                    await load.wait_state(f"sensor.load_{i}", "-1", 30,
                                          republish=(f"load/{i}", json.dumps({"v": -1})))
                discovery_s = time.monotonic() - t0
                after_discovery = procs.usage(target.proc.pid)

                cpu0 = after_discovery["cpu_s"]
                t0 = time.monotonic()
                for r in range(readings):
                    for i in range(entities):
                        await mq.publish(f"load/{i}", '{"v": %d, "seq": %d}' % (r * 7 % 1000, r))
                sent_s = time.monotonic() - t0
                await load.barrier()
                updates_s = time.monotonic() - t0

                samples = []
                body = []
                for _ in range(30):
                    t1 = time.monotonic()
                    async with http.get(f"{target.base_url}/api/states") as resp:
                        body = await resp.json()
                    samples.append((time.monotonic() - t1) * 1000)
                want = str((readings - 1) * 7 % 1000)
                got = {s["entity_id"]: s["state"] for s in body if s["entity_id"].startswith("sensor.load_")}
                wrong = [e for e, v in got.items() if v != want]
                if len(got) != entities or wrong:
                    raise RuntimeError(f"{target_name}: wrong result: {len(got)}/{entities} sensors, "
                                       f"{len(wrong)} with a stale value (e.g. {wrong[:3]})")
                end = procs.usage(target.proc.pid)
                msgs = entities * readings
                return {
                    "boot_s": target.boot_s,
                    "idle_rss_mb": idle["rss_mb"],
                    "loaded_rss_mb": after_discovery["rss_mb"],
                    "peak_rss_mb": end["peak_rss_mb"],
                    "discovery_s": round(discovery_s, 3),
                    "updates_s": round(updates_s, 3),
                    "updates_per_s": round(msgs / updates_s),
                    "harness_limit_per_s": round(msgs / sent_s),
                    "updates_cpu_s": round(end["cpu_s"] - cpu0, 2),
                    "states_ms": round(statistics.median(samples), 2),
                }
    finally:
        if target is not None:
            await target.stop()
        await procs.stop(broker)


ROWS = [
    ("boot_s", "boot to RUNNING", "s", "lower"),
    ("idle_rss_mb", "memory, idle", "MB", "lower"),
    ("loaded_rss_mb", "memory, entities loaded", "MB", "lower"),
    ("peak_rss_mb", "memory, peak", "MB", "lower"),
    ("discovery_s", "discover all entities", "s", "lower"),
    ("updates_s", "process all readings", "s", "lower"),
    ("updates_per_s", "readings per second", "", "higher"),
    ("updates_cpu_s", "CPU spent on readings", "s", "lower"),
    ("states_ms", "GET /api/states median", "ms", "lower"),
]


def report(entities: int, readings: int, results: dict, budgets: dict) -> int:
    print(f"\nload: {entities} sensors x {readings} readings = {entities * readings} messages\n")
    names = list(results)
    print("  " + "".ljust(28) + "".join(n.rjust(14) for n in names) + ("ratio".rjust(10) if len(names) == 2 else ""))
    failed = 0
    for key, label, unit, better in ROWS:
        cells = "".join(f"{results[n][key]:g}{unit}".rjust(14) for n in names)
        extra = ""
        if set(names) == {"marge", "ha"}:
            m, h = results["marge"][key], results["ha"][key]
            ratio = (m / h) if h else float("inf")
            extra = f"{ratio:.3f}x".rjust(10)
            rule = budgets.get(key)
            if rule and ((ratio > rule["max_ratio"]) if better == "lower" else (ratio < rule["min_ratio"])):
                enforced = rule.get("mode") == "enforce"
                failed += enforced
                bound = rule.get("max_ratio", rule.get("min_ratio"))
                extra += f"  {'OVER BUDGET' if enforced else 'over budget (observe)'} (limit {bound}x)"
        print("  " + label.ljust(28) + cells + extra)
    for n in names:
        r = results[n]
        if r["updates_per_s"] > 0.9 * r["harness_limit_per_s"]:
            print(f"\n  note: {n} kept pace with the publisher ({r['harness_limit_per_s']}/s), "
                  "so its readings-per-second figure is a lower bound.")
    if set(names) == {"marge", "ha"}:
        print("\n  Home Assistant here is feature complete and Marge is not, so the memory and boot ratios"
              "\n  overstate Marge's advantage. Marge's own trend is in docs/perf-history.md.")
    return 1 if failed else 0


PAIRS = 3


async def pair(old: str, new: str, entities: int, readings: int) -> None:
    """Run two builds of Marge in turn, several times each, so that a slow
    machine slows both, and print the median of each figure with its range."""
    runs = {old: [], new: []}
    for _ in range(PAIRS):
        for binary, got in runs.items():
            os.environ["MARGE_BIN"] = binary
            got.append(await run_load("marge", entities, readings))
    print(f"\nload: {entities} sensors x {readings} readings, {PAIRS} runs of each build in turn: median (lowest to highest)\n")
    print("  " + "".ljust(28) + "old".rjust(26) + "new".rjust(26) + "ratio".rjust(9))
    for key, label, unit, _ in ROWS:
        cells, medians = "", []
        for got in runs.values():
            figures = [r[key] for r in got]
            medians.append(statistics.median(figures))
            cells += f"{medians[-1]:g}{unit} ({min(figures):g} to {max(figures):g})".rjust(26)
        print("  " + label.ljust(28) + cells + (f"{medians[1] / medians[0]:.2f}x" if medians[0] else "-").rjust(9))


HISTORY_HEADER = """# Marge load-test history

Marge's own figures after each change that touched the message path, so the
cost of every feature is visible. Appended by `scripts/perf.sh --label "..."`.
Memory is comparable between machines; CPU and time are not, so compare those
only between rows recorded on the same machine, and not to judge a change:
`scripts/perf-pair.sh` runs the old and new builds in turn for that. The Home Assistant column is
the same load on the same machine in the same run, for scale.

| date | change | load | idle MB | loaded MB | peak MB | discovery s | CPU for readings s | GET states ms | HA peak MB | HA CPU s |
|---|---|---|---|---|---|---|---|---|---|---|
"""


def append_history(path: Path, label: str, entities: int, readings: int, results: dict) -> None:
    m, h = results["marge"], results.get("ha", {})
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(HISTORY_HEADER)
    row = [time.strftime("%Y-%m-%d"), label, f"{entities}x{readings}", m["idle_rss_mb"], m["loaded_rss_mb"],
           m["peak_rss_mb"], m["discovery_s"], m["updates_cpu_s"], m["states_ms"],
           h.get("peak_rss_mb", ""), h.get("updates_cpu_s", "")]
    with path.open("a") as f:
        f.write("| " + " | ".join(str(c) for c in row) + " |\n")
    print(f"\n  appended to {path.relative_to(path.parents[1])}")

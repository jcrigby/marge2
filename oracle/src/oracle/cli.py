"""oracle record | verify

record  plays scenarios against the pinned Home Assistant and writes golden traces.
verify  plays scenarios against a target (default: marge) and diffs against golden.
"""
from __future__ import annotations

import argparse
import asyncio
import fnmatch
import hashlib
import json
import re
import shutil
import sys
import tempfile
import time
from pathlib import Path

import yaml

from .diff import diff
from .driver import run_scenario
from .normalize import normalize
from .targets import HA_VERSION, ROOT

SCENARIOS = ROOT / "scenarios"
GOLDEN = ROOT / "golden"
APPROVED = ROOT / "approved-differences.yaml"
ORACLE_ID = f"homeassistant=={HA_VERSION}"


def load_scenarios(names: list[str]) -> list[tuple[str, Path, dict]]:
    files = sorted(SCENARIOS.glob("*.yaml"))
    if names:
        wanted = [f for f in files if any(fnmatch.fnmatch(f.stem, n) for n in names)]
        missing = [n for n in names if not any(fnmatch.fnmatch(f.stem, n) for f in files)]
        if missing:
            sys.exit(f"no scenario matches: {', '.join(missing)}")
        files = wanted
    return [(f.stem, f, yaml.safe_load(f.read_text())) for f in files]


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()[:16]


def load_approved() -> list[dict]:
    if not APPROVED.exists():
        return []
    return (yaml.safe_load(APPROVED.read_text()) or {}).get("differences") or []


async def capture(name: str, scenario: dict, target: str, keep: bool) -> tuple[dict | None, str | None, Path]:
    work = Path(tempfile.mkdtemp(prefix=f"oracle-{target}-{name}-"))
    try:
        raw = await run_scenario(scenario, target, work)
        trace = normalize(raw, set(scenario.get("record_events", [])))
        if not keep:
            shutil.rmtree(work, ignore_errors=True)
        return trace, None, work
    except Exception as e:  # reported per scenario; the workdir is kept for the logs
        return None, f"{type(e).__name__}: {e}", work


async def gather_limited(jobs: int, coros):
    sem = asyncio.Semaphore(jobs)

    async def one(c):
        async with sem:
            return await c

    return await asyncio.gather(*(one(c) for c in coros))


def dump(obj) -> str:
    return json.dumps(obj, indent=1, sort_keys=True, ensure_ascii=False) + "\n"


async def cmd_record(args) -> int:
    scenarios = load_scenarios(args.names)
    from .targets import ensure_ha_template
    await ensure_ha_template()
    failed = 0
    for rep in range(args.repeat):
        results = await gather_limited(
            args.jobs, [capture(n, s, "ha", args.keep) for n, _, s in scenarios])
        for (name, path, _), (trace, err, work) in zip(scenarios, results):
            gpath = GOLDEN / f"{name}.json"
            if err:
                failed += 1
                print(f"ERROR {name}: {err}\n      logs: {work}")
                continue
            doc = {"oracle": ORACLE_ID, "scenario_sha": sha(path), "trace": trace}
            if args.check or rep > 0:
                old = json.loads(gpath.read_text()) if gpath.exists() else None
                d = diff(old, doc) if old else [{"path": "/", "expected": "golden file", "actual": "<missing>"}]
                if d:
                    failed += 1
                    print(f"DRIFT {name}: Home Assistant no longer matches the golden trace")
                    report(d, args.max_diffs)
                else:
                    print(f"ok    {name} (reproduced)")
            else:
                GOLDEN.mkdir(exist_ok=True)
                gpath.write_text(dump(doc))
                print(f"wrote {gpath.relative_to(ROOT.parent)}")
    return 1 if failed else 0


def report(diffs: list[dict], limit: int) -> None:
    for d in diffs[:limit]:
        print(f"    {d['path']}\n        expected: {d['expected']}\n        actual:   {d['actual']}")
    if len(diffs) > limit:
        print(f"    ... and {len(diffs) - limit} more")


async def cmd_verify(args) -> int:
    scenarios = load_scenarios(args.names)
    approved = load_approved()
    used = [0] * len(approved)
    started = time.monotonic()
    results = await gather_limited(
        args.jobs, [capture(n, s, args.target, args.keep) for n, _, s in scenarios])
    passed = failed = 0
    for (name, path, _), (trace, err, work) in zip(scenarios, results):
        gpath = GOLDEN / f"{name}.json"
        if not gpath.exists():
            failed += 1
            print(f"FAIL  {name}: no golden trace; run `oracle record {name}`")
            continue
        gold = json.loads(gpath.read_text())
        if gold["scenario_sha"] != sha(path):
            failed += 1
            print(f"FAIL  {name}: scenario changed since the golden trace was recorded; run `oracle record {name}`")
            continue
        if gold["oracle"] != ORACLE_ID:
            failed += 1
            print(f"FAIL  {name}: golden trace is from {gold['oracle']}, pin is {ORACLE_ID}; run `oracle record`")
            continue
        if err:
            failed += 1
            print(f"FAIL  {name}: {err}\n      logs: {work}")
            continue
        real, waived = [], 0
        for d in diff(gold["trace"], trace):
            for i, a in enumerate(approved):
                if fnmatch.fnmatch(name, a["scenario"]) and re.fullmatch(a["path"], d["path"]):
                    used[i] += 1
                    waived += 1
                    break
            else:
                real.append(d)
        note = f" ({waived} approved difference{'s' if waived != 1 else ''})" if waived else ""
        if real:
            failed += 1
            print(f"FAIL  {name}: {len(real)} difference{'s' if len(real) != 1 else ''} from {gold['oracle']}{note}")
            report(real, args.max_diffs)
        else:
            passed += 1
            print(f"ok    {name}{note}")
    stale = [a for a, n in zip(approved, used) if n == 0] if not args.names else []
    for a in stale:
        print(f"STALE approved difference no longer matches anything: {a['scenario']} {a['path']}")
    total = passed + failed
    print(f"\n{passed}/{total} scenarios match {ORACLE_ID} on target '{args.target}' "
          f"in {time.monotonic() - started:.1f}s")
    return 1 if failed or stale else 0


def main() -> None:
    p = argparse.ArgumentParser(prog="oracle", description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    for name in ("record", "verify"):
        sp = sub.add_parser(name)
        sp.add_argument("names", nargs="*", help="scenario names or globs (default: all)")
        sp.add_argument("-j", "--jobs", type=int, default=4)
        sp.add_argument("--keep", action="store_true", help="keep work directories with target logs")
        sp.add_argument("--max-diffs", type=int, default=12)
    rec = sub.choices["record"]
    rec.add_argument("--check", action="store_true", help="compare against golden instead of writing")
    rec.add_argument("--repeat", type=int, default=1,
                     help="record once, then replay N-1 more times and require identical traces")
    sub.choices["verify"].add_argument("--target", default="marge", choices=["marge", "ha"])
    args = p.parse_args()
    sys.exit(asyncio.run(cmd_record(args) if args.cmd == "record" else cmd_verify(args)))

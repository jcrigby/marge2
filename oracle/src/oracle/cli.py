"""oracle record | verify | perf

record  plays scenarios against the pinned Home Assistant and writes golden traces.
verify  plays scenarios against a target (default: marge) and diffs against golden.
perf    runs one load test against Marge and Home Assistant live and compares them.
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
# Scenarios of behaviour Home Assistant has and Marge does not yet: recorded
# like any other, counted in the score, and expected to differ until the
# behaviour is implemented and the scenario moves to scenarios/.
GAPS = ROOT / "gaps"
GOLDEN = ROOT / "golden"
APPROVED = ROOT / "approved-differences.yaml"
ORACLE_ID = f"homeassistant=={HA_VERSION}"


def load_scenarios(names: list[str]) -> list[tuple[str, Path, dict]]:
    files = sorted([*SCENARIOS.glob("*.yaml"), *GAPS.glob("*.yaml")], key=lambda f: (f.parent == GAPS, f.stem))
    clash = {f.stem for f in files if [g.stem for g in files].count(f.stem) > 1}
    if clash:
        sys.exit(f"scenario names used in both scenarios/ and gaps/: {', '.join(sorted(clash))}")
    if names:
        wanted = [f for f in files if any(fnmatch.fnmatch(f.stem, n) for n in names)]
        missing = [n for n in names if not any(fnmatch.fnmatch(f.stem, n) for f in files)]
        if missing:
            sys.exit(f"no scenario matches: {', '.join(missing)}")
        files = wanted
    return [(f.stem, f, yaml.safe_load(f.read_text())) for f in files]


def is_gap(path: Path) -> bool:
    return path.parent == GAPS


def outcome(gap: bool, differences: int) -> str:
    """What a run of a scenario means: "ok", "gap" (a known gap, still open) or "fail".
    A known gap that matches is a failure too, so it cannot stay listed once closed."""
    if gap:
        return "gap" if differences else "fail"
    return "fail" if differences else "ok"


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()[:16]


BUDGETS = ROOT / "budgets.yaml"
METRICS = [("boot_s", "boot", "s"), ("idle_rss_mb", "idle mem", "MB"), ("peak_rss_mb", "peak mem", "MB"),
           ("cpu_s", "cpu", "s"), ("step_median_ms", "step median", "ms"), ("step_max_ms", "step max", "ms")]


def load_budgets() -> dict:
    return (yaml.safe_load(BUDGETS.read_text()) or {}).get("budgets") or {} if BUDGETS.exists() else {}


def check_budgets(budgets: dict, oracle: dict, actual: dict) -> list[tuple[str, bool]]:
    """Compare a run's resource use with the oracle's. Returns (message, enforced) per breach."""
    out = []
    for metric, rule in budgets.items():
        if metric not in oracle or metric not in actual:
            continue
        limit = oracle[metric] * rule["max_ratio"]
        if actual[metric] > limit:
            out.append((f"{metric} = {actual[metric]}, budget is {rule['max_ratio']} x oracle's {oracle[metric]} "
                        f"= {limit:.2f}", rule.get("mode") == "enforce"))
    return out


def resource_table(rows: list, target: str) -> None:
    if not rows:
        return
    print(f"\nresources: {target} / oracle as recorded (lower is better)")
    print("  " + "scenario".ljust(26) + "".join(label.rjust(19) for _, label, _ in METRICS))
    for name, oracle, actual in rows:
        cells = []
        for key, _, unit in METRICS:
            a, o = actual.get(key), oracle.get(key)
            cells.append(f"{a:g}/{o:g}{unit}".rjust(19) if a is not None and o is not None else "-".rjust(19))
        print("  " + name.ljust(26) + "".join(cells))


def scenario_description(path: Path) -> str:
    return (yaml.safe_load(path.read_text()) or {}).get("description", "").strip()


def load_approved() -> list[dict]:
    if not APPROVED.exists():
        return []
    return (yaml.safe_load(APPROVED.read_text()) or {}).get("differences") or []


async def capture(name: str, scenario: dict, target: str, keep: bool) -> tuple[dict | None, str | None, Path]:
    """Returns (result, error, workdir); result is {"trace": ..., "metrics": ...}."""
    work = Path(tempfile.mkdtemp(prefix=f"oracle-{target}-{name}-"))
    try:
        raw = await run_scenario(scenario, target, work)
        trace = normalize(raw, set(scenario.get("record_events", [])))
        if not keep:
            shutil.rmtree(work, ignore_errors=True)
        return {"trace": trace, "metrics": raw["metrics"]}, None, work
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
        for (name, path, _), (res, err, work) in zip(scenarios, results):
            gpath = GOLDEN / f"{name}.json"
            if err:
                failed += 1
                print(f"ERROR {name}: {err}\n      logs: {work}")
                continue
            doc = {"oracle": ORACLE_ID, "scenario_sha": sha(path), "trace": res["trace"], "metrics": res["metrics"]}
            if args.check or rep > 0:
                old = json.loads(gpath.read_text()) if gpath.exists() else None
                behaviour = lambda g: {k: v for k, v in g.items() if k != "metrics"}  # metrics vary run to run
                d = diff(behaviour(old), behaviour(doc)) if old else [{"path": "/", "expected": "golden file", "actual": "<missing>"}]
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
    passed = failed = gaps = 0
    budgets = load_budgets()
    rows = []
    for (name, path, _), (res, err, work) in zip(scenarios, results):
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
        over = check_budgets(budgets, gold.get("metrics") or {}, res["metrics"])
        rows.append((name, gold.get("metrics") or {}, res["metrics"]))
        for d in diff(gold["trace"], res["trace"]):
            for i, a in enumerate(approved):
                if fnmatch.fnmatch(name, a["scenario"]) and re.fullmatch(a["path"], d["path"]):
                    used[i] += 1
                    waived += 1
                    break
            else:
                real.append(d)
        # Show differences in the order they happened: boot, then steps, then the final snapshot.
        real.sort(key=lambda d: 0 if d["path"].startswith("boot") else 1 if d["path"].startswith("steps") else 2)
        note = f" ({waived} approved difference{'s' if waived != 1 else ''})" if waived else ""
        result = outcome(is_gap(path), len(real))
        if result == "gap":
            gaps += 1
            print(f"gap   {name}: {len(real)} difference{'s' if len(real) != 1 else ''} (known gap: "
                  f"{scenario_description(path)})")
            if args.show_gaps:
                report(real, args.max_diffs)
        elif is_gap(path):
            failed += 1
            print(f"FAIL  {name}: the known gap now matches {gold['oracle']}; move it from gaps/ to scenarios/")
        elif real:
            failed += 1
            print(f"FAIL  {name}: {len(real)} difference{'s' if len(real) != 1 else ''} from {gold['oracle']}{note}")
            report(real, args.max_diffs)
        elif any(enforced for _, enforced in over):
            failed += 1
            print(f"FAIL  {name}: behaviour matches but a resource budget is exceeded{note}")
        else:
            passed += 1
            print(f"ok    {name}{note}")
        for text, enforced in over:
            print(f"    {'OVER BUDGET' if enforced else 'over budget (observe only)'}: {text}")
    resource_table(rows, args.target)
    stale = [a for a, n in zip(approved, used) if n == 0] if not args.names else []
    for a in stale:
        print(f"STALE approved difference no longer matches anything: {a['scenario']} {a['path']}")
    total = passed + failed + gaps
    gap_note = f"; {gaps} known gap{'s' if gaps != 1 else ''} (oracle/gaps/)" if gaps else ""
    print(f"\n{passed}/{total} scenarios match {ORACLE_ID} on target '{args.target}'{gap_note} "
          f"in {time.monotonic() - started:.1f}s")
    return 1 if failed or stale else 0


async def cmd_perf(args) -> int:
    from . import perf
    if args.pair:
        await perf.pair(*args.pair, args.entities, args.readings)
        return 0
    results = {}
    for name in args.targets.split(","):  # one at a time, so they do not compete for the CPU
        results[name] = await perf.run_load(name, args.entities, args.readings)
    perf_budgets = (yaml.safe_load(BUDGETS.read_text()) or {}).get("perf") or {} if BUDGETS.exists() else {}
    code = perf.report(args.entities, args.readings, results, perf_budgets)
    if args.label and "marge" in results:
        perf.append_history(ROOT.parent / "docs" / "perf-history.md", args.label, args.entities, args.readings, results)
    return code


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
    sub.choices["verify"].add_argument("--show-gaps", action="store_true", help="list the differences of known gaps")
    pf = sub.add_parser("perf", help="load-test Marge and Home Assistant live and compare")
    pf.add_argument("--entities", type=int, default=500)
    pf.add_argument("--readings", type=int, default=20)
    pf.add_argument("--targets", default="marge,ha", help="comma separated: marge, ha")
    pf.add_argument("--pair", nargs=2, metavar=("OLD", "NEW"), help="compare two builds of Marge, run in turn")
    pf.add_argument("--label", help="append Marge's figures to docs/perf-history.md under this label")
    args = p.parse_args()
    sys.exit(asyncio.run({"record": cmd_record, "verify": cmd_verify, "perf": cmd_perf}[args.cmd](args)))

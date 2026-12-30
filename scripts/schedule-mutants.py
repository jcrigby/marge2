#!/usr/bin/env python3
"""Whether the recordings still hold each rule of docs/scheduling.md.

Breaks the rules one at a time in a copy of the source, and replays the
automation scenarios: at least one must then differ. About nine minutes;
run it after changing the engine's order of things, adding a rule, or
recording from another Home Assistant release.

    scripts/schedule-mutants.py            all
    scripts/schedule-mutants.py restart    those with this in their name
"""
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORK = ROOT / "target/schedule-mutants"
ENGINE = "crates/marge-core/src/engine.rs"
SCENARIOS = ["automation_*", "restart_delay_pending"]

WAKE_AFTER_CALL = "if run.gathered { 3 } else { 1 }"
WAKE_AFTER_WAIT = "            self.next.push_back(Item::Wake(id, 1));\n        }\n    }\n"
NEXT_QUEUED = "self.next.push_back(Item::Wake(next, 0));"
AFTER_DELAY = "Some(Due::Run(id)) => self.next.push_back(Item::Wake(id, 1)),"
RESTART = "RESTART_WAIT: u8 = 8;"

PUBLISHED = 'run.current_action.as_deref() == Some("mqtt.publish")'
AFTER_PUBLISH = f"if {PUBLISHED} {{ %d }} else {{ {WAKE_AFTER_CALL} }}"

# Name, what is replaced, by what, and why no recording tells it apart, for
# those where that is so. One of these being caught is worth knowing too.
MUTANTS = [
    ("client writes first in an iteration", "now.push_back(Item::Write);", "now.push_front(Item::Write);", None),
    ("run one sooner after a call", WAKE_AFTER_CALL, "if run.gathered { 3 } else { 0 }", None),
    ("run one later after a call", WAKE_AFTER_CALL, "if run.gathered { 3 } else { 2 }", None),
    ("run one sooner after a publish", WAKE_AFTER_CALL, AFTER_PUBLISH % 0, None),
    ("run one later after a publish", WAKE_AFTER_CALL, AFTER_PUBLISH % 2, None),
    ("run two later after a publish", WAKE_AFTER_CALL, AFTER_PUBLISH % 3, None),
    ("run one sooner after a gathered call", WAKE_AFTER_CALL, "if run.gathered { 2 } else { 1 }", None),
    ("run one later after a gathered call", WAKE_AFTER_CALL, "if run.gathered { 4 } else { 1 }", None),
    ("gathered call starts at once", "self.host.begin(&call, !held)", "self.host.begin(&call, false && !held)", None),
    ("call that sends nothing waits", "                !waits\n",
     "                if !waits { self.next.push_back(Item::Wake(id, 0)); }\n                false\n", None),
    ("queued run one later", NEXT_QUEUED, NEXT_QUEUED.replace("0", "1"),
     "every run moves on alternate iterations, so it falls in the same place"),
    ("queued run two later", NEXT_QUEUED, NEXT_QUEUED.replace("0", "2"), None),
    ("restarting run two sooner", RESTART, RESTART.replace("= 8", "= 6"), None),
    ("restarting run one sooner", RESTART, RESTART.replace("= 8", "= 7"), None),
    ("restarting run one later", RESTART, RESTART.replace("= 8", "= 9"),
     "every run moves on alternate iterations, so it falls in the same place"),
    ("restarting run two later", RESTART, RESTART.replace("= 8", "= 10"), None),
    ("run one sooner after a delay", AFTER_DELAY, AFTER_DELAY.replace("1", "0"), None),
    ("run one later after a delay", AFTER_DELAY, AFTER_DELAY.replace("1", "2"), None),
    ("run one sooner after a wait", WAKE_AFTER_WAIT, WAKE_AFTER_WAIT.replace("1", "0"), None),
    ("run one later after a wait", WAKE_AFTER_WAIT, WAKE_AFTER_WAIT.replace("1", "2"), None),
    ("a run goes on before the wait its change ended",
     "                            // a wait that ends goes on before this run.\n                            self.take_events().await;\n", "", None),
    ("a run's first step before what its start fired", "NESTED_STARTS: usize = 8;", "NESTED_STARTS: usize = 0;", None),
    ("a wait sees the event it was begun by",
     "        for id in waits {\n            let Some(waiting)", "        for id in self.waits.clone() {\n            let Some(waiting)", None),
    ("a wait sees what its run did before it",
     "        if self.depth < NESTED_STARTS {\n            self.depth += 1;\n            Box::pin(self.take_events()).await;\n"
     "            self.depth -= 1;\n        }\n        // That may have ended the run.\n", "", None),
    ("suspended branch exits without waiting an iteration",
     "        if finished.suspended {\n            self.next.push_back(Item::Wake(id, 0));\n            return false;\n        }\n", "", None),
]


def build(number, before, after):
    source = WORK / ENGINE
    text = (ROOT / ENGINE).read_text()
    if text.count(before) != 1:
        sys.exit(f"{text.count(before)} places, not one, to change in the engine: {before!r}")
    source.write_text(text.replace(before, after))
    subprocess.run(["cargo", "build", "--quiet"], cwd=WORK, check=True)
    binary = WORK / f"marge-{number}"
    shutil.copy2(WORK / "target/debug/marge", binary)
    return binary


def replay(binary):
    """The scenarios that differ."""
    env = {k: v for k, v in os.environ.items() if k != "UV_NATIVE_TLS"}
    done = subprocess.run(
        ["uv", "run", "--quiet", "oracle", "verify", *SCENARIOS],
        cwd=ROOT / "oracle", env={**env, "MARGE_BIN": str(binary), "UV_SYSTEM_CERTS": "1"}, capture_output=True, text=True)
    binary.unlink()
    if "scenarios match" not in done.stdout:
        sys.exit(done.stdout + done.stderr)
    return re.findall(r"^FAIL  (\w+)", done.stdout, re.M)


def main():
    WORK.mkdir(parents=True, exist_ok=True)
    for name in ("Cargo.toml", "Cargo.lock", "crates", "vendor", "oracle/HA_VERSION"):
        into = WORK / name
        if (ROOT / name).is_dir():
            shutil.copytree(ROOT / name, into, dirs_exist_ok=True)
        else:
            into.parent.mkdir(exist_ok=True)
            shutil.copy2(ROOT / name, into)
    wanted = sys.argv[1] if len(sys.argv) > 1 else ""
    chosen = [("unchanged", RESTART, RESTART, "it is the engine as it is")] + [m for m in MUTANTS if wanted in m[0]]
    surprises = 0

    def report(name, untold, differ):
        surprise = bool(differ) == bool(untold)
        what = f"caught by {', '.join(differ)}" if differ else f"not told apart: {untold or 'NO RECORDING HOLDS THIS'}"
        print(f"{'!!' if surprise else 'ok'}  {name}: {what}", flush=True)
        return surprise

    # One is replayed while the next is built.
    with concurrent.futures.ThreadPoolExecutor(1) as pool:
        waiting = []
        for n, (name, before, after, untold) in enumerate(chosen):
            waiting.append((name, untold, pool.submit(replay, build(n, before, after))))
            while len(waiting) > 1:
                name, untold, result = waiting.pop(0)
                surprises += report(name, untold, result.result())
        for name, untold, result in waiting:
            surprises += report(name, untold, result.result())
    sys.exit(1 if surprises else 0)


main()

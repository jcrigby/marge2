---
name: verify
description: Prove a change to Marge is correct by running it against the Home Assistant oracle. Use before every commit, after any change under crates/, and whenever asked whether something works.
---

# Verify

Marge is correct when it behaves like the pinned Home Assistant release.
Passing unit tests is not evidence of that; a matching trace is.

## Run it

```bash
scripts/verify.sh              # build, Rust tests, harness self-tests, all scenarios
scripts/verify.sh mqtt_light   # one scenario (globs allowed)
```

It needs `mosquitto` and `uv` on `PATH`. It does not need Home Assistant: the
oracle's behaviour is already recorded in `oracle/golden/`.

## Read the result

Each scenario prints `ok` or `FAIL` with the first differences as paths:

```text
steps[4:attrs_only].response.body.last_changed
    expected: "t0"        <- what Home Assistant did
    actual:   "t1"        <- what Marge did
```

`t0, t1..` are per-entity timestamp ranks and `ctx0, ctx1..` are context ids
in order of first appearance, so equal tokens mean "same instant" or "same
cause". A `BarrierTimeout` means Marge never acknowledged a step; the kept
work directory printed next to it holds `marge.log`.

## Speed and memory

Every run also measures the target: boot time, idle and peak memory, CPU
time and per-step latency. `verify` prints them next to Home Assistant's
recorded figures and fails a scenario that breaks a budget in
`oracle/budgets.yaml`, even when its behaviour matches.

Per-step latency in `verify` is mostly harness round trips. For real speed
and memory under load use:

```bash
scripts/perf.sh                              # 500 sensors x 20 readings, both systems, live
scripts/perf.sh --entities 2000 --readings 10
scripts/perf.sh --targets marge              # Marge only, a few seconds
```

It builds Marge in release mode, runs the identical load against Marge and
Home Assistant one after the other on this machine, checks both end in the
same state, and prints the ratio for each figure. "CPU spent on readings"
is the speed number to watch: wall-clock throughput is capped by the load
generator. Run it after any change to the message path, the state machine
or serialisation, with `--label "what changed"` so the figures are appended to
`docs/perf-history.md`. That file is the record of what each feature cost.

## Fix the code, never the check

- A difference is a bug in Marge until the owner says otherwise.
- Do not edit `oracle/golden/`, `oracle/approved-differences.yaml`,
  `oracle/out-of-scope.yaml`, `oracle/budgets.yaml` or `oracle/HA_VERSION` to
  make a run pass.
- If a difference looks intentional, stop and show it to the owner with the
  diff path and your reasoning. They decide whether it gets an entry.
- If the same scenario still fails after three fix attempts, stop and report
  what you tried.

## Adding behaviour

1. Write or extend a scenario in `oracle/scenarios/` that exercises it
   through a real path (MQTT discovery, REST, WebSocket).
2. `cd oracle && uv run oracle record <name> --repeat 3` records Home
   Assistant's behaviour and proves the recording is reproducible. Read the
   golden file: confirm the behaviour you meant to capture is in it.
3. `scripts/verify.sh <name>` should now fail on Marge. Implement until it passes.
4. Run the whole of `scripts/verify.sh` before committing.

`oracle record --check` replays every scenario against a live Home Assistant
and reports drift without rewriting anything.

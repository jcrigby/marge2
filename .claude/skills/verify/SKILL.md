---
name: verify
description: Prove a change to Marge is correct by running it against the Home Assistant oracle. Use before every commit, after any change under crates/, and whenever asked whether something works.
---

# Verify

Marge is correct when it behaves like the pinned Home Assistant release.
Passing unit tests is not evidence of that; a matching trace is.

## Run it

```
scripts/verify.sh              # build, Rust tests, harness self-tests, all scenarios
scripts/verify.sh mqtt_light   # one scenario (globs allowed)
```

It needs `mosquitto` and `uv` on PATH. It does not need Home Assistant: the
oracle's behaviour is already recorded in `oracle/golden/`.

## Read the result

Each scenario prints `ok` or `FAIL` with the first differences as paths:

```
steps[4:attrs_only].response.body.last_changed
    expected: "t0"        <- what Home Assistant did
    actual:   "t1"        <- what Marge did
```

`t0, t1..` are per-entity timestamp ranks and `ctx0, ctx1..` are context ids
in order of first appearance, so equal tokens mean "same instant" or "same
cause". A `BarrierTimeout` means Marge never acknowledged a step; the kept
work directory printed next to it holds `marge.log`.

## Fix the code, never the check

- A difference is a bug in Marge until the owner says otherwise.
- Do not edit `oracle/golden/`, `oracle/approved-differences.yaml`,
  `oracle/out-of-scope.yaml` or `oracle/HA_VERSION` to make a run pass.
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

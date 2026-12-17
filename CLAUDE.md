# Marge

A Home Assistant compatible automation hub in Rust. "Compatible" is defined
by measurement: Marge is driven with the same inputs as a pinned Home
Assistant release and must produce the same observable behaviour.

## Layout

- `crates/marge-core/` state machine and events. No I/O, no clock; property tested.
- `crates/marge/` the binary: REST and WebSocket API (axum 0.8, tokio).
- `oracle/` the differential harness (Python, run with `uv`).
  - `scenarios/*.yaml` input scripts
  - `golden/*.json` what Home Assistant did, recorded by `oracle record`
  - `approved-differences.yaml`, `out-of-scope.yaml` the owner's allowances
  - `HA_VERSION` the pinned oracle release
- `scripts/verify.sh` the single pass/fail command.

## Rules

- Run `scripts/verify.sh` before every commit. Use the `verify` skill for how
  to read failures and how to add behaviour.
- New behaviour starts with a scenario recorded from Home Assistant, then code.
- Never change the verification layer to make a run pass: golden traces come
  only from `oracle record`, and the allowance files and the HA pin are the
  owner's decisions. Raise the question instead.
- No sleeps, retries or skips to get green. A flaky scenario is a bug in the
  harness; find the cause.
- Three failed attempts at the same failure: stop and report.
- Core logic goes in `marge-core` with a property test for its invariants.

## Running Marge by hand

`MARGE_TOKEN=dev MARGE_HTTP_PORT=8124 cargo run -p marge`

Marge connects to an MQTT broker as a client, like Home Assistant does; it
does not embed one.

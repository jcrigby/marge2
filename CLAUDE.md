# Marge

A Home Assistant compatible automation hub in Rust. "Compatible" is defined
by measurement: Marge is driven with the same inputs as a pinned Home
Assistant release and must produce the same observable behaviour.

## Layout

- `crates/marge-core/` state machine, events, MQTT entity logic, templates and automation
  matching. No I/O, no clock; property tested.
- `crates/marge/` the binary: REST and WebSocket API (axum 0.8, tokio), MQTT client and discovery (rumqttc),
  service calls, automation runner.
- `oracle/` the differential harness (Python, run with `uv`).
  - `scenarios/*.yaml` input scripts
  - `golden/*.json` what Home Assistant did, recorded by `oracle record`
  - `approved-differences.yaml`, `out-of-scope.yaml`, `budgets.yaml` the owner's allowances
  - `HA_VERSION` the pinned oracle release
- `scripts/verify.sh` the single pass/fail command (behaviour and resource budgets).
- `scripts/perf.sh` live load test of Marge against Home Assistant.
- `scripts/schedule-mutants.py [name]` whether the recordings hold the order automations run
  in (`docs/scheduling.md`); run it after touching that order in `engine.rs`.
- `scripts/miri.sh [target]` memory errors in the YAML parser; run it after touching
  `crates/marge-core/src/yaml/events.rs` or `vendor/`.
- `tools/corpus/` how many real automations load, and what the others need (`docs/coverage.md`).
- `vendor/` sources taken in, with what was changed in them and why.

## Rules

- After every push to main, look at how its GitHub run ends (`gh api
  "repos/jcrigby/marge2/actions/runs?branch=main&per_page=5"`), and at the last nightly
  `oracle-drift` run too. A pass here does not say that it passes there.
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
- Anything not implemented is rejected loudly at load time (a discovery payload, an
  automation option), never approximated. A feature exists once a scenario covers it.
- Marge must stay smaller and faster than the oracle. After touching the
  message path, run `scripts/perf.sh --label "what changed"`; it appends to
  `docs/perf-history.md`. A run over budget may be repeated once, as timings
  on a shared machine are noisy: keep both rows and say so in the commit. Two
  runs over budget are a regression. To tell whether a change made Marge slower,
  run `scripts/perf-pair.sh [commit]`: old and new builds in turn. Rows of the
  history made at different times do not tell.

## Running Marge by hand

`MARGE_TOKEN=dev MARGE_HTTP_PORT=8124 cargo run -p marge` (all settings are
listed in README.md under Running)

Marge connects to an MQTT broker as a client, like Home Assistant does; it
does not embed one.

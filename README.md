# Marge

A Home Assistant compatible automation hub, written in Rust.

Marge does not claim compatibility; it measures it. A pinned Home Assistant
release is the oracle. Both systems are driven with identical inputs through
real paths (MQTT discovery, REST, WebSocket), and everything observable is
compared: API responses, bus events, state changes, and the MQTT commands
sent to devices.

## Status

`scripts/verify.sh` prints the current score. Scenarios that fail are
behaviour Marge does not have yet.

The score has a denominator. `oracle/scenarios/` holds behaviour Marge
matches; `oracle/gaps/` holds behaviour Home Assistant has and Marge does not
yet, recorded against the oracle like any other scenario. A gap must still
differ: once Marge matches one, verify fails until it is moved to
`scenarios/`. `oracle verify --show-gaps` lists them.

A second measure is real devices. `crates/marge-core/tests/data/z2m_discovery.json`
holds the discovery payloads Zigbee2MQTT 2.14.4 publishes for 65 real device
definitions, dumped by its own test suite (`oracle/z2m/marge_corpus.test.ts`).
The `zigbee2mqtt_corpus` test prints how many Marge accepts and why it
refuses the rest; the count may only go up. To regenerate: clone
Koenkk/zigbee2mqtt at the tag, `npx -y pnpm@11.26.0 install --frozen-lockfile
--ignore-scripts`, copy the dumper into `test/extensions/`, and run
`CORPUS_OUT=<file> npx vitest run --config ./test/vitest.config.mts
test/extensions/marge_corpus.test.ts`. The scenarios built from corpus payloads
are written by `oracle/z2m/corpus_scenario.py` and
`oracle/z2m/number_select_scenario.py`, each run as
`python3 -I <script> crates/marge-core/tests/data/z2m_discovery.json <scenario>`.

## How verification works

```
scenario.yaml --> Home Assistant (pinned) --> golden trace  (oracle record)
scenario.yaml --> Marge                   --> trace --> diff against golden  (oracle verify)
```

- Each run gets a private MQTT broker and a freshly booted target.
- Steps are separated by barriers, not sleeps: a marker is sent through the
  same channels as the step and the harness waits to see it come back.
- A step publishes to MQTT (`mqtt`), calls the REST API (`rest`) or the
  WebSocket API (`ws`), waits (`wait`, only to outlast a timer), or stops and
  restarts the broker (`broker: down`, `broker: up`) to test outages.
- Traces are normalised so that only behaviour is compared: timestamps become
  per-entity ranks, context ids become first-appearance tokens.
- Golden traces are recorded once and replayed several times to prove they
  are reproducible, so day-to-day verification needs no Home Assistant and
  takes seconds.
- Pure functions are checked against vectors computed by the pinned Home
  Assistant's own code: colour maths (`oracle/src/oracle/color_vectors.py`),
  MQTT templates (`oracle/src/oracle/template_vectors.py`: about 22,000
  hand-written renders, and 39,300 renders of templates generated with a
  fixed seed from the grammar Marge accepts, with the number of vectors
  checked and refused pinned) and the slugify that makes entity ids
  (`oracle/src/oracle/slug_vectors.py`, about 3,600 names). The generated
  files live in `crates/marge-core/tests/data/` and are regenerated with the
  oracle's Python when the pinned release changes.
- Marge may differ from Home Assistant only where
  `oracle/approved-differences.yaml` says so. Entries that stop matching fail
  the run, so the list cannot rot.

## Speed and memory

Matching behaviour is not enough; Marge also has to be smaller and faster.
Every verification run measures boot time, memory, CPU and latency for the
target and holds Marge to the budgets in `oracle/budgets.yaml`, expressed as
fractions of what Home Assistant used on the same scenario.

`scripts/perf.sh` runs an identical load (by default 500 discovered sensors
and 10,000 readings) against both systems live on the same machine, checks
they end in the same state, and prints the comparison.

## Requirements

Rust 1.88+, [uv](https://docs.astral.sh/uv/), and `mosquitto`. Recording new
golden traces additionally downloads Home Assistant into `oracle/.cache/`.

## Running

`MARGE_TOKEN=<secret> cargo run -p marge` serves the REST and WebSocket APIs on
127.0.0.1. Settings, all environment variables:

- `MARGE_TOKEN`: the bearer token every API call must present. Required, and
  an empty one is refused.
- `MARGE_HTTP_PORT`: default 8124.
- `MARGE_MQTT_HOST`, `MARGE_MQTT_PORT` (default 1883): the broker to join as a
  client. Without a host, MQTT is off.
- `MARGE_MQTT_CLIENT_ID`: default a random id per run, as Home Assistant
  makes one, so two hubs on one broker do not disconnect each other.
- `MARGE_CONFIG_DIR`: where `automations.yaml` is read from.

## History

Marge began as a one-sitting demo in early 2026
([jcrigby/marge](https://github.com/jcrigby/marge)). This is a fresh start
built around the verification harness.

## License

MIT

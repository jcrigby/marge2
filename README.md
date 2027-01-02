# Marge

A Home Assistant compatible automation hub, written in Rust.

Marge does not claim compatibility; it measures it. A pinned Home Assistant
release is the oracle. Both systems are driven with identical inputs through
real paths (MQTT discovery, REST, WebSocket), and everything observable is
compared: API responses, bus events, state changes, and the MQTT commands
sent to devices.

**Live interactive showcase (GitHub Pages):**
[Architecture Explainer](https://jcrigby.github.io/marge2/) ·
[24-Hour 3-House Replay](https://jcrigby.github.io/marge2/house/) ·
[Browser WASM Forth Studio](https://jcrigby.github.io/marge2/studio/) ·
[About Marge](https://jcrigby.github.io/marge2/about/)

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

## What Marge implements

Every capability below is verified against the pinned Home Assistant oracle
(`100/103` scenarios match `homeassistant==2026.12.2`; the 3 remaining files in
`oracle/gaps/` are intentional scope/policy differences):

- **MQTT discovery (10 domains)**: `sensor` (numeric unit conversions, `enum`,
  `date`, `timestamp`, `force_update`), `binary_sensor` (`force_update`),
  `switch`, `light` (`json`, `basic` and `template` schemas), `number`,
  `select`, `button`, `fan`, `cover` and `climate`; UTF-8 `encoding`
  validation, availability (`all`, `any`, `latest`), JSON attributes,
  abbreviations and `~` base topic, and discovery deduplication.
- **Automations and scripts**: `automations.yaml` and `scripts.yaml`; triggers
  (`state`, `numeric_state`, `event` with `event_data` and lists, `time`,
  DST-safe `time_pattern`); conditions (`state`, `numeric_state`, `template`,
  `trigger`, `and`/`or`/`not`); actions (service calls including in-engine
  `automation.*` and `script.*`, `delay`, `wait_for_trigger`, `if`/`then`/`else`,
  `choose`/`default`, inline `condition`, `variables`, `repeat` with `count`,
  `for_each`, `while` and `until`); modes (`single`, `restart`, `queued`,
  `parallel`); Jinja templates including `{% set %}` and `{% for %}`; hot
  `automation.reload` and `script.reload`.
- **Scenes and core services**: `scenes.yaml`, `scene.{turn_on,apply,create,delete,reload}`,
  and `homeassistant.{turn_on,turn_off,toggle}` with multi-domain
  `reproduce_state`.
- **Input helpers**: `input_boolean`, `input_text`, `input_number`,
  `input_select` and `input_datetime` loaded from YAML, with all entity
  services, hot `*.reload`, scene reproduction and state restoration.
- **APIs**: REST (`/api/*`) and WebSocket (`/api/websocket`).

## How verification works

```
scenario.yaml --> Home Assistant (pinned) --> golden trace  (oracle record)
scenario.yaml --> Marge                   --> trace --> diff against golden  (oracle verify)
```

- Each run gets a private MQTT broker and a freshly booted target.
- Steps are separated by barriers, not sleeps: a marker is sent through the
  same channels as the step and the harness waits to see it come back.
- A step publishes to MQTT (`mqtt`), calls the REST API (`rest`) or the
  WebSocket API (`ws`), waits (`wait`, only to outlast a timer), stops and
  restarts the broker (`broker: down`, `broker: up`) to test outages, or
  restarts the target (`restart: {}` with SIGTERM, `restart: {kill: true}`
  with SIGKILL; `away:` is how much time passes on its clock meanwhile, as
  `advance` takes it), with the broker up or down. A `config` step rewrites the
  target's `automations.yaml`, `scripts.yaml`, `scenes.yaml` or input helper
  files (`input_boolean.yaml`, `input_text.yaml`, `input_number.yaml`,
  `input_select.yaml`, `input_datetime.yaml`) while it runs
  (`config: {automations: [...]}`, or text, written as it is), deletes one (`remove: [automations]`) or
  leaves one empty (`empty: [automations]`). An `advance: <seconds>` step
  moves both targets' clocks forward, so delays and timers fall due
  without waiting for them (`oracle/src/oracle/ha_clock/` for the oracle);
  `advance: {to: "mon 12:00:00"}` moves them to the next such time in the
  scenario's time zone (`config: {time_zone: ...}`, UTC if not given), so
  that a scenario about times of day does not depend on when it is run. The
  day can be left out, or be `clocks_forward` or `clocks_back`, the next
  day the zone's clocks change that way.
  Only a scenario with such a step loads the clock control, so every other
  scenario runs an untouched Home Assistant;
  a scenario that restarts its target cannot use it, as a restart sets the
  oracle's clock back. Real time adds to the moved clock, so each timer
  must fall at least ten seconds beyond an `advance` that should not reach
  it, and the harness refuses a run whose steps used up that margin.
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
  checked and refused pinned), templates in automations and what their text
  becomes (`oracle/src/oracle/automation_template_vectors.py`, 14,371
  templates over a small home, more than half of which Home Assistant fails
  too, and 986 texts) and the slugify that makes entity ids
  (`oracle/src/oracle/slug_vectors.py`, about 3,600 names) and what YAML
  means (`oracle/src/oracle/yaml_vectors.py`, about 20,000 texts), and when
  a time of day next comes (`oracle/src/oracle/time_vectors.py`, 12,000
  times in 24 zones, half of them near a change of the clocks). The generated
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

Rust 1.99+, [uv](https://docs.astral.sh/uv/), and `mosquitto`. Recording new
golden traces additionally downloads Home Assistant into `oracle/.cache/`.

## Running

`MARGE_TOKEN=<secret> cargo run -p marge` serves the REST and WebSocket APIs on
127.0.0.1:8124. Settings, all environment variables; one that cannot be
used stops Marge at start with exit code 2:

- `MARGE_TOKEN`: the bearer token every API call must present. Required, and
  an empty one is refused.
- `MARGE_HTTP_HOST`: the IP address to listen on, default 127.0.0.1. Use
  `0.0.0.0` (or `::`) to serve other machines, as Home Assistant does by
  default. Plain HTTP: put a TLS proxy in front for anything but a trusted
  network.
- `MARGE_HTTP_PORT`: default 8124. If it is taken, Marge exits with code 1,
  so a service manager tries again.
- `MARGE_MQTT_HOST`, `MARGE_MQTT_PORT` (default 1883): the broker to join as a
  client. Without a host, MQTT is off.
- `MARGE_MQTT_CLIENT_ID`: default a random id per run, as Home Assistant
  makes one, so two hubs on one broker do not disconnect each other.
- `MARGE_MQTT_USERNAME`, with `MARGE_MQTT_PASSWORD` or
  `MARGE_MQTT_PASSWORD_FILE` (one trailing newline in the file is dropped):
  the broker login. A password without a username is refused.
- `MARGE_MQTT_CA_FILE`: turns TLS on, trusting the PEM certificate
  authorities in this file. `MARGE_MQTT_CLIENT_CERT_FILE` and
  `MARGE_MQTT_CLIENT_KEY_FILE` (PEM, both or neither) answer a broker that
  asks for a client certificate. Unreadable files, files without a
  certificate or key, and a key that does not match its certificate stop
  Marge at start with exit code 2; a broker that the CA does not vouch for
  is logged and retried, like any failed connection.
- Marge leaves "offline" as its last will on `homeassistant/status`, as Home
  Assistant does, so the broker announces it if Marge dies without a clean
  stop; it says "online" there when it connects. Keepalive is 60 seconds.
- `MARGE_LOG`: what is logged, to standard error: `info` by default, or a
  filter as `RUST_LOG` takes one (`debug`, `warn`, `marge::mqtt=debug,info`).
  `MARGE_LOG_FORMAT`: `text` (the default) or `json`, one object a line
  with the message and its fields (entity id, topic, error, ...).
- `MARGE_CONFIG_DIR`: where `automations.yaml`, `scripts.yaml`, `scenes.yaml`,
  and the input helper files (`input_boolean.yaml`, `input_text.yaml`,
  `input_number.yaml`, `input_select.yaml`, `input_datetime.yaml`) are read
  from, at start and when their `*.reload` service is called. A reload leaves
  unchanged automations as they are and replaces the rest, as Home Assistant
  does (`automation_reload`); if a file cannot be read or is invalid, the call
  fails and nothing changes. At a start, a missing or empty file means no
  entries for that domain; an unreadable or malformed file stops Marge with
  exit code 2.
- `MARGE_STORAGE_DIR`: where Marge keeps what outlives a restart. Default
  `$MARGE_CONFIG_DIR/.storage`. With neither set, nothing is kept, and Marge
  says so at start. A directory it cannot open stops it with exit code 2;
  one another Marge is using, perhaps one still stopping, with exit code 1,
  which a service manager retries.
- `MARGE_SAVE_STATES`: when changed states and the entity registry are
  saved. `ha`, the default, saves states every 15 minutes, and the registry
  once it has gone 10 seconds without changing; both at a clean stop and
  when Marge ends itself after a fault. That is how Home Assistant saves
  them, so after a crash Marge comes back as Home Assistant would.
  `on-change` saves a changed state within 2 seconds and the registry
  within 1, so a crash loses little, at the cost of rewriting the files
  that often. Any other value stops Marge at start.
- `MARGE_TIME_ZONE`: the home's time zone, such as `Europe/Berlin`, in
  which automations give times of day, as `time_zone` in Home Assistant's
  configuration. Default `UTC`. A name Marge does not know stops it at
  start.
- `MARGE_TEST_CLOCK`: `off`, the default, or `advanceable`, for the
  harness only: `POST /api/oracle_clock/advance {"seconds": s}` then moves
  Marge's wall and monotonic clocks forward by s, as the oracle's
  test-only `oracle_clock` integration does Home Assistant's.
  `advanceable+s` starts with both s seconds ahead already. Any other
  value stops Marge at start.

### Restarts

Marge keeps three files in its storage directory, each written atomically
(temporary file, fsync, rename): `entity_registry`, which ties each MQTT
unique id to its entity id; `automation_registry`, which does the same for
automations with an id; and `restore_state`, the last states of entities
that restore. After a restart it shows what Home Assistant shows, and the
`restart_*` scenarios check that against the oracle:

- An automation keeps its entity id when its alias changes, and one no
  longer in `automations.yaml` shows `unavailable` and keeps its entity id
  from others (`restart_config_changed`).
- An entity whose discovery is not retained shows `unavailable`, with the
  attributes the registry kept, until its discovery returns. It then comes
  back under the same entity id. Entities without a unique id are forgotten.
- Optimistic MQTT entities (switches, lights, numbers, selects, buttons, fans,
  covers, climates), scenes, scripts and input helpers come back as they were
  (unless a helper specifies `initial`). Automations come back on or off,
  unless `initial_state` says otherwise, and keep `last_triggered`.
- A removed entity gives up its id. If it returns while the id is still
  free, it gets the id back.
- On a clean stop (SIGTERM, SIGINT or SIGHUP) Marge ends every automation
  run (answering calls that wait on one) and saves its states, finishes
  open HTTP requests for up to 5 seconds, publishes `offline` on
  `homeassistant/status`, leaves the broker and saves everything again,
  then exits 0, or 1 if a save failed. The whole stop has 10 seconds: past
  them, or on a second signal, Marge writes its states and the entity
  registry without waiting for any task, gives the disk 3 seconds, and
  exits 1. Killed, it leaves the broker
  to publish that as its last will, and comes back with what it had saved
  (see `MARGE_SAVE_STATES`): `restart_killed` checks both.
- Started while the broker is down, it runs without it, keeps trying, and
  shows its MQTT entities as unavailable until the broker returns
  (`restart_broker_down`).

A file that is not valid JSON is moved aside as `<name>.corrupt`, and Marge
starts without it. A file from another version of Marge, or one that cannot
be read for any other reason, stops Marge with exit code 2 and is left as it
is, since starting without it would overwrite it. A failing write is logged
when writes start failing and when they work again.

`deploy/marge.service` is a systemd unit. It restarts Marge when it fails,
up to five times a minute, and keeps storage in `/var/lib/marge`.
Installation steps are in its comments.

## Marge-Forth and the 3-Way Simulation Station

To explore how small an automation runtime gets when the YAML parser and
compiler stay on the host, the repository also includes a host-compiled Forth
target and a browser-based comparison bench:

- `tools/forth-cc/` (`marge-forth-cc`): uses `marge-core` to parse Home
  Assistant `automations.yaml` on the host and compile it into a compact `MFB1`
  token-threaded binary ROM image (typically a few hundred bytes) plus a
  readable `.fth` word listing.
- `forth/` (`marge-forth`): a zero-dependency C99 token-threaded Forth VM and
  Home Assistant-compatible runtime (~55 KB stripped binary, ~1 MB Linux RSS,
  static zero-`malloc` VM arena) speaking HA REST, RFC 6455 WebSocket, and
  MQTT 3.1.1.
- `tools/forth-wasm/` (`docs/studio/`): compiles `marge-core` + `marge-forth-cc`
  + the `MFB1` VM to zero-import WebAssembly so anyone can edit
  `automations.yaml`, inspect bytecode, simulate sensors, and download `.mfb`
  ROMs directly in the browser.
- `tools/chaos/` (`.github/workflows/chaos.yml`): a seeded 3-way differential
  Chaos Monkey that drives Home Assistant, Marge (Rust), and an ASan + UBSan
  build of `marge-forth` simultaneously through sensor flap storms, threshold
  races, timer restarts, availability drops, and adversarial HTTP/MQTT
  payloads, asserting zero crashes/sanitizers and exact 3/3 final-state
  convergence.
- `scripts/sim.sh` (`tools/sim-station/`): launches a browser-based **3-Way
  Simulation Station** (`http://127.0.0.1:8765`) that runs **Home Assistant
  (Python)**, **Marge (Rust)**, and **Marge-Forth (C99 VM)** live side by side
  against isolated `mosquitto` brokers — streaming real boot times, RSS and
  bare-metal VM memory, per-step reaction latencies, Home Assistant oracle
  `MATCH` verdicts, a YAML-to-Forth bytecode inspector, and an interactive
  3-engine smart-home sandbox with burst and cold-reboot benchmarks.

## History

Marge began as a one-sitting demo in early 2026
([jcrigby/marge](https://github.com/jcrigby/marge)). This is a fresh start
built around the verification harness.

## License

MIT

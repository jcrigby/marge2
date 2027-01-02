# Marge

A Home Assistant compatible automation hub, written in Rust.

Marge does not claim compatibility; it measures it. A pinned Home Assistant
release is the oracle. Both systems are driven with identical inputs through
real paths (MQTT discovery, REST, WebSocket), and everything observable is
compared: API responses, bus events, state changes, and the MQTT commands
sent to devices.

**Live interactive showcase (GitHub Pages — zero backend required):**
- [Architecture Explainer](https://jcrigby.github.io/marge2/) — 4-act interactive tour of resource footprints, cold boot race, YAML-to-Forth ROM compilation, and live VM execution
- [24-Hour 4-House Replay](https://jcrigby.github.io/marge2/house/) — real 18-event recorded smart-home day racing Home Assistant, Marge (Rust), Forth Hub (`MFB1+CFG2` runtime-only), and Forth Rules (`MFB1` C99 VM) side by side with an adaptive fast-forward clock and reaction slow-mo
- [Browser WASM Forth Studio](https://jcrigby.github.io/marge2/studio/) — edit Home Assistant `automations.yaml`, `devices.json`, `helpers.yaml`, and Timezone in the browser, compile with real `marge-core` in WebAssembly into a unified `MFB1+CFG2` runtime bundle, simulate live, download `.mfb`, or push directly via `POST /api/rom`
- [Config-Time vs. Runtime-Only Split](docs/architecture-split.md) — why configuration (YAML, Jinja, MQTT Discovery normalization, 10-year IANA DST tables) lives in Browser WASM / host Rust while the tiny Forth runtime executes a verified binary bundle (`MFB1+CFG2`) with zero YAML/TZDB on device (following KNX/ETS, PLCs, QMK/Vial, eBPF/P4, and Open Firmware `FCode`)
- [Future Roadmap & Prior Art](https://jcrigby.github.io/marge2/roadmap/) ([`docs/roadmap.md`](docs/roadmap.md)) — exploratory roadmap for the Forth event engine (autonomous edge devices, fleet-synced bytecode, fail-safe fallbacks) grounded in Open Firmware `FCode`, spaceflight Forth, eBPF, ESPHome, Tasmota, Shelly, and `remote_homeassistant`
- [About Marge](https://jcrigby.github.io/marge2/about/) — motivation, verification methodology, local CLI quickstart, and repository layout

### Engines at a Glance

Measured live on the same Linux host against private Mosquitto brokers (verified against pinned `homeassistant==2026.12.2`):

| Engine | Status | Linux RSS | Disk / Binary | Cold Boot | Measured Scope & Static Detail |
| --- | --- | ---: | ---: | ---: | --- |
| **Home Assistant `2026.12.2`** | Oracle baseline | 235–319 MB | 806.2 MB venv | 2,800–11,400 ms | Full Python reference ecosystem |
| **Marge (Rust)** | Production-grade headless hub | 14–21 MB | 18.7 MB ELF | 14 ms | `100/103` official oracle scenarios · `565/584` real Z2M payloads |
| **`forth-ha` (Self-Hosted Forth Hub)** | Runtime-Only `CFG2` + dynamic Forth hub | **1.8–2.1 MB** | **71 KB ELF** + `6.0k` LOC `.fth` | **24–55 ms** | **`25/100`** on-the-fly Split Oracle (`19 SPLIT_PASS` + `6 CONFIG_TIME_PASS`, 0 YAML, ASan+UBSan) · **`29/103`** dynamic oracle · **5/5** 3-way split parity |
| **Marge-Forth (`forth/vm_core.c`)** | Hardened MCU rule engine + `CFG2` zero-copy bundle | 1.00 MB (Linux) / **5.1–21.4 KB SRAM (MCU)** | 59 KB ELF / **10.1–15.6 KB Flash** | 7.2 ms | 24h day + **4-way 13/13 Greenhouse MCU** + **14/14 Hub90+`CFG2` bare-metal** + **11/11 Hub90 3-way HA parity** · `489–2,801 B` ROM |

## Candid Status: What Works Today vs. What Doesn't

### Marge (Rust) — Ready as a headless local MQTT / Zigbee2MQTT hub
- **What is solid today:** `100/103` pinned `homeassistant==2026.12.2` scenarios match with `0` entries in `oracle/approved-differences.yaml`; `565/584` (96.7%) real Zigbee2MQTT 2.14.4 device discovery payloads are accepted; Miri passes on `x86_64` and `i686`; nightly `oracle-drift` is green; and black-box stress/security probes (auth, body limits, Slowloris, runaway `mode: restart` automation loops, 500 entities + 1 MB MQTT payloads, clean `SIGTERM`) hold cleanly at ~14–21 MB RSS.
- **What stops it from being a drop-in Home Assistant replacement:**
  - **No UI / Lovelace frontend** (headless YAML + REST/WebSocket API only; HA's frontend and companion app expect additional WS commands like `lovelace/*`, `recorder/*`, and `config/entity_registry/list` that Marge does not serve).
  - **MQTT-only device layer** — relies on out-of-process MQTT bridges (Zigbee2MQTT, Z-Wave JS UI, Tasmota, ESPHome MQTT, OpenMQTTGateway, `rtl_433`) rather than bundling 2,000+ drivers; no built-in `sun`/astro triggers, webhooks, or mobile `notify.*` yet.
  - **No history / recorder / statistics database** (in-memory current state plus crash-safe atomic `restore_state` JSON only).
  - **Single static bearer token & plain HTTP** — no multi-user RBAC, built-in HTTPS (put a TLS reverse proxy in front), add-ons, or blueprints.

### `forth-ha` ([`forth-ha/README.md`](forth-ha/README.md)) — Runtime-Only & Self-Hosted Forth Hub
- **Config-Time vs. Runtime-Only Split ([`docs/architecture-split.md`](docs/architecture-split.md)):** Boots strictly from a single pre-compiled `MFB1+CFG2` binary bundle (`MARGE_BUNDLE=hub.mfb`) containing compiled automations/scripts/scenes, pre-normalized MQTT devices (`~`, abbreviations, pre-built static `attrs_json`, `value_template` JSON paths, availability, retain), pre-validated `input_*` helpers, and a 10-year IANA DST offset table — **zero YAML parsing, zero Discovery schema expansion, and zero TZDB on the device** (while pragmatically keeping minimal zero-`malloc` wire-level JSON extraction for live MQTT telemetry & REST/WS). Supports live atomic bundle hot-swap via `POST /api/rom` preserving all live entity states. Proven with **5/5 exact 3-way parity** against live Home Assistant `2026.12.2` and Marge (Rust) + hot ROM swap under **ASan + UBSan** (`tools/chaos/verify_split_oracle.py`), plus an **on-the-fly 100-scenario Split Oracle projector** (`tools/split-oracle/split_oracle.py` + `hints.yaml`, strictly outside `oracle/` so the official oracle stays 100% untainted and zero-drift): **`19 SPLIT_PASS`** (0 diffs, 0 YAML, 0 MQTT Discovery on the wire) + **`6 CONFIG_TIME_PASS`** (`25/25` ASan+UBSan in CI), **`21 CONFIG_OUT_OF_SCOPE`** (loudly rejected at Config Time), **`19 DYNAMIC_OUT_OF_SCOPE`**, **`35`** remaining gaps, **`0 NEEDS_HINT`**.
- **Dynamic self-hosted mode:** A **71 KB** zero-`malloc` C99 cell-threaded Forth engine (`forth-ha/kernel.c`, 1,689 LOC) hosting ~6,000 LOC of real Forth (`forth-ha/src/*.fth`, `2.01 MiB` static arena) also grades at **`29/103` exact passes** directly against the unmodified official Home Assistant `2026.12.2` oracle (`0` crashes across all 103 scenarios, **1.8–2.1 MB** peak RSS, **24–55 ms** boot, **13/13** live oracle smoke scenarios PASS under ASan+UBSan).
- **Explicit non-goals for the tiny runtime:** Full dynamic Jinja2 (`{% set %}`/`{% for %}`), full multi-topic light color/RGB/CT and `availability_mode: all/any/latest`, Lovelace UI, and recorder DB — configuration belongs at Config Time in the Browser WASM Studio or host `marge-forth-cc`, never in the tiny runtime.

### Marge-Forth (`forth/`, `mcu/greenhouse/`, `mcu/hub90/`, `mcu/esp32_greenhouse/`, `tools/forth-cc/`, `tools/forth-wasm/`) — Hardened MCU Rule VM + Zero-Copy `CFG2` + Dual-Slot OTA
- **What works & is proven today:**
  - Compiles Home Assistant `automations.yaml` + `--scripts`, `--scenes`, `--devices`, `--helpers`, and `--tz <IANA_tz>` into compact `MFB1+CFG2` binary bundles (`489–2,669 B`, CRC32-verified) both from CLI (`marge-forth-cc`) and directly in the browser (`marge-forth-wasm`).
  - **Real freestanding bare-metal core (`forth/vm_core.c`)**: zero `malloc`, zero `libc` I/O, zero POSIX, zero TZDB (**5,272 B** Micro SRAM / **21,904 B** Hub90 SRAM, **15.5 KB** RISC-V RV32IMC Flash) — includes tableless IEEE CRC32, eBPF-style static bytecode & `CFG2` verifier (`vmcore_validate_rom`), zero-copy Flash device/helper/DST accessors (`vmcore_tz_offset_sec`, `vmcore_tick_utc`), and `MargeDualSlot` A/B watchdog rollback preserving live entity states.
  - **Bootable QEMU Cortex-M3 Lean-To Greenhouse (`mcu/greenhouse/`)**: **17.5 KB** full Flash binary executing the 24-hour greenhouse trace (**4-way 13/13 parity** vs HA `2026.12.2`, Marge Rust, and ASan Forth) plus **4/4** bare-metal dual-slot CRC32/verifier/watchdog rollback self-tests.
  - **Live 3-way HA oracles (`verify_phase1_oracle.py`, `verify_hub90_oracle.py`, `verify_split_oracle.py`)**: **13/13 PASS** (Phase 1), **11/11 PASS** (Hub90), and **5/5 PASS + hot swap** (Config-Time/Runtime-Only Split) across HA `2026.12.2`, Marge Rust, and ASan+UBSan Forth, plus **14/14 PASS** bare-metal `VMCORE_PROFILE_HUB` + `CFG2` ASan/UBSan suites.
  - **ESP32-C3/C6 Hybrid Firmware (`mcu/esp32_greenhouse/`)**: ESP-IDF project linking `forth/vm_core.c` directly (**22.9 KB** RISC-V portable core), built-in ~3 KB mobile phone UI + `POST /api/rom`, `unavailable` & stale-sensor heater safety cutoffs, and optional HA MQTT Discovery resync (**7/7** ASan host suites + **6/6** HA discovery entities verified live in Marge).
  - **Adversarial hardening (`tools/chaos/test_forth_hardening.py`)**: strict HTTP/WebSocket bounds, iterative event queue, ROM NUL/size validation, `OP_DEC_JNZ` overflow fix, Bearer auth, gated test clock, JSON-escaped events, depth-capped JSON parser, Slowloris eviction, and `>64 KB` MQTT draining — all passing under ASan + UBSan.
- **What is still prototype / next:**
  - Physical ESP32-C3/C6 bench bring-up with DS18B20/SHT31 hardware (host ASan, RISC-V cross-compile, and live Marge Discovery are verified in CI; physical Wi-Fi/NVS soak testing requires a board on the desk).
  - Evaluating whether Rust `marge` on Linux should also gain an optional Config-Time compiled-bundle mode or remain purely dynamic (`100/103`).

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

## Marge-Forth, Browser Studio, Simulation Station & Chaos Monkey

To explore how small an automation runtime gets when YAML parsing and compilation stay on the host (or in the browser), the repository includes a compiled Forth target, a zero-install WebAssembly studio, a live 3-engine racing station, and a nightly 3-way differential fuzzer:

### 1. Host Compiler (`tools/forth-cc/`) & C99 Token-Threaded VM (`forth/`)

`marge-forth-cc` imports `marge-core` directly to parse Home Assistant `automations.yaml`, `--scripts scripts.yaml`, and `--scenes scenes.yaml` (compiling scripts and scenes as Forth colon definitions with `CALL`/`RET`, plus `trigger.id`, `choose`, `if`/`else`, `repeat` `count`/`while`/`until`, `variables`, fixed-point milli-unit math, cooperative `wait_for_trigger`, wall-clock `time`/`time_pattern`, and native `input_boolean`/`input_number`/`input_select`/`input_text`/actuator services) into a compact `MFB1` binary ROM plus `.fth` listing. `forth/marge_forth.c` + `forth/vm.h` execute that ROM inside a zero-dependency C99 VM speaking Home Assistant REST, RFC 6455 WebSocket, and MQTT 3.1.1 (~63 KB stripped binary, ~1.0 MB Linux RSS):

```bash
# Build the host compiler and stripped C99 VM (plus ASan/UBSan test build)
cargo build --release --manifest-path tools/forth-cc/Cargo.toml
make -C forth && make -C forth asan

# Compile automations.yaml (+ optional scripts.yaml & scenes.yaml) to a static MFB1 ROM + Forth listing
./tools/forth-cc/target/release/marge-forth-cc \
  automations.yaml image.mfb --scripts scripts.yaml --scenes scenes.yaml --fth image.fth

# Run Marge-Forth against a local MQTT broker (prototype — local/trusted networks only)
MARGE_TOKEN=dev MARGE_HTTP_PORT=8125 MARGE_MQTT_HOST=127.0.0.1 MARGE_MQTT_PORT=1883 \
  MARGE_FORTH_IMAGE=image.mfb ./forth/marge-forth

# 3-way differential verification vs live HA 2026.12.2 + Marge (Rust) + ASan Forth
uv --directory oracle run python ../tools/chaos/verify_phase1_oracle.py
uv --directory oracle run python ../tools/chaos/verify_hub90_oracle.py
```

### 2. Bare-Metal MCU Core (`forth/vm_core.c`), Hub90 Profile (`mcu/hub90/`), QEMU Greenhouse (`mcu/greenhouse/`) & ESP32-C3/C6 (`mcu/esp32_greenhouse/`)

`forth/vm_core.c` + `forth/vm_core.h` is a standalone, `-ffreestanding`, zero-`malloc` C99 engine with tableless IEEE CRC32, eBPF-style static bytecode verification, `MargeDualSlot` A/B atomic watchdog rollback, and two compile-time SRAM profiles:
- **Micro profile (default, `mcu/greenhouse/`)**: **5,264 B** `MargeCore` SRAM on Cortex-M3 (**16.8 KB** total Cortex-M3 QEMU ELF; `13/13` greenhouse + `4/4` dual-slot OTA PASS).
- **Hub90 profile (`-DVMCORE_PROFILE_HUB`, `mcu/hub90/`)**: **21,888 B** (`21.4 KB`) `MargeCore` SRAM for **128 entities, 64 automations, 128 triggers, 16 concurrent tasks, 8 KB dual-slot ROMs**, and **13.3 KB** RISC-V RV32IMC Flash (`13/13` ASan+UBSan bare-metal Hub90 suites + `11/11` live 3-way HA `2026.12.2` match).
- **ESP32-C3/C6 Hybrid Firmware (`mcu/esp32_greenhouse/`)**: ESP-IDF reference controller with SoftAP/STA Wi-Fi, 3 KB phone UI + `POST /api/rom` dual-slot OTA, sensor `unavailable`/5-minute silent-freeze cutoffs, `binary_sensor.upstream_connected`, and optional HA MQTT Discovery + reconnect resync (**20.6 KB** portable RV32IMC Flash).

```bash
make -C mcu/greenhouse qemu                                      # Boot bare-metal Cortex-M3 + dual-slot OTA in QEMU
make -C mcu/hub90                                                # Hub90 (VMCORE_PROFILE_HUB) ASan+UBSan + RV32IMC size
make -C mcu/esp32_greenhouse                                     # ASan+UBSan ESP32-C3/C6 hybrid host suite + RV32IMC size
uv --directory oracle run python ../mcu/greenhouse/verify_4way.py # 4-way HA / Rust / Forth / QEMU parity
uv --directory oracle run python ../mcu/esp32_greenhouse/host_test/verify_discovery_marge.py # Live Marge HA Discovery
python3 tools/chaos/test_forth_hardening.py                      # ASan + UBSan adversarial exploit suite
```

### 3. Browser WASM Forth Studio (`tools/forth-wasm/` → `docs/studio/`)

Compiles `marge-core`, the `MFB1` compiler, and a Rust mirror of the `MFB1` VM to a zero-import `wasm32-unknown-unknown` binary (`docs/studio/marge_forth_studio.wasm`, byte-for-byte identical ROM output to `marge-forth-cc`):

```bash
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown --manifest-path tools/forth-wasm/Cargo.toml
cp tools/forth-wasm/target/wasm32-unknown-unknown/release/marge_forth_wasm.wasm \
   docs/studio/marge_forth_studio.wasm
```

### 4. Live 3-Way Simulation Station & 24-Hour Day Recorder (`tools/sim-station/`)

- `./scripts/sim.sh` launches a local browser dashboard (`http://127.0.0.1:8765`) that boots real **Home Assistant (Python)**, **Marge (Rust)**, and **Marge-Forth (C99 VM)** side by side against isolated Mosquitto brokers — streaming boot times, RSS and bare-metal VM RAM, per-step latencies, oracle `MATCH` verdicts, YAML-to-Forth disassembly, and an interactive smart-home sandbox with burst and cold-reboot benchmarks.
- `uv --directory oracle run python ../tools/sim-station/record_day.py` executes the 18-event 24-hour smart-home script across all four live engines (`Home Assistant`, `Marge`, `Forth Hub` in runtime-only `MFB1+CFG2` mode, and `Forth Rules`) and writes `docs/house/recording.json` for the static GitHub Pages 4-House Replay.

### 5. 3-Way Differential Chaos Monkey (`tools/chaos/`, `.github/workflows/chaos.yml`)

A seeded PRNG differential fuzzer that drives Home Assistant `2026.12.2`, Marge (Rust), and an **AddressSanitizer + UndefinedBehaviorSanitizer** build of `marge-forth` simultaneously through sensor flap storms, numeric threshold crossings, `delay` / `restart` / `queued` timer torture, availability outages, discovery churn, and adversarial HTTP/MQTT/JSON payloads — checking zero crashes, zero sanitizer errors, and exact 3/3 final-state convergence. Runs nightly in GitHub Actions (and on-demand via `workflow_dispatch`):

```bash
uv --directory oracle run python ../tools/chaos/chaos.py --runs 5 --ops 100 --asan
# Replay a specific seed:
uv --directory oracle run python ../tools/chaos/chaos.py --seed 20270101 --runs 1 --ops 100 --asan
```

### 6. GitHub Pages Showcase (`docs/`)

Static, zero-external-dependency web apps published directly from `docs/`:

- `docs/index.html` — 4-act interactive Architecture Explainer
- `docs/house/` — 24-Hour 4-House Smart-Home Replay (`recording.json`)
- `docs/studio/` — Browser WASM Forth Studio (`marge_forth_studio.wasm`)
- `docs/roadmap/` & [`docs/roadmap.md`](docs/roadmap.md) — Future Roadmap & Prior Art for the Forth event engine
- `docs/about/` — About Marge (motivation, methodology, CLI quickstart, repo map)

## History

Marge began as a one-sitting demo in early 2026
([jcrigby/marge](https://github.com/jcrigby/marge)). This is a fresh start
built around the verification harness.

## License

MIT

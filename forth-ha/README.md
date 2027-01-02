# `forth-ha` — Self-Hosted Home Assistant Hub Written in Forth

An exploratory **genuine Forth implementation** of a Home Assistant compatible hub: a minimal **zero-`malloc` C99 cell-threaded Forth engine** (`kernel.c`, 1,689 LOC, **71 KB** stripped Linux ELF) hosting **5,764 lines of Forth** (`src/*.fth`, 9 modules, **1,236** dictionary words, **30,838** threaded code cells) that implement the entire hub — JSON parser, entity store, persistence, MQTT 3.1.1 client, HA MQTT Discovery + Jinja `value_template` evaluator, service router, `input_*` helpers, scenes, MFB1 automation/script VM, HTTP/1.1 REST API, and RFC 6455 WebSocket server.

Unlike `forth/` (which uses a small C99 runtime strictly as a bare-metal microcontroller event/rule VM), **`forth-ha/` puts the hub itself in Forth** and is graded directly against the **unmodified official Home Assistant `2026.12.2` differential oracle** (`MARGE_BIN=$PWD/forth-ha/forth-ha uv --directory oracle run oracle verify`).

---

## Measured Numbers (Same Host, Unmodified Official HA `2026.12.2` Oracle)

| Metric | Home Assistant `2026.12.2` | Marge (Rust) | `forth-ha` (Self-Hosted Forth) |
| --- | ---: | ---: | ---: |
| **Official oracle score** | Reference | `100/103` (`0` approved diffs) | **`29/103`** (`29/100` active, `0` crashes) |
| **Peak Linux RSS** | `235–319 MB` | `14–21 MB` | **`1.8–2.1 MB`** (~160× smaller than HA) |
| **Cold boot time** | `2,800–11,393 ms` | `~14 ms` | **`24–55 ms`** (~100–350× faster than HA) |
| **Binary size (stripped ELF)** | `806 MB` venv | `18.7 MB` | **`71 KB`** kernel + `204 KB` `.fth` source |
| **Static Forth runtime** | Python + GC | Rust heap | **Zero `malloc`**, `1,236` words, `30,838` cells, `2.01 MiB` static arena |
| **Sanitizer verification** | — | Miri (`x86_64` + `i686`) | **13/13** live oracle smoke scenarios PASS under **ASan + UBSan** |

---

## Architecture: Kernel vs. Forth Hub

- **`kernel.c` (1,689 LOC, C99 `-Wall -Wextra -Werror`)** — *Only* the cell-threaded Forth interpreter (4 MiB static byte arena, 128K code cells, 4,096 dictionary entries, 512-deep data/return stacks, dedicated compile-time `DO..LOOP` stack, zero `malloc`) plus 26 thin POSIX/wire primitives (`SYS-TCP-LISTEN/ACCEPT/CONNECT`, `SYS-POLL`, `SYS-READ/WRITE/CLOSE`, `SYS-NOW-NS`, `SYS-CLOCK-ADV`, `SYS-WALL-HMS`, `SYS-SHA1-B64`, `SYS-RAND-ULID`, `SYS-F64-PARSE/FMT/CMP`, `SYS-FILE-READ/WRITE`, `SYS-EXEC`, `SYS-GETENV`). Zero Home Assistant business logic lives in C.
- **`src/*.fth` (5,764 LOC across 9 Forth modules)** — All Home Assistant hub logic:
  - [`src/prelude.fth`](src/prelude.fth) (309 LOC): `StrBuf`, string/prefix/suffix/trim utilities, JSON escaping, HA `SB-SLUG` with UTF-8 Latin-1 transliteration, `VALID-ENTITY-ID?`.
  - [`src/json.fth`](src/json.fth) (393 LOC): Recursive-descent JSON validator/scanner, `\uXXXX` → UTF-8 unescaper, `J-GET`, `J-GET-STR`, `J-GET-SCALAR`, `J-GET-INT`, `J-GET-BOOL`, `J-ARRAY-NTH`, `J-GET-PATH`, `J-ITER-OBJ`, `J-OBJ-MERGE`.
  - [`src/entities.fth`](src/entities.fth) (432 LOC): Static 256-entity store, HA `last_changed`/`last_updated`/`last_reported` + ULID context tracking, flat state persistence (`forth_states.dat`) + debounced entity registry (`forth_registry.dat`).
  - [`src/mqtt.fth`](src/mqtt.fth) (269 LOC): Pure Forth MQTT 3.1.1 client (`CONNECT` with LWT `homeassistant/status=offline`, `CONNACK` → `homeassistant/#` + birth `online`, `PUBLISH` QoS 0/1, `PUBACK`, `SUBSCRIBE`, `PINGREQ`, reconnect).
  - [`src/discovery.fth`](src/discovery.fth) (1,233 LOC): All 10 HA MQTT domains (`sensor`, `binary_sensor`, `switch`, `light`, `number`, `select`, `button`, `fan`, `cover`, `climate`), `~` & abbreviation expansion, `unique_id` preservation & deduplication, availability + offline state cache, 5s command-context attribution, and a pure Forth Jinja `value_template` evaluator (`value_json.a.b`, `value_json['pm2.5']`, `value.split(',')[0]`, inline `if`/`else` ternaries with `is defined`/`==`/`!=`, `| float`/`| int`/`| round`/`| default`).
  - [`src/services.fth`](src/services.fth) (1,183 LOC): Domain service router (`switch`, `light`, `fan`, `cover`, `number`, `select`, `button`, `homeassistant.*` delegated calls, `mqtt.publish`, `scene.turn_on`, `scene.apply`, all 5 `input_*` helpers, `automation.*`, `script.*`) plus pure Forth YAML loaders and live hot reloaders for `input_*.yaml` and `scenes.yaml`.
  - [`src/engine.fth`](src/engine.fth) (1,063 LOC): Compiles `automations.yaml`/`scripts.yaml` via `marge-forth-cc --allow-skip --emit-script-entries`, loads the `MFB1` ROM, and executes the bytecode ISA in Forth with an iterative 16-slot event queue, shared run contexts, `automation_triggered`/`script_started` events, `delay`, `for:` holds, `wait_for_trigger`, `time`/`time_pattern`, `single`/`restart`/`queued`/`parallel` modes, and hot reload.
  - [`src/http_ws.fth`](src/http_ws.fth) (736 LOC): Non-blocking multi-connection HTTP/1.1 keep-alive REST server + RFC 6455 WebSocket server (`auth_required`/`auth`/`auth_ok`, `subscribe_events`, `unsubscribe_events`, `get_states`, `get_config`, `call_service`, `fire_event`, `ping`), `/api/oracle_clock/advance`, and `/api/forth/stats`.
  - [`src/main.fth`](src/main.fth) (146 LOC): Bootloader, `MARGE_*` env configuration, `SYS-POLL` main event loop, debounced registry flush, and clean `SIGTERM` shutdown save.

---

## Honest Official Oracle Scoreboard (`29/100` active scenarios, `0` crashes)

### Passing at 0 diffs against `homeassistant==2026.12.2` (29 scenarios)
- **Core REST & WebSocket API (1):** `states_api`
- **MQTT Discovery, Domains & Templates (18):** `mqtt_sensors`, `mqtt_switch`, `mqtt_number`, `mqtt_select`, `mqtt_sensor_energy_unit`, `mqtt_discovery_topic_characters`, `mqtt_unused_discovery_fields`, `mqtt_template_default`, `mqtt_template_indexing`, `mqtt_template_is_defined`, `mqtt_template_comparison`, `gap_button`, `gap_climate`, `gap_cover`, `gap_date_sensor`, `gap_fan`, `gap_light_template_schema`, `gap_non_ascii_names`
- **Input Helpers & Scenes (2):** `input_boolean`, `input_number` (including `homeassistant.*`, `scene.apply`, restart restore, and hot `*.reload`)
- **Automations & Scripts (4):** `automation_motion_light`, `automation_calls_automation`, `automation_delay`, `automation_reload_empty_file`
- **Restart & Crash Persistence (4):** `restart_automations`, `restart_delay_pending`, `restart_killed` (real `SIGKILL` + LWT + debounced registry), `restart_scripts`

### What the remaining 71 scenarios need (honest gaps)
- **Rich Jinja2 templating** (`{% set %}`, `{% for %}`, complex filters/arithmetic in `automation_template_*`, `mqtt_light_template`, `mqtt_json_attributes`).
- **Full multi-attribute MQTT domains**: multi-topic `availability_mode: all/any/latest`, full RGB/HS/XY/color_temp/effect light schemas (`mqtt_light_*`, `light_service_arguments`), full climate/cover/fan/button command templates & validation, unit conversion tables (`mqtt_sensor_units`), and large Zigbee2MQTT device quirks.
- **Full automation/script YAML coverage**: `event_data` subset matching, `variables` + `repeat` (`for_each`/`while`/`until`), advanced `wait_for_trigger`, DST timezone transitions, and per-automation differential reload preserving untouched running delays/holds.
- **Remaining input helper details**: `input_select` duplicate-option dedup & `set_options`, `input_text` `min`/`max`/`pattern` validation, and `input_datetime` component attributes (`year`/`month`/`day`/`hour`/`minute`/`second`/`timestamp`).

---

## Building & Running

```bash
# Build stripped release binary (71 KB) + ASan/UBSan binary + kernel self-test
make -C forth-ha all asan test-kernel

# Build the MFB1 automation/script compiler (used by src/engine.fth when YAML exists)
cargo build --release --manifest-path tools/forth-cc/Cargo.toml

# Run forth-ha in strict Runtime-Only mode (ZERO YAML files, ZERO TZDB on device!)
./tools/forth-cc/target/release/marge-forth-cc automations.yaml hub.mfb \
  --scripts scripts.yaml --scenes scenes.yaml \
  --devices devices.json --helpers ./helpers --tz America/Denver \
  --emit-script-entries
MARGE_TOKEN=dev MARGE_HTTP_PORT=8124 MARGE_BUNDLE=./hub.mfb ./forth-ha/forth-ha

# Hot-swap a new Config-Time bundle live without restarting (preserves entity states!)
curl -X POST -H "Authorization: Bearer dev" -H "Content-Type: application/octet-stream" \
  --data-binary @hub_v2.mfb http://127.0.0.1:8124/api/rom

# Run 3-way Config-Time vs. Runtime-Only parity proof (HA 2026.12.2 + Rust + forth-ha ASan)
MARGE_BIN=$PWD/target/release/marge \
  uv --directory oracle run python ../tools/chaos/verify_split_oracle.py

# Project & grade all 100 official HA scenarios on the fly (zero oracle/ edits, 0 YAML on device!)
# Scoreboard: 19 SPLIT_PASS + 6 CONFIG_TIME_PASS + 21 CONFIG_OUT_OF_SCOPE + 19 DYNAMIC_OUT_OF_SCOPE + 35 gaps (0 NEEDS_HINT)
uv --directory oracle run python ../tools/split-oracle/split_oracle.py -j 6 --forth-bin "$PWD/forth-ha/forth-ha"

# Inspect live Forth dictionary/RAM/CFG2 stats over REST
curl -H "Authorization: Bearer dev" http://127.0.0.1:8124/api/forth/stats

# Grade dynamic mode against the unmodified official Home Assistant 2026.12.2 oracle
MARGE_BIN=$PWD/forth-ha/forth-ha uv --directory oracle run oracle verify -j 8

# Run live official oracle scenarios under AddressSanitizer + UBSan
ASAN_OPTIONS=detect_leaks=0:halt_on_error=1 MARGE_BIN=$PWD/forth-ha/forth-ha-asan \
  uv --directory oracle run oracle verify -j 4 \
  states_api mqtt_sensors mqtt_switch input_boolean input_number \
  gap_climate gap_light_template_schema automation_motion_light \
  automation_delay restart_automations restart_scripts
```

See [`docs/architecture-split.md`](../docs/architecture-split.md) for the full Config-Time vs. Runtime-Only partition, `CFG2` binary specification, on-the-fly 100-scenario split scoreboard, and real-world precedents.

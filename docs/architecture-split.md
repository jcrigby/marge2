# Config-Time vs. Runtime-Only Architecture Split

Home Assistant combines **authoring/configuration** and **24/7 execution** inside one 290 MB Python process. Every time a tiny smart-home hub boots, Home Assistant parses YAML, validates schemas, resolves MQTT Discovery abbreviations and `~` base topics, compiles Jinja2 templates, and loads the full IANA timezone database.

That design makes sense on a general-purpose desktop or Raspberry Pi. It makes **no sense** on a 71 KB Forth hub or a 15 KB bare-metal microcontroller.

Marge's tiny Forth targets explicitly partition the system into **two clean halves**:

1. **Config Time (Browser WASM Studio or Host Rust `marge-forth-cc`)** — runs *only* when a human edits configuration, using `marge-core`'s exact `100/103` HA-verified Rust parsers, validators, and timezone database to compile everything into **one self-contained, CRC32-verified binary bundle (`MFB1+CFG2`)**.
2. **Runtime Only (`forth/vm_core.c` bare-metal MCU & `forth-ha` `MARGE_BUNDLE` mode)** — loads and executes the compiled `.mfb` bundle with **zero** YAML parser, **zero** Jinja compiler, **zero** MQTT Discovery schema validator, and **zero** IANA TZDB on the device.

---

## Real-World Precedents

Separating rich off-device configuration from a tiny deterministic runtime is not new — it is how almost every safety-critical and embedded control industry works:

| Domain | Config-Time Tool (Fat, Human-Facing) | Runtime Device (Tiny, Deterministic) |
| --- | --- | --- |
| **Building Automation (KNX)** | ETS desktop suite (compiles group addresses, device tables, topologies) | Wall switches & DIN-rail actuators running static binary tables (zero UI/XML on device) |
| **Industrial PLCs (IEC 61131-3)** | TIA Portal / CODESYS (Structured Text, Ladder, validation, type checks) | Hard real-time PLC runtime executing compiled bytecode/native scan cycles |
| **Keyboards & Drones (QMK/Vial, Betaflight)** | Browser WebHID / WebSerial configurator | Static flash keymaps & PID tables squirted over USB/HTTP into MCU |
| **Networking & Kernel (Linux eBPF, P4)** | Clang/LLVM + P4 compiler (C/P4 -> verified bytecode) | Kernel / switch ASIC verifier + tiny register/stack VM |
| **Open Firmware & Spaceflight Forth** | Host Forth cross-compiler -> `FCode` / ROM dictionary | Boot PROM / radiation-hardened spacecraft controller (Galileo, Philae, Cassini instruments) |

---

## Exact Partition: What Lives Where

| Concern | Config Time (Browser WASM / `marge-forth-cc`) | Runtime Only (`forth/vm_core.c` & `forth-ha`) |
| --- | --- | --- |
| `automations.yaml`, `scripts.yaml`, `scenes.yaml` | Full `marge-core` YAML parser, schema validation, slugification, branch/subroutine linking -> `MFB1` bytecode | **Never on device** — executes token-threaded `MFB1` bytecode directly |
| MQTT Discovery (`~`, `stat_t`, `cmd_t`, `val_tpl`, `avty_t`, `unique_id`, `device`) | Full `marge-core::mqtt::normalise_discovery` -> pre-expanded 42-byte `CFG2` device records + pre-built static `attrs_json` | **Never needs schema/abbreviation expansion** — subscribes directly to pre-expanded topics, loads static attributes verbatim, & reads pre-extracted JSON path |
| `input_{boolean,number,select,text,datetime}.yaml` | Full `marge-core::helper::Input*Config::parse` validation -> 28-byte `CFG2` helper records | **Never parses helper YAML** — seeds entities & HA attributes directly from `CFG2` |
| Timezones & Daylight Saving Time (IANA TZDB) | `marge-core::zone::Zone` pre-computes an exact 10-year UTC-offset transition table (23 entries = **276 B** for `America/Denver`) | **Zero TZDB** — 15-line integer binary/linear lookup (`vmcore_tz_offset_sec` / `ENG-TZ-OFFSET`) |
| **Wire-Level Runtime JSON** | Extracts static JSON paths (`{{ value_json.temp_c \| float }}` -> `temp_c`) where possible | **Pragmatically kept minimal on device** — devices in the wild publish JSON telemetry payloads (`{"temp_c": 31.5}`) and talk REST/WS JSON, so a tiny zero-`malloc` JSON extractor stays in the runtime |
| Hot Configuration Updates | Browser Studio or CLI compiles new `.mfb` + IEEE CRC32 | Atomic `POST /api/rom` swap (or bare-metal `MargeDualSlot` A/B Flash rollback) preserving live entity states |

### What Will *Never* Be in the Tiny Runtime

Being explicit about non-goals keeps the runtime small, fast, and auditable:
- No full Lovelace frontend, recorder/SQL history database, or Python plugin/add-on ecosystem.
- No arbitrary runtime Jinja2 (`{% for %}`, dynamic Python filters) or dynamic YAML schema migration.
- No bundled 2,000-device protocol drivers (Zigbee/Z-Wave/BLE/Thread talk via MQTT bridges or radio co-processors).
- **What about Rust `marge` on Linux?** Marge (Rust) remains a full dynamic `100/103` Home Assistant compatible hub on Linux (`14–21 MB` RSS, `14 ms` boot) while we evaluate whether an optional compiled-bundle mode makes sense on Linux later.

---

## Binary Bundle Format (`MFB1` + `CFG2` Trailer)

The `CFG2` section is a backward-compatible trailer appended right after `MFB1` bytecode when header flag `MFB_FLAG_CFG2` (`0x0000_0002`) is set and header bytes `[20..24]` hold `cfg2_off` (`u32` little-endian). Every `MFB1` ROM without `CFG2` remains 100% valid.

```text
+---------------------------------------------------------------+
| MFB1 Header (24 B) : magic="MFB1", counts, flags|=0x02, cfg2_off
| String Pool        : NUL-terminated deduplicated strings (shared by MFB1 + CFG2!)
| Automations Table  : 14 B per automation/script entry
| Triggers Table     : 30 B (or 32 B with trigger.id) per trigger
| Forth Bytecode     : token-threaded MFB1 opcodes (scenes/scripts/conditions/actions)
+---------------------------------------------------------------+
| CFG2 Header (12 B) : magic="CFG2", n_devices(u16), n_helpers(u16), n_dst(u16), pad(u16)
| Device Records     : 42 B each (entity_id, domain, flags, topics, payloads, tpl_path, unit, attrs_json, state_on/off, scale)
| Helper Records     : 28 B each (entity_id, kind, flags, name, icon, initial, options, min/max/step)
| DST Table          : 12 B each sorted ascending (utc_epoch_sec: i64, offset_sec: i32)
+---------------------------------------------------------------+
```

Static validation in `vmcore_validate_rom()` (`forth/vm_core.c`) checks every header offset, section bound, string pool index, domain/kind enum, non-zero scale denominator, and strictly ascending DST timestamps before a single byte executes.

---

## Measured Proof (Verified Against Live Home Assistant `2026.12.2`)

### 1. 3-Way Live Oracle Parity (`tools/chaos/verify_split_oracle.py`)

Drives **live Home Assistant `2026.12.2`** (raw YAML + MQTT Discovery + Python TZDB), **Marge (Rust)** (raw YAML + MQTT Discovery), and **Runtime-Only `forth-ha-asan`** (`MARGE_BUNDLE=bundle_v1.mfb` with an **empty** config dir — **0 YAML files, 0 MQTT Discovery messages, 0 TZDB**) simultaneously:

- **Bundle v1**: `1,734 B` total (`83 B` Forth bytecode + `484 B` `CFG2` holding 2 MQTT devices with `~`/abbreviations/`value_template`/availability/retain, 4 `input_*` helpers, and 23 `America/Denver` 10-year DST transitions).
- **Cold boot**: HA `2026.12.2` `2.90–7.13 s` · Marge (Rust) `0.01–0.09 s` · Runtime-Only `forth-ha-asan` **`0.107–0.128 s`** (under ASan+UBSan, `0` YAML files).
- **Result**: **5/5 exact 3-way parity checkpoints** (states + MQTT commands including recovery from `unavailable` -> `20.5` re-triggering `below: 22` identically across all 3 engines!) + **atomic `POST /api/rom` hot swap**:
  - Corrupt ROM rejected (`HTTP 400`, live states untouched).
  - Bundle v2 (`1,885 B`) swapped live (`HTTP 200`), preserving `input_number.daily_cycles=1.0` and `sensor.porch_temp=20.5`, and immediately executing the newly added v2 `manual_boost` automation.
  - **0 ASan/UBSan errors.**

### 2. Bare-Metal MCU Zero-Copy `CFG2` Proof (`mcu/hub90/`)

- **Full Hub90 + `CFG2` bundle** (`2` scenes, `1` script, `7` automations, `10` triggers, `2` pre-normalized devices, `2` helpers, `23` `America/Denver` DST transitions): **`2,801 B` Flash ROM** (`428 B` `CFG2`).
- **Freestanding `forth/vm_core.c`** (`VMCORE_PROFILE_HUB`, zero `malloc`, zero `libc` I/O, zero TZDB):
  - **RISC-V RV32IMC Flash**: **`15,556 B`** text, `0 B` data/bss.
  - **SRAM**: **`21,904 B`** `MargeCore` (zero RAM copy of `CFG2` tables — read directly from Flash!).
  - **Self-test**: **14/14 PASS** under ASan+UBSan, including `vmcore_tick_utc()` firing local `07:30:00` in summer MDT (`13:30:00Z`, `-21600 s`) and winter MST (`-25200 s`) with zero TZDB!

### 3. On-the-Fly 100-Scenario Split Oracle (`tools/split-oracle/`)

Instead of tainting `oracle/` or checking in duplicated split copies that drift from upstream, [`tools/split-oracle/split_oracle.py`](../tools/split-oracle/split_oracle.py) projects the **100 unmodified official HA `2026.12.2` scenarios** on the fly using a small declarative [`tools/split-oracle/hints.yaml`](../tools/split-oracle/hints.yaml) (strictly outside `oracle/`):

- **Zero drift by construction**: every `oracle/scenarios/*.yaml` is projected directly into a Config-Time `marge-forth-cc` compile + a strict Runtime-Only `MARGE_BUNDLE` run (**0 YAML files, 0 MQTT Discovery messages on the wire, 0 TZDB**) and diffed straight against the official `oracle/golden/<name>.json` via `oracle.diff.diff`.
- **Fail-loud classification**: any unambiguous static scenario (`0` duplicate discovery topics, `0` deletes, `0` malformed JSON, `0` reloads, `0` config rewrites) projects automatically; any ambiguous/dynamic scenario **must** be explicitly declared in `hints.yaml` or the runner exits with code `2` (`NEEDS_HINT`), so new upstream scenarios can never be misclassified silently.

#### Full 100-Scenario Split Oracle Scoreboard (`41.6 s`, `0` `NEEDS_HINT`)

| Bucket | Count | Meaning |
| --- | ---: | --- |
| **`SPLIT_PASS`** | **19** | **Exact 0-diff parity** against official HA `2026.12.2` golden in strict Runtime-Only `MARGE_BUNDLE` mode (0 YAML, 0 MQTT Discovery on the wire, ASan+UBSan clean) |
| **`CONFIG_TIME_PASS`** | **6** | **Exact 100% `entity_id` set match** against HA `2026.12.2` golden for Config-Time MQTT Discovery normalization/naming scenarios (`CFG2` binary inspection) |
| **`CONFIG_OUT_OF_SCOPE`** | **21** | **Loudly rejected at Config Time** by `marge-forth-cc` (e.g., Jinja `{% set %}`/`{% for %}`, non-numeric variables, templated `mqtt.publish`) — never silently approximated |
| **`DYNAMIC_OUT_OF_SCOPE`** | **19** | Explicitly classified in `hints.yaml` as testing dynamic runtime YAML/Discovery mutation (live rediscovery, mid-run empty-payload deletion, reload edge cases) |
| **`CONFIG_TIME_GAP`** | **2** | Remaining Config-Time MQTT Discovery naming edge cases (`mqtt_discovery_names`, `mqtt_entity_ids_and_units`) |
| **`RUNTIME_GAP`** | **33** | Remaining runtime behavior gaps (multi-attribute climate/cover/fan/light schemas, unit conversions, `input_*` edge cases, broker outage reconnect, etc.) |
| **`NEEDS_HINT`** | **0** | All 100 active official HA scenarios unambiguously accounted for |

All **25 passing scenarios** (`19 SPLIT_PASS` + `6 CONFIG_TIME_PASS`) plus the `0 NEEDS_HINT` classification guard run under **ASan+UBSan** in `.github/workflows/chaos.yml`.

---

## Try It Yourself

```bash
# 1. Compile a unified Config-Time Runtime Bundle (.mfb) on the host
./tools/forth-cc/target/release/marge-forth-cc \
  automations.yaml hub.mfb \
  --scripts scripts.yaml --scenes scenes.yaml \
  --devices devices.json --helpers ./helpers \
  --tz America/Denver --emit-script-entries --json

# 2. Boot forth-ha in strict Runtime-Only mode (zero YAML files needed!)
MARGE_TOKEN=dev MARGE_HTTP_PORT=8124 MARGE_BUNDLE=./hub.mfb ./forth-ha/forth-ha

# 3. Hot-swap a new bundle over HTTP while preserving live entity states
curl -X POST -H "Authorization: Bearer dev" \
  -H "Content-Type: application/octet-stream" \
  --data-binary @hub_v2.mfb \
  http://127.0.0.1:8124/api/rom

# 4. Run the full 3-way live HA 2026.12.2 + Rust + Runtime-Only forth-ha ASan proof
MARGE_BIN=$PWD/target/release/marge \
  uv --directory oracle run python ../tools/chaos/verify_split_oracle.py

# 5. Project & grade all 100 unmodified official HA scenarios on the fly (zero oracle/ edits!)
uv --directory oracle run python ../tools/split-oracle/split_oracle.py -j 6 --forth-bin "$PWD/forth-ha/forth-ha"
```

Or open the **[Browser WASM Forth Studio](https://jcrigby.github.io/marge2/studio/)**, edit `automations.yaml`, `devices.json`, `helpers.yaml`, and Timezone directly in your browser, download the `.mfb` bundle, or squirt it straight to `http://127.0.0.1:8124/api/rom`.

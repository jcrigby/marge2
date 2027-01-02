# Marge-Forth: Possible Future Roadmap & Prior Art

> **Status:** Grounded in what is already built and verified today across all 4 tiers:
> - **Tier 2 — Marge (Rust Linux Hub)**: `100/103` official HA `2026.12.2` scenarios (`14–21 MB` RSS, `14 ms` boot, `565/584` real Zigbee2MQTT payloads, Miri `x86_64` + `i686`).
> - **Tier 3 — Self-Hosted / Runtime-Only Forth HA Hub (`forth-ha/`)**: Minimal **71 KB** zero-`malloc` C99 Forth kernel (`kernel.c`) hosting ~6,000 LOC of genuine Forth (`src/*.fth`, `2.01 MiB` static arena, **1.8–2.1 MB** peak RSS, **24–55 ms** boot). Boots strictly from a Config-Time `MFB1+CFG2` bundle (`MARGE_BUNDLE=hub.mfb` — **0 YAML, 0 MQTT Discovery on wire, 0 TZDB**) with atomic `POST /api/rom` hot swaps: **`25/100`** on-the-fly Split Oracle (`19 SPLIT_PASS` + `6 CONFIG_TIME_PASS`, ASan+UBSan, `0 NEEDS_HINT`), **5/5** 3-way split parity vs live HA `2026.12.2`, plus **`29/103`** dynamic oracle (`0` crashes).
> - **Tier 4 — Freestanding Bare-Metal MCU Core (`forth/vm_core.c`)**: Dual compile-time profiles, zero `malloc`, zero `libc` I/O, zero TZDB — **Micro profile** (`5,312 B` SRAM, `15.1 KB` RV32IMC Flash) and **Hub90 profile (`-DVMCORE_PROFILE_HUB`)** (`21,904 B` SRAM, `15.2 KB` RV32IMC Flash, `0 B` data/bss, reading `2,801 B` zero-copy `MFB1+CFG2` Flash ROMs with 10-year DST tables). Includes IEEE CRC32, eBPF-style static bytecode/`CFG2` verifier, `MargeDualSlot` A/B watchdog rollback, `scripts.yaml` & `scenes.yaml` (`OP_CALL_SUB`/`OP_RET`), `variables`, fixed-point math, `repeat`, `wait_for_trigger`, and wall-clock `time`/`time_pattern`.
> - **Bare-Metal & Hybrid MCU CI Proofs**: **13/13 + 4/4** ARM Cortex-M3 QEMU greenhouse (`mcu/greenhouse/`, **17.1 KB** total ELF Flash), **14/14** Hub90+`CFG2` bare-metal ASan + **11/11** 3-way HA parity (`mcu/hub90/`), **13/13** Phase 1 3-way HA parity, and **7/7** ESP32-C3/C6 ASan + **6/6** live Marge HA Discovery (`mcu/esp32_greenhouse/`, **22.5 KB** RV32IMC portable stack).

---

## Core Idea: Two Forth Editions — `Forth Rules` vs. `Forth Hub`

Marge uses Forth in **two distinct editions**, both powered by the same **Config-Time vs. Runtime-Only** (`MFB1+CFG2`) split:

1. **`Forth Rules` — Rules Engine Only (`forth/vm_core.c`, `VMCORE_PROFILE_MICRO`, `5.2 KB` SRAM / `15.1 KB` Flash):**
   - Only your automation rules (`automations.yaml` + `scripts.yaml`) compile into a `~0.5–1.1 KB` `MFB1` ROM. Device I/O, sensors, relays, and radios live outside Forth. Ideal for a single fixed-threshold edge device (like a lean-to greenhouse heater/vent controller) that must survive Wi-Fi or hub outages.
2. **`Forth Hub` — Alternative Home Assistant Runtime (`mcu/hub90/` `21.4 KB` SRAM / `15.2 KB` Flash on an MCU, or `forth-ha/` `71 KB` ELF / `1.8–2.1 MB` RSS on tiny Linux):**
   - Replaces the **Home Assistant runtime itself** — entities, scenes, scripts, `input_*` helpers, pre-normalized MQTT devices, and 10-year DST wall-clock scheduling from one zero-copy `MFB1+CFG2` bundle (**0 YAML, 0 TZDB on device**).

### Why `Forth Hub` Matters While Disconnected (Honest Capability Comparison)

| Capability When Wi-Fi / Central Hub Is Down | `Forth Rules` (Rules Engine Only · `5.2 KB` SRAM) | `Forth Hub` (Standalone HA Runtime · `21.4 KB` MCU / `71 KB` Linux) |
| --- | --- | --- |
| **Fixed local pin rules** (`temp < 45°F -> heater ON`) | **Yes** | **Yes** |
| **Live user-adjustable setpoints & modes** (`input_number`, `input_boolean`, `input_select`) | No — baked into ROM until recompile | **Yes** — live helper entities over local AP/LAN, zero recompile |
| **Multi-device scenes & reusable scripts** (`scenes.yaml`, `scripts.yaml`, `variables`, `repeat`) | No — single-board leaf node only | **Yes** — coordinates up to 64 entities across local devices |
| **True local wall-clock + Daylight Saving Time schedules** (`07:30` MDT ↔ MST) | No — relative `delay`/`for:` timers only | **Yes** — `CFG2` 10-year DST table (`276 B` in Flash, zero TZDB) |
| **Direct HA-compatible state & service surface** | No — custom single-device status JSON | **Yes** — full HA entity/service model (and REST/WS on `forth-ha`) |

*Honest boundary:* For a single fixed-threshold relay box, **`Forth Rules` (`5.2 KB`)** is enough. **`Forth Hub` (`21.4 KB` MCU / `71 KB` Linux)** earns its keep when an off-grid cabin, RV, boat, workshop, or outbuilding needs a complete no-Pi standalone mini-hub with live helpers, scenes, scripts, and DST schedules while disconnected. (And if you already have a Raspberry Pi with 512 MB+ RAM, full dynamic **Marge Rust** at `14–21 MB` RSS remains the pragmatic hub.)

---

## Why Edge Bytecode Makes Failures Boring

When safety- or comfort-critical loops (like a greenhouse heater, vent fan, or freeze alarm) live on the MCU instead of across Wi-Fi on a central server, common home-automation failure modes stop being emergencies (see the interactive fault-injection simulator at [jcrigby.github.io/marge2/roadmap/#resilience-sim](https://jcrigby.github.io/marge2/roadmap/#resilience-sim)):

| Failure Mode | Centralized Hub (Dumb Edge Relay) | Hybrid Marge-Forth Edge (`vm_core.c` + Optional Upstream) |
| --- | --- | --- |
| **Wi-Fi / Router Outage** | Sensor readings never reach the hub; heater or vent stays stuck in its last state (freeze or overheat). | Upstream telemetry goes `OFFLINE` cleanly while the local MCU loop keeps executing in `<0.1 ms`. |
| **Central Hub Crash / SD Card Failure** | Automations halt completely until the server is repaired or rebooted. | Zero hub dependency: the local `MFB1` ROM keeps running; upstream resyncs automatically when the hub returns. |
| **Corrupt Rule / OTA Update** | A broken ~1 MB monolithic firmware flash or YAML typo can boot-loop or halt the node. | `MargeDualSlot` (`Slot A` / `Slot B`) validates CRC32 + static bytecode verifier and rolls back atomically on watchdog trip without touching the radio stack *(proven in QEMU + ASan)*. |
| **Power Blink / Brownout** | Router + Linux + Python take ~45–90 seconds to cold-boot and rejoin Wi-Fi while the node is blind. | `vm_core.c` boots straight from Flash in `<1 ms` (no OS, no Wi-Fi wait) and regulates on the first sensor read. |

---

## Why This Isn't as Crazy as It Sounds: Real-World Prior Art

Compiling high-level rules into a tiny stack-based bytecode ROM — and running autonomous hybrid edge controllers that also report to an upstream hub — stands on decades of proven systems engineering:

### 1. Tiny Tokenized Forth & Bytecode VMs in Real Hardware

| Prior Art | What It Proved | Connection to Marge-Forth |
| --- | --- | --- |
| **Open Firmware / IEEE 1275 (`FCode`)** (Sun, Apple PowerPC, IBM POWER, OLPC) | Shipped tokenized Forth bytecode (`FCode`) inside tiny PCI/SBus option ROMs for decades so one compact, architecture-independent ROM could drive hardware across CPUs. | Exact historical ancestor of `MFB1`: host-compiled tokenized Forth stored in Flash and executed by a small platform VM. |
| **Spaceflight Forth (NASA / ESA)** (Philae comet lander, NEAR Shoemaker, Clementine, Galileo) | Deterministic, zero-GC, tiny-SRAM Forth control loops ran real spacecraft where heap fragmentation is fatal and bandwidth is too tight for megabyte firmware uploads. | Same operational constraints as remote/solar/outbuilding controllers: deterministic memory, instant boot, tiny rule patches. |
| **Linux eBPF** | Modern proof of the *"fat host compiler + static verifier → tiny bounded sandboxed VM"* architecture for safe, hot-swappable user logic inside a trusted runtime. | Marge-Forth applies the eBPF contract to microcontrollers: static bytecode verification, bounded instruction budgets, static memory, zero dynamic allocation. |

### 2. Autonomous Hybrid Smart-Home Edge Devices

| Prior Art | Autonomous Standalone? | Upstream HA Device? | Where Marge-Forth Differs |
| --- | --- | --- | --- |
| **ESPHome** (Nabu Casa) | Yes (`on_value_range`, local automations) | Yes (native encrypted API / MQTT) | Closest real-world precedent (popular for standalone greenhouse/RV/fan controllers with built-in `web_server`). Uses ESPHome's own YAML dialect and requires a 1–3 min C++ cross-compile + ~1 MB OTA firmware reflash on every rule tweak. |
| **Tasmota (Rules + Berry VM)** | Yes (Rules & Berry scripts on ESP32) | Yes (Tasmota integration / MQTT / Matter) | Proves embedded rule engines + phone web UIs work cleanly on \$4 ESP32-C3/C6 boards; uses a proprietary rule/Berry dialect unrelated to Home Assistant `automations.yaml`. |
| **Shelly Gen2 / Gen3 / Gen4** (ESP32-C3/C6) | Yes (local mJS JavaScript + fallback scripts) | Yes (Shelly RPC / MQTT / Matter) | Commercial proof that millions of relay modules benefit from local autonomous fallback when Wi-Fi or HA drops; uses vendor-specific JS/RPC. |
| **`remote_homeassistant`** (HACS) | Yes (independent HA node) | Yes (mirrors entities into a master HA) | Proves strong demand for autonomous outbuilding/greenhouse/cabin HA nodes linked upstream — but requires a full Linux + 290 MB Python Raspberry Pi at every outbuilding. |
| **Zigbee / Matter Direct Binding & Industrial PLCs (IEC 61131)** | Yes (local switch-to-light or PLC loops) | Yes (status visible upstream) | Proves safety-critical local control loops belong on the edge, never behind a Wi-Fi hop to a Python server. |

**The unoccupied niche:** Standard Home Assistant `automations.yaml` + `scripts.yaml` + Discovery + Helpers + DST, differentially verified against live Home Assistant `2026.12.2`, hot-swappable as a `0.5–2.8 KB` `MFB1+CFG2` binary bundle from a phone browser via WebAssembly, executing in `5.2–21.4 KB` MCU SRAM (or a `71 KB` self-hosted Forth hub) alongside any radio or GPIO stack.

---

## Roadmap Progress & Next Horizons

### Phase 1 — Push More of Home Assistant Into the Same Tiny VM
- **DONE (3-way HA oracle verified 13/13 Phase 1 + 11/11 Hub90):** Home Assistant `scripts.yaml` & `scenes.yaml` compiled as Forth colon words (`OP_CALL_SUB` / `OP_RET` with bounded return stack, including nested script calls & `script.turn_on`), fixed-point milli-unit Jinja math (`°C ↔ °F`, two-sensor differentials, `min`/`max`, and `unavailable` safe fallback defaults), `variables`, `repeat`, `wait_for_trigger`, and wall-clock `time`/`time_pattern`.
- **Next:** Compiled raw-sensor byte decoders (I2C/BLE/Modbus bit unpacking) and closed-loop fixed-point PID / proportional damper words.

### Phase 2 — Config-Time vs. Runtime-Only (`MFB1+CFG2`) & Failsafe OTA
- **DONE (proven in QEMU + ASan + 100-scenario Split Oracle):** `MargeDualSlot` dual-slot A/B flash manager (`Slot A` / `Slot B`) with tableless IEEE CRC32, eBPF-style static bytecode/`CFG2` verifier (`vmcore_validate_rom`), state-preserving hot reload, and atomic watchdog rollback; unified `MFB1+CFG2` bundles (devices, helpers, 10-year DST tables); and Runtime-Only `forth-ha` + `POST /api/rom` (`25/100` on-the-fly Split Oracle ASan+UBSan, `0 NEEDS_HINT`, `5/5` 3-way split parity).
- **Next:** Non-HTTP transports for ~1 KB `.mfb` rule packets (**BLE GATT, LoRaWAN, Zigbee, NFC tap, RS-485**) directly from a phone browser running [WASM Forth Studio](https://jcrigby.github.io/marge2/studio/), plus closing remaining split-oracle gaps.

### Phase 3 — Real Hybrid Hardware Reference (Lean-To Greenhouse on ESP32-C3/C6)
- **DONE (ESP-IDF firmware + ASan host & live Marge Discovery verified):** [`mcu/esp32_greenhouse/`](../mcu/esp32_greenhouse/) links `forth/vm_core.c` directly (**22.5 KB** RISC-V RV32IMC portable stack: `15.1 KB` VM + `4.0 KB` app + `3.4 KB` HA Discovery), adds `unavailable`/silent-freeze sensor safety cutoffs, a ~3 KB embedded mobile web UI + `POST /api/rom` with SoftAP fallback (`Marge-Greenhouse`), and optional Home Assistant MQTT Discovery + reconnect resync (7/7 ASan + 6/6 entities verified live in Marge).
- **Next:** Physical bench testing on ESP32-C3/C6 hardware with a real DS18B20/SHT31 probe and relay board + NVS boot-restore persistence.

### Phase 4 — Distributed Edge Autonomy & Beyond Smart Homes
- **Automatic rule slicing ("push local rules down to the leaf"):** An upstream Marge or Home Assistant hub analyzes your whole-home `automations.yaml`, extracts room-local or outbuilding-local rules, compiles each slice into a ~200 B ROM, and pushes it down to the local switch/MCU for zero single point of failure.
- **Battery & solar "smart-wake" nodes:** Wake an MCU from µA deep sleep in <1 ms, run 25–50 VM ops in microseconds, toggle a latching relay or decide whether a threshold/rate-of-change warrants waking a LoRa/cellular/Wi-Fi radio, and immediately return to sleep.
- **Optional ~2 KB field-service Forth REPL:** Classic Forth superpower — plug in over WebSerial or BLE from a phone in the field to inspect live entity states, dry-run a rule, or test a relay without a JTAG probe or compiler.
- **Sandboxed customer/installer rules for commercial hardware:** Drop `vm_core.c` into inverters, irrigation manifolds, RV/marine power panels, or HVAC controllers to give end-users safe, deterministic, zero-`malloc` custom automation rules without embedding Lua/JS/Python.

---

## Future Note: Non-MQTT Radio Stacks (Z-Wave & Matter)

Deferred for now while MQTT + `MFB1+CFG2` + bare-metal MCU runtimes mature, with three architectural guardrails recorded for later:

1. **Keep `forth/vm_core.c` strictly transport-agnostic.** Never embed Z-Wave or Matter protocol state machines, commissioning flows, or crypto inside `vm_core.c` (`15.5 KB` Flash, `5.3–21.9 KB` SRAM). Instead, extend `CFG2` device records with a transport tag (`MQTT | GPIO | MATTER_ENDPOINT | ZWAVE_ENDPOINT`) so the host/MCU glue layer translates wire frames into `(entity_id, state)` and maps VM service actions back out.
2. **Linux hubs (`marge` Rust / `forth-ha`) use the sidecar pattern (like Home Assistant Core itself):**
   - **Z-Wave:** `zwave-js-ui` already publishes Home Assistant MQTT Discovery. First step when revisited: collect a real `zwave-js-ui` discovery payload corpus (mirroring our `565/584` Zigbee2MQTT corpus) and grade Marge against it.
   - **Matter:** Either connect to `python-matter-server` over WebSocket / a thin Matter↔MQTT bridge, or evaluate a native Rust sidecar (`rs-matter`) to stay Python-free.
3. **Bare-metal MCUs (`forth/vm_core.c`) target Matter End-Device + Embedded Forth Brain — not full radio controllers:**
   - Full Z-Wave S2 Controllers (Curve25519 + AES-CCM + 1,500-device config DB) and full Matter Fabric Controllers (CA certs, CASE sessions, BLE commissioning) belong on a Linux hub or dedicated gateway, not a `$2` MCU.
   - On an **ESP32-C6** (4–8 MB Flash, 512 KB SRAM, Wi-Fi + Thread 802.15.4 + BLE), pairing `esp-matter` as a **Matter End-Device** with `forth/vm_core.c` (`15.5 KB` Flash, `5.3 KB` SRAM) as the local rule brain gives native Apple Home / Google Home / Alexa / HA pairing with zero MQTT broker *and* autonomous offline fail-safe control.
   - Commissioning, interviewing, and endpoint/command-class discovery remain strictly **Config Time**; Runtime only sees compiled static bindings in `CFG2`.


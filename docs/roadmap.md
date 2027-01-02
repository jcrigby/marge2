# Marge-Forth: Possible Future Roadmap & Prior Art

> **Status:** Grounded in what is already built and verified today:
> - **Freestanding Forth core (`forth/vm_core.c`)**: Dual compile-time profiles, zero `malloc`, zero `libc` I/O — **Micro profile** (`5,264 B` SRAM on Cortex-M3) and **Hub90 profile (`-DVMCORE_PROFILE_HUB`)** (`21,888 B` SRAM for 128 entities, 64 automations, 128 triggers, 16 concurrent tasks, 8 KB dual-slot A/B ROMs, **13.3 KB** RISC-V RV32IMC Flash). Includes IEEE CRC32, eBPF-style static bytecode verifier, `MargeDualSlot` A/B watchdog rollback, `scripts.yaml` & `scenes.yaml` (`OP_CALL_SUB`/`OP_RET`), `trigger.id`, `variables`, fixed-point math, `repeat while`/`until`, cooperative `wait_for_trigger`, wall-clock `time`/`time_pattern`, and native `input_*`/actuator helpers.
> - **Bare-metal ARM Cortex-M3 QEMU proof (`mcu/greenhouse/`)**: **16.8 KB** full Flash binary booting in QEMU — **13/13 greenhouse checkpoints + 4/4 dual-slot CRC32/verifier/watchdog rollback tests PASS**.
> - **90% Standalone HA-in-Forth MCU Hub (`mcu/hub90/` & `tools/chaos/verify_hub90_oracle.py`)**: **11/11 PASS** 3-way exact match against live Home Assistant `2026.12.2`, Marge (Rust), and ASan+UBSan Marge-Forth (2 scenes, 1 variable+math script, 5 automations -> `338 B` bytecode / `1,658 B` ROM), plus **13/13 PASS** bare-metal `VMCORE_PROFILE_HUB` ASan+UBSan suites including `time:`/`time_pattern:` wall-clock triggers.
> - **Phase 1 live 3-way HA oracle (`tools/chaos/verify_phase1_oracle.py`)**: **13/13 PASS** across Home Assistant `2026.12.2`, Marge (Rust), and ASan+UBSan Marge-Forth.
> - **ESP32-C3 / ESP32-C6 Hybrid Firmware (`mcu/esp32_greenhouse/`)**: ESP-IDF reference project linking `forth/vm_core.c` directly (**20.6 KB** total RISC-V RV32IMC Flash for VM + dual-slot OTA + sensor safety watchdog + HA MQTT Discovery), **7/7** ASan+UBSan host suites PASS, and **6/6** emitted HA MQTT Discovery entities verified against live Marge (Rust).
> - **Self-Hosted Forth HA Hub (`forth-ha/`)**: Minimal **71 KB** zero-`malloc` C99 Forth kernel (`kernel.c`) hosting ~6,000 LOC of genuine Forth (`src/*.fth`, `2.01 MiB` static arena) implementing JSON, entity store + registry persistence, MQTT 3.1.1, 10-domain Discovery + Jinja `value_template`, services/`input_*`/`scene.apply`, MFB1 engine, HTTP/1.1 REST, and RFC 6455 WebSocket — **`29/103` exact passes** (`0` crashes, **1.8–2.1 MB** peak RSS, **24–55 ms** boot, **13/13** live oracle scenarios PASS under ASan+UBSan) against the unmodified official Home Assistant `2026.12.2` oracle.
> - **Config-Time vs. Runtime-Only Split ([`docs/architecture-split.md`](architecture-split.md))**: Browser WASM (`tools/forth-wasm`) and CLI (`marge-forth-cc`) now compile `automations.yaml`, `scripts.yaml`, `scenes.yaml`, MQTT Discovery `devices.json`, `input_*.yaml` helpers, and 10-year IANA DST offset tables into ONE CRC32-verified **`MFB1+CFG2` binary bundle** (`1,600–2,669 B`). Both freestanding `forth/vm_core.c` (**14/14 Hub90+`CFG2` bare-metal PASS**, `15.5 KB` RV32IMC Flash, zero TZDB) and Runtime-Only `forth-ha` (`MARGE_BUNDLE=hub.mfb` + atomic `POST /api/rom` hot swap, **5/5 exact 3-way parity** vs. live HA `2026.12.2` & Marge Rust under ASan+UBSan) execute with **zero YAML and zero TZDB on the device**.

---

## Core Idea: Forth Is Strictly the Event Engine

In Marge-Forth, Forth is **not** trying to be an OS, a web server, or a radio driver stack. It is strictly the **event and rule engine**:

- A fat host compiler (`marge-forth-cc`, or the browser via WebAssembly) parses standard Home Assistant `automations.yaml` (and `scripts.yaml`) and compiles triggers, conditions, delays, scripts, fixed-point math, and actions into compact token-threaded bytecode (`MFB1`).
- At runtime, the tiny C99 VM sits right alongside whatever I/O the chip already has (local GPIOs, I2C sensors, a Zigbee/Thread/BLE/Wi-Fi stack, or an MQTT link), taking state changes in and firing relay/service commands out.
- The compiled rules can be differentially proven against a real pinned Home Assistant oracle *before* flashing a ~1 KB ROM onto a \$4 microcontroller.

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

**The unoccupied niche:** Standard Home Assistant `automations.yaml` + `scripts.yaml`, differentially verified against live Home Assistant `2026.12.2`, hot-swappable as a ~1 KB binary ROM from a phone browser via WebAssembly, executing in 4.7 KB SRAM alongside any radio or GPIO stack.

---

## Roadmap Progress & Next Horizons

### Phase 1 — Push More of Home Assistant Into the Same Tiny VM
- **DONE (3-way HA oracle verified 13/13):** Home Assistant `scripts.yaml` compiled as Forth colon words (`OP_CALL_SUB` / `OP_RET` with bounded return stack, including nested script calls & `script.turn_on`), plus fixed-point milli-unit Jinja math (`°C ↔ °F`, two-sensor differentials, `min`/`max`, and `unavailable` safe fallback defaults).
- **Next:** Compiled raw-sensor byte decoders (I2C/BLE/Modbus bit unpacking) and closed-loop fixed-point PID / proportional damper words.

### Phase 2 — "Rules as a Packet" & Failsafe OTA
- **DONE (proven in bare-metal QEMU + ASan):** `MargeDualSlot` dual-slot A/B flash manager (`Slot A` / `Slot B`) with tableless IEEE CRC32, eBPF-style static bytecode verifier (`vmcore_validate_rom`), state-preserving hot reload, and atomic watchdog rollback.
- **Next:** Non-HTTP transports for ~1 KB `.mfb` rule packets (**BLE GATT, LoRaWAN, Zigbee, NFC tap, RS-485**) directly from a phone browser running [WASM Forth Studio](https://jcrigby.github.io/marge2/studio/).

### Phase 3 — Real Hybrid Hardware Reference (Lean-To Greenhouse on ESP32-C3/C6)
- **DONE (ESP-IDF firmware + ASan host & live Marge Discovery verified):** [`mcu/esp32_greenhouse/`](../mcu/esp32_greenhouse/) links `forth/vm_core.c` directly (**17.7 KB** RISC-V RV32IMC Flash), adds `unavailable`/silent-freeze sensor safety cutoffs, a ~3 KB embedded mobile web UI + `POST /api/rom` with SoftAP fallback (`Marge-Greenhouse`), and optional Home Assistant MQTT Discovery + reconnect resync (6/6 entities verified live in Marge).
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


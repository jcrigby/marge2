# Marge-Forth: Possible Future Roadmap & Prior Art

> **Status:** Exploratory roadmap grounded in what already works today — a freestanding, zero-`malloc` C99 Forth core (`forth/vm_core.c`: **4,592 B SRAM**, **4.7 KB** ARM Cortex-M3 Flash / **6.5 KB** RISC-V RV32IMC Flash) executing standard Home Assistant `automations.yaml` compiled to a **~500–1,200 B `MFB1` ROM**, differentially verified 4 ways against Home Assistant `2026.12.2`, Marge (Rust), ASan+UBSan Marge-Forth, and bare-metal ARM Cortex-M3 in QEMU (`mcu/greenhouse/`).

---

## Core Idea: Forth Is Strictly the Event Engine

In Marge-Forth, Forth is **not** trying to be an OS, a web server, or a radio driver stack. It is strictly the **event and rule engine**:

- A fat host compiler (`marge-forth-cc`, or the browser via WebAssembly) parses standard Home Assistant `automations.yaml` and compiles triggers, conditions, delays, and actions into compact token-threaded bytecode (`MFB1`).
- At runtime, the tiny C99 VM sits right alongside whatever I/O the chip already has (local GPIOs, I2C sensors, a Zigbee/Thread/BLE/Wi-Fi stack, or an MQTT link), taking state changes in and firing relay/service commands out.
- The compiled rules can be differentially proven against a real pinned Home Assistant oracle *before* flashing a ~1 KB ROM onto a \$4 microcontroller.

---

## Why Edge Bytecode Makes Failures Boring

When safety- or comfort-critical loops (like a greenhouse heater, vent fan, or freeze alarm) live on the MCU instead of across Wi-Fi on a central server, common home-automation failure modes stop being emergencies (see the interactive fault-injection simulator at [jcrigby.github.io/marge2/roadmap/#resilience-sim](https://jcrigby.github.io/marge2/roadmap/#resilience-sim)):

| Failure Mode | Centralized Hub (Dumb Edge Relay) | Hybrid Marge-Forth Edge (`vm_core.c` + Optional Upstream) |
| --- | --- | --- |
| **Wi-Fi / Router Outage** | Sensor readings never reach the hub; heater or vent stays stuck in its last state (freeze or overheat). | Upstream telemetry goes `OFFLINE` cleanly while the local MCU loop keeps executing in `<0.1 ms`. |
| **Central Hub Crash / SD Card Failure** | Automations halt completely until the server is repaired or rebooted. | Zero hub dependency: the local `MFB1` ROM keeps running; upstream resyncs automatically when the hub returns. |
| **Corrupt Rule / OTA Update** | A broken ~1 MB monolithic firmware flash or YAML typo can boot-loop or halt the node. | Dual-slot flash (`Slot A` / `Slot B`) validates the ~1 KB `MFB1` ROM CRC/watchdog and rolls back in `1 ms` without touching the radio stack *(Phase 2)*. |
| **Power Blink / Brownout** | Router + Linux + Python take ~45–90 seconds to cold-boot and rejoin Wi-Fi while the node is blind. | `vm_core.c` boots straight from Flash in `<1 ms` (no OS, no Wi-Fi wait) and regulates on the first sensor read. |

---

## Why This Isn't as Crazy as It Sounds: Real-World Prior Art

Compiling high-level rules into a tiny stack-based bytecode ROM — and running autonomous hybrid edge controllers that also report to an upstream hub — stands on decades of proven systems engineering:

### 1. Tiny Tokenized Forth & Bytecode VMs in Real Hardware

| Prior Art | What It Proved | Connection to Marge-Forth |
| --- | --- | --- |
| **Open Firmware / IEEE 1275 (`FCode`)** (Sun, Apple PowerPC, IBM POWER, OLPC) | Shipped tokenized Forth bytecode (`FCode`) inside tiny PCI/SBus option ROMs for decades so one compact, architecture-independent ROM could drive hardware across CPUs. | Exact historical ancestor of `MFB1`: host-compiled tokenized Forth stored in Flash and executed by a small platform VM. |
| **Spaceflight Forth (NASA / ESA)** (Philae comet lander, NEAR Shoemaker, Clementine, Galileo) | Deterministic, zero-GC, tiny-SRAM Forth control loops ran real spacecraft where heap fragmentation is fatal and bandwidth is too tight for megabyte firmware uploads. | Same operational constraints as remote/solar/outbuilding controllers: deterministic memory, instant boot, tiny rule patches. |
| **Linux eBPF** | Modern proof of the *"fat host compiler + static verifier → tiny bounded sandboxed VM"* architecture for safe, hot-swappable user logic inside a trusted runtime. | Marge-Forth applies the eBPF contract to microcontrollers: bounded instruction budgets, static memory, zero dynamic allocation. |

### 2. Autonomous Hybrid Smart-Home Edge Devices

| Prior Art | Autonomous Standalone? | Upstream HA Device? | Where Marge-Forth Differs |
| --- | --- | --- | --- |
| **ESPHome** (Nabu Casa) | Yes (`on_value_range`, local automations) | Yes (native encrypted API / MQTT) | Closest real-world precedent (popular for standalone greenhouse/RV/fan controllers with built-in `web_server`). Uses ESPHome's own YAML dialect and requires a 1–3 min C++ cross-compile + ~1 MB OTA firmware reflash on every rule tweak. |
| **Tasmota (Rules + Berry VM)** | Yes (Rules & Berry scripts on ESP32) | Yes (Tasmota integration / MQTT / Matter) | Proves embedded rule engines + phone web UIs work cleanly on \$4 ESP32-C3/C6 boards; uses a proprietary rule/Berry dialect unrelated to Home Assistant `automations.yaml`. |
| **Shelly Gen2 / Gen3 / Gen4** (ESP32-C3/C6) | Yes (local mJS JavaScript + fallback scripts) | Yes (Shelly RPC / MQTT / Matter) | Commercial proof that millions of relay modules benefit from local autonomous fallback when Wi-Fi or HA drops; uses vendor-specific JS/RPC. |
| **`remote_homeassistant`** (HACS) | Yes (independent HA node) | Yes (mirrors entities into a master HA) | Proves strong demand for autonomous outbuilding/greenhouse/cabin HA nodes linked upstream — but requires a full Linux + 290 MB Python Raspberry Pi at every outbuilding. |
| **Zigbee / Matter Direct Binding & Industrial PLCs (IEC 61131)** | Yes (local switch-to-light or PLC loops) | Yes (status visible upstream) | Proves safety-critical local control loops belong on the edge, never behind a Wi-Fi hop to a Python server. |

**The unoccupied niche:** Standard Home Assistant `automations.yaml`, differentially verified against live Home Assistant `2026.12.2`, hot-swappable as a ~1 KB binary ROM from a phone browser via WebAssembly, executing in 4.5 KB SRAM alongside any radio or GPIO stack.

---

## Possible Future Roadmap

### Phase 1 — Push More of Home Assistant Into the Same Tiny VM
- **Compiled sensor codecs & math (replacing simple Jinja `value_template`s):** Compile unit conversions (`°C ↔ °F`), ADC/I2C/BLE/Modbus byte unpacking, linear calibration, and moving averages into 10–30 byte Forth words. One generic firmware can decode new sensors without reflashing C.
- **Home Assistant `scripts:` as Forth colon definitions:** Reusable HA scripts map 1:1 to Forth words (`: bedtime-routine ... ;`), needing only a single `CALL` opcode and a tiny return stack.
- **Fixed-point closed-loop control:** Add compact fixed-point arithmetic words for proportional vent dampers, PWM fan curves, and PID climate control (beyond bang-bang on/off hysteresis).

### Phase 2 — "Rules as a Packet" & Failsafe OTA
- **Rule updates over constrained links:** Because an entire rule set is ~500–1,200 bytes (not a ~1 MB C++ binary), push updated ROMs over **BLE GATT, LoRaWAN, Zigbee, NFC tap, RS-485, or a tiny HTTP `POST /rom`** directly from a phone browser running [WASM Forth Studio](https://jcrigby.github.io/marge2/studio/).
- **Dual-slot A/B atomic rollback:** Keep two 2 KB ROM slots (`Slot A` / `Slot B`) in MCU flash with CRC verification and watchdog-guarded promotion — if a new rule ROM trips a safety check, revert in 1 millisecond.

### Phase 3 — Real Hybrid Hardware Reference (Lean-To Greenhouse on ESP32-C3/C6)
- **Standalone + upstream dual-mode firmware:** Port `forth/vm_core.c` onto a \$4–\$6 **ESP32-C3 / ESP32-C6** wired to a temp/humidity probe, door reed switch, and heater/vent relays (building directly on `mcu/greenhouse/`):
  - **Standalone mode:** Runs compiled Forth rules autonomously with zero Pi, zero SD card, zero cloud; serves a tiny built-in mobile web page (with Wi-Fi AP fallback) for phone monitoring, manual overrides, and 1 KB `.mfb` ROM uploads.
  - **Upstream device mode:** When home Wi-Fi + an MQTT broker / Marge / Home Assistant hub are reachable, automatically publishes Home Assistant MQTT Discovery and live state telemetry so the greenhouse also appears natively in the main house dashboard — while keeping full local autonomy if Wi-Fi or the upstream hub goes down.

### Phase 4 — Distributed Edge Autonomy & Beyond Smart Homes
- **Automatic rule slicing ("push local rules down to the leaf"):** An upstream Marge or Home Assistant hub analyzes your whole-home `automations.yaml`, extracts room-local or outbuilding-local rules, compiles each slice into a ~200 B ROM, and pushes it down to the local switch/MCU for zero single point of failure.
- **Battery & solar "smart-wake" nodes:** Wake an MCU from µA deep sleep in <1 ms, run 25–50 VM ops in microseconds, toggle a latching relay or decide whether a threshold/rate-of-change warrants waking a LoRa/cellular/Wi-Fi radio, and immediately return to sleep.
- **Optional ~2 KB field-service Forth REPL:** Classic Forth superpower — plug in over WebSerial or BLE from a phone in the field to inspect live entity states, dry-run a rule, or test a relay without a JTAG probe or compiler.
- **Sandboxed customer/installer rules for commercial hardware:** Drop `vm_core.c` into inverters, irrigation manifolds, RV/marine power panels, or HVAC controllers to give end-users safe, deterministic, zero-`malloc` custom automation rules without embedding Lua/JS/Python.

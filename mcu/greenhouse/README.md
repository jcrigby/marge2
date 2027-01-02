# Lean-To Greenhouse Standalone MCU Controller (`Marge-Forth`)

A real-world, standalone Home Assistant-compatible controller for a **lean-to greenhouse** — compiled directly from standard Home Assistant [`greenhouse.yaml`](greenhouse.yaml) into a **1,138-byte `MFB1` Forth ROM** (**76 bytes** of bytecode) executing on a freestanding, zero-`malloc` C99 VM (`forth/vm_core.c`).

## Measured Bare-Metal Silicon Footprint

Built with `-Os -ffreestanding -nostdlib -Wall -Wextra -Werror` (no RTOS, no `libc`, no `malloc`, no Python, no Raspberry Pi):

| Target | Flash (`.text` + `.rodata`) | SRAM (`.data` + `.bss`) | Compiled ROM (`MFB1`) |
| --- | ---: | ---: | ---: |
| **ARM Cortex-M3 (`greenhouse_cm3.elf`, full bootable firmware)** | **10,316 B (10.1 KB)** | **4,600 B (4.5 KB)** | 1,138 B (76 B bytecode) |
| **RISC-V RV32IMC (`vm_core.o` — ESP32-C3 / ESP32-C6 ISA)** | **6,691 B (6.5 KB)** | **4,592 B (`sizeof(MargeCore)`)** | 1,138 B (76 B bytecode) |

## Thermal & Safety Rules (`greenhouse.yaml`)

- **Pre-dawn / night heating:** Temp `< 45°F` (and door closed) → interlock vent fan OFF, turn **Heater ON**. Turns OFF above `52°F` (`7°F` hysteresis prevents relay chatter).
- **Afternoon solar venting:** Temp `> 78°F` → interlock heater OFF, turn **Vent Fan ON**. Turns OFF below `72°F` (`6°F` hysteresis).
- **Door-open safety cutoff (`for: "00:02:00"`):** Brief door openings (< 2 min to water plants) leave the heater alone; leaving the door propped open for 2 minutes shuts the **Heater OFF**.
- **Freeze emergency alarm:** Temp `< 36°F` → **Freeze Alarm ON** (clears above `40°F`).

## Run in QEMU & 4-Way Differential Verification

```bash
# 1. Compile greenhouse.yaml -> greenhouse.mfb -> bare-metal ARM Cortex-M3 ELF and boot in QEMU
make -C mcu/greenhouse qemu

# 2. Print real ARM Cortex-M3 + RISC-V RV32IMC (ESP32-C3/C6) section sizes
make -C mcu/greenhouse size-report

# 3. 4-Way Differential Proof: Home Assistant 2026.12.2 vs Marge Rust vs C99 ASan Forth vs QEMU Cortex-M3
uv --directory oracle run python ../mcu/greenhouse/verify_4way.py
```

All four engines match **13/13 checkpoints** across the 24-hour thermal & door-hold trace.

## Recommended Real Hardware Blueprint (Phone-Configurable + Optional Upstream Hub)

- **MCU:** **ESP32-C3** or **ESP32-C6** (\$4–\$6, RISC-V `rv32imc`, 400 KB SRAM, built-in Wi-Fi + BLE + Zigbee/Thread on C6).
- **I/O Wiring:**
  - `GPIO 4` → DS18B20 or I2C BME280/SHT40 temperature/humidity probe (`sensor.greenhouse_temp`)
  - `GPIO 5` → Magnetic door reed switch (`binary_sensor.gh_door`)
  - `GPIO 6` → Opto-isolated 5V relay / SSR for space heater (`switch.gh_heater`)
  - `GPIO 7` → Relay for exhaust / ridge vent fan (`switch.gh_vent_fan`)
  - `GPIO 8` → Freeze warning LED / buzzer (`switch.gh_freeze_alarm`)
- **Phone Monitoring & Rule Updates (No Pi, No Cloud):**
  - Serve a tiny built-in mobile web page on port 80 (or Wi-Fi AP fallback if LAN is down) showing live temperature, door state, heater/vent relays, manual override toggles, and a **`POST /rom`** upload endpoint that accepts a ~1 KB `.mfb` ROM compiled directly on your phone/laptop in [Browser WASM Forth Studio](https://jcrigby.github.io/marge2/studio/) and hot-swaps rules into flash without reflashing C firmware.
- **Hybrid Upstream Mode (Optional):**
  - If an upstream MQTT broker / Home Assistant / Marge hub is reachable on Wi-Fi, the board publishes Home Assistant MQTT Discovery + state updates so the greenhouse also shows up as a native device in your main house dashboard — while continuing to run its compiled Forth rules autonomously even when Wi-Fi or the upstream hub is down.

# Marge-Forth Hybrid Greenhouse — ESP32-C3 / ESP32-C6 Reference Firmware

A dual-mode Lean-To Greenhouse controller built for **\$4–\$6 ESP32-C3 / ESP32-C6** boards linking [`forth/vm_core.c`](../../forth/vm_core.c) directly with zero `malloc` and zero Python.

## Hybrid Standalone + Upstream Architecture

1. **Standalone Autonomous Mode (always on, `<1 ms` local boot):**
   - Boots `forth/vm_core.c` + compiled `MFB1` ROM (`1,138 B`) from dual-slot `MargeDualSlot` storage before Wi-Fi even initializes.
   - Runs heater/vent hysteresis, freeze alarm, door-open safety cutoff, `unavailable`-sensor cutoff, and a 5-minute silent-freeze sensor watchdog locally on GPIO.
   - Serves a built-in ~2.4 KB mobile web UI (`GET /`, `GET /api/status`, `POST /api/override`, `POST /api/rom`) over home Wi-Fi or SoftAP fallback (`Marge-Greenhouse`) — allowing 1 KB `.mfb` rule ROM hot-swaps straight from [WASM Forth Studio](https://jcrigby.github.io/marge2/studio/) with CRC32 + static verifier + atomic A/B rollback.
2. **Optional Upstream Home Assistant Device Mode:**
   - When `MARGE_MQTT_URI` is configured and reachable, publishes standard Home Assistant MQTT Discovery payloads for all 6 entities (`sensor.greenhouse_temp`, `binary_sensor.gh_door`, `binary_sensor.upstream_connected`, `switch.gh_heater`, `switch.gh_vent_fan`, `switch.gh_freeze_alarm`) and automatically resyncs state on reconnect.
   - If Wi-Fi or the upstream hub crashes, `binary_sensor.upstream_connected` drops to `off` and local Forth rules keep running undisturbed.

## Default ESP32-C3 GPIO Wiring

| Function | GPIO | Notes |
| --- | --- | --- |
| Heater Relay | `GPIO 4` | Active-high relay output (default OFF on boot & sensor fault) |
| Vent Fan Relay | `GPIO 5` | Active-high relay output |
| Freeze Alarm | `GPIO 6` | Active-high buzzer / LED indicator |
| Door Reed Switch | `GPIO 7` | Active-low with internal pull-up |

Set `GH_SIM_SENSOR_DEMO=1` (default) to test on a bare ESP32-C3 devkit with zero external wiring, or `0` to hook up a DS18B20 / SHT31 / BME280 probe.

## Building & Flashing with ESP-IDF 5.x

```bash
# 1. Regenerate greenhouse_rom.h from greenhouse.yaml if edited
make -C ../greenhouse greenhouse_rom.h

# 2. Build & flash to an ESP32-C3 (or esp32c6)
idf.py set-target esp32c3
idf.py build flash monitor
```

## Automated Verification (Runs Locally & in CI Without Hardware)

```bash
# ASan + UBSan host integration test + RISC-V RV32IMC (ESP32-C3/C6 ISA) size report
make -C mcu/esp32_greenhouse

# Feed emitted HA MQTT Discovery JSON into a live Marge (Rust) hub and verify 6/6 entities
uv --directory oracle run python ../mcu/esp32_greenhouse/host_test/verify_discovery_marge.py
```

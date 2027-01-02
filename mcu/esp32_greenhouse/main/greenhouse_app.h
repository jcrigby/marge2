/*
 * Platform-independent Hybrid Standalone + Upstream Greenhouse Controller.
 *
 * Links directly with `forth/vm_core.c` (zero malloc, zero libc I/O).
 * Works identically on:
 *   - Real ESP32-C3 / ESP32-C6 (ESP-IDF app_main.c)
 *   - Bare-metal RISC-V RV32IMC cross-compile verification
 *   - Host ASan+UBSan integration test harness
 */
#ifndef MARGE_ESP32_GREENHOUSE_APP_H
#define MARGE_ESP32_GREENHOUSE_APP_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include "vm_core.h"

#define GH_PIN_HEATER       (1u << 0)
#define GH_PIN_VENT_FAN     (1u << 1)
#define GH_PIN_FREEZE_ALARM (1u << 2)

/* Platform callbacks wired by ESP-IDF (GPIO + non-blocking MQTT) or host test */
typedef struct {
    void (*set_gpio)(void *ctx, uint8_t gpio_mask);
    void (*mqtt_pub)(void *ctx, const char *topic, const char *payload, bool retain);
    void (*persist_slots)(void *ctx, const MargeDualSlot *slots);
} GhPlatformOps;

typedef struct {
    MargeCore      core;
    MargeDualSlot  slots;
    GhPlatformOps  ops;
    void          *plat_ctx;

    uint8_t        gpio_mask;
    bool           upstream_connected;
    uint32_t       relay_toggles;
    uint32_t       ota_uploads;
    uint64_t       last_temp_ms;
    bool           sensor_stale_fault;
    char           node_id[32];
} GhApp;

/* Initialize controller with factory MFB1 ROM (Slot 0 CONFIRMED). */
bool gh_app_init(GhApp *app,
                 const char *node_id,
                 const uint8_t *factory_rom,
                 uint32_t factory_len,
                 const GhPlatformOps *ops,
                 void *plat_ctx);

/* Inbound local sensor updates (called from local ADC/I2C/GPIO loop; never blocks on Wi-Fi). */
void gh_app_on_temp_reading(GhApp *app, const char *temp_str, uint64_t now_ms);
void gh_app_on_door_change(GhApp *app, bool door_open, uint64_t now_ms);

/* Periodic tick (advances `for:` holds, `delay:` timers, and stale-sensor safety watchdog). */
void gh_app_tick(GhApp *app, uint64_t now_ms, uint64_t stale_timeout_ms);

/* Upstream link status transitions (`binary_sensor.upstream_connected` + HA Discovery resync). */
void gh_app_set_upstream(GhApp *app, bool connected, uint64_t now_ms);

/* Handle manual override (from Phone Web UI or upstream MQTT command topic). */
bool gh_app_override_switch(GhApp *app, const char *entity_id, const char *cmd, uint64_t now_ms);

/* Handle live 1 KB `.mfb` ROM upload from Phone Web UI (`POST /api/rom`).
 * Stages into inactive slot, validates CRC32 + static bytecode verifier,
 * hot-activates preserving live entity states. Caller calls `gh_app_confirm_ota`
 * after verifying first healthy loop tick, or `gh_app_watchdog_rollback` on fault. */
bool gh_app_upload_rom(GhApp *app, const uint8_t *rom, uint32_t rom_len, uint32_t expected_crc32);
bool gh_app_confirm_ota(GhApp *app);
bool gh_app_watchdog_rollback(GhApp *app);

/* Serialize live controller telemetry into caller's static buffer as JSON (`GET /api/status`). */
size_t gh_app_status_json(const GhApp *app, char *buf, size_t cap);

#endif /* MARGE_ESP32_GREENHOUSE_APP_H */

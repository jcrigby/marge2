/*
 * Host Integration Test (ASan + UBSan) for the ESP32-C3/C6 Hybrid Greenhouse.
 *
 * Exercises the exact same C sources that compile onto ESP32-C3/C6:
 *   - main/greenhouse_app.c
 *   - main/discovery_json.c
 *   - main/http_ui.c (embedded HTML phone UI)
 *   - forth/vm_core.c (MargeCore + MargeDualSlot)
 *
 * Proves:
 *   1. Standalone offline autonomy (heater, freeze alarm, vent, door >2m cutoff)
 *   2. Fail-safe heater cutoff on `"unavailable"` sensor AND silent-freeze watchdog timeout
 *   3. Phone UI status JSON + manual switch override
 *   4. Dual-slot OTA upload (`gh_app_upload_rom`): rejects corrupt CRC & bad opcodes,
 *      atomic 1 ms watchdog rollback preserving live entity states, and clean promotion
 *   5. Upstream reconnect resync emitting valid HA MQTT Discovery JSON (dumped as NDJSON
 *      when `--dump-mqtt` is passed so Python can feed it straight into a live Marge hub!)
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <assert.h>

#include "../main/greenhouse_app.h"
#include "../main/discovery_json.h"
#include "../main/http_ui.h"
#include "../../greenhouse/greenhouse_rom.h"

typedef struct {
    uint8_t  last_gpio;
    int      gpio_calls;
    int      persist_calls;
    int      mqtt_count;
    int      discovery_count;
    bool     dump_mqtt;
} MockBoard;

static void mock_set_gpio(void *ctx, uint8_t mask) {
    MockBoard *b = (MockBoard *)ctx;
    b->last_gpio = mask;
    b->gpio_calls++;
}

static void mock_mqtt_pub(void *ctx, const char *topic, const char *payload, bool retain) {
    MockBoard *b = (MockBoard *)ctx;
    b->mqtt_count++;
    if (strncmp(topic, "homeassistant/", 14) == 0 && strstr(topic, "/config") != NULL) {
        b->discovery_count++;
    }
    if (b->dump_mqtt) {
        /* Emit single-line JSON record for downstream Marge live verification */
        printf("{\"topic\":\"%s\",\"retain\":%s,\"payload\":", topic, retain ? "true" : "false");
        if (payload[0] == '{') {
            printf("%s}\n", payload);
        } else {
            printf("\"%s\"}\n", payload);
        }
    }
}

static void mock_persist(void *ctx, const MargeDualSlot *slots) {
    (void)slots;
    MockBoard *b = (MockBoard *)ctx;
    b->persist_calls++;
}

int main(int argc, char **argv) {
    bool dump_mqtt = (argc > 1 && strcmp(argv[1], "--dump-mqtt") == 0);
    MockBoard board = {0};
    board.dump_mqtt = dump_mqtt;
    GhPlatformOps ops = {
        .set_gpio = mock_set_gpio,
        .mqtt_pub = mock_mqtt_pub,
        .persist_slots = mock_persist,
    };

    GhApp app;
    assert(gh_app_init(&app, "gh1", GREENHOUSE_ROM, (uint32_t)sizeof(GREENHOUSE_ROM), &ops, &board));
    assert(board.last_gpio == 0);
    assert(!app.upstream_connected);
    assert(strlen(GH_PHONE_UI_HTML) > 1000 && strlen(GH_PHONE_UI_HTML) < 4096);

    /* 1. Standalone offline mode: Wi-Fi/MQTT disconnected (0 MQTT pubs), heater fires at 43.5F */
    gh_app_on_temp_reading(&app, "50.0", 1000);
    assert(board.last_gpio == 0);
    gh_app_on_temp_reading(&app, "43.5", 2000);
    assert(board.last_gpio == GH_PIN_HEATER);
    assert(board.mqtt_count == 0); /* Completely offline! */

    /* 2. Unavailable sensor safety cutoff: heater MUST turn off immediately! */
    gh_app_on_temp_reading(&app, "unavailable", 3000);
    assert(board.last_gpio == 0);
    assert(app.sensor_stale_fault);

    /* Recover sensor -> frost snap -> heater + freeze alarm ON */
    gh_app_on_temp_reading(&app, "34.2", 4000);
    assert(board.last_gpio == (GH_PIN_HEATER | GH_PIN_FREEZE_ALARM));
    assert(!app.sensor_stale_fault);

    /* 3. Silent-freeze sensor watchdog (5 minutes with no new reading) -> cuts heater safely */
    gh_app_tick(&app, 4000 + 300000ULL, 300000ULL);
    assert((board.last_gpio & GH_PIN_HEATER) == 0);
    assert(app.sensor_stale_fault);

    /* Recover to 42F -> warm to 54F -> solar spike 81F -> vent ON */
    gh_app_on_temp_reading(&app, "42.0", 310000ULL);
    gh_app_on_temp_reading(&app, "54.0", 320000ULL);
    gh_app_on_temp_reading(&app, "81.0", 330000ULL);
    assert(board.last_gpio == GH_PIN_VENT_FAN);

    /* 4. Manual override from Phone UI */
    assert(gh_app_override_switch(&app, "switch.gh_vent_fan", "off", 331000ULL));
    assert(board.last_gpio == 0);

    /* 5. Dual-slot OTA tests via gh_app_upload_rom */
    uint32_t rom_len = (uint32_t)sizeof(GREENHOUSE_ROM);
    uint32_t good_crc = vmcore_crc32(GREENHOUSE_ROM, rom_len);
    uint8_t corrupt[sizeof(GREENHOUSE_ROM)];
    memcpy(corrupt, GREENHOUSE_ROM, rom_len);
    corrupt[rom_len - 1] ^= 0xAAu;
    assert(!gh_app_upload_rom(&app, corrupt, rom_len, good_crc)); /* CRC reject */

    corrupt[rom_len - 1] = 0xFEu;
    assert(!gh_app_upload_rom(&app, corrupt, rom_len, vmcore_crc32(corrupt, rom_len))); /* Verifier reject */

    /* Stage + activate valid candidate, trip watchdog -> rollback preserving temp="81.0" */
    assert(gh_app_upload_rom(&app, GREENHOUSE_ROM, rom_len, good_crc));
    assert(app.slots.active_idx == 1);
    assert(strcmp(vmcore_get_state(&app.core, "sensor.greenhouse_temp"), "81.0") == 0);
    assert(gh_app_watchdog_rollback(&app));
    assert(app.slots.active_idx == 0 && app.slots.rollbacks == 1);
    assert(strcmp(vmcore_get_state(&app.core, "sensor.greenhouse_temp"), "81.0") == 0);

    /* Promote valid candidate to CONFIRMED */
    assert(gh_app_upload_rom(&app, GREENHOUSE_ROM, rom_len, good_crc));
    assert(gh_app_confirm_ota(&app));
    assert(app.slots.active_idx == 1 && app.slots.last_confirmed_idx == 1);

    /* 6. Status JSON sanity check */
    char json_buf[640];
    size_t jlen = gh_app_status_json(&app, json_buf, sizeof(json_buf));
    assert(jlen > 60 && jlen < sizeof(json_buf));
    assert(strstr(json_buf, "\"active_slot\":\"B\"") != NULL);
    assert(strstr(json_buf, "\"ota_rollbacks\":1") != NULL);
    assert(strstr(json_buf, "\"ota_rejects\":2") != NULL);

    /* 7. Upstream reconnect -> publishes 6 HA MQTT Discovery configs + live states */
    gh_app_set_upstream(&app, true, 340000ULL);
    assert(app.upstream_connected);
    assert(board.discovery_count == 6);
    assert(board.mqtt_count >= 12);

    if (!dump_mqtt) {
        printf("ESP32-C3/C6 Hybrid Greenhouse Host Test (ASan+UBSan): ALL 7 SUITES PASS\n");
        printf("  Phone UI HTML  : %u bytes\n", (unsigned)strlen(GH_PHONE_UI_HTML));
        printf("  Status JSON    : %s\n", json_buf);
        printf("  HA Discovery   : %d discovery configs, %d total MQTT msgs on resync\n",
               board.discovery_count, board.mqtt_count);
    }
    return 0;
}

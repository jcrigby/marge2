/*
 * Marge-Forth Hybrid Lean-To Greenhouse — ESP32-C3 / ESP32-C6 Reference Firmware
 *
 * Dual-mode architecture:
 *   1. STANDALONE AUTONOMOUS MODE (always active, <1 ms boot):
 *      - Runs `forth/vm_core.c` + compiled `MFB1` ROM from dual-slot NVS/Flash.
 *      - Reads local temperature & door GPIO/I2C every second and drives
 *        heater, vent fan, and freeze-alarm relays directly — ZERO Wi-Fi or
 *        upstream hub dependency.
 *      - Serves mobile Phone UI + `POST /api/rom` over local Wi-Fi or SoftAP
 *        fallback ("Marge-Greenhouse").
 *   2. OPTIONAL UPSTREAM HA DEVICE MODE:
 *      - When `MARGE_MQTT_URI` is configured and reachable, publishes standard
 *        Home Assistant MQTT Discovery payloads + live states and subscribes
 *        to command topics for dashboard overrides — automatically resyncing
 *        whenever Wi-Fi or the upstream hub reconnects.
 */
#include <stdio.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "driver/gpio.h"
#include "esp_event.h"
#include "esp_log.h"
#include "esp_netif.h"
#include "esp_timer.h"
#include "esp_wifi.h"
#include "mqtt_client.h"
#include "nvs_flash.h"

#include "greenhouse_app.h"
#include "discovery_json.h"
#include "http_ui.h"
#include "greenhouse_rom.h" /* Generated from mcu/greenhouse/greenhouse.yaml */

static const char *TAG = "marge_gh";

/* Default ESP32-C3 SuperMini / DevKitM-1 GPIO wiring (override via sdkconfig) */
#ifndef GH_GPIO_HEATER
#define GH_GPIO_HEATER       GPIO_NUM_4
#endif
#ifndef GH_GPIO_VENT_FAN
#define GH_GPIO_VENT_FAN     GPIO_NUM_5
#endif
#ifndef GH_GPIO_FREEZE_ALARM
#define GH_GPIO_FREEZE_ALARM GPIO_NUM_6
#endif
#ifndef GH_GPIO_DOOR_REED
#define GH_GPIO_DOOR_REED    GPIO_NUM_7
#endif

/* Set to 0 when wiring a physical DS18B20 / SHT31 / BME280 probe */
#ifndef GH_SIM_SENSOR_DEMO
#define GH_SIM_SENSOR_DEMO   1
#endif

#ifndef MARGE_WIFI_SSID
#define MARGE_WIFI_SSID      ""
#endif
#ifndef MARGE_WIFI_PASS
#define MARGE_WIFI_PASS      ""
#endif
#ifndef MARGE_MQTT_URI
#define MARGE_MQTT_URI       ""
#endif

static GhApp g_app;
static esp_mqtt_client_handle_t g_mqtt = NULL;

static uint64_t esp_now_ms(void) {
    return (uint64_t)(esp_timer_get_time() / 1000LL);
}

static void plat_set_gpio(void *ctx, uint8_t mask) {
    (void)ctx;
    gpio_set_level(GH_GPIO_HEATER,       (mask & GH_PIN_HEATER) ? 1 : 0);
    gpio_set_level(GH_GPIO_VENT_FAN,     (mask & GH_PIN_VENT_FAN) ? 1 : 0);
    gpio_set_level(GH_GPIO_FREEZE_ALARM, (mask & GH_PIN_FREEZE_ALARM) ? 1 : 0);
}

static void plat_mqtt_pub(void *ctx, const char *topic, const char *payload, bool retain) {
    (void)ctx;
    if (!g_mqtt) return;
    esp_mqtt_client_publish(g_mqtt, topic, payload, 0, 0, retain ? 1 : 0);
}

static void plat_persist_slots(void *ctx, const MargeDualSlot *slots) {
    (void)ctx;
    nvs_handle_t h;
    if (nvs_open("marge_rom", NVS_READWRITE, &h) == ESP_OK) {
        nvs_set_blob(h, "slots", slots, sizeof(*slots));
        nvs_commit(h);
        nvs_close(h);
    }
}

static void mqtt_event_handler(void *arg, esp_event_base_t base, int32_t event_id, void *data) {
    (void)arg; (void)base;
    esp_mqtt_event_handle_t ev = (esp_mqtt_event_handle_t)data;
    switch ((esp_mqtt_event_id_t)event_id) {
        case MQTT_EVENT_CONNECTED:
            ESP_LOGI(TAG, "Upstream MQTT connected — publishing HA Discovery");
            esp_mqtt_client_subscribe(g_mqtt, "gh1/+/set", 0);
            gh_app_set_upstream(&g_app, true, esp_now_ms());
            break;
        case MQTT_EVENT_DISCONNECTED:
            ESP_LOGW(TAG, "Upstream MQTT disconnected — continuing autonomous local loop");
            gh_app_set_upstream(&g_app, false, esp_now_ms());
            break;
        case MQTT_EVENT_DATA: {
            char topic[96] = {0}, payload[32] = {0};
            size_t tlen = (size_t)ev->topic_len < sizeof(topic) - 1 ? (size_t)ev->topic_len : sizeof(topic) - 1;
            size_t plen = (size_t)ev->data_len  < sizeof(payload) - 1 ? (size_t)ev->data_len : sizeof(payload) - 1;
            memcpy(topic, ev->topic, tlen);
            memcpy(payload, ev->data, plen);
            if (strcmp(topic, "gh1/heater/set") == 0)
                gh_app_override_switch(&g_app, "switch.gh_heater", payload, esp_now_ms());
            else if (strcmp(topic, "gh1/vent_fan/set") == 0)
                gh_app_override_switch(&g_app, "switch.gh_vent_fan", payload, esp_now_ms());
            else if (strcmp(topic, "gh1/freeze_alarm/set") == 0)
                gh_app_override_switch(&g_app, "switch.gh_freeze_alarm", payload, esp_now_ms());
            break;
        }
        default:
            break;
    }
}

static void wifi_init_apsta(void) {
    ESP_ERROR_CHECK(esp_netif_init());
    ESP_ERROR_CHECK(esp_event_loop_create_default());
    esp_netif_create_default_wifi_ap();
    esp_netif_create_default_wifi_sta();

    wifi_init_config_t wcfg = WIFI_INIT_CONFIG_DEFAULT();
    ESP_ERROR_CHECK(esp_wifi_init(&wcfg));

    wifi_config_t ap_cfg = {0};
    strcpy((char *)ap_cfg.ap.ssid, "Marge-Greenhouse");
    ap_cfg.ap.ssid_len = (uint8_t)strlen("Marge-Greenhouse");
    ap_cfg.ap.max_connection = 4;
    ap_cfg.ap.authmode = WIFI_AUTH_OPEN;

    if (MARGE_WIFI_SSID[0] != '\0') {
        wifi_config_t sta_cfg = {0};
        strncpy((char *)sta_cfg.sta.ssid, MARGE_WIFI_SSID, sizeof(sta_cfg.sta.ssid) - 1);
        strncpy((char *)sta_cfg.sta.password, MARGE_WIFI_PASS, sizeof(sta_cfg.sta.password) - 1);
        ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_APSTA));
        ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_STA, &sta_cfg));
        ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_AP, &ap_cfg));
    } else {
        ESP_ERROR_CHECK(esp_wifi_set_mode(WIFI_MODE_AP));
        ESP_ERROR_CHECK(esp_wifi_set_config(WIFI_IF_AP, &ap_cfg));
    }
    ESP_ERROR_CHECK(esp_wifi_start());
    if (MARGE_WIFI_SSID[0] != '\0') esp_wifi_connect();
}

void app_main(void) {
    esp_err_t ret = nvs_flash_init();
    if (ret == ESP_ERR_NVS_NO_FREE_PAGES || ret == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        ESP_ERROR_CHECK(nvs_flash_erase());
        ESP_ERROR_CHECK(nvs_flash_init());
    }

    /* Configure local relay outputs & door reed input first (before Wi-Fi!) */
    gpio_config_t out_cfg = {
        .pin_bit_mask = (1ULL << GH_GPIO_HEATER) | (1ULL << GH_GPIO_VENT_FAN) | (1ULL << GH_GPIO_FREEZE_ALARM),
        .mode = GPIO_MODE_OUTPUT,
    };
    gpio_config(&out_cfg);
    gpio_config_t in_cfg = {
        .pin_bit_mask = (1ULL << GH_GPIO_DOOR_REED),
        .mode = GPIO_MODE_INPUT,
        .pull_up_en = GPIO_PULLUP_ENABLE,
    };
    gpio_config(&in_cfg);

    /* Boot Marge-Forth VM immediately (<1 ms) — local safety runs even before Wi-Fi starts! */
    GhPlatformOps ops = {
        .set_gpio      = plat_set_gpio,
        .mqtt_pub      = plat_mqtt_pub,
        .persist_slots = plat_persist_slots,
    };
    if (!gh_app_init(&g_app, "gh1", GREENHOUSE_ROM, (uint32_t)sizeof(GREENHOUSE_ROM), &ops, NULL)) {
        ESP_LOGE(TAG, "Failed to initialize Marge-Forth VM");
        return;
    }
    ESP_LOGI(TAG, "Marge-Forth booted: SRAM=%u B, ROM=%u B, bytecode=%u B",
             (unsigned)sizeof(MargeCore), (unsigned)g_app.core.rom_len, (unsigned)g_app.core.code_len);

    /* Bring up SoftAP/STA Wi-Fi + Phone Web UI + optional upstream MQTT */
    wifi_init_apsta();
    gh_http_start(&g_app);

    if (MARGE_MQTT_URI[0] != '\0') {
        esp_mqtt_client_config_t mcfg = {
            .broker.address.uri = MARGE_MQTT_URI,
            .session.last_will.topic = "gh1/status",
            .session.last_will.msg = "offline",
            .session.last_will.retain = 1,
        };
        g_mqtt = esp_mqtt_client_init(&mcfg);
        esp_mqtt_client_register_event(g_mqtt, ESP_EVENT_ANY_ID, mqtt_event_handler, NULL);
        esp_mqtt_client_start(g_mqtt);
    }

    /* Main autonomous control loop (never blocks on Wi-Fi or upstream hub) */
    uint32_t tick = 0;
    while (1) {
        uint64_t now = esp_now_ms();
        bool door_open = (gpio_get_level(GH_GPIO_DOOR_REED) == 0);
        gh_app_on_door_change(&g_app, door_open, now);

#if GH_SIM_SENSOR_DEMO
        /* Built-in thermal sweep so an empty $4 devkit demos heater/vent right away */
        static const char *const DEMO_TEMPS[] = { "50.0", "43.5", "34.2", "42.0", "53.4", "80.8", "70.5" };
        if (tick % 50u == 0) {
            const char *t = DEMO_TEMPS[(tick / 50u) % (sizeof(DEMO_TEMPS) / sizeof(DEMO_TEMPS[0]))];
            gh_app_on_temp_reading(&g_app, t, now);
        }
#else
        /* Wire your DS18B20 / SHT31 / BME280 driver here and call gh_app_on_temp_reading() */
#endif

        gh_app_tick(&g_app, now, 300000ULL); /* 5-minute stale-sensor safety watchdog */
        tick++;
        vTaskDelay(pdMS_TO_TICKS(100));
    }
}

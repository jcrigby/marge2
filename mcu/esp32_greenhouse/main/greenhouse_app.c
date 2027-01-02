/*
 * Platform-independent Hybrid Standalone + Upstream Greenhouse Controller.
 *
 * Strictly freestanding C99 (zero malloc, zero stdio). Runs identically on
 * ESP32-C3/C6 (RISC-V RV32IMC) and x86_64 ASan+UBSan host integration tests.
 */
#include "greenhouse_app.h"
#include "discovery_json.h"

static int ga_streq(const char *a, const char *b) {
    if (!a || !b) return 0;
    while (*a && (*a == *b)) { a++; b++; }
    return *a == '\0' && *b == '\0';
}

static void ga_strcopy(char *dst, size_t cap, const char *src) {
    if (cap == 0) return;
    size_t i = 0;
    if (src) {
        while (src[i] && i + 1 < cap) { dst[i] = src[i]; i++; }
    }
    dst[i] = '\0';
}

typedef struct {
    char  *buf;
    size_t cap;
    size_t len;
} JsonBuf;

static void jb_init(JsonBuf *jb, char *buf, size_t cap) {
    jb->buf = buf;
    jb->cap = cap;
    jb->len = 0;
    if (cap > 0) buf[0] = '\0';
}

static void jb_puts(JsonBuf *jb, const char *s) {
    if (!s) return;
    while (*s && jb->len + 1 < jb->cap) jb->buf[jb->len++] = *s++;
    if (jb->cap > 0) jb->buf[jb->len] = '\0';
}

static void jb_put_u32(JsonBuf *jb, uint32_t v) {
    char d[12];
    int n = 0;
    if (v == 0) { jb_puts(jb, "0"); return; }
    while (v > 0 && n < 11) { d[n++] = (char)('0' + (v % 10u)); v /= 10u; }
    while (n > 0 && jb->len + 1 < jb->cap) jb->buf[jb->len++] = d[--n];
    if (jb->cap > 0) jb->buf[jb->len] = '\0';
}

static void jb_put_str_escaped(JsonBuf *jb, const char *s) {
    jb_puts(jb, "\"");
    if (s) {
        while (*s && jb->len + 2 < jb->cap) {
            if (*s == '"' || *s == '\\') {
                jb->buf[jb->len++] = '\\';
                jb->buf[jb->len++] = *s++;
            } else if ((uint8_t)*s < 0x20u) {
                s++;
            } else {
                jb->buf[jb->len++] = *s++;
            }
        }
    }
    jb_puts(jb, "\"");
}

static void gh_on_service_call(void *user_ctx, const char *domain,
                               const char *service, const char *eid) {
    GhApp *app = (GhApp *)user_ctx;
    if (!app || !ga_streq(domain, "switch")) return;

    uint8_t mask = 0;
    if (ga_streq(eid, "switch.gh_heater"))            mask = GH_PIN_HEATER;
    else if (ga_streq(eid, "switch.gh_vent_fan"))     mask = GH_PIN_VENT_FAN;
    else if (ga_streq(eid, "switch.gh_freeze_alarm")) mask = GH_PIN_FREEZE_ALARM;
    else return;

    uint8_t before = app->gpio_mask;
    if (ga_streq(service, "turn_on"))       app->gpio_mask |= mask;
    else if (ga_streq(service, "turn_off")) app->gpio_mask &= (uint8_t)~mask;
    else if (ga_streq(service, "toggle"))   app->gpio_mask ^= mask;

    if (app->gpio_mask != before) {
        app->relay_toggles++;
        if (app->ops.set_gpio) app->ops.set_gpio(app->plat_ctx, app->gpio_mask);
    }
    gh_publish_entity_state(app, eid, (app->gpio_mask & mask) ? "on" : "off");
}

static void gh_on_mqtt_pub(void *user_ctx, const char *topic,
                           const char *payload, uint8_t qos, uint8_t retain) {
    (void)qos;
    GhApp *app = (GhApp *)user_ctx;
    if (app && app->upstream_connected && app->ops.mqtt_pub) {
        app->ops.mqtt_pub(app->plat_ctx, topic, payload, retain != 0);
    }
}

static MargeCoreHooks gh_make_hooks(void) {
    MargeCoreHooks h;
    h.on_service_call = gh_on_service_call;
    h.on_mqtt_publish = gh_on_mqtt_pub;
    h.on_auto_triggered = NULL;
    return h;
}

bool gh_app_init(GhApp *app,
                 const char *node_id,
                 const uint8_t *factory_rom,
                 uint32_t factory_len,
                 const GhPlatformOps *ops,
                 void *plat_ctx) {
    if (!app || !factory_rom || factory_len == 0) return false;
    uint8_t *z = (uint8_t *)app;
    for (size_t i = 0; i < sizeof(*app); i++) z[i] = 0;

    ga_strcopy(app->node_id, sizeof(app->node_id), (node_id && node_id[0]) ? node_id : "gh1");
    if (ops) app->ops = *ops;
    app->plat_ctx = plat_ctx;

    MargeCoreHooks hooks = gh_make_hooks();
    if (!vmcore_slots_init(&app->slots, factory_rom, factory_len)) return false;
    if (!vmcore_slots_boot(&app->slots, &app->core, &hooks, app)) return false;

    /* Safe initial entity states (heater/vent/alarm OFF, upstream OFF until connected) */
    vmcore_set_state(&app->core, "switch.gh_heater", "off", 0);
    vmcore_set_state(&app->core, "switch.gh_vent_fan", "off", 0);
    vmcore_set_state(&app->core, "switch.gh_freeze_alarm", "off", 0);
    vmcore_set_state(&app->core, "binary_sensor.gh_door", "off", 0);
    vmcore_set_state(&app->core, "binary_sensor.upstream_connected", "off", 0);

    if (app->ops.set_gpio) app->ops.set_gpio(app->plat_ctx, 0);
    return true;
}

static void gh_force_heater_safety_cutoff(GhApp *app, uint64_t now_ms) {
    if (app->gpio_mask & GH_PIN_HEATER) {
        app->gpio_mask &= (uint8_t)~GH_PIN_HEATER;
        app->relay_toggles++;
        if (app->ops.set_gpio) app->ops.set_gpio(app->plat_ctx, app->gpio_mask);
    }
    vmcore_set_state(&app->core, "switch.gh_heater", "off", now_ms);
    gh_publish_entity_state(app, "switch.gh_heater", "off");
}

void gh_app_on_temp_reading(GhApp *app, const char *temp_str, uint64_t now_ms) {
    if (!app || !temp_str) return;
    if (ga_streq(temp_str, "unavailable") || ga_streq(temp_str, "unknown")) {
        /* Fail-safe cutoff (inspired by TheThinkingHome do-not-cook-the-fish):
         * never leave a heater energized when the temperature probe fails! */
        app->sensor_stale_fault = true;
        vmcore_set_state(&app->core, "sensor.greenhouse_temp", temp_str, now_ms);
        gh_force_heater_safety_cutoff(app, now_ms);
        gh_publish_entity_state(app, "sensor.greenhouse_temp", temp_str);
        return;
    }
    app->last_temp_ms = now_ms;
    app->sensor_stale_fault = false;
    vmcore_set_state(&app->core, "sensor.greenhouse_temp", temp_str, now_ms);
    gh_publish_entity_state(app, "sensor.greenhouse_temp", temp_str);
}

void gh_app_on_door_change(GhApp *app, bool door_open, uint64_t now_ms) {
    if (!app) return;
    const char *st = door_open ? "on" : "off";
    vmcore_set_state(&app->core, "binary_sensor.gh_door", st, now_ms);
    gh_publish_entity_state(app, "binary_sensor.gh_door", st);
}

void gh_app_tick(GhApp *app, uint64_t now_ms, uint64_t stale_timeout_ms) {
    if (!app) return;
    vmcore_tick(&app->core, now_ms);
    /* Silent-freeze sensor watchdog (inspired by Sensor Watchdog pattern) */
    if (stale_timeout_ms > 0 && app->last_temp_ms > 0 &&
        now_ms > app->last_temp_ms &&
        (now_ms - app->last_temp_ms) >= stale_timeout_ms &&
        !app->sensor_stale_fault) {
        app->sensor_stale_fault = true;
        vmcore_set_state(&app->core, "sensor.greenhouse_temp", "unavailable", now_ms);
        gh_force_heater_safety_cutoff(app, now_ms);
        gh_publish_entity_state(app, "sensor.greenhouse_temp", "unavailable");
    }
}

void gh_app_set_upstream(GhApp *app, bool connected, uint64_t now_ms) {
    if (!app) return;
    bool prev = app->upstream_connected;
    app->upstream_connected = connected;
    vmcore_set_state(&app->core, "binary_sensor.upstream_connected",
                     connected ? "on" : "off", now_ms);
    if (connected && !prev) {
        /* Reconnect resync: re-advertise HA MQTT Discovery + live states */
        gh_publish_ha_discovery(app);
    }
}

bool gh_app_override_switch(GhApp *app, const char *entity_id, const char *cmd, uint64_t now_ms) {
    if (!app || !entity_id || !cmd) return false;
    uint8_t mask = 0;
    if (ga_streq(entity_id, "switch.gh_heater"))            mask = GH_PIN_HEATER;
    else if (ga_streq(entity_id, "switch.gh_vent_fan"))     mask = GH_PIN_VENT_FAN;
    else if (ga_streq(entity_id, "switch.gh_freeze_alarm")) mask = GH_PIN_FREEZE_ALARM;
    else return false;

    const char *nxt = NULL;
    if (ga_streq(cmd, "on") || ga_streq(cmd, "ON") || ga_streq(cmd, "turn_on")) {
        app->gpio_mask |= mask;
        nxt = "on";
    } else if (ga_streq(cmd, "off") || ga_streq(cmd, "OFF") || ga_streq(cmd, "turn_off")) {
        app->gpio_mask &= (uint8_t)~mask;
        nxt = "off";
    } else if (ga_streq(cmd, "toggle")) {
        app->gpio_mask ^= mask;
        nxt = (app->gpio_mask & mask) ? "on" : "off";
    } else {
        return false;
    }

    app->relay_toggles++;
    if (app->ops.set_gpio) app->ops.set_gpio(app->plat_ctx, app->gpio_mask);
    vmcore_set_state(&app->core, entity_id, nxt, now_ms);
    gh_publish_entity_state(app, entity_id, nxt);
    return true;
}

bool gh_app_upload_rom(GhApp *app, const uint8_t *rom, uint32_t rom_len, uint32_t expected_crc32) {
    if (!app) return false;
    if (!vmcore_slots_stage(&app->slots, rom, rom_len, expected_crc32)) {
        return false;
    }
    MargeCoreHooks hooks = gh_make_hooks();
    if (!vmcore_slots_activate_candidate(&app->slots, &app->core, &hooks, app)) {
        return false;
    }
    app->ota_uploads++;
    if (app->ops.persist_slots) app->ops.persist_slots(app->plat_ctx, &app->slots);
    return true;
}

bool gh_app_confirm_ota(GhApp *app) {
    if (!app) return false;
    if (!vmcore_slots_confirm(&app->slots)) return false;
    if (app->ops.persist_slots) app->ops.persist_slots(app->plat_ctx, &app->slots);
    return true;
}

bool gh_app_watchdog_rollback(GhApp *app) {
    if (!app) return false;
    MargeCoreHooks hooks = gh_make_hooks();
    if (!vmcore_slots_watchdog_rollback(&app->slots, &app->core, &hooks, app)) {
        return false;
    }
    if (app->ops.persist_slots) app->ops.persist_slots(app->plat_ctx, &app->slots);
    return true;
}

static const char *slot_state_name(uint8_t st) {
    switch (st) {
        case VMCORE_SLOT_CONFIRMED: return "confirmed";
        case VMCORE_SLOT_CANDIDATE: return "candidate";
        case VMCORE_SLOT_REJECTED:  return "rejected";
        default:                    return "empty";
    }
}

size_t gh_app_status_json(const GhApp *app, char *buf, size_t cap) {
    JsonBuf jb;
    jb_init(&jb, buf, cap);
    if (!app) { jb_puts(&jb, "{}"); return jb.len; }

    const char *temp = vmcore_get_state(&app->core, "sensor.greenhouse_temp");
    const char *door = vmcore_get_state(&app->core, "binary_sensor.gh_door");
    const VmCoreRomSlot *act = &app->slots.slots[app->slots.active_idx & 1u];

    jb_puts(&jb, "{\"node_id\":");
    jb_put_str_escaped(&jb, app->node_id);
    jb_puts(&jb, ",\"temp\":");
    jb_put_str_escaped(&jb, temp ? temp : "unknown");
    jb_puts(&jb, ",\"door\":");
    jb_put_str_escaped(&jb, door ? door : "off");
    jb_puts(&jb, ",\"heater\":");
    jb_puts(&jb, (app->gpio_mask & GH_PIN_HEATER) ? "true" : "false");
    jb_puts(&jb, ",\"vent_fan\":");
    jb_puts(&jb, (app->gpio_mask & GH_PIN_VENT_FAN) ? "true" : "false");
    jb_puts(&jb, ",\"freeze_alarm\":");
    jb_puts(&jb, (app->gpio_mask & GH_PIN_FREEZE_ALARM) ? "true" : "false");
    jb_puts(&jb, ",\"upstream_connected\":");
    jb_puts(&jb, app->upstream_connected ? "true" : "false");
    jb_puts(&jb, ",\"sensor_stale_fault\":");
    jb_puts(&jb, app->sensor_stale_fault ? "true" : "false");
    jb_puts(&jb, ",\"active_slot\":");
    jb_puts(&jb, (app->slots.active_idx == 0) ? "\"A\"" : "\"B\"");
    jb_puts(&jb, ",\"slot_state\":");
    jb_put_str_escaped(&jb, slot_state_name(act->state));
    jb_puts(&jb, ",\"slot_seq\":");
    jb_put_u32(&jb, act->seq);
    jb_puts(&jb, ",\"rom_bytes\":");
    jb_put_u32(&jb, app->core.rom_len);
    jb_puts(&jb, ",\"code_bytes\":");
    jb_put_u32(&jb, app->core.code_len);
    jb_puts(&jb, ",\"vm_sram_bytes\":");
    jb_put_u32(&jb, (uint32_t)sizeof(MargeCore));
    jb_puts(&jb, ",\"vm_ops\":");
    jb_put_u32(&jb, app->core.vm_ops_executed);
    jb_puts(&jb, ",\"ota_uploads\":");
    jb_put_u32(&jb, app->ota_uploads);
    jb_puts(&jb, ",\"ota_rejects\":");
    jb_put_u32(&jb, app->slots.rejects);
    jb_puts(&jb, ",\"ota_rollbacks\":");
    jb_put_u32(&jb, app->slots.rollbacks);
    jb_puts(&jb, "}");
    return jb.len;
}

/*
 * Zero-malloc Home Assistant MQTT Discovery & State Resync publisher.
 * Freestanding C99 (no stdio, no malloc) — compiles cleanly on RISC-V RV32IMC
 * and x86_64 host tests alike.
 */
#include "discovery_json.h"

typedef struct {
    char  *buf;
    size_t cap;
    size_t len;
} FixedBuf;

static void fb_init(FixedBuf *fb, char *buf, size_t cap) {
    fb->buf = buf;
    fb->cap = cap;
    fb->len = 0;
    if (cap > 0) buf[0] = '\0';
}

static void fb_puts(FixedBuf *fb, const char *s) {
    if (!s) return;
    while (*s && fb->len + 1 < fb->cap) {
        fb->buf[fb->len++] = *s++;
    }
    if (fb->cap > 0) fb->buf[fb->len] = '\0';
}

static int dc_streq(const char *a, const char *b) {
    if (!a || !b) return 0;
    while (*a && (*a == *b)) { a++; b++; }
    return *a == '\0' && *b == '\0';
}

static void fb_device_block(FixedBuf *fb, const char *node_id) {
    fb_puts(fb, ",\"device\":{\"identifiers\":[\"marge_forth_");
    fb_puts(fb, node_id);
    fb_puts(fb, "\"],\"name\":\"Marge-Forth Greenhouse\",\"manufacturer\":\"Marge-Forth\",\"model\":\"ESP32-C3/C6 Autonomous Edge\",\"sw_version\":\"vm_core-1.0\"}");
}

static void pub_sensor_disc(const GhApp *app, const char *obj_id, const char *name,
                            const char *state_subtopic, const char *unit,
                            const char *dev_class) {
    char topic[128];
    char payload[512];
    FixedBuf ft, fp;
    fb_init(&ft, topic, sizeof(topic));
    fb_puts(&ft, "homeassistant/sensor/");
    fb_puts(&ft, app->node_id);
    fb_puts(&ft, "_");
    fb_puts(&ft, obj_id);
    fb_puts(&ft, "/config");

    fb_init(&fp, payload, sizeof(payload));
    fb_puts(&fp, "{\"name\":\"");
    fb_puts(&fp, name);
    fb_puts(&fp, "\",\"unique_id\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "_");
    fb_puts(&fp, obj_id);
    fb_puts(&fp, "\",\"state_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/");
    fb_puts(&fp, state_subtopic);
    fb_puts(&fp, "\",\"availability_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/status\"");
    if (unit && unit[0]) {
        fb_puts(&fp, ",\"unit_of_measurement\":\"");
        fb_puts(&fp, unit);
        fb_puts(&fp, "\"");
    }
    if (dev_class && dev_class[0]) {
        fb_puts(&fp, ",\"device_class\":\"");
        fb_puts(&fp, dev_class);
        fb_puts(&fp, "\"");
    }
    fb_device_block(&fp, app->node_id);
    fb_puts(&fp, "}");

    app->ops.mqtt_pub(app->plat_ctx, topic, payload, true);
}

static void pub_binsensor_disc(const GhApp *app, const char *obj_id, const char *name,
                               const char *state_subtopic, const char *dev_class) {
    char topic[128];
    char payload[512];
    FixedBuf ft, fp;
    fb_init(&ft, topic, sizeof(topic));
    fb_puts(&ft, "homeassistant/binary_sensor/");
    fb_puts(&ft, app->node_id);
    fb_puts(&ft, "_");
    fb_puts(&ft, obj_id);
    fb_puts(&ft, "/config");

    fb_init(&fp, payload, sizeof(payload));
    fb_puts(&fp, "{\"name\":\"");
    fb_puts(&fp, name);
    fb_puts(&fp, "\",\"unique_id\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "_");
    fb_puts(&fp, obj_id);
    fb_puts(&fp, "\",\"state_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/");
    fb_puts(&fp, state_subtopic);
    fb_puts(&fp, "\",\"payload_on\":\"ON\",\"payload_off\":\"OFF\",\"availability_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/status\"");
    if (dev_class && dev_class[0]) {
        fb_puts(&fp, ",\"device_class\":\"");
        fb_puts(&fp, dev_class);
        fb_puts(&fp, "\"");
    }
    fb_device_block(&fp, app->node_id);
    fb_puts(&fp, "}");

    app->ops.mqtt_pub(app->plat_ctx, topic, payload, true);
}

static void pub_switch_disc(const GhApp *app, const char *obj_id, const char *name,
                            const char *subtopic) {
    char topic[128];
    char payload[512];
    FixedBuf ft, fp;
    fb_init(&ft, topic, sizeof(topic));
    fb_puts(&ft, "homeassistant/switch/");
    fb_puts(&ft, app->node_id);
    fb_puts(&ft, "_");
    fb_puts(&ft, obj_id);
    fb_puts(&ft, "/config");

    fb_init(&fp, payload, sizeof(payload));
    fb_puts(&fp, "{\"name\":\"");
    fb_puts(&fp, name);
    fb_puts(&fp, "\",\"unique_id\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "_");
    fb_puts(&fp, obj_id);
    fb_puts(&fp, "\",\"state_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/");
    fb_puts(&fp, subtopic);
    fb_puts(&fp, "/state\",\"command_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/");
    fb_puts(&fp, subtopic);
    fb_puts(&fp, "/set\",\"payload_on\":\"ON\",\"payload_off\":\"OFF\",\"availability_topic\":\"");
    fb_puts(&fp, app->node_id);
    fb_puts(&fp, "/status\"");
    fb_device_block(&fp, app->node_id);
    fb_puts(&fp, "}");

    app->ops.mqtt_pub(app->plat_ctx, topic, payload, true);
}

void gh_publish_entity_state(const GhApp *app, const char *entity_id, const char *state) {
    if (!app || !app->upstream_connected || !app->ops.mqtt_pub || !entity_id || !state) return;
    char topic[128];
    FixedBuf ft;
    fb_init(&ft, topic, sizeof(topic));
    fb_puts(&ft, app->node_id);

    const char *out_val = state;
    if (dc_streq(entity_id, "sensor.greenhouse_temp")) {
        fb_puts(&ft, "/temp");
    } else if (dc_streq(entity_id, "binary_sensor.gh_door")) {
        fb_puts(&ft, "/door");
        out_val = dc_streq(state, "on") ? "ON" : "OFF";
    } else if (dc_streq(entity_id, "binary_sensor.upstream_connected")) {
        fb_puts(&ft, "/upstream");
        out_val = dc_streq(state, "on") ? "ON" : "OFF";
    } else if (dc_streq(entity_id, "switch.gh_heater")) {
        fb_puts(&ft, "/heater/state");
        out_val = dc_streq(state, "on") ? "ON" : "OFF";
    } else if (dc_streq(entity_id, "switch.gh_vent_fan")) {
        fb_puts(&ft, "/vent_fan/state");
        out_val = dc_streq(state, "on") ? "ON" : "OFF";
    } else if (dc_streq(entity_id, "switch.gh_freeze_alarm")) {
        fb_puts(&ft, "/freeze_alarm/state");
        out_val = dc_streq(state, "on") ? "ON" : "OFF";
    } else {
        return;
    }

    app->ops.mqtt_pub(app->plat_ctx, topic, out_val, true);
}

void gh_publish_all_states(const GhApp *app) {
    if (!app || !app->upstream_connected || !app->ops.mqtt_pub) return;
    static const char *const EIDS[] = {
        "sensor.greenhouse_temp",
        "binary_sensor.gh_door",
        "binary_sensor.upstream_connected",
        "switch.gh_heater",
        "switch.gh_vent_fan",
        "switch.gh_freeze_alarm",
    };
    for (size_t i = 0; i < sizeof(EIDS) / sizeof(EIDS[0]); i++) {
        const char *st = vmcore_get_state(&app->core, EIDS[i]);
        if (st && st[0]) gh_publish_entity_state(app, EIDS[i], st);
    }
}

void gh_publish_ha_discovery(const GhApp *app) {
    if (!app || !app->upstream_connected || !app->ops.mqtt_pub) return;

    char avail[96];
    FixedBuf fa;
    fb_init(&fa, avail, sizeof(avail));
    fb_puts(&fa, app->node_id);
    fb_puts(&fa, "/status");
    app->ops.mqtt_pub(app->plat_ctx, avail, "online", true);

    pub_sensor_disc(app, "temp", "Greenhouse Temp", "temp", "°F", "temperature");
    pub_binsensor_disc(app, "door", "Greenhouse Door", "door", "door");
    pub_binsensor_disc(app, "upstream", "Greenhouse Upstream Link", "upstream", "connectivity");
    pub_switch_disc(app, "heater", "Greenhouse Heater", "heater");
    pub_switch_disc(app, "vent_fan", "Greenhouse Vent Fan", "vent_fan");
    pub_switch_disc(app, "freeze_alarm", "Greenhouse Freeze Alarm", "freeze_alarm");

    gh_publish_all_states(app);
}

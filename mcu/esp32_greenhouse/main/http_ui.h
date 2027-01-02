/*
 * Embedded Mobile Phone Web UI + REST API for Marge-Forth ESP32 Greenhouse.
 *
 * Serves a tiny ~2.4 KB mobile-friendly status, manual override, and `.mfb`
 * ROM upload page over local Wi-Fi or SoftAP fallback ("Marge-Greenhouse").
 *   - GET  /             : mobile web dashboard
 *   - GET  /api/status   : live JSON telemetry (temp, relays, slot A/B, ops)
 *   - POST /api/override : toggle/set heater or vent manually
 *   - POST /api/rom      : hot-upload a ~1 KB `.mfb` ROM into inactive slot
 */
#ifndef MARGE_ESP32_HTTP_UI_H
#define MARGE_ESP32_HTTP_UI_H

#include "greenhouse_app.h"

#ifdef ESP_PLATFORM
#include "esp_http_server.h"
httpd_handle_t gh_http_start(GhApp *app);
#endif

/* Embedded HTML page exposed for size reporting & host inspection */
extern const char GH_PHONE_UI_HTML[];

#endif /* MARGE_ESP32_HTTP_UI_H */

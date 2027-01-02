/*
 * Tiny embedded mobile phone dashboard + REST endpoints for ESP-IDF.
 * Compiles with zero external web assets (works offline in SoftAP mode).
 */
#include "http_ui.h"
#include <string.h>
#include <stdlib.h>

const char GH_PHONE_UI_HTML[] =
"<!doctype html><html><head><meta charset=utf-8>"
"<meta name=viewport content='width=device-width,initial-scale=1'>"
"<title>Marge-Forth Greenhouse</title>"
"<style>"
"body{margin:0;padding:16px;font-family:system-ui,sans-serif;background:#111315;color:#eef1f4}"
".c{max-width:460px;margin:0 auto;display:flex;flex-direction:column;gap:12px}"
".card{background:#181b1f;border:1px solid #2a2f36;border-radius:10px;padding:14px}"
".row{display:flex;justify-content:space-between;align-items:center;gap:8px}"
".big{font-size:32px;font-weight:700;font-family:monospace}"
".pill{padding:4px 9px;border-radius:6px;font:700 12px monospace;border:1px solid #2a2f36}"
".on{border-color:#3fb950;color:#3fb950}.off{color:#8b949e}"
"button{font:600 14px system-ui;padding:10px 14px;border-radius:8px;border:1px solid #39c5cf;background:#0e1013;color:#39c5cf;cursor:pointer}"
"input[type=file]{width:100%;color:#eef1f4;margin:8px 0}"
".m{font:12px monospace;color:#8b949e}"
"</style></head><body><div class=c>"
"<div class=card><div class=row><strong>Lean-To Greenhouse</strong><span id=up class=pill>LOCAL</span></div>"
"<div class=row style='margin-top:8px'><span id=temp class=big>--°F</span><span id=slot class=m>Slot A</span></div>"
"<div class=m id=meta>4.7 KB Forth VM · zero malloc</div></div>"
"<div class=card><div class=row><span>Heater</span><span id=h class=pill>OFF</span><button onclick=\"ov('switch.gh_heater')\">Toggle</button></div>"
"<div class=row style='margin-top:10px'><span>Vent Fan</span><span id=v class=pill>OFF</span><button onclick=\"ov('switch.gh_vent_fan')\">Toggle</button></div>"
"<div class=row style='margin-top:10px'><span>Door</span><span id=d class=pill>CLOSED</span><span id=f class=pill>FROST OK</span></div></div>"
"<div class=card><strong>Hot-Swap Forth Rule ROM (.mfb)</strong>"
"<div class=m>Compile in WASM Studio on your phone and upload (~1 KB). Invalid CRC or bytecode rolls back automatically.</div>"
"<input id=rom type=file accept='.mfb,.bin'><button onclick='upRom()'>Upload &amp; Activate ROM</button>"
"<div id=msg class=m style='margin-top:6px'></div></div></div>"
"<script>"
"async function poll(){const s=await (await fetch('/api/status')).json();"
"temp.textContent=s.temp+'°F';"
"up.textContent=s.upstream_connected?'HA LINKED':'STANDALONE';"
"up.className='pill '+(s.upstream_connected?'on':'off');"
"h.textContent=s.heater?'ON':'OFF';h.className='pill '+(s.heater?'on':'off');"
"v.textContent=s.vent_fan?'ON':'OFF';v.className='pill '+(s.vent_fan?'on':'off');"
"d.textContent=s.door==='on'?'OPEN':'CLOSED';"
"f.textContent=s.freeze_alarm?'FREEZE!':'FROST OK';"
"slot.textContent='Slot '+s.active_slot+' ('+s.slot_state+' #'+s.slot_seq+')';"
"meta.textContent=s.rom_bytes+' B ROM · '+s.code_bytes+' B bytecode · '+s.vm_ops+' ops · '+s.ota_rollbacks+' rollbacks';}"
"async function ov(e){await fetch('/api/override?entity_id='+encodeURIComponent(e)+'&cmd=toggle',{method:'POST'});poll();}"
"async function upRom(){const f=rom.files[0];if(!f)return;"
"const buf=await f.arrayBuffer();"
"const r=await fetch('/api/rom',{method:'POST',body:buf});"
"msg.textContent=await r.text();poll();}"
"poll();setInterval(poll,2000);"
"</script></body></html>";

#ifdef ESP_PLATFORM
#include "esp_timer.h"

static uint64_t now_ms_esp(void) {
    return (uint64_t)(esp_timer_get_time() / 1000LL);
}

static esp_err_t h_root(httpd_req_t *req) {
    httpd_resp_set_type(req, "text/html; charset=utf-8");
    return httpd_resp_send(req, GH_PHONE_UI_HTML, HTTPD_RESP_USE_STRLEN);
}

static esp_err_t h_status(httpd_req_t *req) {
    GhApp *app = (GhApp *)req->user_ctx;
    char buf[512];
    size_t n = gh_app_status_json(app, buf, sizeof(buf));
    httpd_resp_set_type(req, "application/json");
    return httpd_resp_send(req, buf, (ssize_t)n);
}

static esp_err_t h_override(httpd_req_t *req) {
    GhApp *app = (GhApp *)req->user_ctx;
    char q[128] = {0}, eid[48] = {0}, cmd[16] = {0};
    if (httpd_req_get_url_query_str(req, q, sizeof(q)) == ESP_OK) {
        httpd_query_key_value(q, "entity_id", eid, sizeof(eid));
        httpd_query_key_value(q, "cmd", cmd, sizeof(cmd));
    }
    if (!gh_app_override_switch(app, eid, cmd, now_ms_esp())) {
        httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "invalid override");
        return ESP_OK;
    }
    httpd_resp_sendstr(req, "{\"ok\":true}");
    return ESP_OK;
}

static esp_err_t h_upload_rom(httpd_req_t *req) {
    GhApp *app = (GhApp *)req->user_ctx;
    if (req->content_len <= 0 || (size_t)req->content_len > VMCORE_SLOT_MAX) {
        httpd_resp_send_err(req, HTTPD_413_CONTENT_TOO_LARGE, "ROM exceeds 2048 B slot");
        return ESP_OK;
    }
    static uint8_t rx_buf[VMCORE_SLOT_MAX];
    size_t total = 0;
    while (total < (size_t)req->content_len) {
        int r = httpd_req_recv(req, (char *)(rx_buf + total), (size_t)req->content_len - total);
        if (r <= 0) {
            httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "truncated upload");
            return ESP_OK;
        }
        total += (size_t)r;
    }
    uint32_t expect_crc = 0;
    char hdr[16] = {0};
    if (httpd_req_get_hdr_value_str(req, "X-CRC32", hdr, sizeof(hdr)) == ESP_OK) {
        expect_crc = (uint32_t)strtoul(hdr, NULL, 16);
    }
    if (!gh_app_upload_rom(app, rx_buf, (uint32_t)total, expect_crc)) {
        httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "ROM rejected (CRC or verifier failed)");
        return ESP_OK;
    }
    /* Promote after clean activation; real hardware may wait 10s watchdog window */
    gh_app_confirm_ota(app);
    httpd_resp_sendstr(req, "ROM activated and confirmed");
    return ESP_OK;
}

httpd_handle_t gh_http_start(GhApp *app) {
    httpd_config_t cfg = HTTPD_DEFAULT_CONFIG();
    httpd_handle_t srv = NULL;
    if (httpd_start(&srv, &cfg) != ESP_OK) return NULL;
    const httpd_uri_t routes[] = {
        { .uri = "/",             .method = HTTP_GET,  .handler = h_root,       .user_ctx = app },
        { .uri = "/api/status",   .method = HTTP_GET,  .handler = h_status,     .user_ctx = app },
        { .uri = "/api/override", .method = HTTP_POST, .handler = h_override,   .user_ctx = app },
        { .uri = "/api/rom",      .method = HTTP_POST, .handler = h_upload_rom, .user_ctx = app },
    };
    for (size_t i = 0; i < sizeof(routes) / sizeof(routes[0]); i++) {
        httpd_register_uri_handler(srv, &routes[i]);
    }
    return srv;
}
#endif

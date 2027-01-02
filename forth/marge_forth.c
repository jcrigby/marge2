/*
 * Marge-Forth — Bare-metal-ready token-threaded Forth VM + Home Assistant
 * compatible runtime (REST, RFC 6455 WebSocket, MQTT 3.1.1).
 *
 * Zero external dependencies beyond libc + libm.
 * Compile: cc -std=c99 -D_POSIX_C_SOURCE=200809L -Os -s -Wall -Wextra -Werror \
 *          -o marge-forth marge_forth.c -lm
 */
#include "vm.h"

#include <arpa/inet.h>
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <math.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

/* =========================================================================
 * 1. Global configuration & static VM arena (zero malloc inside VM)
 * ========================================================================= */

static MargeVm g_vm; /* Static BSS arena */

static char g_token[128]      = "dev";
static char g_http_host[64]   = "127.0.0.1";
static int  g_http_port       = 8124;
static char g_mqtt_host[128]  = "127.0.0.1";
static int  g_mqtt_port       = 1883;
static char g_image_path[512] = "";
static char g_listing_path[512] = "";
static char g_listing_buf[32768];
static size_t g_listing_len   = 0;

static volatile sig_atomic_t g_stop = 0;

/* Virtual / test clock offset in nanoseconds */
static int64_t  g_clock_offset_ns    = 0;
static bool     g_test_clock_enabled = false;
static uint64_t g_ctx_seq            = 1;

static void on_signal(int sig) {
    (void)sig;
    g_stop = 1;
}

static uint64_t now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    int64_t ns = (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec + g_clock_offset_ns;
    return ns > 0 ? (uint64_t)ns : 0;
}

static uint64_t mono_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000ULL + (uint64_t)(ts.tv_nsec / 1000000L);
}

static void format_ts_utc(uint64_t ns, char out[TS_STR_MAX]) {
    time_t sec = (time_t)(ns / 1000000000ULL);
    unsigned usec = (unsigned)((ns % 1000000000ULL) / 1000ULL);
    struct tm tm;
    gmtime_r(&sec, &tm);
    snprintf(out, TS_STR_MAX, "%04u-%02u-%02uT%02u:%02u:%02u.%06u+00:00",
             (unsigned)(tm.tm_year + 1900) % 10000u,
             (unsigned)(tm.tm_mon + 1) % 100u,
             (unsigned)tm.tm_mday % 100u,
             (unsigned)tm.tm_hour % 100u,
             (unsigned)tm.tm_min % 100u,
             (unsigned)tm.tm_sec % 100u,
             usec % 1000000u);
}

static void gen_ctx_id(char out[CTX_ID_MAX]) {
    static const char crock[] = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    uint64_t ms = now_ns() / 1000000ULL;
    uint64_t seq = g_ctx_seq++;
    /* 10 chars timestamp + 16 chars monotonic sequence (valid 26-char ULID) */
    for (int i = 9; i >= 0; i--) {
        out[i] = crock[ms & 31u];
        ms >>= 5;
    }
    uint64_t hi = (uint64_t)getpid() ^ 0x5A3C96F1ULL;
    uint64_t lo = seq;
    for (int i = 25; i >= 18; i--) {
        out[i] = crock[lo & 31u];
        lo >>= 5;
    }
    for (int i = 17; i >= 10; i--) {
        out[i] = crock[hi & 31u];
        hi >>= 5;
    }
    out[26] = '\0';
}

/* =========================================================================
 * 2. String builder & JSON utilities
 * ========================================================================= */

typedef struct {
    char  *buf;
    size_t len;
    size_t cap;
    bool   heap;
} StrBuf;

static void sb_init_heap(StrBuf *sb, size_t init_cap) {
    sb->cap = init_cap > 64 ? init_cap : 64;
    sb->buf = (char *)malloc(sb->cap);
    sb->len = 0;
    sb->heap = true;
    if (sb->buf) sb->buf[0] = '\0';
}

static void sb_init_fixed(StrBuf *sb, char *buf, size_t cap) {
    sb->buf = buf;
    sb->len = 0;
    sb->cap = cap;
    sb->heap = false;
    if (cap > 0) buf[0] = '\0';
}

static void sb_free(StrBuf *sb) {
    if (sb->heap && sb->buf) free(sb->buf);
    sb->buf = NULL;
    sb->len = sb->cap = 0;
}

static void sb_reserve(StrBuf *sb, size_t extra) {
    if (sb->len + extra + 1 <= sb->cap) return;
    if (!sb->heap) return;
    size_t ncap = sb->cap * 2;
    while (ncap < sb->len + extra + 1) ncap *= 2;
    char *nb = (char *)realloc(sb->buf, ncap);
    if (!nb) return;
    sb->buf = nb;
    sb->cap = ncap;
}

static void sb_append_n(StrBuf *sb, const char *s, size_t n) {
    if (!sb->buf || n == 0) return;
    sb_reserve(sb, n);
    size_t avail = sb->cap > sb->len + 1 ? sb->cap - sb->len - 1 : 0;
    if (n > avail) n = avail;
    memcpy(sb->buf + sb->len, s, n);
    sb->len += n;
    sb->buf[sb->len] = '\0';
}

static void sb_append(StrBuf *sb, const char *s) {
    sb_append_n(sb, s, strlen(s));
}

static void sb_append_char(StrBuf *sb, char c) {
    sb_append_n(sb, &c, 1);
}

static void sb_printf(StrBuf *sb, const char *fmt, ...) {
    char tmp[512];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(tmp, sizeof(tmp), fmt, ap);
    va_end(ap);
    if (n > 0) {
        size_t len = (size_t)n < sizeof(tmp) ? (size_t)n : sizeof(tmp) - 1;
        sb_append_n(sb, tmp, len);
    }
}

static void sb_json_str(StrBuf *sb, const char *s) {
    sb_append_char(sb, '"');
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        switch (*p) {
            case '"':  sb_append(sb, "\\\""); break;
            case '\\': sb_append(sb, "\\\\"); break;
            case '\b': sb_append(sb, "\\b"); break;
            case '\f': sb_append(sb, "\\f"); break;
            case '\n': sb_append(sb, "\\n"); break;
            case '\r': sb_append(sb, "\\r"); break;
            case '\t': sb_append(sb, "\\t"); break;
            default:
                if (*p < 0x20) sb_printf(sb, "\\u%04x", *p);
                else sb_append_char(sb, (char)*p);
                break;
        }
    }
    sb_append_char(sb, '"');
}

static void sb_json_opt_str(StrBuf *sb, const char *s) {
    if (!s || !s[0]) sb_append(sb, "null");
    else sb_json_str(sb, s);
}

/* ---- Minimal strict JSON scanner/parser ---- */

static const char *j_ws(const char *p) {
    while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
    return p;
}

static int hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static void utf8_encode(uint32_t cp, char *out, size_t *pos, size_t cap) {
    if (cp < 0x80) {
        if (*pos + 1 < cap) out[(*pos)++] = (char)cp;
    } else if (cp < 0x800) {
        if (*pos + 2 < cap) {
            out[(*pos)++] = (char)(0xC0 | (cp >> 6));
            out[(*pos)++] = (char)(0x80 | (cp & 0x3F));
        }
    } else if (cp < 0x10000) {
        if (*pos + 3 < cap) {
            out[(*pos)++] = (char)(0xE0 | (cp >> 12));
            out[(*pos)++] = (char)(0x80 | ((cp >> 6) & 0x3F));
            out[(*pos)++] = (char)(0x80 | (cp & 0x3F));
        }
    } else if (cp <= 0x10FFFF) {
        if (*pos + 4 < cap) {
            out[(*pos)++] = (char)(0xF0 | (cp >> 18));
            out[(*pos)++] = (char)(0x80 | ((cp >> 12) & 0x3F));
            out[(*pos)++] = (char)(0x80 | ((cp >> 6) & 0x3F));
            out[(*pos)++] = (char)(0x80 | (cp & 0x3F));
        }
    }
}

static const char *j_parse_str(const char *p, char *out, size_t cap) {
    p = j_ws(p);
    if (*p != '"') return NULL;
    p++;
    size_t pos = 0;
    while (*p && *p != '"') {
        if ((unsigned char)*p < 0x20) return NULL;
        if (*p == '\\') {
            p++;
            switch (*p) {
                case '"':  if (pos + 1 < cap) out[pos++] = '"'; p++; break;
                case '\\': if (pos + 1 < cap) out[pos++] = '\\'; p++; break;
                case '/':  if (pos + 1 < cap) out[pos++] = '/'; p++; break;
                case 'b':  if (pos + 1 < cap) out[pos++] = '\b'; p++; break;
                case 'f':  if (pos + 1 < cap) out[pos++] = '\f'; p++; break;
                case 'n':  if (pos + 1 < cap) out[pos++] = '\n'; p++; break;
                case 'r':  if (pos + 1 < cap) out[pos++] = '\r'; p++; break;
                case 't':  if (pos + 1 < cap) out[pos++] = '\t'; p++; break;
                case 'u': {
                    p++;
                    int h0 = hex_val(p[0]), h1 = hex_val(p[1]), h2 = hex_val(p[2]), h3 = hex_val(p[3]);
                    if (h0 < 0 || h1 < 0 || h2 < 0 || h3 < 0) return NULL;
                    uint32_t cp = (uint32_t)((h0 << 12) | (h1 << 8) | (h2 << 4) | h3);
                    p += 4;
                    if (cp >= 0xD800 && cp <= 0xDBFF && p[0] == '\\' && p[1] == 'u') {
                        int l0 = hex_val(p[2]), l1 = hex_val(p[3]), l2 = hex_val(p[4]), l3 = hex_val(p[5]);
                        if (l0 >= 0 && l1 >= 0 && l2 >= 0 && l3 >= 0) {
                            uint32_t lo = (uint32_t)((l0 << 12) | (l1 << 8) | (l2 << 4) | l3);
                            if (lo >= 0xDC00 && lo <= 0xDFFF) {
                                cp = 0x10000 + (((cp - 0xD800) << 10) | (lo - 0xDC00));
                                p += 6;
                            }
                        }
                    }
                    utf8_encode(cp, out, &pos, cap);
                    break;
                }
                default: return NULL;
            }
        } else {
            if (pos + 1 < cap) out[pos++] = *p;
            p++;
        }
    }
    if (*p != '"') return NULL;
    if (cap > 0) out[pos] = '\0';
    return p + 1;
}

#define MAX_JSON_DEPTH 32

static const char *j_skip_val_depth(const char *p, int depth) {
    if (depth > MAX_JSON_DEPTH) return NULL;
    p = j_ws(p);
    if (*p == '"') {
        p++;
        while (*p && *p != '"') {
            if (*p == '\\' && p[1]) p += 2;
            else p++;
        }
        return *p == '"' ? p + 1 : NULL;
    }
    if (*p == '{') {
        p = j_ws(p + 1);
        if (*p == '}') return p + 1;
        while (*p) {
            if (*p != '"') return NULL;
            p = j_skip_val_depth(p, depth + 1);
            if (!p) return NULL;
            p = j_ws(p);
            if (*p != ':') return NULL;
            p = j_skip_val_depth(p + 1, depth + 1);
            if (!p) return NULL;
            p = j_ws(p);
            if (*p == '}') return p + 1;
            if (*p != ',') return NULL;
            p = j_ws(p + 1);
        }
        return NULL;
    }
    if (*p == '[') {
        p = j_ws(p + 1);
        if (*p == ']') return p + 1;
        while (*p) {
            p = j_skip_val_depth(p, depth + 1);
            if (!p) return NULL;
            p = j_ws(p);
            if (*p == ']') return p + 1;
            if (*p != ',') return NULL;
            p = j_ws(p + 1);
        }
        return NULL;
    }
    if (strncmp(p, "true", 4) == 0)  return p + 4;
    if (strncmp(p, "false", 5) == 0) return p + 5;
    if (strncmp(p, "null", 4) == 0)  return p + 4;
    if (*p == '-' || (*p >= '0' && *p <= '9')) {
        if (*p == '-') p++;
        if (*p < '0' || *p > '9') return NULL;
        while (*p >= '0' && *p <= '9') p++;
        if (*p == '.') {
            p++;
            if (*p < '0' || *p > '9') return NULL;
            while (*p >= '0' && *p <= '9') p++;
        }
        if (*p == 'e' || *p == 'E') {
            p++;
            if (*p == '+' || *p == '-') p++;
            if (*p < '0' || *p > '9') return NULL;
            while (*p >= '0' && *p <= '9') p++;
        }
        return p;
    }
    return NULL;
}

static const char *j_skip_val(const char *p) {
    return j_skip_val_depth(p, 0);
}

static bool j_valid_object(const char *s) {
    const char *p = j_ws(s);
    if (*p != '{') return false;
    const char *end = j_skip_val(p);
    if (!end) return false;
    return *j_ws(end) == '\0';
}

/* Find top-level key in a JSON object; returns pointer to value start or NULL. */
static const char *j_obj_get(const char *obj, const char *key) {
    const char *p = j_ws(obj);
    if (*p != '{') return NULL;
    p = j_ws(p + 1);
    if (*p == '}') return NULL;
    char kbuf[128];
    while (*p) {
        p = j_parse_str(p, kbuf, sizeof(kbuf));
        if (!p) return NULL;
        p = j_ws(p);
        if (*p != ':') return NULL;
        const char *val = j_ws(p + 1);
        if (strcmp(kbuf, key) == 0) return val;
        p = j_skip_val(val);
        if (!p) return NULL;
        p = j_ws(p);
        if (*p == '}') return NULL;
        if (*p != ',') return NULL;
        p = j_ws(p + 1);
    }
    return NULL;
}

static bool j_get_str(const char *obj, const char *key, char *out, size_t cap) {
    const char *v = j_obj_get(obj, key);
    if (!v || *v != '"') return false;
    return j_parse_str(v, out, cap) != NULL;
}

static bool j_get_bool(const char *obj, const char *key, bool *out) {
    const char *v = j_obj_get(obj, key);
    if (!v) return false;
    if (strncmp(v, "true", 4) == 0)  { *out = true;  return true; }
    if (strncmp(v, "false", 5) == 0) { *out = false; return true; }
    return false;
}

static bool j_get_int(const char *obj, const char *key, long *out) {
    const char *v = j_obj_get(obj, key);
    if (!v) return false;
    if (*v != '-' && !isdigit((unsigned char)*v)) return false;
    char *end = NULL;
    long n = strtol(v, &end, 10);
    if (end == v) return false;
    *out = n;
    return true;
}

static bool j_get_double(const char *obj, const char *key, double *out) {
    const char *v = j_obj_get(obj, key);
    if (!v) return false;
    if (*v != '-' && !isdigit((unsigned char)*v)) return false;
    char *end = NULL;
    double n = strtod(v, &end);
    if (end == v) return false;
    *out = n;
    return true;
}

/* Extract scalar JSON value as string (for value_json.<k> and REST state).
 * If ha_python_bool is true, booleans stringify as "True"/"False" like HA REST API. */
static bool j_scalar_to_str(const char *v, char *out, size_t cap, bool ha_python_bool) {
    v = j_ws(v);
    if (*v == '"') return j_parse_str(v, out, cap) != NULL;
    if (strncmp(v, "true", 4) == 0) {
        snprintf(out, cap, "%s", ha_python_bool ? "True" : "True");
        return true;
    }
    if (strncmp(v, "false", 5) == 0) {
        snprintf(out, cap, "%s", ha_python_bool ? "False" : "False");
        return true;
    }
    if (strncmp(v, "null", 4) == 0) return false;
    if (*v == '-' || isdigit((unsigned char)*v)) {
        const char *end = j_skip_val(v);
        if (!end) return false;
        size_t n = (size_t)(end - v);
        if (n >= cap) n = cap - 1;
        memcpy(out, v, n);
        out[n] = '\0';
        return true;
    }
    return false;
}

/* Canonicalize a JSON object with sorted keys (compact, no spaces) so
 * attribute comparison is order-independent. */
typedef struct {
    char        key[128];
    const char *val_start;
    size_t      val_len;
} JsonKv;

static int cmp_json_kv(const void *a, const void *b) {
    return strcmp(((const JsonKv *)a)->key, ((const JsonKv *)b)->key);
}

static bool j_canonicalize_val(const char *p, StrBuf *sb);

static bool j_canonicalize_obj(const char *p, StrBuf *sb) {
    p = j_ws(p);
    if (*p != '{') return false;
    p = j_ws(p + 1);
    sb_append_char(sb, '{');
    if (*p == '}') {
        sb_append_char(sb, '}');
        return true;
    }
    JsonKv kvs[32];
    int n = 0;
    while (*p && n < 32) {
        p = j_parse_str(p, kvs[n].key, sizeof(kvs[n].key));
        if (!p) return false;
        p = j_ws(p);
        if (*p != ':') return false;
        const char *vs = j_ws(p + 1);
        const char *ve = j_skip_val(vs);
        if (!ve) return false;
        kvs[n].val_start = vs;
        kvs[n].val_len = (size_t)(ve - vs);
        n++;
        p = j_ws(ve);
        if (*p == '}') break;
        if (*p != ',') return false;
        p = j_ws(p + 1);
    }
    qsort(kvs, (size_t)n, sizeof(JsonKv), cmp_json_kv);
    for (int i = 0; i < n; i++) {
        if (i > 0) sb_append_char(sb, ',');
        sb_json_str(sb, kvs[i].key);
        sb_append_char(sb, ':');
        if (!j_canonicalize_val(kvs[i].val_start, sb)) return false;
    }
    sb_append_char(sb, '}');
    return true;
}

static bool j_canonicalize_val(const char *p, StrBuf *sb) {
    p = j_ws(p);
    if (*p == '{') return j_canonicalize_obj(p, sb);
    if (*p == '[') {
        p = j_ws(p + 1);
        sb_append_char(sb, '[');
        if (*p == ']') {
            sb_append_char(sb, ']');
            return true;
        }
        int i = 0;
        while (*p) {
            if (i++ > 0) sb_append_char(sb, ',');
            if (!j_canonicalize_val(p, sb)) return false;
            p = j_skip_val(p);
            if (!p) return false;
            p = j_ws(p);
            if (*p == ']') { sb_append_char(sb, ']'); return true; }
            if (*p != ',') return false;
            p = j_ws(p + 1);
        }
        return false;
    }
    if (*p == '"') {
        char tmp[512];
        if (!j_parse_str(p, tmp, sizeof(tmp))) return false;
        sb_json_str(sb, tmp);
        return true;
    }
    const char *e = j_skip_val(p);
    if (!e) return false;
    sb_append_n(sb, p, (size_t)(e - p));
    return true;
}

/* =========================================================================
 * 3. Embedded SHA-1 & Base64 (for RFC 6455 WebSocket handshake)
 * ========================================================================= */

static uint32_t rol32(uint32_t v, unsigned n) {
    return (v << n) | (v >> (32 - n));
}

static void sha1_digest(const uint8_t *msg, size_t len, uint8_t out[20]) {
    uint32_t h0 = 0x67452301u, h1 = 0xEFCDAB89u, h2 = 0x98BADCFEu;
    uint32_t h3 = 0x10325476u, h4 = 0xC3D2E1F0u;

    size_t total = ((len + 9 + 63) / 64) * 64;
    uint8_t buf[256];
    if (total > sizeof(buf)) return;
    memset(buf, 0, total);
    memcpy(buf, msg, len);
    buf[len] = 0x80;
    uint64_t bitlen = (uint64_t)len * 8ULL;
    for (int i = 0; i < 8; i++)
        buf[total - 1 - i] = (uint8_t)((bitlen >> (i * 8)) & 0xFF);

    for (size_t off = 0; off < total; off += 64) {
        uint32_t w[80];
        for (int i = 0; i < 16; i++) {
            const uint8_t *b = buf + off + i * 4;
            w[i] = ((uint32_t)b[0] << 24) | ((uint32_t)b[1] << 16) |
                   ((uint32_t)b[2] << 8)  | (uint32_t)b[3];
        }
        for (int i = 16; i < 80; i++)
            w[i] = rol32(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);

        uint32_t a = h0, b = h1, c = h2, d = h3, e = h4;
        for (int i = 0; i < 80; i++) {
            uint32_t f, k;
            if (i < 20)      { f = (b & c) | ((~b) & d);           k = 0x5A827999u; }
            else if (i < 40) { f = b ^ c ^ d;                      k = 0x6ED9EBA1u; }
            else if (i < 60) { f = (b & c) | (b & d) | (c & d);    k = 0x8F1BBCDCu; }
            else             { f = b ^ c ^ d;                      k = 0xCA62C1D6u; }
            uint32_t t = rol32(a, 5) + f + e + k + w[i];
            e = d; d = c; c = rol32(b, 30); b = a; a = t;
        }
        h0 += a; h1 += b; h2 += c; h3 += d; h4 += e;
    }
    uint32_t hs[5] = {h0, h1, h2, h3, h4};
    for (int i = 0; i < 5; i++) {
        out[i * 4 + 0] = (uint8_t)(hs[i] >> 24);
        out[i * 4 + 1] = (uint8_t)(hs[i] >> 16);
        out[i * 4 + 2] = (uint8_t)(hs[i] >> 8);
        out[i * 4 + 3] = (uint8_t)(hs[i]);
    }
}

static void base64_encode(const uint8_t *in, size_t len, char *out) {
    static const char tbl[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    size_t j = 0;
    for (size_t i = 0; i < len; i += 3) {
        uint32_t v = (uint32_t)in[i] << 16;
        if (i + 1 < len) v |= (uint32_t)in[i + 1] << 8;
        if (i + 2 < len) v |= (uint32_t)in[i + 2];
        out[j++] = tbl[(v >> 18) & 63];
        out[j++] = tbl[(v >> 12) & 63];
        out[j++] = (i + 1 < len) ? tbl[(v >> 6) & 63] : '=';
        out[j++] = (i + 2 < len) ? tbl[v & 63] : '=';
    }
    out[j] = '\0';
}

/* =========================================================================
 * 4. Forward declarations for Event Bus & MQTT Client
 * ========================================================================= */

static void ws_broadcast_event(const char *event_type, const char *data_json,
                               const char *origin, const char *ts,
                               const char *ctx_id, const char *ctx_parent,
                               const char *ctx_user);
static void mqtt_publish_msg(const char *topic, const char *payload, size_t plen,
                             uint8_t qos, bool retain);
static void mqtt_subscribe_topic(const char *topic);
static void mqtt_unsubscribe_topic(const char *topic);
static void vm_on_state_changed(const char *eid, const char *old_state,
                                const char *new_state, const char *ctx_id);
static void vm_on_event(const char *event_type, const char *ctx_id);

/* =========================================================================
 * 5. State Machine & Entity Management (inside static g_vm)
 * ========================================================================= */

static bool valid_entity_id(const char *eid) {
    const char *dot = strchr(eid, '.');
    if (!dot || dot == eid || dot[1] == '\0') return false;
    if (strchr(dot + 1, '.') != NULL) return false;
    /* Domain: [a-z0-9_], no leading/trailing _ */
    if (eid[0] == '_' || dot[-1] == '_') return false;
    for (const char *p = eid; p < dot; p++) {
        if (!((*p >= 'a' && *p <= 'z') || (*p >= '0' && *p <= '9') || *p == '_'))
            return false;
    }
    /* Object ID: [a-z0-9_], no leading/trailing _ */
    const char *obj = dot + 1;
    size_t olen = strlen(obj);
    if (obj[0] == '_' || obj[olen - 1] == '_') return false;
    for (size_t i = 0; i < olen; i++) {
        char c = obj[i];
        if (!((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '_'))
            return false;
    }
    return true;
}

static size_t utf8_char_count(const char *s) {
    size_t count = 0;
    for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
        if ((*p & 0xC0) != 0x80) count++;
    }
    return count;
}

static void slugify(const char *in, char *out, size_t cap) {
    size_t j = 0;
    bool prev_us = true;
    for (const unsigned char *p = (const unsigned char *)in; *p && j + 1 < cap; p++) {
        unsigned char c = *p;
        if (c >= 'A' && c <= 'Z') c = (unsigned char)(c - 'A' + 'a');
        if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')) {
            out[j++] = (char)c;
            prev_us = false;
        } else if (!prev_us) {
            out[j++] = '_';
            prev_us = true;
        }
    }
    while (j > 0 && out[j - 1] == '_') j--;
    out[j] = '\0';
}

static Entity *find_entity(const char *eid) {
    for (size_t i = 0; i < VM_MAX_ENTITIES; i++) {
        if (g_vm.entities[i].used && strcmp(g_vm.entities[i].entity_id, eid) == 0)
            return &g_vm.entities[i];
    }
    return NULL;
}

static Entity *alloc_entity(const char *eid) {
    for (size_t i = 0; i < VM_MAX_ENTITIES; i++) {
        if (!g_vm.entities[i].used) {
            memset(&g_vm.entities[i], 0, sizeof(Entity));
            g_vm.entities[i].used = true;
            snprintf(g_vm.entities[i].entity_id, EID_MAX, "%s", eid);
            strcpy(g_vm.entities[i].attrs_json, "{}");
            return &g_vm.entities[i];
        }
    }
    return NULL;
}

static void serialize_entity(const Entity *e, StrBuf *sb) {
    sb_append(sb, "{\"entity_id\":");
    sb_json_str(sb, e->entity_id);
    sb_append(sb, ",\"state\":");
    sb_json_str(sb, e->state);
    sb_append(sb, ",\"attributes\":");
    sb_append(sb, e->attrs_json[0] ? e->attrs_json : "{}");
    sb_append(sb, ",\"last_changed\":");
    sb_json_str(sb, e->last_changed);
    sb_append(sb, ",\"last_reported\":");
    sb_json_str(sb, e->last_reported);
    sb_append(sb, ",\"last_updated\":");
    sb_json_str(sb, e->last_updated);
    sb_append(sb, ",\"context\":{\"id\":");
    sb_json_str(sb, e->ctx_id);
    sb_append(sb, ",\"parent_id\":");
    sb_json_opt_str(sb, e->ctx_parent);
    sb_append(sb, ",\"user_id\":");
    sb_json_opt_str(sb, e->ctx_user);
    sb_append(sb, "}}");
}

/* Returns 1 if created, 0 if updated, -1 on error. Sets *changed_out if state/attrs changed. */
static int set_state_internal(const char *eid, const char *new_state,
                              const char *attrs_json, bool force_update,
                              const char *ctx_id_in, const char *ctx_parent,
                              const char *ctx_user, bool *changed_out,
                              Entity **out_ent) {
    if (changed_out) *changed_out = false;
    Entity *e = find_entity(eid);
    bool created = (e == NULL);

    char canon_attrs[ATTRS_MAX];
    StrBuf asb;
    sb_init_fixed(&asb, canon_attrs, sizeof(canon_attrs));
    if (attrs_json && attrs_json[0]) {
        if (!j_canonicalize_obj(attrs_json, &asb)) {
            strcpy(canon_attrs, "{}");
        }
    } else {
        strcpy(canon_attrs, "{}");
    }

    char ts[TS_STR_MAX];
    format_ts_utc(now_ns(), ts);

    if (created) {
        e = alloc_entity(eid);
        if (!e) return -1;
        snprintf(e->state, STATE_MAX, "%s", new_state);
        snprintf(e->attrs_json, ATTRS_MAX, "%s", canon_attrs);
        strcpy(e->last_changed, ts);
        strcpy(e->last_updated, ts);
        strcpy(e->last_reported, ts);
        if (ctx_id_in && ctx_id_in[0]) snprintf(e->ctx_id, CTX_ID_MAX, "%s", ctx_id_in);
        else gen_ctx_id(e->ctx_id);
        snprintf(e->ctx_parent, CTX_ID_MAX, "%s", ctx_parent ? ctx_parent : "");
        snprintf(e->ctx_user, CTX_ID_MAX, "%s", ctx_user ? ctx_user : "");

        if (changed_out) *changed_out = true;
        if (out_ent) *out_ent = e;

        g_vm.state_changes++;
        StrBuf dsb;
        sb_init_heap(&dsb, 512);
        sb_append(&dsb, "{\"entity_id\":");
        sb_json_str(&dsb, eid);
        sb_append(&dsb, ",\"old_state\":null,\"new_state\":");
        serialize_entity(e, &dsb);
        sb_append_char(&dsb, '}');
        ws_broadcast_event("state_changed", dsb.buf, "LOCAL", ts,
                           e->ctx_id, e->ctx_parent, e->ctx_user);
        sb_free(&dsb);

        vm_on_state_changed(eid, NULL, e->state, e->ctx_id);
        return 1;
    }

    bool state_diff = strcmp(e->state, new_state) != 0;
    bool attrs_diff = strcmp(e->attrs_json, canon_attrs) != 0;
    if (!state_diff && !attrs_diff && !force_update) {
        if (out_ent) *out_ent = e;
        return 0;
    }

    /* Snapshot old entity before mutating */
    Entity old_copy = *e;
    snprintf(e->state, STATE_MAX, "%s", new_state);
    snprintf(e->attrs_json, ATTRS_MAX, "%s", canon_attrs);
    if (state_diff) strcpy(e->last_changed, ts);
    strcpy(e->last_updated, ts);
    strcpy(e->last_reported, ts);
    if (ctx_id_in && ctx_id_in[0]) snprintf(e->ctx_id, CTX_ID_MAX, "%s", ctx_id_in);
    else gen_ctx_id(e->ctx_id);
    snprintf(e->ctx_parent, CTX_ID_MAX, "%s", ctx_parent ? ctx_parent : "");
    snprintf(e->ctx_user, CTX_ID_MAX, "%s", ctx_user ? ctx_user : "");

    if (changed_out) *changed_out = true;
    if (out_ent) *out_ent = e;

    g_vm.state_changes++;
    StrBuf dsb;
    sb_init_heap(&dsb, 1024);
    sb_append(&dsb, "{\"entity_id\":");
    sb_json_str(&dsb, eid);
    sb_append(&dsb, ",\"old_state\":");
    serialize_entity(&old_copy, &dsb);
    sb_append(&dsb, ",\"new_state\":");
    serialize_entity(e, &dsb);
    sb_append_char(&dsb, '}');
    ws_broadcast_event("state_changed", dsb.buf, "LOCAL", ts,
                       e->ctx_id, e->ctx_parent, e->ctx_user);
    sb_free(&dsb);

    vm_on_state_changed(eid, old_copy.state, e->state, e->ctx_id);
    return 0;
}

static bool remove_entity(const char *eid) {
    Entity *e = find_entity(eid);
    if (!e) return false;
    Entity old_copy = *e;
    e->used = false;

    char ts[TS_STR_MAX], cid[CTX_ID_MAX];
    format_ts_utc(now_ns(), ts);
    gen_ctx_id(cid);

    g_vm.state_changes++;
    StrBuf dsb;
    sb_init_heap(&dsb, 512);
    sb_append(&dsb, "{\"entity_id\":");
    sb_json_str(&dsb, eid);
    sb_append(&dsb, ",\"old_state\":");
    serialize_entity(&old_copy, &dsb);
    sb_append(&dsb, ",\"new_state\":null}");
    ws_broadcast_event("state_changed", dsb.buf, "LOCAL", ts, cid, "", "");
    sb_free(&dsb);
    return true;
}

/* =========================================================================
 * 6. MFB1 ROM Image Loader & Token-Threaded Forth VM
 * ========================================================================= */

static uint16_t rd_u16(const uint8_t *p) {
    return (uint16_t)p[0] | ((uint16_t)p[1] << 8);
}

static int16_t rd_i16(const uint8_t *p) {
    return (int16_t)rd_u16(p);
}

static uint32_t rd_u32(const uint8_t *p) {
    return (uint32_t)p[0] | ((uint32_t)p[1] << 8) |
           ((uint32_t)p[2] << 16) | ((uint32_t)p[3] << 24);
}

static int32_t rd_i32(const uint8_t *p) {
    return (int32_t)rd_u32(p);
}

static double rd_f64(const uint8_t *p) {
    double d;
    memcpy(&d, p, 8);
    return d;
}

static const char *vm_str(uint16_t idx) {
    if (idx == NO_STR || idx >= g_vm.n_strings) return "";
    return g_vm.strings[idx];
}

static const char *mode_name(uint8_t m) {
    switch (m) {
        case MODE_RESTART:  return "restart";
        case MODE_QUEUED:   return "queued";
        case MODE_PARALLEL: return "parallel";
        default:            return "single";
    }
}

static void sync_auto_entity(uint16_t idx, const char *ctx_id,
                             const char *ctx_parent, const char *ctx_user) {
    ForthAuto *a = &g_vm.autos[idx];
    const char *eid = vm_str(a->entity_id_str);
    const char *alias = vm_str(a->alias_str);
    const char *aid = vm_str(a->id_str);

    char attrs[ATTRS_MAX];
    StrBuf sb;
    sb_init_fixed(&sb, attrs, sizeof(attrs));
    sb_append(&sb, "{\"current\":");
    sb_printf(&sb, "%u", (unsigned)a->current_runs);
    sb_append(&sb, ",\"friendly_name\":");
    sb_json_str(&sb, alias);
    if (aid[0]) {
        sb_append(&sb, ",\"id\":");
        sb_json_str(&sb, aid);
    }
    sb_append(&sb, ",\"last_triggered\":");
    sb_json_opt_str(&sb, a->last_triggered);
    sb_append(&sb, ",\"mode\":");
    sb_json_str(&sb, mode_name(a->mode));
    sb_append_char(&sb, '}');

    set_state_internal(eid, a->enabled ? "on" : "off", attrs, false,
                       ctx_id, ctx_parent, ctx_user, NULL, NULL);
}

static bool load_mfb_image(const char *path) {
    if (!path || !path[0]) return true; /* No image configured = 0 automations */
    FILE *fp = fopen(path, "rb");
    if (!fp) {
        fprintf(stderr, "marge-forth: cannot open image %s: %s\n", path, strerror(errno));
        return false;
    }
    size_t n = fread(g_vm.rom, 1, VM_ROM_MAX, fp);
    int extra = fgetc(fp);
    fclose(fp);
    if (extra != EOF) {
        fprintf(stderr, "marge-forth: image %s exceeds VM_ROM_MAX (%u bytes)\n", path, VM_ROM_MAX);
        return false;
    }
    if (n < MFB_HEADER_LEN || memcmp(g_vm.rom, MFB_MAGIC, 4) != 0) {
        fprintf(stderr, "marge-forth: invalid MFB1 image %s (%zu bytes)\n", path, n);
        return false;
    }
    g_vm.rom_total_bytes = (uint32_t)n;
    g_vm.n_strings       = rd_u16(g_vm.rom + 4);
    g_vm.n_autos         = rd_u16(g_vm.rom + 6);
    g_vm.n_triggers      = rd_u16(g_vm.rom + 8);
    g_vm.code_len        = rd_u16(g_vm.rom + 10);
    g_vm.str_pool_bytes  = rd_u32(g_vm.rom + 12);
    uint32_t hdr_flags   = rd_u32(g_vm.rom + 16);
    size_t trig_len      = (hdr_flags & MFB_FLAG_TRIG_ID) ? MFB_TRIG_LEN_EXT : MFB_TRIG_LEN;

    if (g_vm.n_strings > VM_MAX_STRINGS || g_vm.n_autos > VM_MAX_AUTOS ||
        g_vm.n_triggers > VM_MAX_TRIGGERS) {
        fprintf(stderr, "marge-forth: image exceeds static VM arena limits\n");
        return false;
    }

    size_t off = MFB_HEADER_LEN;
    for (uint16_t i = 0; i < g_vm.n_strings; i++) {
        if (off + 2 > n) return false;
        uint16_t slen = rd_u16(g_vm.rom + off);
        off += 2;
        if (off + slen + 1 > n) return false;
        if (g_vm.rom[off + slen] != 0) {
            fprintf(stderr, "marge-forth: string #%u missing NUL terminator\n", (unsigned)i);
            return false;
        }
        g_vm.strings[i] = (const char *)(g_vm.rom + off);
        g_vm.string_lens[i] = slen;
        off += (size_t)slen + 1;
    }
    if (off != MFB_HEADER_LEN + g_vm.str_pool_bytes) {
        fprintf(stderr, "marge-forth: string pool size mismatch\n");
        return false;
    }
    for (uint16_t i = 0; i < g_vm.n_autos; i++) {
        if (off + MFB_AUTO_LEN > n) return false;
        ForthAuto *a = &g_vm.autos[i];
        memset(a, 0, sizeof(*a));
        a->id_str        = rd_u16(g_vm.rom + off + 0);
        a->alias_str     = rd_u16(g_vm.rom + off + 2);
        a->entity_id_str = rd_u16(g_vm.rom + off + 4);
        a->mode          = g_vm.rom[off + 6];
        a->initial_state = g_vm.rom[off + 7];
        a->max_runs      = rd_u16(g_vm.rom + off + 8);
        a->cond_pc       = rd_u16(g_vm.rom + off + 10);
        a->act_pc        = rd_u16(g_vm.rom + off + 12);
        a->enabled       = (a->initial_state != 0);
        if (a->cond_pc != NO_PC && a->cond_pc >= g_vm.code_len) return false;
        if (g_vm.code_len > 0 && a->act_pc >= g_vm.code_len) return false;
        off += MFB_AUTO_LEN;
    }
    for (uint16_t i = 0; i < g_vm.n_triggers; i++) {
        if (off + trig_len > n) return false;
        ForthTrigger *t = &g_vm.triggers[i];
        t->auto_idx    = rd_u16(g_vm.rom + off + 0);
        t->kind        = g_vm.rom[off + 2];
        t->flags       = g_vm.rom[off + 3];
        t->target_str  = rd_u16(g_vm.rom + off + 4);
        t->from_str    = rd_u16(g_vm.rom + off + 6);
        t->to_str      = rd_u16(g_vm.rom + off + 8);
        t->hold_ms     = rd_u32(g_vm.rom + off + 10);
        t->above       = rd_f64(g_vm.rom + off + 14);
        t->below       = rd_f64(g_vm.rom + off + 22);
        t->trig_id_str = (hdr_flags & MFB_FLAG_TRIG_ID) ? rd_u16(g_vm.rom + off + 30) : NO_STR;
        if (t->auto_idx >= g_vm.n_autos) return false;
        off += trig_len;
    }
    if (off + g_vm.code_len > n) return false;
    g_vm.code = g_vm.rom + off;

    /* Register automation entities (without WS clients connected yet) */
    for (uint16_t i = 0; i < g_vm.n_autos; i++) {
        sync_auto_entity(i, NULL, "", "");
    }
    return true;
}

static void load_listing_file(const char *path) {
    if (!path || !path[0]) return;
    FILE *fp = fopen(path, "rb");
    if (!fp) return;
    g_listing_len = fread(g_listing_buf, 1, sizeof(g_listing_buf) - 1, fp);
    g_listing_buf[g_listing_len] = '\0';
    fclose(fp);
}

/* Forward declaration for service calls executed from Forth VM or REST/WS */
static int call_service(const char *domain, const char *service,
                        const char *body_json, const char *svc_ctx_in,
                        const char *parent_ctx, const char *user_ctx,
                        StrBuf *changed_arr_out, char *err_out, size_t err_cap);

static void vm_push(ForthTask *t, int32_t v) {
    if (t->sp < (int32_t)VM_DSTACK_SIZE) {
        t->dstack[t->sp++] = v;
        if ((uint32_t)t->sp > g_vm.stack_high_water)
            g_vm.stack_high_water = (uint32_t)t->sp;
    }
}

static int32_t vm_pop(ForthTask *t) {
    return t->sp > 0 ? t->dstack[--t->sp] : 0;
}

static bool parse_strict_double(const char *s, double *out) {
    if (!s || !s[0]) return false;
    char *end = NULL;
    double v = strtod(s, &end);
    if (end == s || *end != '\0' || isnan(v) || isinf(v)) return false;
    *out = v;
    return true;
}

static bool parse_milli_i32(const char *s, int32_t *out) {
    double v = 0.0;
    if (!parse_strict_double(s, &v)) return false;
    double scaled = v * 1000.0;
    if (scaled >= 2147483000.0) { *out = 2147483000; return true; }
    if (scaled <= -2147483000.0) { *out = -2147483000; return true; }
    *out = (int32_t)(scaled >= 0.0 ? (scaled + 0.5) : (scaled - 0.5));
    return true;
}

static void format_milli_i32_ex(int32_t milli, char *out, size_t cap, bool force_dot_zero) {
    if (cap == 0) return;
    int64_t mag = milli < 0 ? -(int64_t)milli : (int64_t)milli;
    uint32_t whole = (uint32_t)(mag / 1000);
    uint32_t frac = (uint32_t)(mag % 1000);
    if (frac == 0) {
        snprintf(out, cap, "%s%u%s", milli < 0 ? "-" : "", whole, force_dot_zero ? ".0" : "");
    } else {
        char f[4];
        snprintf(f, sizeof(f), "%03u", frac);
        size_t flen = 3;
        while (flen > 1 && f[flen - 1] == '0') flen--;
        f[flen] = '\0';
        snprintf(out, cap, "%s%u.%s", milli < 0 ? "-" : "", whole, f);
    }
}

static void format_milli_i32(int32_t milli, char *out, size_t cap) {
    format_milli_i32_ex(milli, out, cap, false);
}

static int vm_exec_math_op(ForthTask *t, uint8_t op) {
    switch (op) {
        case OP_ADD: {
            uint32_t b = (uint32_t)vm_pop(t), a = (uint32_t)vm_pop(t);
            vm_push(t, (int32_t)(a + b));
            return 1;
        }
        case OP_SUB: {
            uint32_t b = (uint32_t)vm_pop(t), a = (uint32_t)vm_pop(t);
            vm_push(t, (int32_t)(a - b));
            return 1;
        }
        case OP_MUL_FP: {
            int64_t b = (int64_t)vm_pop(t), a = (int64_t)vm_pop(t);
            int64_t prod = a * b;
            int64_t res = (prod >= 0) ? ((prod + 500) / 1000) : ((prod - 500) / 1000);
            vm_push(t, (int32_t)res);
            return 1;
        }
        case OP_DIV_FP: {
            int64_t b = (int64_t)vm_pop(t), a = (int64_t)vm_pop(t);
            if (b == 0) return -1;
            vm_push(t, (int32_t)((a * 1000) / b));
            return 1;
        }
        case OP_MOD_FP: {
            int64_t b = (int64_t)vm_pop(t), a = (int64_t)vm_pop(t);
            if (b == 0) return -1;
            vm_push(t, (int32_t)(a % b));
            return 1;
        }
        case OP_MIN: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a < b ? a : b);
            return 1;
        }
        case OP_MAX: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a > b ? a : b);
            return 1;
        }
        case OP_CMP_GT: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a > b ? 1 : 0);
            return 1;
        }
        case OP_CMP_LT: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a < b ? 1 : 0);
            return 1;
        }
        case OP_CMP_GE: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a >= b ? 1 : 0);
            return 1;
        }
        case OP_CMP_LE: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a <= b ? 1 : 0);
            return 1;
        }
        case OP_CMP_EQ: {
            int32_t b = vm_pop(t), a = vm_pop(t);
            vm_push(t, a == b ? 1 : 0);
            return 1;
        }
        case OP_GET_NUM_DEF: {
            if (t->pc + 6 > g_vm.code_len) return -1;
            uint16_t es = rd_u16(g_vm.code + t->pc);
            int32_t def_m = rd_i32(g_vm.code + t->pc + 2);
            t->pc += 6;
            Entity *e = find_entity(vm_str(es));
            int32_t val = def_m;
            if (e) (void)parse_milli_i32(e->state, &val);
            vm_push(t, val);
            return 1;
        }
        case OP_LOAD_VAR: {
            if (t->pc + 1 > g_vm.code_len) return -1;
            uint8_t slot = g_vm.code[t->pc++];
            if (slot >= VM_MAX_LOCALS) return -1;
            vm_push(t, t->locals[slot]);
            return 1;
        }
        case OP_STORE_VAR: {
            if (t->pc + 1 > g_vm.code_len) return -1;
            uint8_t slot = g_vm.code[t->pc++];
            if (slot >= VM_MAX_LOCALS) return -1;
            t->locals[slot] = vm_pop(t);
            return 1;
        }
        case OP_TRIG_ID_EQ: {
            if (t->pc + 2 > g_vm.code_len) return -1;
            uint16_t exp_s = rd_u16(g_vm.code + t->pc);
            t->pc += 2;
            bool eq = false;
            if (t->trig_id_str != NO_STR && exp_s != NO_STR) {
                eq = (t->trig_id_str == exp_s) ||
                     (strcmp(vm_str(t->trig_id_str), vm_str(exp_s)) == 0);
            }
            vm_push(t, eq ? 1 : 0);
            return 1;
        }
        default:
            return 0;
    }
}

/* Evaluate a Forth condition word at cond_pc synchronously. Returns true if TOS != 0. */
static bool vm_eval_cond(uint16_t pc, uint16_t trig_id_str) {
    if (pc == NO_PC || pc >= g_vm.code_len) return true;
    ForthTask tmp;
    memset(&tmp, 0, sizeof(tmp));
    tmp.pc = pc;
    tmp.trig_id_str = trig_id_str;

    int guard = 4096;
    while (guard-- > 0 && tmp.pc < g_vm.code_len) {
        uint8_t op = g_vm.code[tmp.pc++];
        g_vm.ops_executed++;
        switch (op) {
            case OP_EXIT:
                return vm_pop(&tmp) != 0;
            case OP_CALL_SUB: {
                if (tmp.pc + 2 > g_vm.code_len || tmp.rsp >= VM_RSTACK_SIZE) return false;
                uint16_t target = rd_u16(g_vm.code + tmp.pc);
                tmp.pc += 2;
                if (target >= g_vm.code_len) return false;
                tmp.rstack[tmp.rsp++] = tmp.pc;
                tmp.pc = target;
                break;
            }
            case OP_RET:
                if (tmp.rsp > 0) {
                    tmp.pc = tmp.rstack[--tmp.rsp];
                    break;
                }
                return vm_pop(&tmp) != 0;
            case OP_LIT_I32: {
                if (tmp.pc + 4 > g_vm.code_len) return false;
                int32_t v = rd_i32(g_vm.code + tmp.pc);
                tmp.pc += 4;
                vm_push(&tmp, v);
                break;
            }
            case OP_DUP: {
                int32_t v = tmp.sp > 0 ? tmp.dstack[tmp.sp - 1] : 0;
                vm_push(&tmp, v);
                break;
            }
            case OP_DROP:
                (void)vm_pop(&tmp);
                break;
            case OP_AND: {
                int32_t b = vm_pop(&tmp), a = vm_pop(&tmp);
                vm_push(&tmp, (a && b) ? 1 : 0);
                break;
            }
            case OP_OR: {
                int32_t b = vm_pop(&tmp), a = vm_pop(&tmp);
                vm_push(&tmp, (a || b) ? 1 : 0);
                break;
            }
            case OP_NOT: {
                int32_t a = vm_pop(&tmp);
                vm_push(&tmp, a ? 0 : 1);
                break;
            }
            case OP_BRANCH: {
                if (tmp.pc + 2 > g_vm.code_len) return false;
                int16_t rel = rd_i16(g_vm.code + tmp.pc);
                tmp.pc = (uint16_t)((int32_t)tmp.pc + 2 + rel);
                break;
            }
            case OP_0BRANCH: {
                if (tmp.pc + 2 > g_vm.code_len) return false;
                int16_t rel = rd_i16(g_vm.code + tmp.pc);
                tmp.pc += 2;
                if (vm_pop(&tmp) == 0) tmp.pc = (uint16_t)((int32_t)tmp.pc + rel);
                break;
            }
            case OP_STATE_EQ: {
                if (tmp.pc + 4 > g_vm.code_len) return false;
                uint16_t es = rd_u16(g_vm.code + tmp.pc);
                uint16_t ss = rd_u16(g_vm.code + tmp.pc + 2);
                tmp.pc += 4;
                Entity *e = find_entity(vm_str(es));
                vm_push(&tmp, (e && strcmp(e->state, vm_str(ss)) == 0) ? 1 : 0);
                break;
            }
            case OP_STATE_NUM_CMP: {
                if (tmp.pc + 19 > g_vm.code_len) return false;
                uint16_t es = rd_u16(g_vm.code + tmp.pc);
                uint8_t mask = g_vm.code[tmp.pc + 2];
                double above = rd_f64(g_vm.code + tmp.pc + 3);
                double below = rd_f64(g_vm.code + tmp.pc + 11);
                tmp.pc += 19;
                Entity *e = find_entity(vm_str(es));
                double val = 0.0;
                bool ok = e && parse_strict_double(e->state, &val);
                if (ok && (mask & 1u) && !(val > above)) ok = false;
                if (ok && (mask & 2u) && !(val < below)) ok = false;
                vm_push(&tmp, ok ? 1 : 0);
                break;
            }
            default: {
                int mr = vm_exec_math_op(&tmp, op);
                if (mr <= 0) return false;
                break;
            }
        }
    }
    return false;
}

static void vm_start_auto_run(uint16_t aidx, uint16_t trig_id_str,
                              const char *parent_ctx,
                              const char *user_ctx, const char *source);

static void vm_finish_task(ForthTask *t) {
    uint16_t aidx = t->auto_idx;
    bool had_delay = t->had_delay;
    char run_ctx[CTX_ID_MAX], run_parent[CTX_ID_MAX], run_user[CTX_ID_MAX];
    strcpy(run_ctx, t->run_ctx_id);
    strcpy(run_parent, t->run_parent_id);
    strcpy(run_user, t->run_user_id);
    t->active = false;
    t->sleeping = false;
    t->waiting = false;
    if (aidx < g_vm.n_autos) {
        ForthAuto *a = &g_vm.autos[aidx];
        if (a->current_runs > 0) a->current_runs--;
        if (had_delay) {
            sync_auto_entity(aidx, NULL, "", "");
        } else {
            sync_auto_entity(aidx, run_ctx, run_parent, run_user);
        }
        if (a->mode == MODE_QUEUED && a->queued_runs > 0 && a->current_runs == 0) {
            char next_parent[CTX_ID_MAX];
            uint16_t next_tid = a->queued_trig_id[0];
            snprintf(next_parent, sizeof(next_parent), "%s", a->queued_parent[0]);
            for (uint16_t q = 1; q < a->queued_runs; q++) {
                memcpy(a->queued_parent[q - 1], a->queued_parent[q], CTX_ID_MAX);
                a->queued_trig_id[q - 1] = a->queued_trig_id[q];
            }
            a->queued_runs--;
            vm_start_auto_run(aidx, next_tid, next_parent, "", "queued");
        }
    }
}

static void vm_call_service_with_arg(ForthTask *t, const char *dom, const char *svc,
                                     const char *eid, const char *arg) {
    char body[512];
    StrBuf bsb;
    sb_init_fixed(&bsb, body, sizeof(body));
    sb_append_char(&bsb, '{');
    bool need_comma = false;
    if (eid && eid[0]) {
        sb_append(&bsb, "\"entity_id\":");
        sb_json_str(&bsb, eid);
        need_comma = true;
    }
    if (arg) {
        const char *key = (strcmp(dom, "input_select") == 0) ? "option" : "value";
        if (need_comma) sb_append_char(&bsb, ',');
        sb_json_str(&bsb, key);
        sb_append_char(&bsb, ':');
        sb_json_str(&bsb, arg);
    }
    sb_append_char(&bsb, '}');
    call_service(dom, svc, body, t->run_ctx_id,
                 t->run_parent_id, t->run_user_id, NULL, NULL, 0);
}

static void vm_run_task(ForthTask *t) {
    int guard = 8192;
    while (t->active && !t->sleeping && !t->waiting && guard-- > 0 && t->pc < g_vm.code_len) {
        uint8_t op = g_vm.code[t->pc++];
        g_vm.ops_executed++;
        switch (op) {
            case OP_EXIT:
                vm_finish_task(t);
                return;
            case OP_CALL_SUB: {
                if (t->pc + 2 > g_vm.code_len || t->rsp >= VM_RSTACK_SIZE) {
                    vm_finish_task(t);
                    return;
                }
                uint16_t target = rd_u16(g_vm.code + t->pc);
                t->pc += 2;
                if (target >= g_vm.code_len) {
                    vm_finish_task(t);
                    return;
                }
                t->rstack[t->rsp++] = t->pc;
                t->pc = target;
                break;
            }
            case OP_RET:
                if (t->rsp > 0) {
                    t->pc = t->rstack[--t->rsp];
                    break;
                }
                vm_finish_task(t);
                return;
            case OP_LIT_I32: {
                if (t->pc + 4 > g_vm.code_len) { vm_finish_task(t); return; }
                vm_push(t, rd_i32(g_vm.code + t->pc));
                t->pc += 4;
                break;
            }
            case OP_DUP:
                vm_push(t, t->sp > 0 ? t->dstack[t->sp - 1] : 0);
                break;
            case OP_DROP:
                (void)vm_pop(t);
                break;
            case OP_AND: {
                int32_t b = vm_pop(t), a = vm_pop(t);
                vm_push(t, (a && b) ? 1 : 0);
                break;
            }
            case OP_OR: {
                int32_t b = vm_pop(t), a = vm_pop(t);
                vm_push(t, (a || b) ? 1 : 0);
                break;
            }
            case OP_NOT:
                vm_push(t, vm_pop(t) ? 0 : 1);
                break;
            case OP_BRANCH: {
                if (t->pc + 2 > g_vm.code_len) { vm_finish_task(t); return; }
                int16_t rel = rd_i16(g_vm.code + t->pc);
                t->pc += 2;
                int32_t next = (int32_t)t->pc + (int32_t)rel;
                if (next < 0 || next > (int32_t)g_vm.code_len) { vm_finish_task(t); return; }
                t->pc = (uint16_t)next;
                break;
            }
            case OP_0BRANCH: {
                if (t->pc + 2 > g_vm.code_len) { vm_finish_task(t); return; }
                int16_t rel = rd_i16(g_vm.code + t->pc);
                t->pc += 2;
                if (vm_pop(t) == 0) {
                    int32_t next = (int32_t)t->pc + (int32_t)rel;
                    if (next < 0 || next > (int32_t)g_vm.code_len) { vm_finish_task(t); return; }
                    t->pc = (uint16_t)next;
                }
                break;
            }
            case OP_STATE_EQ: {
                if (t->pc + 4 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t es = rd_u16(g_vm.code + t->pc);
                uint16_t ss = rd_u16(g_vm.code + t->pc + 2);
                t->pc += 4;
                Entity *e = find_entity(vm_str(es));
                vm_push(t, (e && strcmp(e->state, vm_str(ss)) == 0) ? 1 : 0);
                break;
            }
            case OP_STATE_NUM_CMP: {
                if (t->pc + 19 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t es = rd_u16(g_vm.code + t->pc);
                uint8_t mask = g_vm.code[t->pc + 2];
                double above = rd_f64(g_vm.code + t->pc + 3);
                double below = rd_f64(g_vm.code + t->pc + 11);
                t->pc += 19;
                Entity *e = find_entity(vm_str(es));
                double val = 0.0;
                bool ok = e && parse_strict_double(e->state, &val);
                if (ok && (mask & 1u) && !(val > above)) ok = false;
                if (ok && (mask & 2u) && !(val < below)) ok = false;
                vm_push(t, ok ? 1 : 0);
                break;
            }
            case OP_SVC_CALL:
            case OP_SVC_CALL_ONE: {
                if (t->pc + 6 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t ds = rd_u16(g_vm.code + t->pc);
                uint16_t ss = rd_u16(g_vm.code + t->pc + 2);
                uint16_t es = rd_u16(g_vm.code + t->pc + 4);
                t->pc += 6;
                char body[256];
                if (es != NO_STR) {
                    StrBuf bsb;
                    sb_init_fixed(&bsb, body, sizeof(body));
                    if (op == OP_SVC_CALL) {
                        sb_append(&bsb, "{\"entity_id\":[");
                        sb_json_str(&bsb, vm_str(es));
                        sb_append(&bsb, "]}");
                    } else {
                        sb_append(&bsb, "{\"entity_id\":");
                        sb_json_str(&bsb, vm_str(es));
                        sb_append_char(&bsb, '}');
                    }
                } else {
                    strcpy(body, "{}");
                }
                call_service(vm_str(ds), vm_str(ss), body, t->run_ctx_id,
                             t->run_parent_id, t->run_user_id, NULL, NULL, 0);
                break;
            }
            case OP_SVC_CALL_ARG: {
                if (t->pc + 8 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t ds = rd_u16(g_vm.code + t->pc);
                uint16_t ss = rd_u16(g_vm.code + t->pc + 2);
                uint16_t es = rd_u16(g_vm.code + t->pc + 4);
                uint16_t as = rd_u16(g_vm.code + t->pc + 6);
                t->pc += 8;
                vm_call_service_with_arg(t, vm_str(ds), vm_str(ss),
                                         es == NO_STR ? "" : vm_str(es), vm_str(as));
                break;
            }
            case OP_SVC_CALL_NUM: {
                if (t->pc + 6 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t ds = rd_u16(g_vm.code + t->pc);
                uint16_t ss = rd_u16(g_vm.code + t->pc + 2);
                uint16_t es = rd_u16(g_vm.code + t->pc + 4);
                t->pc += 6;
                int32_t val = vm_pop(t);
                char nbuf[64];
                format_milli_i32(val, nbuf, sizeof(nbuf));
                vm_call_service_with_arg(t, vm_str(ds), vm_str(ss),
                                         es == NO_STR ? "" : vm_str(es), nbuf);
                break;
            }
            case OP_WAIT_STATE: {
                if (t->pc + 9 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t es  = rd_u16(g_vm.code + t->pc);
                uint16_t ts  = rd_u16(g_vm.code + t->pc + 2);
                uint32_t tmo = rd_u32(g_vm.code + t->pc + 4);
                bool cont    = g_vm.code[t->pc + 8] != 0;
                t->pc += 9;
                t->waiting = true;
                t->had_delay = true;
                t->wait_eid_str = es;
                t->wait_to_str = ts;
                t->wait_continue = cont;
                t->wake_ns = (tmo > 0) ? (now_ns() + (uint64_t)tmo * 1000000ULL) : 0;
                return;
            }
            case OP_MQTT_PUB: {
                if (t->pc + 6 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t ts_idx = rd_u16(g_vm.code + t->pc);
                uint16_t ps_idx = rd_u16(g_vm.code + t->pc + 2);
                uint8_t qos = g_vm.code[t->pc + 4];
                bool retain = g_vm.code[t->pc + 5] != 0;
                t->pc += 6;
                const char *topic = vm_str(ts_idx);
                const char *payload = vm_str(ps_idx);
                mqtt_publish_msg(topic, payload, strlen(payload), qos, retain);
                break;
            }
            case OP_DELAY_MS: {
                if (t->pc + 4 > g_vm.code_len) { vm_finish_task(t); return; }
                uint32_t ms = rd_u32(g_vm.code + t->pc);
                t->pc += 4;
                if (ms > 0) {
                    t->sleeping = true;
                    t->had_delay = true;
                    t->wake_ns = now_ns() + (uint64_t)ms * 1000000ULL;
                    return;
                }
                break;
            }
            case OP_ASSERT_COND:
                if (vm_pop(t) == 0) {
                    vm_finish_task(t);
                    return;
                }
                break;
            case OP_DEC_JNZ: {
                if (t->pc + 2 > g_vm.code_len) { vm_finish_task(t); return; }
                int16_t rel = rd_i16(g_vm.code + t->pc);
                t->pc += 2;
                uint32_t u = (uint32_t)vm_pop(t);
                u -= 1u;
                int32_t n = (int32_t)u;
                vm_push(t, n);
                if (n > 0) {
                    int32_t next = (int32_t)t->pc + (int32_t)rel;
                    if (next < 0 || next > (int32_t)g_vm.code_len) { vm_finish_task(t); return; }
                    t->pc = (uint16_t)next;
                }
                break;
            }
            case OP_SET_NUM: {
                if (t->pc + 2 > g_vm.code_len) { vm_finish_task(t); return; }
                uint16_t es = rd_u16(g_vm.code + t->pc);
                t->pc += 2;
                int32_t val = vm_pop(t);
                const char *eid = vm_str(es);
                if (eid && eid[0]) {
                    char buf[64];
                    format_milli_i32(val, buf, sizeof(buf));
                    set_state_internal(eid, buf, NULL, false, t->run_ctx_id,
                                       t->run_parent_id, t->run_user_id, NULL, NULL);
                }
                break;
            }
            default: {
                int mr = vm_exec_math_op(t, op);
                if (mr <= 0) {
                    vm_finish_task(t);
                    return;
                }
                break;
            }
        }
    }
    if (t->active && !t->sleeping && !t->waiting) vm_finish_task(t);
}

typedef struct {
    bool     active;
    uint16_t trig_idx;
    uint64_t fire_ns;
    char     ctx_id[CTX_ID_MAX];
    char     eid[EID_MAX];
} ForthHold;

static ForthHold g_vm_holds[VM_MAX_TRIGGERS];

static void vm_cancel_hold(uint16_t trig_idx) {
    for (size_t i = 0; i < VM_MAX_TRIGGERS; i++) {
        if (g_vm_holds[i].active && g_vm_holds[i].trig_idx == trig_idx) {
            g_vm_holds[i].active = false;
        }
    }
}

static void vm_schedule_hold(uint16_t trig_idx, uint64_t fire_ns,
                             const char *ctx_id, const char *eid) {
    vm_cancel_hold(trig_idx);
    for (size_t i = 0; i < VM_MAX_TRIGGERS; i++) {
        if (!g_vm_holds[i].active) {
            g_vm_holds[i].active = true;
            g_vm_holds[i].trig_idx = trig_idx;
            g_vm_holds[i].fire_ns = fire_ns;
            snprintf(g_vm_holds[i].ctx_id, CTX_ID_MAX, "%s", ctx_id ? ctx_id : "");
            snprintf(g_vm_holds[i].eid, EID_MAX, "%s", eid ? eid : "");
            return;
        }
    }
}

static void vm_cancel_auto_tasks(uint16_t aidx) {
    for (size_t i = 0; i < VM_MAX_TASKS; i++) {
        if (g_vm.tasks[i].active && g_vm.tasks[i].auto_idx == aidx) {
            g_vm.tasks[i].active = false;
            g_vm.tasks[i].sleeping = false;
            g_vm.tasks[i].waiting = false;
        }
    }
    g_vm.autos[aidx].current_runs = 0;
    g_vm.autos[aidx].queued_runs = 0;
}

static void vm_start_auto_run(uint16_t aidx, uint16_t trig_id_str,
                              const char *parent_ctx,
                              const char *user_ctx, const char *source) {
    if (aidx >= g_vm.n_autos) return;
    ForthAuto *a = &g_vm.autos[aidx];

    if (a->mode == MODE_SINGLE && a->current_runs >= 1) return;
    if (a->mode == MODE_RESTART && a->current_runs >= 1) {
        vm_cancel_auto_tasks(aidx);
    }
    if (a->mode == MODE_QUEUED && a->current_runs >= 1) {
        if (a->queued_runs < a->max_runs && a->queued_runs < VM_MAX_QUEUED) {
            a->queued_trig_id[a->queued_runs] = trig_id_str;
            snprintf(a->queued_parent[a->queued_runs++], CTX_ID_MAX, "%s",
                     parent_ctx ? parent_ctx : "");
        }
        return;
    }
    if (a->mode == MODE_PARALLEL && a->current_runs >= a->max_runs) return;

    ForthTask *slot = NULL;
    for (size_t i = 0; i < VM_MAX_TASKS; i++) {
        if (!g_vm.tasks[i].active) { slot = &g_vm.tasks[i]; break; }
    }
    if (!slot) return;

    memset(slot, 0, sizeof(*slot));
    slot->active = true;
    slot->auto_idx = aidx;
    slot->pc = a->act_pc;
    slot->trig_id_str = trig_id_str;
    gen_ctx_id(slot->run_ctx_id);
    snprintf(slot->run_parent_id, CTX_ID_MAX, "%s", parent_ctx ? parent_ctx : "");
    snprintf(slot->run_user_id, CTX_ID_MAX, "%s", user_ctx ? user_ctx : "");

    char ts[TS_STR_MAX], run_id[CTX_ID_MAX];
    format_ts_utc(now_ns(), ts);
    gen_ctx_id(run_id);
    strcpy(a->last_triggered, ts);
    a->current_runs++;

    /* Fire automation_triggered event */
    g_vm.events_fired++;
    StrBuf dsb;
    sb_init_heap(&dsb, 320);
    sb_append(&dsb, "{\"entity_id\":");
    sb_json_str(&dsb, vm_str(a->entity_id_str));
    if (vm_str(a->id_str)[0]) {
        sb_append(&dsb, ",\"item_id\":");
        sb_json_str(&dsb, vm_str(a->id_str));
    }
    sb_append(&dsb, ",\"name\":");
    sb_json_str(&dsb, vm_str(a->alias_str));
    sb_append(&dsb, ",\"run_id\":");
    sb_json_str(&dsb, run_id);
    if (source && source[0]) {
        sb_append(&dsb, ",\"source\":");
        sb_json_str(&dsb, source);
    }
    sb_append_char(&dsb, '}');
    ws_broadcast_event("automation_triggered", dsb.buf, "LOCAL", ts,
                       slot->run_ctx_id, slot->run_parent_id, slot->run_user_id);
    sb_free(&dsb);

    /* Update automation entity (current=1, last_triggered=ts) */
    sync_auto_entity(aidx, slot->run_ctx_id, slot->run_parent_id, slot->run_user_id);

    /* Execute Forth bytecode synchronously until OP_EXIT, OP_DELAY_MS, or OP_WAIT_STATE */
    vm_run_task(slot);
}

static void vm_tick_timers(void) {
    uint64_t tnow = now_ns();
    /* Fire due `for:` hold timers */
    for (size_t i = 0; i < VM_MAX_TRIGGERS; i++) {
        if (g_vm_holds[i].active && tnow >= g_vm_holds[i].fire_ns) {
            ForthHold h = g_vm_holds[i];
            g_vm_holds[i].active = false;
            if (h.trig_idx < g_vm.n_triggers) {
                ForthTrigger *tr = &g_vm.triggers[h.trig_idx];
                uint16_t aidx = tr->auto_idx;
                if (aidx < g_vm.n_autos && g_vm.autos[aidx].enabled &&
                    vm_eval_cond(g_vm.autos[aidx].cond_pc, tr->trig_id_str)) {
                    char src[128];
                    snprintf(src, sizeof(src), "state of %s", h.eid);
                    vm_start_auto_run(aidx, tr->trig_id_str, h.ctx_id, "", src);
                }
            }
        }
    }
    /* Resume sleeping OP_DELAY_MS tasks & handle OP_WAIT_STATE timeouts */
    for (size_t i = 0; i < VM_MAX_TASKS; i++) {
        ForthTask *t = &g_vm.tasks[i];
        if (!t->active) continue;
        if (t->sleeping && tnow >= t->wake_ns) {
            t->sleeping = false;
            vm_run_task(t);
        } else if (t->waiting && t->wake_ns > 0 && tnow >= t->wake_ns) {
            t->waiting = false;
            t->wake_ns = 0;
            if (t->wait_continue) {
                vm_run_task(t);
            } else {
                vm_finish_task(t);
            }
        }
    }
}

static int vm_next_timeout_ms(void) {
    uint64_t tnow = now_ns();
    int best = 50;
    for (size_t i = 0; i < VM_MAX_TRIGGERS; i++) {
        if (g_vm_holds[i].active) {
            if (g_vm_holds[i].fire_ns <= tnow) return 0;
            uint64_t diff_ms = (g_vm_holds[i].fire_ns - tnow) / 1000000ULL;
            if (diff_ms < (uint64_t)best) best = (int)diff_ms;
        }
    }
    for (size_t i = 0; i < VM_MAX_TASKS; i++) {
        if (g_vm.tasks[i].active &&
            (g_vm.tasks[i].sleeping || (g_vm.tasks[i].waiting && g_vm.tasks[i].wake_ns > 0))) {
            if (g_vm.tasks[i].wake_ns <= tnow) return 0;
            uint64_t diff_ms = (g_vm.tasks[i].wake_ns - tnow) / 1000000ULL;
            if (diff_ms < (uint64_t)best) best = (int)diff_ms;
        }
    }
    return best;
}

/* Iterative state-change dispatch queue (prevents C call-stack overflow on self-triggering loops) */
#define VM_STATE_Q_CAP    32
#define VM_STATE_DISPATCH_BUDGET 64

typedef struct {
    bool has_old;
    char eid[EID_MAX];
    char old_state[STATE_MAX];
    char new_state[STATE_MAX];
    char ctx_id[CTX_ID_MAX];
} PendingStateEvt;

static PendingStateEvt g_state_q[VM_STATE_Q_CAP];
static size_t g_state_q_head = 0, g_state_q_tail = 0, g_state_q_count = 0;
static bool   g_state_dispatching = false;

static void vm_dispatch_one_state_evt(const PendingStateEvt *ev) {
    const char *eid = ev->eid;
    const char *old_state = ev->has_old ? ev->old_state : NULL;
    const char *new_state = ev->new_state;
    const char *ctx_id = ev->ctx_id;
    bool state_changed = (!old_state || strcmp(old_state, new_state) != 0);

    /* 0. Wake tasks suspended in OP_WAIT_STATE */
    if (state_changed) {
        for (size_t i = 0; i < VM_MAX_TASKS; i++) {
            ForthTask *t = &g_vm.tasks[i];
            if (!t->active || !t->waiting) continue;
            if (strcmp(vm_str(t->wait_eid_str), eid) != 0) continue;
            if (t->wait_to_str != NO_STR && strcmp(new_state, vm_str(t->wait_to_str)) != 0)
                continue;
            t->waiting = false;
            t->wake_ns = 0;
            vm_run_task(t);
        }
    }

    for (uint16_t i = 0; i < g_vm.n_triggers; i++) {
        ForthTrigger *tr = &g_vm.triggers[i];
        if (tr->auto_idx >= g_vm.n_autos) continue;
        if (tr->kind != TRIG_STATE && tr->kind != TRIG_NUMERIC) continue;
        if (strcmp(vm_str(tr->target_str), eid) != 0) continue;

        bool matched = false;
        if (tr->kind == TRIG_STATE) {
            if (!state_changed) continue;
            bool from_ok = (tr->from_str == NO_STR) ||
                           (old_state && strcmp(old_state, vm_str(tr->from_str)) == 0);
            bool to_ok   = (tr->to_str == NO_STR) ||
                           (strcmp(new_state, vm_str(tr->to_str)) == 0);
            if (!to_ok) vm_cancel_hold(i);
            matched = from_ok && to_ok;
        } else if (tr->kind == TRIG_NUMERIC) {
            double nv = 0.0, ov = 0.0;
            bool new_in = parse_strict_double(new_state, &nv);
            if (new_in && (tr->flags & 1u) && !(nv > tr->above)) new_in = false;
            if (new_in && (tr->flags & 2u) && !(nv < tr->below)) new_in = false;
            if (!new_in) {
                vm_cancel_hold(i);
                continue;
            }
            bool old_in = false;
            if (old_state && parse_strict_double(old_state, &ov)) {
                old_in = true;
                if ((tr->flags & 1u) && !(ov > tr->above)) old_in = false;
                if ((tr->flags & 2u) && !(ov < tr->below)) old_in = false;
            }
            matched = !old_in;
        }

        if (!matched) continue;
        ForthAuto *a = &g_vm.autos[tr->auto_idx];
        if (!a->enabled) continue;

        if (tr->hold_ms > 0) {
            vm_schedule_hold(i, now_ns() + (uint64_t)tr->hold_ms * 1000000ULL, ctx_id, eid);
        } else if (vm_eval_cond(a->cond_pc, tr->trig_id_str)) {
            char src[128];
            snprintf(src, sizeof(src), "state of %s", eid);
            vm_start_auto_run(tr->auto_idx, tr->trig_id_str, ctx_id, "", src);
        }
    }
}

static void vm_on_state_changed(const char *eid, const char *old_state,
                                const char *new_state, const char *ctx_id) {
    if (!new_state) return;
    if (g_state_q_count < VM_STATE_Q_CAP) {
        PendingStateEvt *slot = &g_state_q[g_state_q_tail];
        slot->has_old = (old_state != NULL);
        snprintf(slot->eid, EID_MAX, "%s", eid ? eid : "");
        snprintf(slot->old_state, STATE_MAX, "%s", old_state ? old_state : "");
        snprintf(slot->new_state, STATE_MAX, "%s", new_state);
        snprintf(slot->ctx_id, CTX_ID_MAX, "%s", ctx_id ? ctx_id : "");
        g_state_q_tail = (g_state_q_tail + 1) % VM_STATE_Q_CAP;
        g_state_q_count++;
    }
    if (g_state_dispatching) return;

    g_state_dispatching = true;
    int budget = VM_STATE_DISPATCH_BUDGET;
    while (g_state_q_count > 0 && budget-- > 0) {
        PendingStateEvt ev = g_state_q[g_state_q_head];
        g_state_q_head = (g_state_q_head + 1) % VM_STATE_Q_CAP;
        g_state_q_count--;
        vm_dispatch_one_state_evt(&ev);
    }
    if (budget <= 0) {
        /* Break runaway synchronous self-triggering loops safely */
        g_state_q_head = g_state_q_tail = g_state_q_count = 0;
    }
    g_state_dispatching = false;
}

static void vm_on_event(const char *event_type, const char *ctx_id) {
    for (uint16_t i = 0; i < g_vm.n_triggers; i++) {
        ForthTrigger *tr = &g_vm.triggers[i];
        if (tr->kind != TRIG_EVENT) continue;
        if (tr->auto_idx >= g_vm.n_autos) continue;
        ForthAuto *a = &g_vm.autos[tr->auto_idx];
        if (!a->enabled) continue;
        if (strcmp(vm_str(tr->target_str), event_type) != 0) continue;

        if (vm_eval_cond(a->cond_pc, tr->trig_id_str)) {
            char src[128];
            snprintf(src, sizeof(src), "event '%.100s'", event_type);
            vm_start_auto_run(tr->auto_idx, tr->trig_id_str, ctx_id, "", src);
        }
    }
}

/* =========================================================================
 * 7. MQTT Entities, Templates & Services
 * ========================================================================= */

static MqttEntity *find_mqtt_by_disc(const char *disc_topic) {
    for (size_t i = 0; i < VM_MAX_MQTT_ENTS; i++) {
        if (g_vm.mqtt_ents[i].used &&
            strcmp(g_vm.mqtt_ents[i].discovery_topic, disc_topic) == 0)
            return &g_vm.mqtt_ents[i];
    }
    return NULL;
}

static MqttEntity *find_mqtt_by_eid(const char *eid) {
    for (size_t i = 0; i < VM_MAX_MQTT_ENTS; i++) {
        if (g_vm.mqtt_ents[i].used &&
            strcmp(g_vm.mqtt_ents[i].entity_id, eid) == 0)
            return &g_vm.mqtt_ents[i];
    }
    return NULL;
}

static void build_mqtt_attrs(const MqttEntity *m, char out[ATTRS_MAX]) {
    StrBuf sb;
    sb_init_fixed(&sb, out, ATTRS_MAX);
    sb_append_char(&sb, '{');
    bool first = true;
    if (m->comp == MQTT_COMP_SWITCH && m->optimistic) {
        sb_append(&sb, "\"assumed_state\":true");
        first = false;
    }
    if (m->device_class[0]) {
        if (!first) sb_append_char(&sb, ',');
        sb_append(&sb, "\"device_class\":");
        sb_json_str(&sb, m->device_class);
        first = false;
    }
    if (m->name[0]) {
        if (!first) sb_append_char(&sb, ',');
        sb_append(&sb, "\"friendly_name\":");
        sb_json_str(&sb, m->name);
        first = false;
    }
    if (m->state_class[0]) {
        if (!first) sb_append_char(&sb, ',');
        sb_append(&sb, "\"state_class\":");
        sb_json_str(&sb, m->state_class);
        first = false;
    }
    if (m->unit_of_meas[0]) {
        if (!first) sb_append_char(&sb, ',');
        sb_append(&sb, "\"unit_of_measurement\":");
        sb_json_str(&sb, m->unit_of_meas);
    }
    sb_append_char(&sb, '}');
}

/* Evaluate minimal HA MQTT value_template subset:
 *   {{ value_json.key }} / {{ value_json['key'] }}
 *   {{ value | int + N }} / {{ value | int - N }} / {{ value | int }}
 *   {{ value }}
 */
static bool eval_value_template(const char *tmpl, const char *payload,
                                char *out, size_t cap) {
    if (!tmpl || !tmpl[0]) {
        snprintf(out, cap, "%s", payload);
        return true;
    }
    const char *s = strstr(tmpl, "{{");
    const char *e = s ? strstr(s + 2, "}}") : NULL;
    if (!s || !e) {
        snprintf(out, cap, "%s", tmpl);
        return true;
    }
    char expr[160];
    size_t elen = (size_t)(e - (s + 2));
    if (elen >= sizeof(expr)) elen = sizeof(expr) - 1;
    memcpy(expr, s + 2, elen);
    expr[elen] = '\0';
    /* trim spaces */
    char *p = expr;
    while (*p == ' ' || *p == '\t') p++;
    size_t l = strlen(p);
    while (l > 0 && (p[l - 1] == ' ' || p[l - 1] == '\t')) p[--l] = '\0';

    if (strncmp(p, "value_json.", 11) == 0) {
        if (!j_valid_object(payload)) return false;
        const char *key = p + 11;
        const char *v = j_obj_get(payload, key);
        if (!v) return false;
        return j_scalar_to_str(v, out, cap, false);
    }
    if (strncmp(p, "value", 5) == 0) {
        const char *rest = p + 5;
        while (*rest == ' ') rest++;
        if (*rest == '\0') {
            snprintf(out, cap, "%s", payload);
            return true;
        }
        if (*rest == '|') {
            rest++;
            while (*rest == ' ') rest++;
            if (strncmp(rest, "int", 3) == 0) {
                char *end = NULL;
                long v = strtol(payload, &end, 10);
                if (end == payload) return false;
                rest += 3;
                while (*rest == ' ') rest++;
                if (*rest == '+' || *rest == '-') {
                    char op = *rest++;
                    while (*rest == ' ') rest++;
                    long rhs = strtol(rest, NULL, 10);
                    v = (op == '+') ? (v + rhs) : (v - rhs);
                }
                snprintf(out, cap, "%ld", v);
                return true;
            }
        }
    }
    return false;
}

static void handle_mqtt_discovery(const char *topic, const char *payload, size_t plen) {
    /* Expected: homeassistant/<comp>/<obj_id>/config or homeassistant/<comp>/<node>/<obj_id>/config */
    if (strncmp(topic, "homeassistant/", 14) != 0) return;
    const char *rest = topic + 14;
    const char *s1 = strchr(rest, '/');
    if (!s1) return;
    char comp_str[32];
    size_t clen = (size_t)(s1 - rest);
    if (clen >= sizeof(comp_str)) return;
    memcpy(comp_str, rest, clen);
    comp_str[clen] = '\0';

    uint8_t comp = MQTT_COMP_NONE;
    if (strcmp(comp_str, "sensor") == 0)             comp = MQTT_COMP_SENSOR;
    else if (strcmp(comp_str, "binary_sensor") == 0) comp = MQTT_COMP_BINARY_SENSOR;
    else if (strcmp(comp_str, "switch") == 0)        comp = MQTT_COMP_SWITCH;
    else return; /* Unsupported component -> ignore */

    const char *s2 = strchr(s1 + 1, '/');
    if (!s2) return;
    char obj_id[64] = "";
    if (strcmp(s2, "/config") == 0) {
        size_t olen = (size_t)(s2 - (s1 + 1));
        if (olen >= sizeof(obj_id)) olen = sizeof(obj_id) - 1;
        memcpy(obj_id, s1 + 1, olen);
        obj_id[olen] = '\0';
    } else {
        const char *s3 = strchr(s2 + 1, '/');
        if (!s3 || strcmp(s3, "/config") != 0) return;
        size_t olen = (size_t)(s3 - (s2 + 1));
        if (olen >= sizeof(obj_id)) olen = sizeof(obj_id) - 1;
        memcpy(obj_id, s2 + 1, olen);
        obj_id[olen] = '\0';
    }

    MqttEntity *existing = find_mqtt_by_disc(topic);
    if (plen == 0) {
        if (existing) {
            if (existing->has_state_topic) mqtt_unsubscribe_topic(existing->state_topic);
            if (existing->has_avail_topic) mqtt_unsubscribe_topic(existing->availability_topic);
            remove_entity(existing->entity_id);
            existing->used = false;
        }
        return;
    }

    if (!j_valid_object(payload)) return;

    char state_topic[TOPIC_MAX] = "";
    char cmd_topic[TOPIC_MAX]   = "";
    char avail_topic[TOPIC_MAX] = "";
    bool has_st = j_get_str(payload, "state_topic", state_topic, sizeof(state_topic)) ||
                  j_get_str(payload, "stat_t", state_topic, sizeof(state_topic));
    bool has_ct = j_get_str(payload, "command_topic", cmd_topic, sizeof(cmd_topic)) ||
                  j_get_str(payload, "cmd_t", cmd_topic, sizeof(cmd_topic));
    bool has_av = j_get_str(payload, "availability_topic", avail_topic, sizeof(avail_topic)) ||
                  j_get_str(payload, "avty_t", avail_topic, sizeof(avail_topic));

    if ((comp == MQTT_COMP_SENSOR || comp == MQTT_COMP_BINARY_SENSOR) && !has_st) return;
    if (comp == MQTT_COMP_SWITCH && !has_ct) return;

    bool is_new = (existing == NULL);
    MqttEntity *m = existing;
    if (!m) {
        for (size_t i = 0; i < VM_MAX_MQTT_ENTS; i++) {
            if (!g_vm.mqtt_ents[i].used) { m = &g_vm.mqtt_ents[i]; break; }
        }
        if (!m) return;
        memset(m, 0, sizeof(*m));
        m->used = true;
        m->comp = comp;
        snprintf(m->discovery_topic, TOPIC_MAX, "%s", topic);
    }

    char prev_st[TOPIC_MAX], prev_av[TOPIC_MAX];
    bool prev_has_st = m->has_state_topic, prev_has_av = m->has_avail_topic;
    strcpy(prev_st, m->state_topic);
    strcpy(prev_av, m->availability_topic);

    m->name[0] = m->unique_id[0] = m->value_template[0] = '\0';
    m->unit_of_meas[0] = m->device_class[0] = m->state_class[0] = '\0';
    (void)j_get_str(payload, "name", m->name, sizeof(m->name));
    if (!j_get_str(payload, "unique_id", m->unique_id, sizeof(m->unique_id)))
        (void)j_get_str(payload, "uniq_id", m->unique_id, sizeof(m->unique_id));
    if (!j_get_str(payload, "value_template", m->value_template, sizeof(m->value_template)))
        (void)j_get_str(payload, "val_tpl", m->value_template, sizeof(m->value_template));
    if (!j_get_str(payload, "unit_of_measurement", m->unit_of_meas, sizeof(m->unit_of_meas)))
        (void)j_get_str(payload, "unit_of_meas", m->unit_of_meas, sizeof(m->unit_of_meas));
    if (!j_get_str(payload, "device_class", m->device_class, sizeof(m->device_class)))
        (void)j_get_str(payload, "dev_cla", m->device_class, sizeof(m->device_class));
    if (!j_get_str(payload, "state_class", m->state_class, sizeof(m->state_class)))
        (void)j_get_str(payload, "stat_cla", m->state_class, sizeof(m->state_class));

    strcpy(m->payload_on, "ON");
    strcpy(m->payload_off, "OFF");
    if (!j_get_str(payload, "payload_on", m->payload_on, sizeof(m->payload_on)))
        (void)j_get_str(payload, "pl_on", m->payload_on, sizeof(m->payload_on));
    if (!j_get_str(payload, "payload_off", m->payload_off, sizeof(m->payload_off)))
        (void)j_get_str(payload, "pl_off", m->payload_off, sizeof(m->payload_off));
    strcpy(m->state_on, m->payload_on);
    strcpy(m->state_off, m->payload_off);
    (void)j_get_str(payload, "state_on", m->state_on, sizeof(m->state_on));
    (void)j_get_str(payload, "state_off", m->state_off, sizeof(m->state_off));

    strcpy(m->payload_avail, "online");
    strcpy(m->payload_not_avail, "offline");
    (void)j_get_str(payload, "payload_available", m->payload_avail, sizeof(m->payload_avail));
    (void)j_get_str(payload, "payload_not_available", m->payload_not_avail, sizeof(m->payload_not_avail));

    m->has_state_topic = has_st;
    snprintf(m->state_topic, TOPIC_MAX, "%s", state_topic);
    snprintf(m->command_topic, TOPIC_MAX, "%s", cmd_topic);
    m->has_avail_topic = has_av;
    snprintf(m->availability_topic, TOPIC_MAX, "%s", avail_topic);

    m->optimistic = !has_st;
    (void)j_get_bool(payload, "optimistic", &m->optimistic);
    m->retain = false;
    (void)j_get_bool(payload, "retain", &m->retain);
    m->force_update = false;
    if (!j_get_bool(payload, "force_update", &m->force_update))
        (void)j_get_bool(payload, "frc_upd", &m->force_update);
    long q = 0;
    m->qos = j_get_int(payload, "qos", &q) ? (uint8_t)q : 0;

    if (is_new) {
        char slug[64];
        slugify(m->name[0] ? m->name : obj_id, slug, sizeof(slug));
        if (!slug[0]) strcpy(slug, "unnamed");
        snprintf(m->entity_id, EID_MAX, "%.24s.%.60s", comp_str, slug);
        if (find_entity(m->entity_id)) {
            for (unsigned n = 2; n < 999u; n++) {
                snprintf(m->entity_id, EID_MAX, "%.24s.%.56s_%u", comp_str, slug, n);
                if (!find_entity(m->entity_id)) break;
            }
        }
        m->available = !m->has_avail_topic;
    }

    char attrs[ATTRS_MAX];
    build_mqtt_attrs(m, attrs);
    if (is_new) {
        set_state_internal(m->entity_id, m->available ? "unknown" : "unavailable",
                           attrs, false, NULL, "", "", NULL, NULL);
    } else {
        Entity *e = find_entity(m->entity_id);
        char cur[STATE_MAX];
        snprintf(cur, sizeof(cur), "%s", e ? e->state : (m->available ? "unknown" : "unavailable"));
        set_state_internal(m->entity_id, cur, attrs, false, NULL, "", "", NULL, NULL);
    }

    if (prev_has_st && (!m->has_state_topic || strcmp(prev_st, m->state_topic) != 0))
        mqtt_unsubscribe_topic(prev_st);
    if (prev_has_av && (!m->has_avail_topic || strcmp(prev_av, m->availability_topic) != 0))
        mqtt_unsubscribe_topic(prev_av);
    if (m->has_state_topic) mqtt_subscribe_topic(m->state_topic);
    if (m->has_avail_topic) mqtt_subscribe_topic(m->availability_topic);
}

static void handle_mqtt_message(const char *topic, const char *payload, size_t plen) {
    if (strncmp(topic, "homeassistant/", 14) == 0 &&
        strlen(topic) > 7 &&
        strcmp(topic + strlen(topic) - 7, "/config") == 0) {
        handle_mqtt_discovery(topic, payload, plen);
        return;
    }

    for (size_t i = 0; i < VM_MAX_MQTT_ENTS; i++) {
        MqttEntity *m = &g_vm.mqtt_ents[i];
        if (!m->used) continue;

        if (m->has_avail_topic && strcmp(m->availability_topic, topic) == 0) {
            char attrs[ATTRS_MAX];
            build_mqtt_attrs(m, attrs);
            if (strcmp(payload, m->payload_avail) == 0) {
                if (!m->available) {
                    m->available = true;
                    set_state_internal(m->entity_id,
                                       m->has_last_value ? m->last_value : "unknown",
                                       attrs, false, NULL, "", "", NULL, NULL);
                }
            } else if (strcmp(payload, m->payload_not_avail) == 0) {
                m->available = false;
                set_state_internal(m->entity_id, "unavailable", attrs, false,
                                   NULL, "", "", NULL, NULL);
            }
        }

        if (m->has_state_topic && strcmp(m->state_topic, topic) == 0) {
            char val[STATE_MAX];
            if (!eval_value_template(m->value_template, payload, val, sizeof(val)))
                continue;
            char resolved[STATE_MAX] = "";
            bool valid = false;
            if (m->comp == MQTT_COMP_SENSOR) {
                if (utf8_char_count(val) <= 255) {
                    snprintf(resolved, sizeof(resolved), "%s", val);
                    valid = true;
                }
            } else if (m->comp == MQTT_COMP_BINARY_SENSOR) {
                if (strcmp(val, m->payload_on) == 0)       { strcpy(resolved, "on"); valid = true; }
                else if (strcmp(val, m->payload_off) == 0) { strcpy(resolved, "off"); valid = true; }
            } else if (m->comp == MQTT_COMP_SWITCH) {
                if (strcmp(val, m->state_on) == 0)         { strcpy(resolved, "on"); valid = true; }
                else if (strcmp(val, m->state_off) == 0)   { strcpy(resolved, "off"); valid = true; }
            }
            if (!valid) continue;
            snprintf(m->last_value, sizeof(m->last_value), "%s", resolved);
            m->has_last_value = true;
            if (m->has_avail_topic && !m->available) continue;

            char attrs[ATTRS_MAX];
            build_mqtt_attrs(m, attrs);
            if (m->comp == MQTT_COMP_SWITCH && m->has_pend_ctx) {
                m->has_pend_ctx = false;
                set_state_internal(m->entity_id, resolved, attrs, false,
                                   m->pend_ctx, m->pend_parent, m->pend_user, NULL, NULL);
            } else {
                set_state_internal(m->entity_id, resolved, attrs, m->force_update,
                                   NULL, "", "", NULL, NULL);
            }
        }
    }
}

/* Parse entity_id (string or array) from service call JSON */
static int extract_entity_ids(const char *body, char eids[][EID_MAX], int max_eids) {
    const char *v = j_obj_get(body, "entity_id");
    if (!v) {
        const char *tgt = j_obj_get(body, "target");
        if (tgt && *tgt == '{') v = j_obj_get(tgt, "entity_id");
    }
    if (!v) return 0;
    v = j_ws(v);
    int n = 0;
    if (*v == '"') {
        if (j_parse_str(v, eids[0], EID_MAX)) n = 1;
    } else if (*v == '[') {
        v = j_ws(v + 1);
        while (*v && *v != ']' && n < max_eids) {
            v = j_parse_str(v, eids[n], EID_MAX);
            if (!v) break;
            n++;
            v = j_ws(v);
            if (*v == ',') v = j_ws(v + 1);
        }
    }
    return n;
}

/* Emit HA call_service event with canonical service_data (flattening target.entity_id if needed) */
static void emit_call_service_event(const char *domain, const char *service,
                                    const char *body, const char *svc_ctx,
                                    const char *parent_ctx, const char *user_ctx) {
    char ts[TS_STR_MAX];
    format_ts_utc(now_ns(), ts);
    char sd_canon[ATTRS_MAX] = "{}";
    /* If body has {"target":{"entity_id":...}} and no top-level entity_id, flatten like HA */
    const char *tgt = j_obj_get(body, "target");
    if (tgt && *tgt == '{' && !j_obj_get(body, "entity_id")) {
        const char *teid = j_obj_get(tgt, "entity_id");
        if (teid) {
            const char *teid_end = j_skip_val(teid);
            if (teid_end) {
                StrBuf fsb;
                sb_init_fixed(&fsb, sd_canon, sizeof(sd_canon));
                sb_append(&fsb, "{\"entity_id\":");
                sb_append_n(&fsb, teid, (size_t)(teid_end - teid));
                sb_append_char(&fsb, '}');
            }
        }
    } else if (j_valid_object(body)) {
        StrBuf csb;
        sb_init_fixed(&csb, sd_canon, sizeof(sd_canon));
        if (!j_canonicalize_obj(body, &csb)) strcpy(sd_canon, "{}");
    }

    StrBuf esb;
    sb_init_heap(&esb, 512);
    sb_append(&esb, "{\"domain\":");
    sb_json_str(&esb, domain);
    sb_append(&esb, ",\"service\":");
    sb_json_str(&esb, service);
    sb_append(&esb, ",\"service_data\":");
    sb_append(&esb, sd_canon);
    sb_append_char(&esb, '}');
    ws_broadcast_event("call_service", esb.buf, "LOCAL", ts,
                       svc_ctx, parent_ctx ? parent_ctx : "",
                       user_ctx ? user_ctx : "");
    sb_free(&esb);
}

/* Returns HTTP status (200 or 400). */
static int call_service(const char *domain, const char *service,
                        const char *body_json, const char *svc_ctx_in,
                        const char *parent_ctx, const char *user_ctx,
                        StrBuf *changed_arr_out, char *err_out, size_t err_cap) {
    const char *body = (body_json && body_json[0]) ? body_json : "{}";
    char svc_ctx[CTX_ID_MAX];
    if (svc_ctx_in && svc_ctx_in[0]) snprintf(svc_ctx, sizeof(svc_ctx), "%s", svc_ctx_in);
    else gen_ctx_id(svc_ctx);

    if (changed_arr_out) sb_append_char(changed_arr_out, '[');
    bool first_changed = true;

    if (strcmp(domain, "switch") == 0) {
        emit_call_service_event(domain, service, body, svc_ctx, parent_ctx, user_ctx);
        char eids[16][EID_MAX];
        int ne = extract_entity_ids(body, eids, 16);
        for (int i = 0; i < ne; i++) {
            MqttEntity *m = find_mqtt_by_eid(eids[i]);
            if (!m || m->comp != MQTT_COMP_SWITCH) continue;
            Entity *e = find_entity(m->entity_id);
            bool turn_on = false;
            if (strcmp(service, "turn_on") == 0)       turn_on = true;
            else if (strcmp(service, "turn_off") == 0) turn_on = false;
            else if (strcmp(service, "toggle") == 0)   turn_on = !(e && strcmp(e->state, "on") == 0);
            else continue;

            const char *pl = turn_on ? m->payload_on : m->payload_off;
            mqtt_publish_msg(m->command_topic, pl, strlen(pl), m->qos, m->retain);
            if (m->optimistic) {
                char attrs[ATTRS_MAX];
                build_mqtt_attrs(m, attrs);
                bool changed = false;
                Entity *ent = NULL;
                set_state_internal(m->entity_id, turn_on ? "on" : "off", attrs, false,
                                   svc_ctx, parent_ctx ? parent_ctx : "",
                                   user_ctx ? user_ctx : "", &changed, &ent);
                if (changed && ent && changed_arr_out) {
                    if (!first_changed) sb_append_char(changed_arr_out, ',');
                    serialize_entity(ent, changed_arr_out);
                    first_changed = false;
                }
            } else {
                m->has_pend_ctx = true;
                snprintf(m->pend_ctx, CTX_ID_MAX, "%s", svc_ctx);
                snprintf(m->pend_parent, CTX_ID_MAX, "%s", parent_ctx ? parent_ctx : "");
                snprintf(m->pend_user, CTX_ID_MAX, "%s", user_ctx ? user_ctx : "");
            }
        }
        if (changed_arr_out) sb_append_char(changed_arr_out, ']');
        return 200;
    }

    if (strcmp(domain, "input_boolean") == 0 ||
        strcmp(domain, "light") == 0 ||
        strcmp(domain, "fan") == 0 ||
        strcmp(domain, "siren") == 0 ||
        strcmp(domain, "cover") == 0 ||
        strcmp(domain, "valve") == 0 ||
        strcmp(domain, "lock") == 0) {
        emit_call_service_event(domain, service, body, svc_ctx, parent_ctx, user_ctx);
        char eids[16][EID_MAX];
        int ne = extract_entity_ids(body, eids, 16);
        for (int i = 0; i < ne; i++) {
            Entity *cur = find_entity(eids[i]);
            const char *nxt = NULL;
            if (strcmp(service, "turn_on") == 0) nxt = "on";
            else if (strcmp(service, "turn_off") == 0) nxt = "off";
            else if (strcmp(service, "toggle") == 0)
                nxt = (cur && strcmp(cur->state, "on") == 0) ? "off" : "on";
            else if (strcmp(service, "open_cover") == 0 || strcmp(service, "open_valve") == 0)
                nxt = "open";
            else if (strcmp(service, "close_cover") == 0 || strcmp(service, "close_valve") == 0)
                nxt = "closed";
            else if (strcmp(service, "stop_cover") == 0 || strcmp(service, "stop_valve") == 0)
                nxt = "stopped";
            else if (strcmp(service, "lock") == 0) nxt = "locked";
            else if (strcmp(service, "unlock") == 0) nxt = "unlocked";
            if (!nxt) continue;
            bool changed = false;
            Entity *ent = NULL;
            set_state_internal(eids[i], nxt, NULL, false, svc_ctx,
                               parent_ctx ? parent_ctx : "",
                               user_ctx ? user_ctx : "", &changed, &ent);
            if (changed && ent && changed_arr_out) {
                if (!first_changed) sb_append_char(changed_arr_out, ',');
                serialize_entity(ent, changed_arr_out);
                first_changed = false;
            }
        }
        if (changed_arr_out) sb_append_char(changed_arr_out, ']');
        return 200;
    }

    if (strcmp(domain, "input_number") == 0) {
        emit_call_service_event(domain, service, body, svc_ctx, parent_ctx, user_ctx);
        char eids[16][EID_MAX];
        int ne = extract_entity_ids(body, eids, 16);
        char vstr[64] = "";
        const char *vv = j_obj_get(body, "value");
        if (vv) j_scalar_to_str(j_ws(vv), vstr, sizeof(vstr), false);
        for (int i = 0; i < ne; i++) {
            Entity *cur = find_entity(eids[i]);
            int32_t cur_m = 0;
            if (cur) (void)parse_milli_i32(cur->state, &cur_m);
            int32_t next_m = cur_m;
            bool ok = false;
            if (strcmp(service, "set_value") == 0 && parse_milli_i32(vstr, &next_m)) {
                ok = true;
            } else if (strcmp(service, "increment") == 0) {
                next_m = cur_m + 1000;
                ok = true;
            } else if (strcmp(service, "decrement") == 0) {
                next_m = cur_m - 1000;
                ok = true;
            }
            if (!ok) continue;
            char nbuf[64];
            format_milli_i32_ex(next_m, nbuf, sizeof(nbuf), true);
            bool changed = false;
            Entity *ent = NULL;
            set_state_internal(eids[i], nbuf, NULL, false, svc_ctx,
                               parent_ctx ? parent_ctx : "",
                               user_ctx ? user_ctx : "", &changed, &ent);
            if (changed && ent && changed_arr_out) {
                if (!first_changed) sb_append_char(changed_arr_out, ',');
                serialize_entity(ent, changed_arr_out);
                first_changed = false;
            }
        }
        if (changed_arr_out) sb_append_char(changed_arr_out, ']');
        return 200;
    }

    if (strcmp(domain, "input_select") == 0 || strcmp(domain, "input_text") == 0) {
        emit_call_service_event(domain, service, body, svc_ctx, parent_ctx, user_ctx);
        char eids[16][EID_MAX];
        int ne = extract_entity_ids(body, eids, 16);
        const char *key = (strcmp(domain, "input_select") == 0) ? "option" : "value";
        char vstr[STATE_MAX] = "";
        const char *vv = j_obj_get(body, key);
        if (vv) j_scalar_to_str(j_ws(vv), vstr, sizeof(vstr), false);
        for (int i = 0; i < ne; i++) {
            bool changed = false;
            Entity *ent = NULL;
            set_state_internal(eids[i], vstr, NULL, false, svc_ctx,
                               parent_ctx ? parent_ctx : "",
                               user_ctx ? user_ctx : "", &changed, &ent);
            if (changed && ent && changed_arr_out) {
                if (!first_changed) sb_append_char(changed_arr_out, ',');
                serialize_entity(ent, changed_arr_out);
                first_changed = false;
            }
        }
        if (changed_arr_out) sb_append_char(changed_arr_out, ']');
        return 200;
    }

    if (strcmp(domain, "automation") == 0) {
        emit_call_service_event(domain, service, body, svc_ctx, parent_ctx, user_ctx);
        char eids[16][EID_MAX];
        int ne = extract_entity_ids(body, eids, 16);
        bool skip_cond = true;
        j_get_bool(body, "skip_condition", &skip_cond);

        for (int i = 0; i < ne; i++) {
            bool target_all = (strcmp(eids[i], "all") == 0);
            for (uint16_t aidx = 0; aidx < g_vm.n_autos; aidx++) {
                ForthAuto *a = &g_vm.autos[aidx];
                const char *aeid = vm_str(a->entity_id_str);
                if (!target_all && strcmp(aeid, eids[i]) != 0) continue;

                if (strcmp(service, "turn_on") == 0) {
                    if (!a->enabled) {
                        a->enabled = true;
                        sync_auto_entity(aidx, svc_ctx, parent_ctx ? parent_ctx : "",
                                         user_ctx ? user_ctx : "");
                        Entity *ent = find_entity(aeid);
                        if (ent && changed_arr_out) {
                            if (!first_changed) sb_append_char(changed_arr_out, ',');
                            serialize_entity(ent, changed_arr_out);
                            first_changed = false;
                        }
                    }
                } else if (strcmp(service, "turn_off") == 0) {
                    bool was_on = a->enabled;
                    bool had_runs = a->current_runs > 0;
                    if (had_runs) vm_cancel_auto_tasks(aidx);
                    a->enabled = false;
                    if (was_on || had_runs) {
                        sync_auto_entity(aidx, svc_ctx, parent_ctx ? parent_ctx : "",
                                         user_ctx ? user_ctx : "");
                        Entity *ent = find_entity(aeid);
                        if (ent && changed_arr_out) {
                            if (!first_changed) sb_append_char(changed_arr_out, ',');
                            serialize_entity(ent, changed_arr_out);
                            first_changed = false;
                        }
                    }
                } else if (strcmp(service, "toggle") == 0) {
                    if (a->enabled) {
                        if (a->current_runs > 0) vm_cancel_auto_tasks(aidx);
                        a->enabled = false;
                    } else {
                        a->enabled = true;
                    }
                    sync_auto_entity(aidx, svc_ctx, parent_ctx ? parent_ctx : "",
                                     user_ctx ? user_ctx : "");
                    Entity *ent = find_entity(aeid);
                    if (ent && changed_arr_out) {
                        if (!first_changed) sb_append_char(changed_arr_out, ',');
                        serialize_entity(ent, changed_arr_out);
                        first_changed = false;
                    }
                } else if (strcmp(service, "trigger") == 0) {
                    if (skip_cond || vm_eval_cond(a->cond_pc, NO_STR)) {
                        vm_start_auto_run(aidx, NO_STR, svc_ctx, "", "");
                    }
                }
            }
        }
        if (changed_arr_out) sb_append_char(changed_arr_out, ']');
        return 200;
    }

    if (strcmp(domain, "mqtt") == 0 && strcmp(service, "publish") == 0) {
        if (j_obj_get(body, "entity_id") != NULL) {
            if (err_out) snprintf(err_out, err_cap, "extra keys not allowed @ data['entity_id']");
            return 400;
        }
        char topic[TOPIC_MAX] = "";
        if (!j_get_str(body, "topic", topic, sizeof(topic)) || !topic[0] ||
            strchr(topic, '+') || strchr(topic, '#')) {
            if (err_out) snprintf(err_out, err_cap, "invalid topic");
            return 400;
        }
        char payload[512] = "";
        const char *pv = j_obj_get(body, "payload");
        if (pv) {
            pv = j_ws(pv);
            if (*pv == '[' || *pv == '{') {
                if (err_out) snprintf(err_out, err_cap, "payload must be scalar");
                return 400;
            }
            if (strncmp(pv, "null", 4) != 0)
                j_scalar_to_str(pv, payload, sizeof(payload), false);
        }
        long qos = 0;
        const char *qv = j_obj_get(body, "qos");
        if (qv) {
            char qs[16] = "";
            if (*qv == '"' && j_parse_str(qv, qs, sizeof(qs))) qos = strtol(qs, NULL, 10);
            else if (!j_get_int(body, "qos", &qos)) qos = -1;
            if (qos < 0 || qos > 2) {
                if (err_out) snprintf(err_out, err_cap, "invalid qos");
                return 400;
            }
        }
        bool retain = false;
        const char *rv = j_obj_get(body, "retain");
        if (rv) {
            char rs[16] = "";
            if (*rv == '"' && j_parse_str(rv, rs, sizeof(rs))) {
                retain = (strcmp(rs, "true") == 0 || strcmp(rs, "yes") == 0 || strcmp(rs, "1") == 0);
            } else {
                j_get_bool(body, "retain", &retain);
            }
        }
        mqtt_publish_msg(topic, payload, strlen(payload), (uint8_t)qos, retain);
        if (changed_arr_out) sb_append_char(changed_arr_out, ']');
        return 200;
    }

    if (changed_arr_out) sb_append_char(changed_arr_out, ']');
    return 200;
}

/* =========================================================================
 * 8. Raw POSIX MQTT 3.1.1 Client
 * ========================================================================= */

#define MQTT_BUF_CAP 65536u
#define MAX_MQTT_SUBS 128u

typedef struct {
    bool used;
    int  refcount;
    char topic[TOPIC_MAX];
} MqttSub;

static int      g_mqtt_fd = -1;
static bool     g_mqtt_connected = false;
static uint8_t  g_mqtt_rx[MQTT_BUF_CAP];
static size_t   g_mqtt_rx_len = 0;
static uint8_t  g_mqtt_tx[MQTT_BUF_CAP];
static size_t   g_mqtt_tx_len = 0;
static uint16_t g_mqtt_pkt_id = 1;
static uint64_t g_mqtt_last_tx_ms = 0;
static uint64_t g_mqtt_next_reconnect_ms = 0;
static MqttSub  g_mqtt_subs[MAX_MQTT_SUBS];

static void mqtt_tx_queue(const uint8_t *data, size_t len) {
    if (g_mqtt_tx_len + len > MQTT_BUF_CAP) return;
    memcpy(g_mqtt_tx + g_mqtt_tx_len, data, len);
    g_mqtt_tx_len += len;
    g_mqtt_last_tx_ms = mono_ms();
}

static size_t mqtt_enc_remlen(uint8_t out[4], size_t len) {
    size_t n = 0;
    do {
        uint8_t b = (uint8_t)(len % 128);
        len /= 128;
        if (len > 0) b |= 0x80;
        out[n++] = b;
    } while (len > 0 && n < 4);
    return n;
}

static void mqtt_send_packet(uint8_t hdr, const uint8_t *body, size_t blen) {
    uint8_t rl[4];
    size_t rln = mqtt_enc_remlen(rl, blen);
    mqtt_tx_queue(&hdr, 1);
    mqtt_tx_queue(rl, rln);
    if (blen > 0) mqtt_tx_queue(body, blen);
}

static void mqtt_put_str(uint8_t *buf, size_t *pos, const char *s) {
    size_t l = strlen(s);
    buf[(*pos)++] = (uint8_t)(l >> 8);
    buf[(*pos)++] = (uint8_t)(l & 0xFF);
    memcpy(buf + *pos, s, l);
    *pos += l;
}

static void mqtt_send_connect(void) {
    uint8_t b[256];
    size_t pos = 0;
    mqtt_put_str(b, &pos, "MQTT");
    b[pos++] = 4; /* MQTT 3.1.1 */
    b[pos++] = 0x02 | 0x04; /* CleanSession | WillFlag (QoS 0, retain 0) */
    b[pos++] = 0;
    b[pos++] = 60; /* KeepAlive = 60s */
    char cid[64];
    snprintf(cid, sizeof(cid), "marge-forth-%d", (int)getpid());
    mqtt_put_str(b, &pos, cid);
    mqtt_put_str(b, &pos, "homeassistant/status");
    mqtt_put_str(b, &pos, "offline");
    mqtt_send_packet(0x10, b, pos);
}

static void mqtt_send_sub_wire(const char *topic) {
    if (!g_mqtt_connected) return;
    uint8_t b[TOPIC_MAX + 8];
    size_t pos = 0;
    uint16_t pid = g_mqtt_pkt_id++;
    if (pid == 0) pid = g_mqtt_pkt_id++;
    b[pos++] = (uint8_t)(pid >> 8);
    b[pos++] = (uint8_t)(pid & 0xFF);
    mqtt_put_str(b, &pos, topic);
    b[pos++] = 0; /* QoS 0 */
    mqtt_send_packet(0x82, b, pos);
}

static void mqtt_send_unsub_wire(const char *topic) {
    if (!g_mqtt_connected) return;
    uint8_t b[TOPIC_MAX + 8];
    size_t pos = 0;
    uint16_t pid = g_mqtt_pkt_id++;
    if (pid == 0) pid = g_mqtt_pkt_id++;
    b[pos++] = (uint8_t)(pid >> 8);
    b[pos++] = (uint8_t)(pid & 0xFF);
    mqtt_put_str(b, &pos, topic);
    mqtt_send_packet(0xA2, b, pos);
}

static void mqtt_subscribe_topic(const char *topic) {
    for (size_t i = 0; i < MAX_MQTT_SUBS; i++) {
        if (g_mqtt_subs[i].used && strcmp(g_mqtt_subs[i].topic, topic) == 0) {
            g_mqtt_subs[i].refcount++;
            /* Re-send SUBSCRIBE so broker delivers any retained payload */
            mqtt_send_sub_wire(topic);
            return;
        }
    }
    for (size_t i = 0; i < MAX_MQTT_SUBS; i++) {
        if (!g_mqtt_subs[i].used) {
            g_mqtt_subs[i].used = true;
            g_mqtt_subs[i].refcount = 1;
            snprintf(g_mqtt_subs[i].topic, TOPIC_MAX, "%s", topic);
            mqtt_send_sub_wire(topic);
            return;
        }
    }
}

static void mqtt_unsubscribe_topic(const char *topic) {
    for (size_t i = 0; i < MAX_MQTT_SUBS; i++) {
        if (g_mqtt_subs[i].used && strcmp(g_mqtt_subs[i].topic, topic) == 0) {
            if (--g_mqtt_subs[i].refcount <= 0) {
                g_mqtt_subs[i].used = false;
                mqtt_send_unsub_wire(topic);
            }
            return;
        }
    }
}

static void mqtt_publish_msg(const char *topic, const char *payload, size_t plen,
                             uint8_t qos, bool retain) {
    if (!g_mqtt_connected) return;
    if (plen > 8192) plen = 8192;
    uint8_t b[TOPIC_MAX + 8 + 8192];
    size_t pos = 0;
    mqtt_put_str(b, &pos, topic);
    if (qos > 0) {
        uint16_t pid = g_mqtt_pkt_id++;
        if (pid == 0) pid = g_mqtt_pkt_id++;
        b[pos++] = (uint8_t)(pid >> 8);
        b[pos++] = (uint8_t)(pid & 0xFF);
    }
    if (plen > 0) {
        memcpy(b + pos, payload, plen);
        pos += plen;
    }
    uint8_t hdr = (uint8_t)(0x30 | ((qos & 3u) << 1) | (retain ? 1u : 0u));
    mqtt_send_packet(hdr, b, pos);
    g_vm.mqtt_published++;
}

static void mqtt_close(void) {
    if (g_mqtt_fd >= 0) {
        close(g_mqtt_fd);
        g_mqtt_fd = -1;
    }
    g_mqtt_connected = false;
    g_mqtt_rx_len = 0;
    g_mqtt_tx_len = 0;
    g_mqtt_next_reconnect_ms = mono_ms() + 200;
}

static void mqtt_try_connect(void) {
    if (g_mqtt_fd >= 0) return;
    if (mono_ms() < g_mqtt_next_reconnect_ms) return;

    struct addrinfo hints, *res = NULL;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    char port_s[16];
    snprintf(port_s, sizeof(port_s), "%d", g_mqtt_port);
    if (getaddrinfo(g_mqtt_host, port_s, &hints, &res) != 0 || !res) {
        g_mqtt_next_reconnect_ms = mono_ms() + 500;
        return;
    }
    int fd = socket(res->ai_family, res->ai_socktype, res->ai_protocol);
    if (fd < 0) { freeaddrinfo(res); return; }
    int one = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL, 0) | O_NONBLOCK);
    int rc = connect(fd, res->ai_addr, res->ai_addrlen);
    freeaddrinfo(res);
    if (rc < 0 && errno != EINPROGRESS) {
        close(fd);
        g_mqtt_next_reconnect_ms = mono_ms() + 250;
        return;
    }
    g_mqtt_fd = fd;
    g_mqtt_rx_len = 0;
    g_mqtt_tx_len = 0;
    mqtt_send_connect();
}

static void mqtt_flush_tx(void) {
    if (g_mqtt_fd < 0 || g_mqtt_tx_len == 0) return;
    ssize_t n = send(g_mqtt_fd, g_mqtt_tx, g_mqtt_tx_len, MSG_NOSIGNAL);
    if (n > 0) {
        memmove(g_mqtt_tx, g_mqtt_tx + n, g_mqtt_tx_len - (size_t)n);
        g_mqtt_tx_len -= (size_t)n;
    } else if (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK) {
        mqtt_close();
    }
}

static void mqtt_on_connected(void) {
    g_mqtt_connected = true;
    mqtt_send_sub_wire("homeassistant/+/+/config");
    mqtt_send_sub_wire("homeassistant/+/+/+/config");
    for (size_t i = 0; i < MAX_MQTT_SUBS; i++) {
        if (g_mqtt_subs[i].used) mqtt_send_sub_wire(g_mqtt_subs[i].topic);
    }
    mqtt_publish_msg("homeassistant/status", "online", 6, 0, false);
}

static size_t g_mqtt_skip_bytes = 0;

static void mqtt_process_rx(void) {
    size_t pos = 0;
    while (pos < g_mqtt_rx_len) {
        if (g_mqtt_skip_bytes > 0) {
            size_t avail = g_mqtt_rx_len - pos;
            size_t drop = avail < g_mqtt_skip_bytes ? avail : g_mqtt_skip_bytes;
            pos += drop;
            g_mqtt_skip_bytes -= drop;
            continue;
        }
        if (pos + 2 > g_mqtt_rx_len) break;
        uint8_t hdr = g_mqtt_rx[pos];
        size_t mult = 1, remlen = 0, idx = pos + 1;
        bool complete = false;
        while (idx < g_mqtt_rx_len && idx < pos + 5) {
            uint8_t b = g_mqtt_rx[idx++];
            remlen += (size_t)(b & 0x7F) * mult;
            if ((b & 0x80) == 0) { complete = true; break; }
            mult *= 128;
        }
        if (!complete) break;
        if (remlen > MQTT_BUF_CAP - 5) {
            /* Packet exceeds static RX buffer; drain & discard cleanly without disconnect loop */
            size_t have = g_mqtt_rx_len - idx;
            if (have >= remlen) {
                pos = idx + remlen;
            } else {
                g_mqtt_skip_bytes = remlen - have;
                pos = g_mqtt_rx_len;
            }
            continue;
        }
        if (idx + remlen > g_mqtt_rx_len) break;

        uint8_t ptype = hdr >> 4;
        const uint8_t *body = g_mqtt_rx + idx;
        if (ptype == 2 && remlen >= 2) { /* CONNACK */
            if (body[1] == 0) mqtt_on_connected();
            else { mqtt_close(); return; }
        } else if (ptype == 3 && remlen >= 2) { /* PUBLISH */
            uint8_t qos = (hdr >> 1) & 3u;
            uint16_t tlen = (uint16_t)(((uint16_t)body[0] << 8) | body[1]);
            size_t off = 2 + tlen;
            if (off <= remlen) {
                char topic[TOPIC_MAX];
                size_t tc = tlen < TOPIC_MAX - 1 ? tlen : TOPIC_MAX - 1;
                memcpy(topic, body + 2, tc);
                topic[tc] = '\0';
                if (qos > 0 && off + 2 <= remlen) {
                    uint8_t ack[2] = {body[off], body[off + 1]};
                    if (qos == 1) mqtt_send_packet(0x40, ack, 2); /* PUBACK */
                    off += 2;
                }
                size_t plen = remlen - off;
                char *pl = (char *)malloc(plen + 1);
                if (pl) {
                    memcpy(pl, body + off, plen);
                    pl[plen] = '\0';
                    handle_mqtt_message(topic, pl, plen);
                    free(pl);
                }
            }
        }
        pos = idx + remlen;
    }
    if (pos > 0) {
        memmove(g_mqtt_rx, g_mqtt_rx + pos, g_mqtt_rx_len - pos);
        g_mqtt_rx_len -= pos;
    }
}

static void mqtt_handle_read(void) {
    if (g_mqtt_fd < 0) return;
    if (g_mqtt_rx_len >= MQTT_BUF_CAP) { mqtt_close(); g_mqtt_skip_bytes = 0; return; }
    ssize_t n = recv(g_mqtt_fd, g_mqtt_rx + g_mqtt_rx_len,
                     MQTT_BUF_CAP - g_mqtt_rx_len, 0);
    if (n > 0) {
        g_mqtt_rx_len += (size_t)n;
        mqtt_process_rx();
    } else if (n == 0 || (errno != EAGAIN && errno != EWOULDBLOCK)) {
        mqtt_close();
        g_mqtt_skip_bytes = 0;
    }
}

/* =========================================================================
 * 9. HTTP/1.1 + RFC 6455 WebSocket Server
 * ========================================================================= */

#define MAX_CLIENTS     32
#define CLIENT_RX_CAP   65536
#define MAX_WS_SUBS     8

typedef struct {
    bool   used;
    long   id;
    char   event_type[64]; /* empty = all events */
} WsSub;

typedef struct {
    bool     used;
    int      fd;
    bool     is_ws;
    bool     ws_authed;
    uint64_t last_active_ms;
    uint8_t *rx;
    size_t   rx_len;
    size_t   rx_cap;
    uint8_t *tx;
    size_t   tx_len;
    size_t   tx_cap;
    bool     close_after_tx;
    WsSub    subs[MAX_WS_SUBS];
} Client;

static Client g_clients[MAX_CLIENTS];

static void client_close(Client *c) {
    if (c->fd >= 0) close(c->fd);
    free(c->rx);
    free(c->tx);
    memset(c, 0, sizeof(*c));
    c->fd = -1;
}

static void client_queue_tx(Client *c, const void *data, size_t len) {
    if (!c->used || len == 0) return;
    if (c->tx_len + len > c->tx_cap) {
        size_t ncap = c->tx_cap ? c->tx_cap * 2 : 4096;
        while (ncap < c->tx_len + len) ncap *= 2;
        uint8_t *nb = (uint8_t *)realloc(c->tx, ncap);
        if (!nb) return;
        c->tx = nb;
        c->tx_cap = ncap;
    }
    memcpy(c->tx + c->tx_len, data, len);
    c->tx_len += len;
}

static void client_flush_tx(Client *c) {
    if (!c->used || c->tx_len == 0) return;
    ssize_t n = send(c->fd, c->tx, c->tx_len, MSG_NOSIGNAL);
    if (n > 0) {
        memmove(c->tx, c->tx + n, c->tx_len - (size_t)n);
        c->tx_len -= (size_t)n;
        if (c->tx_len == 0 && c->close_after_tx) client_close(c);
    } else if (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK) {
        client_close(c);
    }
}

static void ws_send_frame(Client *c, uint8_t opcode, const void *data, size_t len) {
    uint8_t hdr[10];
    size_t hlen = 0;
    hdr[hlen++] = (uint8_t)(0x80 | (opcode & 0x0F));
    if (len < 126) {
        hdr[hlen++] = (uint8_t)len;
    } else if (len < 65536) {
        hdr[hlen++] = 126;
        hdr[hlen++] = (uint8_t)(len >> 8);
        hdr[hlen++] = (uint8_t)(len & 0xFF);
    } else {
        hdr[hlen++] = 127;
        for (int i = 7; i >= 0; i--)
            hdr[hlen++] = (uint8_t)((len >> (i * 8)) & 0xFF);
    }
    client_queue_tx(c, hdr, hlen);
    client_queue_tx(c, data, len);
}

static void ws_send_text(Client *c, const char *txt) {
    ws_send_frame(c, 0x1, txt, strlen(txt));
}

static void ws_broadcast_event(const char *event_type, const char *data_json,
                               const char *origin, const char *ts,
                               const char *ctx_id, const char *ctx_parent,
                               const char *ctx_user) {
    for (int i = 0; i < MAX_CLIENTS; i++) {
        Client *c = &g_clients[i];
        if (!c->used || !c->is_ws || !c->ws_authed) continue;
        for (int s = 0; s < MAX_WS_SUBS; s++) {
            if (!c->subs[s].used) continue;
            if (c->subs[s].event_type[0] &&
                strcmp(c->subs[s].event_type, event_type) != 0) continue;
            StrBuf sb;
            sb_init_heap(&sb, 512);
            sb_printf(&sb, "{\"id\":%ld,\"type\":\"event\",\"event\":{\"event_type\":",
                      c->subs[s].id);
            sb_json_str(&sb, event_type);
            sb_append(&sb, ",\"data\":");
            sb_append(&sb, data_json);
            sb_append(&sb, ",\"origin\":");
            sb_json_str(&sb, origin);
            sb_append(&sb, ",\"time_fired\":");
            sb_json_str(&sb, ts);
            sb_append(&sb, ",\"context\":{\"id\":");
            sb_json_str(&sb, ctx_id);
            sb_append(&sb, ",\"parent_id\":");
            sb_json_opt_str(&sb, ctx_parent);
            sb_append(&sb, ",\"user_id\":");
            sb_json_opt_str(&sb, ctx_user);
            sb_append(&sb, "}}}");
            ws_send_text(c, sb.buf);
            sb_free(&sb);
        }
    }
}

static void ws_handle_json(Client *c, const char *msg) {
    char type[64] = "";
    if (!j_get_str(msg, "type", type, sizeof(type))) return;

    if (!c->ws_authed) {
        if (strcmp(type, "auth") == 0) {
            char tok[128] = "";
            if (j_get_str(msg, "access_token", tok, sizeof(tok)) &&
                strcmp(tok, g_token) == 0) {
                c->ws_authed = true;
                ws_send_text(c, "{\"type\":\"auth_ok\",\"ha_version\":\"marge-forth-0.1\"}");
            } else {
                ws_send_text(c, "{\"type\":\"auth_invalid\",\"message\":\"Invalid access token\"}");
                c->close_after_tx = true;
            }
        }
        return;
    }

    long wid = 0;
    j_get_int(msg, "id", &wid);

    if (strcmp(type, "ping") == 0) {
        char buf[64];
        snprintf(buf, sizeof(buf), "{\"id\":%ld,\"type\":\"pong\"}", wid);
        ws_send_text(c, buf);
    } else if (strcmp(type, "subscribe_events") == 0) {
        char et[64] = "";
        j_get_str(msg, "event_type", et, sizeof(et));
        for (int s = 0; s < MAX_WS_SUBS; s++) {
            if (!c->subs[s].used) {
                c->subs[s].used = true;
                c->subs[s].id = wid;
                snprintf(c->subs[s].event_type, sizeof(c->subs[s].event_type), "%s", et);
                break;
            }
        }
        char buf[96];
        snprintf(buf, sizeof(buf),
                 "{\"id\":%ld,\"type\":\"result\",\"success\":true,\"result\":null}", wid);
        ws_send_text(c, buf);
    } else if (strcmp(type, "unsubscribe_events") == 0) {
        long sid = 0;
        j_get_int(msg, "subscription", &sid);
        for (int s = 0; s < MAX_WS_SUBS; s++) {
            if (c->subs[s].used && c->subs[s].id == sid) c->subs[s].used = false;
        }
        char buf[96];
        snprintf(buf, sizeof(buf),
                 "{\"id\":%ld,\"type\":\"result\",\"success\":true,\"result\":null}", wid);
        ws_send_text(c, buf);
    } else if (strcmp(type, "get_states") == 0) {
        StrBuf sb;
        sb_init_heap(&sb, 2048);
        sb_printf(&sb, "{\"id\":%ld,\"type\":\"result\",\"success\":true,\"result\":[", wid);
        bool first = true;
        for (size_t i = 0; i < VM_MAX_ENTITIES; i++) {
            if (!g_vm.entities[i].used) continue;
            if (!first) sb_append_char(&sb, ',');
            serialize_entity(&g_vm.entities[i], &sb);
            first = false;
        }
        sb_append(&sb, "]}");
        ws_send_text(c, sb.buf);
        sb_free(&sb);
    } else if (strcmp(type, "call_service") == 0) {
        char domain[64] = "", service[64] = "";
        j_get_str(msg, "domain", domain, sizeof(domain));
        j_get_str(msg, "service", service, sizeof(service));
        /* Build merged body from service_data + target */
        StrBuf bsb;
        sb_init_heap(&bsb, 512);
        sb_append_char(&bsb, '{');
        bool any = false;
        const char *sd = j_obj_get(msg, "service_data");
        if (sd && *sd == '{') {
            const char *sde = j_skip_val(sd);
            if (sde && sde > sd + 2) {
                /* Strip outer braces if non-empty */
                const char *inner = j_ws(sd + 1);
                if (*inner != '}') {
                    sb_append_n(&bsb, inner, (size_t)((sde - 1) - inner));
                    any = true;
                }
            }
        }
        const char *tg = j_obj_get(msg, "target");
        if (tg && *tg == '{') {
            const char *tge = j_skip_val(tg);
            if (tge) {
                if (any) sb_append_char(&bsb, ',');
                sb_append(&bsb, "\"target\":");
                sb_append_n(&bsb, tg, (size_t)(tge - tg));
            }
        }
        sb_append_char(&bsb, '}');

        char err[128] = "";
        char cid[CTX_ID_MAX];
        gen_ctx_id(cid);
        int st = call_service(domain, service, bsb.buf, cid, "", "marge_user",
                              NULL, err, sizeof(err));
        sb_free(&bsb);

        StrBuf rsb;
        sb_init_heap(&rsb, 256);
        if (st == 200) {
            sb_printf(&rsb, "{\"id\":%ld,\"type\":\"result\",\"success\":true,\"result\":{\"context\":{\"id\":", wid);
            sb_json_str(&rsb, cid);
            sb_append(&rsb, ",\"parent_id\":null,\"user_id\":\"marge_user\"}}}");
        } else {
            sb_printf(&rsb, "{\"id\":%ld,\"type\":\"result\",\"success\":false,\"error\":{\"code\":\"invalid_format\",\"message\":", wid);
            sb_json_str(&rsb, err[0] ? err : "Service call failed");
            sb_append(&rsb, "}}");
        }
        ws_send_text(c, rsb.buf);
        sb_free(&rsb);
    }
}

static void ws_process_rx(Client *c) {
    while (c->used && c->rx_len >= 2) {
        uint8_t b0 = c->rx[0], b1 = c->rx[1];
        uint8_t opcode = b0 & 0x0F;
        bool masked = (b1 & 0x80) != 0;
        uint64_t plen = b1 & 0x7F;
        size_t off = 2;
        if (plen == 126) {
            if (c->rx_len < 4) return;
            plen = ((uint64_t)c->rx[2] << 8) | c->rx[3];
            off = 4;
        } else if (plen == 127) {
            if (c->rx_len < 10) return;
            plen = 0;
            for (int i = 0; i < 8; i++) plen = (plen << 8) | c->rx[2 + i];
            off = 10;
        }
        /* Reject oversized or wrap-around WebSocket frame lengths before allocation */
        if (plen > CLIENT_RX_CAP) {
            client_close(c);
            return;
        }
        uint8_t mask[4] = {0, 0, 0, 0};
        if (masked) {
            if (c->rx_len < off + 4) return;
            memcpy(mask, c->rx + off, 4);
            off += 4;
        }
        if (c->rx_len < off || c->rx_len - off < (size_t)plen) return;

        size_t frame_len = (size_t)plen;
        char *payload = (char *)malloc(frame_len + 1);
        if (!payload) {
            client_close(c);
            return;
        }
        for (size_t i = 0; i < frame_len; i++)
            payload[i] = (char)(c->rx[off + i] ^ (masked ? mask[i & 3] : 0));
        payload[frame_len] = '\0';
        if (opcode == 0x1) {
            ws_handle_json(c, payload);
        } else if (opcode == 0x9) {
            ws_send_frame(c, 0xA, payload, frame_len); /* PONG */
        } else if (opcode == 0x8) {
            ws_send_frame(c, 0x8, "", 0);
            c->close_after_tx = true;
        }
        free(payload);
        if (!c->used) return;
        size_t total = off + frame_len;
        memmove(c->rx, c->rx + total, c->rx_len - total);
        c->rx_len -= total;
    }
}

/* ---- HTTP response helper & telemetry ---- */

static void http_send(Client *c, int status, const char *ctype,
                      const char *body, size_t blen) {
    const char *reason = "OK";
    if (status == 201) reason = "Created";
    else if (status == 400) reason = "Bad Request";
    else if (status == 401) reason = "Unauthorized";
    else if (status == 404) reason = "Not Found";
    else if (status == 405) reason = "Method Not Allowed";

    char hdr[512];
    int hlen = snprintf(hdr, sizeof(hdr),
                        "HTTP/1.1 %d %s\r\n"
                        "Content-Type: %s\r\n"
                        "Content-Length: %zu\r\n"
                        "Connection: keep-alive\r\n\r\n",
                        status, reason, ctype, blen);
    client_queue_tx(c, hdr, (size_t)hlen);
    if (blen > 0) client_queue_tx(c, body, blen);
}

static void http_send_json(Client *c, int status, const char *json) {
    http_send(c, status, "application/json", json, strlen(json));
}

static long read_proc_rss_kb(void) {
    FILE *fp = fopen("/proc/self/status", "r");
    if (!fp) return 0;
    char line[256];
    long rss = 0;
    while (fgets(line, sizeof(line), fp)) {
        if (strncmp(line, "VmRSS:", 6) == 0) {
            sscanf(line + 6, "%ld", &rss);
            break;
        }
    }
    fclose(fp);
    return rss;
}

static size_t read_binary_bytes(void) {
    struct stat st;
    if (stat("/proc/self/exe", &st) == 0) return (size_t)st.st_size;
    return 0;
}

static void send_forth_stats(Client *c) {
    size_t ent_cnt = 0, mq_cnt = 0, task_cnt = 0;
    for (size_t i = 0; i < VM_MAX_ENTITIES; i++)
        if (g_vm.entities[i].used) ent_cnt++;
    for (size_t i = 0; i < VM_MAX_MQTT_ENTS; i++)
        if (g_vm.mqtt_ents[i].used) mq_cnt++;
    for (size_t i = 0; i < VM_MAX_TASKS; i++)
        if (g_vm.tasks[i].active) task_cnt++;

    /* Exact bare-metal active RAM accounting */
    size_t ram_entities_bytes = ent_cnt * sizeof(Entity);
    size_t ram_mqtt_bytes     = mq_cnt * sizeof(MqttEntity);
    size_t ram_autos_bytes    = (size_t)g_vm.n_autos * sizeof(ForthAuto);
    size_t ram_tasks_bytes    = (task_cnt > 0 ? task_cnt : 1) * sizeof(ForthTask);
    size_t ram_active_bytes   = ram_entities_bytes + ram_mqtt_bytes +
                                ram_autos_bytes + ram_tasks_bytes;

    /* Compact bare-metal MCU estimate (packed 64B state + 32B task frames) */
    size_t bare_metal_ram_bytes =
        g_vm.rom_total_bytes +
        ent_cnt * 128u +
        mq_cnt * 160u +
        (size_t)g_vm.n_autos * 48u +
        (size_t)g_vm.n_triggers * 32u +
        (task_cnt > 0 ? task_cnt : 1) * 192u;

    StrBuf sb;
    sb_init_heap(&sb, 1024);
    sb_printf(&sb,
        "{"
        "\"engine\":\"marge-forth\","
        "\"binary_bytes\":%zu,"
        "\"rss_kb\":%ld,"
        "\"vm_arena_bytes\":%zu,"
        "\"rom_total_bytes\":%u,"
        "\"rom_code_bytes\":%u,"
        "\"rom_string_bytes\":%u,"
        "\"ram_active_bytes\":%zu,"
        "\"bare_metal_ram_bytes\":%zu,"
        "\"entities_count\":%zu,"
        "\"mqtt_entities_count\":%zu,"
        "\"automations_count\":%u,"
        "\"triggers_count\":%u,"
        "\"active_tasks\":%zu,"
        "\"ops_executed\":%llu,"
        "\"stack_high_water\":%u,"
        "\"state_changes\":%llu,"
        "\"events_fired\":%llu,"
        "\"mqtt_published\":%llu"
        "}",
        read_binary_bytes(),
        read_proc_rss_kb(),
        sizeof(MargeVm),
        g_vm.rom_total_bytes,
        (unsigned)g_vm.code_len,
        g_vm.str_pool_bytes,
        ram_active_bytes,
        bare_metal_ram_bytes,
        ent_cnt,
        mq_cnt,
        (unsigned)g_vm.n_autos,
        (unsigned)g_vm.n_triggers,
        task_cnt,
        (unsigned long long)g_vm.ops_executed,
        g_vm.stack_high_water,
        (unsigned long long)g_vm.state_changes,
        (unsigned long long)g_vm.events_fired,
        (unsigned long long)g_vm.mqtt_published);
    http_send_json(c, 200, sb.buf);
    sb_free(&sb);
}

static bool header_value(const char *hdrs, size_t hlen, const char *name,
                         char *out, size_t cap) {
    size_t nlen = strlen(name);
    const char *p = hdrs;
    const char *end = hdrs + hlen;
    while (p < end) {
        const char *eol = strstr(p, "\r\n");
        if (!eol || eol > end) break;
        if ((size_t)(eol - p) > nlen + 1 && p[nlen] == ':') {
            bool match = true;
            for (size_t i = 0; i < nlen; i++) {
                if (tolower((unsigned char)p[i]) != tolower((unsigned char)name[i])) {
                    match = false;
                    break;
                }
            }
            if (match) {
                const char *v = p + nlen + 1;
                while (v < eol && (*v == ' ' || *v == '\t')) v++;
                size_t vl = (size_t)(eol - v);
                if (vl >= cap) vl = cap - 1;
                memcpy(out, v, vl);
                out[vl] = '\0';
                return true;
            }
        }
        p = eol + 2;
    }
    return false;
}

static void handle_http_request(Client *c, const char *method, const char *path,
                                const char *hdrs, size_t hlen,
                                const char *body, size_t blen) {
    /* Strip query string */
    char clean_path[256];
    const char *q = strchr(path, '?');
    size_t plen = q ? (size_t)(q - path) : strlen(path);
    if (plen >= sizeof(clean_path)) plen = sizeof(clean_path) - 1;
    memcpy(clean_path, path, plen);
    clean_path[plen] = '\0';

    /* WebSocket upgrade */
    if (strcmp(method, "GET") == 0 && strcmp(clean_path, "/api/websocket") == 0) {
        char ws_key[128] = "";
        if (!header_value(hdrs, hlen, "Sec-WebSocket-Key", ws_key, sizeof(ws_key))) {
            http_send_json(c, 400, "{\"message\":\"Missing Sec-WebSocket-Key\"}");
            return;
        }
        char concat[192];
        snprintf(concat, sizeof(concat), "%s258EAFA5-E914-47DA-95CA-C5AB0DC85B11", ws_key);
        uint8_t digest[20];
        sha1_digest((const uint8_t *)concat, strlen(concat), digest);
        char accept[64];
        base64_encode(digest, 20, accept);

        char resp[256];
        int rlen = snprintf(resp, sizeof(resp),
                            "HTTP/1.1 101 Switching Protocols\r\n"
                            "Upgrade: websocket\r\n"
                            "Connection: Upgrade\r\n"
                            "Sec-WebSocket-Accept: %s\r\n\r\n",
                            accept);
        client_queue_tx(c, resp, (size_t)rlen);
        c->is_ws = true;
        c->ws_authed = false;
        ws_send_text(c, "{\"type\":\"auth_required\",\"ha_version\":\"marge-forth-0.1\"}");
        return;
    }

    /* Bearer token check */
    char auth[192] = "";
    char expected[160];
    snprintf(expected, sizeof(expected), "Bearer %s", g_token);
    if (!header_value(hdrs, hlen, "Authorization", auth, sizeof(auth)) ||
        strcmp(auth, expected) != 0) {
        http_send(c, 401, "text/plain", "401: Unauthorized", 17);
        return;
    }

    /* Authenticated telemetry endpoints */
    if (strcmp(method, "GET") == 0 && strcmp(clean_path, "/api/forth/stats") == 0) {
        send_forth_stats(c);
        return;
    }
    if (strcmp(method, "GET") == 0 && strcmp(clean_path, "/api/forth/listing") == 0) {
        http_send(c, 200, "text/plain; charset=utf-8", g_listing_buf, g_listing_len);
        return;
    }

    /* Routes */
    if (strcmp(method, "GET") == 0 && strcmp(clean_path, "/api/") == 0) {
        http_send_json(c, 200, "{\"message\":\"API running.\"}");
        return;
    }
    if (strcmp(method, "GET") == 0 && strcmp(clean_path, "/api/config") == 0) {
        http_send_json(c, 200,
            "{\"state\":\"RUNNING\",\"unit_system\":{\"temperature\":\"°C\"},"
            "\"version\":\"marge-forth-0.1\"}");
        return;
    }
    if (strcmp(method, "GET") == 0 && strcmp(clean_path, "/api/states") == 0) {
        StrBuf sb;
        sb_init_heap(&sb, 2048);
        sb_append_char(&sb, '[');
        bool first = true;
        for (size_t i = 0; i < VM_MAX_ENTITIES; i++) {
            if (!g_vm.entities[i].used) continue;
            if (!first) sb_append_char(&sb, ',');
            serialize_entity(&g_vm.entities[i], &sb);
            first = false;
        }
        sb_append_char(&sb, ']');
        http_send_json(c, 200, sb.buf);
        sb_free(&sb);
        return;
    }
    if (strncmp(clean_path, "/api/states/", 12) == 0) {
        const char *eid = clean_path + 12;
        if (strcmp(method, "GET") == 0) {
            Entity *e = find_entity(eid);
            if (!e) {
                http_send_json(c, 404, "{\"message\":\"Entity not found.\"}");
                return;
            }
            StrBuf sb;
            sb_init_heap(&sb, 512);
            serialize_entity(e, &sb);
            http_send_json(c, 200, sb.buf);
            sb_free(&sb);
            return;
        }
        if (strcmp(method, "POST") == 0) {
            if (!valid_entity_id(eid)) {
                http_send_json(c, 400, "{\"message\":\"Invalid entity ID specified.\"}");
                return;
            }
            if (blen == 0 || !j_valid_object(body)) {
                http_send_json(c, 400, "{\"message\":\"State data should be a JSON object.\"}");
                return;
            }
            const char *sv = j_obj_get(body, "state");
            if (!sv || strncmp(sv, "null", 4) == 0) {
                http_send_json(c, 400, "{\"message\":\"No state specified.\"}");
                return;
            }
            char state_s[512];
            if (!j_scalar_to_str(sv, state_s, sizeof(state_s), true)) {
                http_send_json(c, 400, "{\"message\":\"Invalid state specified.\"}");
                return;
            }
            if (utf8_char_count(state_s) > 255) {
                http_send_json(c, 400, "{\"message\":\"Invalid state specified.\"}");
                return;
            }
            char attrs_raw[ATTRS_MAX] = "{}";
            const char *av = j_obj_get(body, "attributes");
            if (av && *av == '{') {
                const char *ae = j_skip_val(av);
                if (ae) {
                    size_t al = (size_t)(ae - av);
                    if (al < sizeof(attrs_raw)) {
                        memcpy(attrs_raw, av, al);
                        attrs_raw[al] = '\0';
                    }
                }
            }
            Entity *ent = NULL;
            int rc = set_state_internal(eid, state_s, attrs_raw, false,
                                        NULL, "", "marge_user", NULL, &ent);
            if (rc < 0 || !ent) {
                http_send_json(c, 400, "{\"message\":\"Entity table full.\"}");
                return;
            }
            StrBuf sb;
            sb_init_heap(&sb, 512);
            serialize_entity(ent, &sb);
            http_send_json(c, rc == 1 ? 201 : 200, sb.buf);
            sb_free(&sb);
            return;
        }
        if (strcmp(method, "DELETE") == 0) {
            if (!remove_entity(eid)) {
                http_send_json(c, 404, "{\"message\":\"Entity not found.\"}");
                return;
            }
            http_send_json(c, 200, "{\"message\":\"Entity removed.\"}");
            return;
        }
    }
    if (strcmp(method, "POST") == 0 && strncmp(clean_path, "/api/services/", 14) == 0) {
        const char *rest = clean_path + 14;
        const char *sl = strchr(rest, '/');
        if (!sl) {
            http_send_json(c, 400, "{\"message\":\"Invalid service path.\"}");
            return;
        }
        char domain[64], service[64];
        size_t dl = (size_t)(sl - rest);
        if (dl >= sizeof(domain)) dl = sizeof(domain) - 1;
        memcpy(domain, rest, dl);
        domain[dl] = '\0';
        snprintf(service, sizeof(service), "%s", sl + 1);

        StrBuf changed;
        sb_init_heap(&changed, 512);
        char err[128] = "";
        int st = call_service(domain, service, blen ? body : "{}", NULL, "", "marge_user",
                              &changed, err, sizeof(err));
        if (st == 200) {
            http_send_json(c, 200, changed.buf);
        } else {
            StrBuf esb;
            sb_init_heap(&esb, 192);
            sb_append(&esb, "{\"message\":");
            sb_json_str(&esb, err[0] ? err : "Service call failed");
            sb_append_char(&esb, '}');
            http_send_json(c, st, esb.buf);
            sb_free(&esb);
        }
        sb_free(&changed);
        return;
    }
    if (strcmp(method, "POST") == 0 && strncmp(clean_path, "/api/events/", 12) == 0) {
        const char *etype = clean_path + 12;
        char canon_data[ATTRS_MAX] = "{}";
        if (blen > 0 && j_valid_object(body)) {
            StrBuf csb;
            sb_init_fixed(&csb, canon_data, sizeof(canon_data));
            if (!j_canonicalize_obj(body, &csb)) strcpy(canon_data, "{}");
        }
        char ts[TS_STR_MAX], cid[CTX_ID_MAX];
        format_ts_utc(now_ns(), ts);
        gen_ctx_id(cid);
        g_vm.events_fired++;
        ws_broadcast_event(etype, canon_data, "REMOTE", ts, cid, "", "marge_user");
        vm_on_event(etype, cid);

        char msg[256];
        snprintf(msg, sizeof(msg), "Event %.200s fired.", etype);
        StrBuf rsb;
        sb_init_heap(&rsb, 320);
        sb_append(&rsb, "{\"message\":");
        sb_json_str(&rsb, msg);
        sb_append_char(&rsb, '}');
        http_send_json(c, 200, rsb.buf);
        sb_free(&rsb);
        return;
    }
    if (strcmp(method, "POST") == 0 &&
        strcmp(clean_path, "/api/oracle_clock/advance") == 0) {
        if (!g_test_clock_enabled) {
            http_send_json(c, 404, "{\"message\":\"404: Not Found\"}");
            return;
        }
        double secs = 0.0;
        if (blen > 0 && j_get_double(body, "seconds", &secs) && secs > 0.0) {
            g_clock_offset_ns += (int64_t)(secs * 1e9);
            vm_tick_timers();
        }
        char ts[TS_STR_MAX], resp[128];
        format_ts_utc(now_ns(), ts);
        snprintf(resp, sizeof(resp), "{\"now\":\"%s\"}", ts);
        http_send_json(c, 200, resp);
        return;
    }

    http_send_json(c, 404, "{\"message\":\"404: Not Found\"}");
}

static bool parse_strict_content_length(const char *s, size_t *out) {
    if (!s) return false;
    while (*s == ' ' || *s == '\t') s++;
    if (*s < '0' || *s > '9') return false;
    uint64_t v = 0;
    while (*s >= '0' && *s <= '9') {
        uint64_t d = (uint64_t)(*s - '0');
        if (v > (uint64_t)CLIENT_RX_CAP) {
            *out = CLIENT_RX_CAP + 1;
            return true;
        }
        v = v * 10u + d;
        s++;
    }
    while (*s == ' ' || *s == '\t') s++;
    if (*s != '\0') return false;
    *out = (size_t)v;
    return true;
}

static void http_process_rx(Client *c) {
    while (c->used && !c->is_ws && c->rx_len > 0) {
        /* Find end of HTTP headers */
        char *end = NULL;
        for (size_t i = 0; i + 3 < c->rx_len; i++) {
            if (c->rx[i] == '\r' && c->rx[i + 1] == '\n' &&
                c->rx[i + 2] == '\r' && c->rx[i + 3] == '\n') {
                end = (char *)(c->rx + i);
                break;
            }
        }
        if (!end) return;
        size_t hdr_len = (size_t)(end - (char *)c->rx) + 2; /* include last \r\n */
        size_t body_off = hdr_len + 2;

        /* Parse Content-Length strictly (no negative, no overflow, bounded) */
        char cl_str[32] = "";
        size_t content_len = 0;
        if (header_value((const char *)c->rx, hdr_len, "Content-Length", cl_str, sizeof(cl_str))) {
            if (!parse_strict_content_length(cl_str, &content_len)) {
                http_send(c, 400, "text/plain", "400: Bad Request", 16);
                c->close_after_tx = true;
                c->rx_len = 0;
                return;
            }
            if (content_len > CLIENT_RX_CAP || body_off > CLIENT_RX_CAP ||
                content_len > CLIENT_RX_CAP - body_off) {
                http_send(c, 413, "text/plain", "413: Payload Too Large", 22);
                c->close_after_tx = true;
                c->rx_len = 0;
                return;
            }
        }
        if (c->rx_len < body_off || c->rx_len - body_off < content_len) return;

        /* Parse request line */
        char method[16] = "", path[256] = "";
        const char *line_end = strstr((const char *)c->rx, "\r\n");
        if (line_end) {
            sscanf((const char *)c->rx, "%15s %255s", method, path);
        }

        char *body_copy = (char *)malloc(content_len + 1);
        if (!body_copy) { client_close(c); return; }
        if (content_len > 0) memcpy(body_copy, c->rx + body_off, content_len);
        body_copy[content_len] = '\0';
        handle_http_request(c, method, path, (const char *)c->rx, hdr_len,
                            body_copy, content_len);
        free(body_copy);
        if (!c->used) return;

        size_t total = body_off + content_len;
        memmove(c->rx, c->rx + total, c->rx_len - total);
        c->rx_len -= total;
        if (c->is_ws && c->rx_len > 0) ws_process_rx(c);
    }
}

static void client_handle_read(Client *c) {
    uint8_t tmp[4096];
    ssize_t n = recv(c->fd, tmp, sizeof(tmp), 0);
    if (n <= 0) {
        if (n == 0 || (errno != EAGAIN && errno != EWOULDBLOCK)) client_close(c);
        return;
    }
    c->last_active_ms = mono_ms();
    if (c->rx_len + (size_t)n > c->rx_cap) {
        size_t ncap = c->rx_cap ? c->rx_cap * 2 : 8192;
        while (ncap < c->rx_len + (size_t)n) ncap *= 2;
        if (ncap > CLIENT_RX_CAP) { client_close(c); return; }
        uint8_t *nb = (uint8_t *)realloc(c->rx, ncap);
        if (!nb) { client_close(c); return; }
        c->rx = nb;
        c->rx_cap = ncap;
    }
    memcpy(c->rx + c->rx_len, tmp, (size_t)n);
    c->rx_len += (size_t)n;

    if (c->is_ws) ws_process_rx(c);
    else http_process_rx(c);
}

/* =========================================================================
 * 10. Main Event Loop
 * ========================================================================= */

static void parse_env(void) {
    const char *v;
    if ((v = getenv("MARGE_TOKEN")) && v[0])
        snprintf(g_token, sizeof(g_token), "%s", v);
    if ((v = getenv("MARGE_HTTP_HOST")) && v[0])
        snprintf(g_http_host, sizeof(g_http_host), "%s", v);
    if ((v = getenv("MARGE_HTTP_PORT")) && v[0])
        g_http_port = atoi(v);
    if ((v = getenv("MARGE_MQTT_HOST")) && v[0])
        snprintf(g_mqtt_host, sizeof(g_mqtt_host), "%s", v);
    if ((v = getenv("MARGE_MQTT_PORT")) && v[0])
        g_mqtt_port = atoi(v);
    if ((v = getenv("MARGE_FORTH_IMAGE")) && v[0])
        snprintf(g_image_path, sizeof(g_image_path), "%s", v);
    if ((v = getenv("MARGE_FORTH_LISTING")) && v[0])
        snprintf(g_listing_path, sizeof(g_listing_path), "%s", v);
    if ((v = getenv("MARGE_TEST_CLOCK")) && v[0]) {
        if (strcmp(v, "advanceable") == 0) {
            g_test_clock_enabled = true;
        } else if (strncmp(v, "advanceable+", 12) == 0) {
            g_test_clock_enabled = true;
            double off_s = strtod(v + 12, NULL);
            g_clock_offset_ns = (int64_t)(off_s * 1e9);
        }
    }
}

static int start_http_listener(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL, 0) | O_NONBLOCK);

    struct sockaddr_in addr;
    memset(&addr, 0, sizeof(addr));
    addr.sin_family = AF_INET;
    addr.sin_port = htons((uint16_t)g_http_port);
    if (inet_pton(AF_INET, g_http_host, &addr.sin_addr) != 1)
        addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        perror("bind");
        close(fd);
        return -1;
    }
    if (listen(fd, 128) < 0) {
        perror("listen");
        close(fd);
        return -1;
    }
    return fd;
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    signal(SIGINT, on_signal);
    signal(SIGTERM, on_signal);

    for (int i = 0; i < MAX_CLIENTS; i++) g_clients[i].fd = -1;

    parse_env();
    if (!load_mfb_image(g_image_path)) return 1;
    load_listing_file(g_listing_path);

    int listen_fd = start_http_listener();
    if (listen_fd < 0) return 1;

    fprintf(stderr,
            "marge-forth listening on %s:%d (mqtt %s:%d, rom=%uB, code=%uB, autos=%u, arena=%zuB)\n",
            g_http_host, g_http_port, g_mqtt_host, g_mqtt_port,
            g_vm.rom_total_bytes, (unsigned)g_vm.code_len,
            (unsigned)g_vm.n_autos, sizeof(MargeVm));

    while (!g_stop) {
        mqtt_try_connect();
        vm_tick_timers();

        /* Evict idle non-WebSocket HTTP sockets (defeats Slowloris lockout) */
        uint64_t now_m = mono_ms();
        for (int i = 0; i < MAX_CLIENTS; i++) {
            if (g_clients[i].used && !g_clients[i].is_ws &&
                now_m - g_clients[i].last_active_ms > 5000ULL) {
                client_close(&g_clients[i]);
            }
        }

        /* MQTT keepalive ping every 25s */
        if (g_mqtt_connected && now_m - g_mqtt_last_tx_ms > 25000ULL) {
            mqtt_send_packet(0xC0, NULL, 0); /* PINGREQ */
        }

        struct pollfd pfds[MAX_CLIENTS + 2];
        int map[MAX_CLIENTS + 2];
        int nfds = 0;

        pfds[nfds].fd = listen_fd;
        pfds[nfds].events = POLLIN;
        map[nfds++] = -1;

        if (g_mqtt_fd >= 0) {
            pfds[nfds].fd = g_mqtt_fd;
            pfds[nfds].events = POLLIN | (g_mqtt_tx_len > 0 ? POLLOUT : 0);
            map[nfds++] = -2;
        }

        for (int i = 0; i < MAX_CLIENTS; i++) {
            if (!g_clients[i].used) continue;
            pfds[nfds].fd = g_clients[i].fd;
            pfds[nfds].events = POLLIN | (g_clients[i].tx_len > 0 ? POLLOUT : 0);
            map[nfds++] = i;
        }

        int timeout = vm_next_timeout_ms();
        int rc = poll(pfds, (nfds_t)nfds, timeout);
        if (rc < 0) {
            if (errno == EINTR) continue;
            break;
        }

        for (int k = 0; k < nfds; k++) {
            short re = pfds[k].revents;
            if (!re) continue;
            if (map[k] == -1) {
                if (re & POLLIN) {
                    for (;;) {
                        int cfd = accept(listen_fd, NULL, NULL);
                        if (cfd < 0) break;
                        int one = 1;
                        setsockopt(cfd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
                        fcntl(cfd, F_SETFL, fcntl(cfd, F_GETFL, 0) | O_NONBLOCK);
                        int slot = -1;
                        for (int i = 0; i < MAX_CLIENTS; i++) {
                            if (!g_clients[i].used) { slot = i; break; }
                        }
                        if (slot < 0) {
                            /* Evict oldest non-WebSocket HTTP client to prevent slot exhaustion */
                            uint64_t oldest = UINT64_MAX;
                            for (int i = 0; i < MAX_CLIENTS; i++) {
                                if (g_clients[i].used && !g_clients[i].is_ws &&
                                    g_clients[i].last_active_ms < oldest) {
                                    oldest = g_clients[i].last_active_ms;
                                    slot = i;
                                }
                            }
                            if (slot >= 0) client_close(&g_clients[slot]);
                        }
                        if (slot < 0) { close(cfd); break; }
                        memset(&g_clients[slot], 0, sizeof(Client));
                        g_clients[slot].used = true;
                        g_clients[slot].fd = cfd;
                        g_clients[slot].last_active_ms = mono_ms();
                    }
                }
            } else if (map[k] == -2) {
                if (re & (POLLERR | POLLHUP)) { mqtt_close(); continue; }
                if (re & POLLOUT) mqtt_flush_tx();
                if (re & POLLIN)  mqtt_handle_read();
                if (g_mqtt_fd >= 0 && g_mqtt_tx_len > 0) mqtt_flush_tx();
            } else {
                Client *c = &g_clients[map[k]];
                if (!c->used) continue;
                if (re & (POLLERR | POLLHUP)) { client_close(c); continue; }
                if (re & POLLOUT) client_flush_tx(c);
                if (c->used && (re & POLLIN)) client_handle_read(c);
                if (c->used && c->tx_len > 0) client_flush_tx(c);
            }
        }
        /* Flush any newly queued MQTT publishes or WS broadcasts immediately */
        if (g_mqtt_fd >= 0 && g_mqtt_tx_len > 0) mqtt_flush_tx();
        for (int i = 0; i < MAX_CLIENTS; i++) {
            if (g_clients[i].used && g_clients[i].tx_len > 0)
                client_flush_tx(&g_clients[i]);
        }
    }

    /* Clean MQTT DISCONNECT */
    if (g_mqtt_connected && g_mqtt_fd >= 0) {
        uint8_t disc[2] = {0xE0, 0x00};
        ssize_t unused = send(g_mqtt_fd, disc, 2, MSG_NOSIGNAL);
        (void)unused;
    }
    mqtt_close();
    for (int i = 0; i < MAX_CLIENTS; i++) {
        if (g_clients[i].used) client_close(&g_clients[i]);
    }
    close(listen_fd);
    return 0;
}

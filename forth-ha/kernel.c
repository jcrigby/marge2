/*
 * forth-ha/kernel.c — Minimal Zero-Malloc Forth Inner Interpreter & OS Primitives
 *
 * This C99 kernel implements ONLY the Forth language engine (dictionary,
 * cell-threaded inner interpreter, compiler, stacks, static byte arena) plus
 * thin POSIX socket/poll/clock/file primitives.
 *
 * The ENTIRE Home Assistant hub (JSON, entities, MQTT 3.1.1, MQTT Discovery,
 * HTTP/1.1 REST, RFC 6455 WebSocket, services, helpers, and automation engine)
 * is written in Forth source code under `forth-ha/src/` and compiled live
 * into the Forth dictionary at startup (~2 ms).
 */
#define _POSIX_C_SOURCE 200809L

#include <arpa/inet.h>
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <math.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* ---- Static Zero-Malloc Forth Arenas ---- */
#define FORTH_RAM_BYTES   (4u * 1024u * 1024u) /* 4 MiB linear byte RAM for hub tables & buffers */
#define FORTH_CODE_CELLS  (128u * 1024u)       /* 128K threaded code cells */
#define FORTH_MAX_WORDS   4096u
#define FORTH_DSTACK_MAX  512u
#define FORTH_RSTACK_MAX  512u
#define FORTH_CSTACK_MAX  256u
#define FORTH_NAME_MAX    48u
#define FORTH_STR_LIT_MAX 262144u

typedef int64_t cell_t;
typedef uint64_t ucell_t;

typedef struct {
    char     name[FORTH_NAME_MAX];
    uint8_t  name_len;
    uint8_t  flags;      /* bit0 = IMMEDIATE, bit1 = HIDDEN */
    uint8_t  kind;       /* 0=PRIM, 1=COLON, 2=CONST, 3=VAR, 4=DOES */
    uint8_t  _pad;
    int32_t  prim_id;    /* for PRIM */
    uint32_t code_ip;    /* for COLON / DOES */
    cell_t   param;      /* for CONST / VAR / DOES data addr */
} Word;

#define WF_IMMEDIATE 1u
#define WF_HIDDEN    2u

enum {
    WK_PRIM  = 0,
    WK_COLON = 1,
    WK_CONST = 2,
    WK_VAR   = 3,
    WK_DOES  = 4,
};

/* Special threaded code opcodes (negative values; >= 0 is Word index XT!) */
enum {
    TC_EXIT      = -1,
    TC_LIT       = -2,  /* followed by 2 int32 cells (int64) */
    TC_BRANCH    = -3,  /* followed by int32 target ip */
    TC_0BRANCH   = -4,  /* followed by int32 target ip */
    TC_SLIT      = -5,  /* followed by ram_addr (int32), len (int32) */
    TC_DO        = -6,  /* ( limit start -- ) push to rstack */
    TC_QDO       = -7,  /* followed by int32 exit_ip */
    TC_LOOP      = -8,  /* followed by int32 loop_start_ip */
    TC_PLOOP     = -9,  /* followed by int32 loop_start_ip */
    TC_LEAVE     = -10, /* followed by int32 exit_ip */
    TC_DOES_SET  = -11, /* followed by int32 does_ip */
};

/* Global static VM state (zero malloc!) */
static uint8_t  g_ram[FORTH_RAM_BYTES];
static uint32_t g_here = 16u; /* Reserve address 0..15 as NULL guard */
static int32_t  g_code[FORTH_CODE_CELLS];
static uint32_t g_cp = 0u;
static Word     g_words[FORTH_MAX_WORDS];
static uint32_t g_nwords = 0u;

static cell_t   g_ds[FORTH_DSTACK_MAX];
static int32_t  g_dsp = 0;
static cell_t   g_rs[FORTH_RSTACK_MAX];
static int32_t  g_rsp = 0;

/* Compile-time control flow stack (IF/ELSE/BEGIN) & separate DO..LOOP stack */
static int32_t  g_cs[FORTH_CSTACK_MAX];
static int32_t  g_csp = 0;
static int32_t  g_lcs[FORTH_CSTACK_MAX];
static int32_t  g_lcsp = 0;

/* Interpreter state */
static bool     g_compiling = false;
static int32_t  g_cur_word = -1;
static bool     g_abort = false;
static char     g_base_dir[PATH_MAX] = ".";

/* Active input source */
typedef struct {
    const char *buf;
    size_t      len;
    size_t      pos;
    int         line;
    char        fname[256];
} InputSrc;

static InputSrc g_in_stack[16];
static int      g_in_depth = 0;

/* Signal & clock state */
static volatile sig_atomic_t g_stop_req = 0;
static int64_t g_clock_offset_ns = 0;
static bool    g_clock_advanceable = false;
static uint64_t g_rand_state = 0x9E3779B97F4A7C15ULL;

static void on_signal(int sig) {
    (void)sig;
    g_stop_req = 1;
}

static uint32_t g_last_ip = 0;

static const char *word_for_ip(uint32_t ip) {
    const char *best = "?";
    uint32_t best_ip = 0;
    for (uint32_t i = 0; i < g_nwords; i++) {
        if (g_words[i].kind == WK_COLON && g_words[i].code_ip <= ip && g_words[i].code_ip >= best_ip) {
            best_ip = g_words[i].code_ip;
            best = g_words[i].name;
        }
    }
    return best;
}

static void f_fail(const char *msg) {
    if (g_in_depth > 0) {
        InputSrc *s = &g_in_stack[g_in_depth - 1];
        fprintf(stderr, "forth-ha error [%s:%d in %s ip=%u dsp=%d]: %s\n",
                s->fname, s->line, word_for_ip(g_last_ip), g_last_ip, g_dsp, msg);
    } else {
        fprintf(stderr, "forth-ha error [in %s ip=%u dsp=%d]: %s\n",
                word_for_ip(g_last_ip), g_last_ip, g_dsp, msg);
    }
    g_abort = true;
}

static inline void ds_push(cell_t v) {
    if (g_dsp >= (int32_t)FORTH_DSTACK_MAX) { f_fail("data stack overflow"); return; }
    g_ds[g_dsp++] = v;
}

static inline cell_t ds_pop(void) {
    if (g_dsp <= 0) { f_fail("data stack underflow"); return 0; }
    return g_ds[--g_dsp];
}

static inline void rs_push(cell_t v) {
    if (g_rsp >= (int32_t)FORTH_RSTACK_MAX) { f_fail("return stack overflow"); return; }
    g_rs[g_rsp++] = v;
}

static inline cell_t rs_pop(void) {
    if (g_rsp <= 0) { f_fail("return stack underflow"); return 0; }
    return g_rs[--g_rsp];
}

static inline bool ram_ok(ucell_t addr, ucell_t len) {
    return addr <= FORTH_RAM_BYTES && len <= FORTH_RAM_BYTES - addr;
}

static uint32_t ram_alloc(uint32_t n) {
    if (n > FORTH_RAM_BYTES - g_here) { f_fail("Forth RAM exhausted"); return 0; }
    uint32_t p = g_here;
    g_here += n;
    return p;
}

static void ram_align(void) {
    g_here = (g_here + 7u) & ~7u;
    if (g_here > FORTH_RAM_BYTES) { f_fail("Forth RAM exhausted"); g_here = FORTH_RAM_BYTES; }
}

static void emit_tc(int32_t v) {
    if (g_cp >= FORTH_CODE_CELLS) { f_fail("Forth code space exhausted"); return; }
    g_code[g_cp++] = v;
}

static void emit_lit(cell_t v) {
    emit_tc(TC_LIT);
    uint64_t u = (uint64_t)v;
    emit_tc((int32_t)(uint32_t)(u & 0xFFFFFFFFu));
    emit_tc((int32_t)(uint32_t)(u >> 32));
}

/* Case-insensitive ASCII compare for Forth dictionary lookup */
static bool name_eq(const char *a, size_t alen, const char *b, size_t blen) {
    if (alen != blen) return false;
    for (size_t i = 0; i < alen; i++) {
        if (toupper((unsigned char)a[i]) != toupper((unsigned char)b[i])) return false;
    }
    return true;
}

static int32_t dict_find(const char *name, size_t len) {
    for (int32_t i = (int32_t)g_nwords - 1; i >= 0; i--) {
        if (g_words[i].flags & WF_HIDDEN) continue;
        if (name_eq(g_words[i].name, g_words[i].name_len, name, len)) return i;
    }
    return -1;
}

static int32_t dict_add(const char *name, size_t len, uint8_t kind, uint8_t flags) {
    if (g_nwords >= FORTH_MAX_WORDS) { f_fail("Forth dictionary full"); return -1; }
    if (len == 0 || len >= FORTH_NAME_MAX) { f_fail("invalid word name length"); return -1; }
    int32_t idx = (int32_t)g_nwords++;
    Word *w = &g_words[idx];
    memset(w, 0, sizeof(*w));
    memcpy(w->name, name, len);
    w->name[len] = '\0';
    w->name_len = (uint8_t)len;
    w->kind = kind;
    w->flags = flags;
    return idx;
}

/* ---- SHA-1 + Base64 (RFC 6455 WebSocket handshake primitive) ---- */

static uint32_t rol32(uint32_t v, unsigned n) { return (v << n) | (v >> (32u - n)); }

static void sha1_compute(const uint8_t *msg, size_t len, uint8_t out[20]) {
    uint32_t h0 = 0x67452301u, h1 = 0xEFCDAB89u, h2 = 0x98BADCFEu,
             h3 = 0x10325476u, h4 = 0xC3D2E1F0u;
    size_t total = ((len + 9u + 63u) / 64u) * 64u;
    uint8_t buf[256];
    if (total > sizeof(buf)) total = sizeof(buf);
    memset(buf, 0, total);
    if (len > total - 9u) len = total - 9u;
    memcpy(buf, msg, len);
    buf[len] = 0x80u;
    uint64_t bits = (uint64_t)len * 8ULL;
    for (int i = 0; i < 8; i++) buf[total - 1u - (size_t)i] = (uint8_t)(bits >> (i * 8));

    for (size_t off = 0; off < total; off += 64u) {
        uint32_t w[80];
        for (int i = 0; i < 16; i++) {
            w[i] = ((uint32_t)buf[off + i * 4] << 24)
                 | ((uint32_t)buf[off + i * 4 + 1] << 16)
                 | ((uint32_t)buf[off + i * 4 + 2] << 8)
                 | ((uint32_t)buf[off + i * 4 + 3]);
        }
        for (int i = 16; i < 80; i++)
            w[i] = rol32(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
        uint32_t a = h0, b = h1, c = h2, d = h3, e = h4;
        for (int i = 0; i < 80; i++) {
            uint32_t f, k;
            if (i < 20)      { f = (b & c) | ((~b) & d); k = 0x5A827999u; }
            else if (i < 40) { f = b ^ c ^ d;            k = 0x6ED9EBA1u; }
            else if (i < 60) { f = (b & c) | (b & d) | (c & d); k = 0x8F1BBCDCu; }
            else             { f = b ^ c ^ d;            k = 0xCA62C1D6u; }
            uint32_t tmp = rol32(a, 5) + f + e + k + w[i];
            e = d; d = c; c = rol32(b, 30); b = a; a = tmp;
        }
        h0 += a; h1 += b; h2 += c; h3 += d; h4 += e;
    }
    uint32_t hs[5] = { h0, h1, h2, h3, h4 };
    for (int i = 0; i < 5; i++) {
        out[i * 4 + 0] = (uint8_t)(hs[i] >> 24);
        out[i * 4 + 1] = (uint8_t)(hs[i] >> 16);
        out[i * 4 + 2] = (uint8_t)(hs[i] >> 8);
        out[i * 4 + 3] = (uint8_t)(hs[i]);
    }
}

static size_t base64_encode(const uint8_t *in, size_t len, char *out, size_t cap) {
    static const char tbl[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    size_t j = 0;
    for (size_t i = 0; i < len && j + 4 < cap; i += 3) {
        uint32_t v = ((uint32_t)in[i] << 16)
                   | (i + 1 < len ? ((uint32_t)in[i + 1] << 8) : 0u)
                   | (i + 2 < len ? (uint32_t)in[i + 2] : 0u);
        out[j++] = tbl[(v >> 18) & 63u];
        out[j++] = tbl[(v >> 12) & 63u];
        out[j++] = (i + 1 < len) ? tbl[(v >> 6) & 63u] : '=';
        out[j++] = (i + 2 < len) ? tbl[v & 63u] : '=';
    }
    if (cap > 0) out[j < cap ? j : cap - 1] = '\0';
    return j;
}

/* ---- Time & Random helpers ---- */

static int64_t sys_now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return (int64_t)ts.tv_sec * 1000000000LL + (int64_t)ts.tv_nsec + g_clock_offset_ns;
}

static uint64_t xorshift64(void) {
    uint64_t x = g_rand_state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    g_rand_state = x;
    return x;
}

/* ---- Input parsing helpers ---- */

static bool parse_next_word(char *out, size_t cap, size_t *out_len) {
    if (g_in_depth <= 0) return false;
    InputSrc *s = &g_in_stack[g_in_depth - 1];
    while (s->pos < s->len) {
        unsigned char c = (unsigned char)s->buf[s->pos];
        if (c == '\n') { s->line++; s->pos++; }
        else if (isspace(c)) { s->pos++; }
        else break;
    }
    if (s->pos >= s->len) return false;
    size_t n = 0;
    while (s->pos < s->len) {
        unsigned char c = (unsigned char)s->buf[s->pos];
        if (isspace(c)) {
            if (c == ' ' || c == '\t') s->pos++;
            break;
        }
        if (n + 1 < cap) out[n++] = (char)c;
        s->pos++;
    }
    out[n] = '\0';
    *out_len = n;
    return true;
}

static size_t parse_until_char(char delim, char *out, size_t cap) {
    if (g_in_depth <= 0) return 0;
    InputSrc *s = &g_in_stack[g_in_depth - 1];
    size_t n = 0;
    while (s->pos < s->len) {
        char c = s->buf[s->pos++];
        if (c == '\n') s->line++;
        if (c == delim) break;
        if (n + 1 < cap) out[n++] = c;
    }
    if (cap > 0) out[n] = '\0';
    return n;
}

static bool parse_number(const char *tok, size_t len, cell_t *out) {
    if (len == 0) return false;
    size_t i = 0;
    int sign = 1;
    if (tok[0] == '-') { sign = -1; i = 1; }
    else if (tok[0] == '+') { i = 1; }
    if (i >= len) return false;

    int base = 10;
    if (len - i > 2 && tok[i] == '0' && (tok[i + 1] == 'x' || tok[i + 1] == 'X')) {
        base = 16; i += 2;
    } else if (tok[i] == '$') {
        base = 16; i += 1;
    } else if (tok[i] == '#') {
        base = 10; i += 1;
    }
    if (i >= len) return false;

    ucell_t val = 0;
    for (; i < len; i++) {
        char c = tok[i];
        int d = -1;
        if (c >= '0' && c <= '9') d = c - '0';
        else if (c >= 'a' && c <= 'f') d = 10 + (c - 'a');
        else if (c >= 'A' && c <= 'F') d = 10 + (c - 'A');
        if (d < 0 || d >= base) return false;
        val = val * (ucell_t)base + (ucell_t)d;
    }
    *out = (sign < 0) ? (cell_t)(-(int64_t)val) : (cell_t)val;
    return true;
}

/* ---- Forward declarations ---- */
static void exec_xt(int32_t xt);
static bool eval_buffer(const char *src, size_t len, const char *fname);
static bool include_file(const char *rel_or_abs);

/* ---- Primitives Table ---- */
enum {
    P_DUP = 1, P_DROP, P_SWAP, P_OVER, P_ROT, P_MROT, P_NIP, P_TUCK,
    P_2DUP, P_2DROP, P_2SWAP, P_2OVER, P_QDUP, P_PICK, P_DEPTH,
    P_TOR, P_RFROM, P_RFETCH,
    P_ADD, P_SUB, P_MUL, P_DIV, P_MOD, P_DIVMOD, P_NEGATE, P_ABS,
    P_MIN, P_MAX, P_1PLUS, P_1MINUS, P_2STAR, P_2SLASH,
    P_AND, P_OR, P_XOR, P_INVERT, P_LSHIFT, P_RSHIFT,
    P_EQ, P_NEQ, P_LT, P_GT, P_LE, P_GE, P_0EQ, P_0LT, P_0GT, P_ULT,
    P_FETCH, P_STORE, P_CFETCH, P_CSTORE, P_WFETCH, P_WSTORE, P_LFETCH, P_LSTORE,
    P_PLUSSTORE, P_CELL, P_CELLS, P_HERE, P_ALLOT, P_ALIGN, P_COMMA, P_CCOMMA,
    P_CMOVE, P_CMOVE_UP, P_FILL, P_ERASE, P_COMPARE, P_COMPARE_CI, P_SEARCH,
    P_COLON, P_SEMI, P_IMMEDIATE, P_CONSTANT, P_VARIABLE, P_VALUE, P_TO,
    P_CREATE, P_DOES, P_BUFFER, P_TICK, P_BTICK, P_EXECUTE, P_RECURSE, P_EXIT,
    P_IF, P_ELSE, P_THEN, P_BEGIN, P_AGAIN, P_UNTIL, P_WHILE, P_REPEAT,
    P_DO, P_QDO, P_LOOP, P_PLOOP, P_I, P_J, P_LEAVE, P_UNLOOP,
    P_BACKSLASH, P_PAREN, P_SQUOTE, P_DOTQUOTE, P_CHAR, P_BCHAR,
    P_INCLUDE, P_EVALUATE, P_DOT, P_UDOT, P_EMIT, P_CR, P_TYPE, P_SPACE, P_SPACES,
    P_PARSE_NUM,
    /* Minimal OS & Wire Primitives */
    P_SYS_GETENV, P_SYS_TCP_LISTEN, P_SYS_TCP_CONNECT, P_SYS_TCP_ACCEPT,
    P_SYS_READ, P_SYS_WRITE, P_SYS_CLOSE, P_SYS_POLL,
    P_SYS_NOW_NS, P_SYS_CLOCK_ADV, P_SYS_CLOCK_ADV_OK,
    P_SYS_WALL_UTC, P_SYS_WALL_HMS, P_SYS_RAND_ULID, P_SYS_WS_ACCEPT,
    P_SYS_FILE_READ, P_SYS_FILE_WRITE, P_SYS_EXEC, P_SYS_BASE_DIR,
    P_SYS_F64_PARSE, P_SYS_F64_CMP, P_SYS_F64_FMT, P_SYS_FORTH_STATS,
    P_SYS_STOP_REQ, P_SYS_EXIT, P_SYS_LOG_ERR,
};

static void run_colon(uint32_t start_ip) {
    /* Push sentinel IP (-1) so TC_EXIT knows when this top-level frame ends */
    int32_t base_rsp = g_rsp;
    uint32_t ip = start_ip;
    while (!g_abort) {
        if (ip >= g_cp) { f_fail("IP out of bounds"); return; }
        g_last_ip = ip;
        int32_t ins = g_code[ip++];
        if (ins >= 0) {
            if ((uint32_t)ins >= g_nwords) { f_fail("invalid XT"); return; }
            Word *w = &g_words[ins];
            switch (w->kind) {
                case WK_PRIM:
                    exec_xt(ins);
                    break;
                case WK_COLON:
                    rs_push((cell_t)ip);
                    ip = w->code_ip;
                    break;
                case WK_CONST:
                    ds_push(w->param);
                    break;
                case WK_VAR:
                    ds_push(w->param);
                    break;
                case WK_DOES:
                    ds_push(w->param);
                    rs_push((cell_t)ip);
                    ip = w->code_ip;
                    break;
            }
            continue;
        }
        switch (ins) {
            case TC_EXIT:
                if (g_rsp <= base_rsp) return;
                ip = (uint32_t)rs_pop();
                break;
            case TC_LIT: {
                uint32_t lo = (uint32_t)g_code[ip++];
                uint32_t hi = (uint32_t)g_code[ip++];
                ds_push((cell_t)(((uint64_t)hi << 32) | (uint64_t)lo));
                break;
            }
            case TC_BRANCH:
                ip = (uint32_t)g_code[ip];
                break;
            case TC_0BRANCH: {
                uint32_t tgt = (uint32_t)g_code[ip++];
                if (ds_pop() == 0) ip = tgt;
                break;
            }
            case TC_SLIT: {
                uint32_t addr = (uint32_t)g_code[ip++];
                uint32_t len  = (uint32_t)g_code[ip++];
                ds_push((cell_t)addr);
                ds_push((cell_t)len);
                break;
            }
            case TC_DO: {
                cell_t start = ds_pop();
                cell_t limit = ds_pop();
                rs_push(limit);
                rs_push(start);
                break;
            }
            case TC_QDO: {
                uint32_t exit_ip = (uint32_t)g_code[ip++];
                cell_t start = ds_pop();
                cell_t limit = ds_pop();
                if (start == limit) {
                    ip = exit_ip;
                } else {
                    rs_push(limit);
                    rs_push(start);
                }
                break;
            }
            case TC_LOOP: {
                uint32_t loop_ip = (uint32_t)g_code[ip++];
                cell_t idx = rs_pop() + 1;
                cell_t lim = rs_pop();
                if (idx < lim) {
                    rs_push(lim);
                    rs_push(idx);
                    ip = loop_ip;
                }
                break;
            }
            case TC_PLOOP: {
                uint32_t loop_ip = (uint32_t)g_code[ip++];
                cell_t step = ds_pop();
                cell_t idx = rs_pop();
                cell_t lim = rs_pop();
                cell_t next = idx + step;
                bool cont = (step >= 0) ? (next < lim) : (next >= lim);
                if (cont) {
                    rs_push(lim);
                    rs_push(next);
                    ip = loop_ip;
                }
                break;
            }
            case TC_LEAVE: {
                uint32_t exit_ip = (uint32_t)g_code[ip++];
                (void)rs_pop();
                (void)rs_pop();
                ip = exit_ip;
                break;
            }
            case TC_DOES_SET: {
                uint32_t does_ip = (uint32_t)g_code[ip++];
                if (g_nwords > 0) {
                    Word *last = &g_words[g_nwords - 1];
                    last->kind = WK_DOES;
                    last->code_ip = does_ip;
                }
                if (g_rsp <= base_rsp) return;
                ip = (uint32_t)rs_pop();
                break;
            }
            default:
                f_fail("unknown threaded opcode");
                return;
        }
    }
}

static void exec_prim(int32_t p) {
    switch (p) {
        case P_DUP: { cell_t a = ds_pop(); ds_push(a); ds_push(a); break; }
        case P_DROP: (void)ds_pop(); break;
        case P_SWAP: { cell_t b = ds_pop(), a = ds_pop(); ds_push(b); ds_push(a); break; }
        case P_OVER: {
            if (g_dsp < 2) { f_fail("stack underflow (OVER)"); return; }
            ds_push(g_ds[g_dsp - 2]); break;
        }
        case P_ROT: {
            cell_t c = ds_pop(), b = ds_pop(), a = ds_pop();
            ds_push(b); ds_push(c); ds_push(a); break;
        }
        case P_MROT: {
            cell_t c = ds_pop(), b = ds_pop(), a = ds_pop();
            ds_push(c); ds_push(a); ds_push(b); break;
        }
        case P_NIP: { cell_t b = ds_pop(); (void)ds_pop(); ds_push(b); break; }
        case P_TUCK: { cell_t b = ds_pop(), a = ds_pop(); ds_push(b); ds_push(a); ds_push(b); break; }
        case P_2DUP: {
            if (g_dsp < 2) { f_fail("stack underflow (2DUP)"); return; }
            cell_t a = g_ds[g_dsp - 2], b = g_ds[g_dsp - 1];
            ds_push(a); ds_push(b); break;
        }
        case P_2DROP: (void)ds_pop(); (void)ds_pop(); break;
        case P_2SWAP: {
            cell_t d = ds_pop(), c = ds_pop(), b = ds_pop(), a = ds_pop();
            ds_push(c); ds_push(d); ds_push(a); ds_push(b); break;
        }
        case P_2OVER: {
            if (g_dsp < 4) { f_fail("stack underflow (2OVER)"); return; }
            cell_t a = g_ds[g_dsp - 4], b = g_ds[g_dsp - 3];
            ds_push(a); ds_push(b); break;
        }
        case P_QDUP: {
            if (g_dsp < 1) { f_fail("stack underflow (?DUP)"); return; }
            if (g_ds[g_dsp - 1] != 0) ds_push(g_ds[g_dsp - 1]);
            break;
        }
        case P_PICK: {
            cell_t n = ds_pop();
            if (n < 0 || n >= g_dsp) { f_fail("PICK out of range"); return; }
            ds_push(g_ds[g_dsp - 1 - n]); break;
        }
        case P_DEPTH: ds_push(g_dsp); break;
        case P_TOR: rs_push(ds_pop()); break;
        case P_RFROM: ds_push(rs_pop()); break;
        case P_RFETCH: {
            if (g_rsp < 1) { f_fail("rstack underflow"); return; }
            ds_push(g_rs[g_rsp - 1]); break;
        }
        case P_ADD: { ucell_t b = (ucell_t)ds_pop(), a = (ucell_t)ds_pop(); ds_push((cell_t)(a + b)); break; }
        case P_SUB: { ucell_t b = (ucell_t)ds_pop(), a = (ucell_t)ds_pop(); ds_push((cell_t)(a - b)); break; }
        case P_MUL: { ucell_t b = (ucell_t)ds_pop(), a = (ucell_t)ds_pop(); ds_push((cell_t)(a * b)); break; }
        case P_DIV: {
            cell_t b = ds_pop(), a = ds_pop();
            if (b == 0) { ds_push(0); break; }
            if (a == INT64_MIN && b == -1) { ds_push(INT64_MIN); break; }
            ds_push(a / b); break;
        }
        case P_MOD: {
            cell_t b = ds_pop(), a = ds_pop();
            if (b == 0) { ds_push(0); break; }
            if (a == INT64_MIN && b == -1) { ds_push(0); break; }
            ds_push(a % b); break;
        }
        case P_DIVMOD: {
            cell_t b = ds_pop(), a = ds_pop();
            if (b == 0) { ds_push(0); ds_push(0); break; }
            ds_push(a % b); ds_push(a / b); break;
        }
        case P_NEGATE: { ucell_t a = (ucell_t)ds_pop(); ds_push((cell_t)(0u - a)); break; }
        case P_ABS: { cell_t a = ds_pop(); ds_push(a < 0 ? (cell_t)(0u - (ucell_t)a) : a); break; }
        case P_MIN: { cell_t b = ds_pop(), a = ds_pop(); ds_push(a < b ? a : b); break; }
        case P_MAX: { cell_t b = ds_pop(), a = ds_pop(); ds_push(a > b ? a : b); break; }
        case P_1PLUS: { ucell_t a = (ucell_t)ds_pop(); ds_push((cell_t)(a + 1u)); break; }
        case P_1MINUS: { ucell_t a = (ucell_t)ds_pop(); ds_push((cell_t)(a - 1u)); break; }
        case P_2STAR: { ucell_t a = (ucell_t)ds_pop(); ds_push((cell_t)(a << 1)); break; }
        case P_2SLASH: { cell_t a = ds_pop(); ds_push(a >> 1); break; }
        case P_AND: { cell_t b = ds_pop(), a = ds_pop(); ds_push(a & b); break; }
        case P_OR:  { cell_t b = ds_pop(), a = ds_pop(); ds_push(a | b); break; }
        case P_XOR: { cell_t b = ds_pop(), a = ds_pop(); ds_push(a ^ b); break; }
        case P_INVERT: ds_push(~ds_pop()); break;
        case P_LSHIFT: { ucell_t n = (ucell_t)ds_pop(), a = (ucell_t)ds_pop(); ds_push(n >= 64 ? 0 : (cell_t)(a << n)); break; }
        case P_RSHIFT: { ucell_t n = (ucell_t)ds_pop(), a = (ucell_t)ds_pop(); ds_push(n >= 64 ? 0 : (cell_t)(a >> n)); break; }
        case P_EQ:  { cell_t b = ds_pop(), a = ds_pop(); ds_push(a == b ? -1 : 0); break; }
        case P_NEQ: { cell_t b = ds_pop(), a = ds_pop(); ds_push(a != b ? -1 : 0); break; }
        case P_LT:  { cell_t b = ds_pop(), a = ds_pop(); ds_push(a < b ? -1 : 0); break; }
        case P_GT:  { cell_t b = ds_pop(), a = ds_pop(); ds_push(a > b ? -1 : 0); break; }
        case P_LE:  { cell_t b = ds_pop(), a = ds_pop(); ds_push(a <= b ? -1 : 0); break; }
        case P_GE:  { cell_t b = ds_pop(), a = ds_pop(); ds_push(a >= b ? -1 : 0); break; }
        case P_0EQ: ds_push(ds_pop() == 0 ? -1 : 0); break;
        case P_0LT: ds_push(ds_pop() < 0 ? -1 : 0); break;
        case P_0GT: ds_push(ds_pop() > 0 ? -1 : 0); break;
        case P_ULT: { ucell_t b = (ucell_t)ds_pop(), a = (ucell_t)ds_pop(); ds_push(a < b ? -1 : 0); break; }
        case P_FETCH: {
            ucell_t a = (ucell_t)ds_pop();
            if (!ram_ok(a, 8)) { f_fail("@ out of bounds"); return; }
            cell_t v; memcpy(&v, g_ram + a, 8); ds_push(v); break;
        }
        case P_STORE: {
            ucell_t a = (ucell_t)ds_pop(); cell_t v = ds_pop();
            if (!ram_ok(a, 8)) { f_fail("! out of bounds"); return; }
            memcpy(g_ram + a, &v, 8); break;
        }
        case P_CFETCH: {
            ucell_t a = (ucell_t)ds_pop();
            if (!ram_ok(a, 1)) { f_fail("C@ out of bounds"); return; }
            ds_push((cell_t)g_ram[a]); break;
        }
        case P_CSTORE: {
            ucell_t a = (ucell_t)ds_pop(); cell_t v = ds_pop();
            if (!ram_ok(a, 1)) { f_fail("C! out of bounds"); return; }
            g_ram[a] = (uint8_t)(v & 0xFF); break;
        }
        case P_WFETCH: {
            ucell_t a = (ucell_t)ds_pop();
            if (!ram_ok(a, 2)) { f_fail("W@ out of bounds"); return; }
            uint16_t v = (uint16_t)((uint16_t)g_ram[a] | ((uint16_t)g_ram[a + 1] << 8));
            ds_push((cell_t)v); break;
        }
        case P_WSTORE: {
            ucell_t a = (ucell_t)ds_pop(); cell_t v = ds_pop();
            if (!ram_ok(a, 2)) { f_fail("W! out of bounds"); return; }
            g_ram[a] = (uint8_t)(v & 0xFF);
            g_ram[a + 1] = (uint8_t)((v >> 8) & 0xFF); break;
        }
        case P_LFETCH: {
            ucell_t a = (ucell_t)ds_pop();
            if (!ram_ok(a, 4)) { f_fail("L@ out of bounds"); return; }
            uint32_t v; memcpy(&v, g_ram + a, 4); ds_push((cell_t)v); break;
        }
        case P_LSTORE: {
            ucell_t a = (ucell_t)ds_pop(); cell_t v = ds_pop();
            if (!ram_ok(a, 4)) { f_fail("L! out of bounds"); return; }
            uint32_t u = (uint32_t)v; memcpy(g_ram + a, &u, 4); break;
        }
        case P_PLUSSTORE: {
            ucell_t a = (ucell_t)ds_pop(); ucell_t d = (ucell_t)ds_pop();
            if (!ram_ok(a, 8)) { f_fail("+! out of bounds"); return; }
            cell_t v; memcpy(&v, g_ram + a, 8);
            v = (cell_t)((ucell_t)v + d);
            memcpy(g_ram + a, &v, 8); break;
        }
        case P_CELL: ds_push(8); break;
        case P_CELLS: ds_push(ds_pop() * 8); break;
        case P_HERE: ds_push((cell_t)g_here); break;
        case P_ALLOT: {
            cell_t n = ds_pop();
            if (n < 0 || (ucell_t)n > FORTH_RAM_BYTES - g_here) { f_fail("ALLOT out of bounds"); return; }
            g_here += (uint32_t)n; break;
        }
        case P_ALIGN: ram_align(); break;
        case P_COMMA: {
            cell_t v = ds_pop(); ram_align();
            uint32_t a = ram_alloc(8);
            if (!g_abort) memcpy(g_ram + a, &v, 8);
            break;
        }
        case P_CCOMMA: {
            cell_t v = ds_pop();
            uint32_t a = ram_alloc(1);
            if (!g_abort) g_ram[a] = (uint8_t)(v & 0xFF);
            break;
        }
        case P_CMOVE: {
            ucell_t n = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop(), src = (ucell_t)ds_pop();
            if (n == 0) break;
            if (!ram_ok(src, n) || !ram_ok(dst, n)) { f_fail("CMOVE out of bounds"); return; }
            memmove(g_ram + dst, g_ram + src, (size_t)n); break;
        }
        case P_CMOVE_UP: {
            ucell_t n = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop(), src = (ucell_t)ds_pop();
            if (n == 0) break;
            if (!ram_ok(src, n) || !ram_ok(dst, n)) { f_fail("CMOVE> out of bounds"); return; }
            memmove(g_ram + dst, g_ram + src, (size_t)n); break;
        }
        case P_FILL: {
            cell_t c = ds_pop(); ucell_t n = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            if (n == 0) break;
            if (!ram_ok(dst, n)) { f_fail("FILL out of bounds"); return; }
            memset(g_ram + dst, (int)(c & 0xFF), (size_t)n); break;
        }
        case P_ERASE: {
            ucell_t n = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            if (n == 0) break;
            if (!ram_ok(dst, n)) { f_fail("ERASE out of bounds"); return; }
            memset(g_ram + dst, 0, (size_t)n); break;
        }
        case P_COMPARE: {
            ucell_t l2 = (ucell_t)ds_pop(), a2 = (ucell_t)ds_pop();
            ucell_t l1 = (ucell_t)ds_pop(), a1 = (ucell_t)ds_pop();
            if (!ram_ok(a1, l1) || !ram_ok(a2, l2)) { f_fail("COMPARE out of bounds"); return; }
            ucell_t m = l1 < l2 ? l1 : l2;
            int c = m ? memcmp(g_ram + a1, g_ram + a2, (size_t)m) : 0;
            if (c == 0) c = (l1 < l2) ? -1 : (l1 > l2 ? 1 : 0);
            ds_push(c < 0 ? -1 : (c > 0 ? 1 : 0)); break;
        }
        case P_COMPARE_CI: {
            ucell_t l2 = (ucell_t)ds_pop(), a2 = (ucell_t)ds_pop();
            ucell_t l1 = (ucell_t)ds_pop(), a1 = (ucell_t)ds_pop();
            if (!ram_ok(a1, l1) || !ram_ok(a2, l2)) { f_fail("COMPARE-CI out of bounds"); return; }
            ucell_t m = l1 < l2 ? l1 : l2;
            int c = 0;
            for (ucell_t i = 0; i < m; i++) {
                int ca = tolower(g_ram[a1 + i]), cb = tolower(g_ram[a2 + i]);
                if (ca != cb) { c = ca - cb; break; }
            }
            if (c == 0) c = (l1 < l2) ? -1 : (l1 > l2 ? 1 : 0);
            ds_push(c < 0 ? -1 : (c > 0 ? 1 : 0)); break;
        }
        case P_SEARCH: {
            /* ( c-addr1 u1 c-addr2 u2 -- c-addr3 u3 flag ) */
            ucell_t l2 = (ucell_t)ds_pop(), a2 = (ucell_t)ds_pop();
            ucell_t l1 = (ucell_t)ds_pop(), a1 = (ucell_t)ds_pop();
            if (!ram_ok(a1, l1) || !ram_ok(a2, l2)) { f_fail("SEARCH out of bounds"); return; }
            if (l2 == 0) { ds_push((cell_t)a1); ds_push((cell_t)l1); ds_push(-1); break; }
            if (l2 <= l1) {
                for (ucell_t i = 0; i <= l1 - l2; i++) {
                    if (memcmp(g_ram + a1 + i, g_ram + a2, (size_t)l2) == 0) {
                        ds_push((cell_t)(a1 + i));
                        ds_push((cell_t)(l1 - i));
                        ds_push(-1);
                        return;
                    }
                }
            }
            ds_push((cell_t)a1); ds_push((cell_t)l1); ds_push(0);
            break;
        }
        case P_COLON: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail(": missing name"); return; }
            int32_t idx = dict_add(tok, n, WK_COLON, WF_HIDDEN);
            if (idx < 0) return;
            g_words[idx].code_ip = g_cp;
            g_cur_word = idx;
            g_compiling = true;
            break;
        }
        case P_SEMI: {
            if (!g_compiling) { f_fail("; outside definition"); return; }
            emit_tc(TC_EXIT);
            if (g_cur_word >= 0) g_words[g_cur_word].flags &= ~WF_HIDDEN;
            g_cur_word = -1;
            g_compiling = false;
            break;
        }
        case P_IMMEDIATE:
            if (g_nwords > 0) g_words[g_nwords - 1].flags |= WF_IMMEDIATE;
            break;
        case P_CONSTANT: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("CONSTANT missing name"); return; }
            cell_t v = ds_pop();
            int32_t idx = dict_add(tok, n, WK_CONST, 0);
            if (idx >= 0) g_words[idx].param = v;
            break;
        }
        case P_VARIABLE: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("VARIABLE missing name"); return; }
            ram_align();
            uint32_t addr = ram_alloc(8);
            int32_t idx = dict_add(tok, n, WK_VAR, 0);
            if (idx >= 0) g_words[idx].param = (cell_t)addr;
            break;
        }
        case P_VALUE: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("VALUE missing name"); return; }
            cell_t v = ds_pop();
            int32_t idx = dict_add(tok, n, WK_CONST, 0);
            if (idx >= 0) g_words[idx].param = v;
            break;
        }
        case P_TO: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("TO missing name"); return; }
            int32_t idx = dict_find(tok, n);
            if (idx < 0) { f_fail("TO unknown value"); return; }
            if (g_compiling) {
                /* Emit inline store via helper? Use a VAR-backed value or literal word ptr */
                /* Store directly into g_words[idx].param via hidden prim not needed if VALUE uses RAM! */
                f_fail("TO inside colon: use VARIABLE @/! instead");
                return;
            }
            g_words[idx].param = ds_pop();
            break;
        }
        case P_CREATE: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("CREATE missing name"); return; }
            ram_align();
            int32_t idx = dict_add(tok, n, WK_VAR, 0);
            if (idx >= 0) g_words[idx].param = (cell_t)g_here;
            break;
        }
        case P_BUFFER: {
            /* ( n "name" -- ) */
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("BUFFER: missing name"); return; }
            cell_t sz = ds_pop();
            if (sz < 0) { f_fail("BUFFER: negative size"); return; }
            ram_align();
            uint32_t addr = ram_alloc((uint32_t)sz);
            int32_t idx = dict_add(tok, n, WK_VAR, 0);
            if (idx >= 0) g_words[idx].param = (cell_t)addr;
            break;
        }
        case P_DOES: {
            if (!g_compiling) { f_fail("DOES> outside definition"); return; }
            emit_tc(TC_DOES_SET);
            emit_tc((int32_t)(g_cp + 1u));
            break;
        }
        case P_TICK: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("' missing name"); return; }
            int32_t idx = dict_find(tok, n);
            if (idx < 0) { f_fail("' word not found"); return; }
            ds_push((cell_t)idx);
            break;
        }
        case P_BTICK: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("['] missing name"); return; }
            int32_t idx = dict_find(tok, n);
            if (idx < 0) { f_fail("['] word not found"); return; }
            emit_lit((cell_t)idx);
            break;
        }
        case P_EXECUTE: {
            cell_t xt = ds_pop();
            if (xt < 0 || (uint32_t)xt >= g_nwords) { f_fail("EXECUTE invalid XT"); return; }
            exec_xt((int32_t)xt);
            break;
        }
        case P_RECURSE:
            if (!g_compiling || g_cur_word < 0) { f_fail("RECURSE outside definition"); return; }
            emit_tc(g_cur_word);
            break;
        case P_EXIT:
            if (!g_compiling) { f_fail("EXIT outside definition"); return; }
            emit_tc(TC_EXIT);
            break;
        case P_IF:
            emit_tc(TC_0BRANCH);
            g_cs[g_csp++] = (int32_t)g_cp;
            emit_tc(0);
            break;
        case P_ELSE: {
            if (g_csp < 1) { f_fail("ELSE without IF"); return; }
            int32_t patch_if = g_cs[--g_csp];
            emit_tc(TC_BRANCH);
            g_cs[g_csp++] = (int32_t)g_cp;
            emit_tc(0);
            g_code[patch_if] = (int32_t)g_cp;
            break;
        }
        case P_THEN: {
            if (g_csp < 1) { f_fail("THEN without IF/ELSE"); return; }
            int32_t patch = g_cs[--g_csp];
            g_code[patch] = (int32_t)g_cp;
            break;
        }
        case P_BEGIN:
            g_cs[g_csp++] = (int32_t)g_cp;
            break;
        case P_AGAIN: {
            if (g_csp < 1) { f_fail("AGAIN without BEGIN"); return; }
            int32_t tgt = g_cs[--g_csp];
            emit_tc(TC_BRANCH);
            emit_tc(tgt);
            break;
        }
        case P_UNTIL: {
            if (g_csp < 1) { f_fail("UNTIL without BEGIN"); return; }
            int32_t tgt = g_cs[--g_csp];
            emit_tc(TC_0BRANCH);
            emit_tc(tgt);
            break;
        }
        case P_WHILE:
            emit_tc(TC_0BRANCH);
            g_cs[g_csp++] = (int32_t)g_cp;
            emit_tc(0);
            break;
        case P_REPEAT: {
            if (g_csp < 2) { f_fail("REPEAT without BEGIN..WHILE"); return; }
            int32_t patch_while = g_cs[--g_csp];
            int32_t begin_ip = g_cs[--g_csp];
            emit_tc(TC_BRANCH);
            emit_tc(begin_ip);
            g_code[patch_while] = (int32_t)g_cp;
            break;
        }
        case P_DO:
            emit_tc(TC_DO);
            g_lcs[g_lcsp++] = -1; /* no qdo/leave chain marker */
            g_lcs[g_lcsp++] = (int32_t)g_cp;
            break;
        case P_QDO:
            emit_tc(TC_QDO);
            g_lcs[g_lcsp++] = (int32_t)g_cp; /* patch head for exit_ip */
            emit_tc(-1);
            g_lcs[g_lcsp++] = (int32_t)g_cp;
            break;
        case P_LEAVE: {
            if (g_lcsp < 2) { f_fail("LEAVE outside DO"); return; }
            emit_tc(TC_LEAVE);
            int32_t prev = g_lcs[g_lcsp - 2];
            g_lcs[g_lcsp - 2] = (int32_t)g_cp;
            emit_tc(prev);
            break;
        }
        case P_LOOP:
        case P_PLOOP: {
            if (g_lcsp < 2) { f_fail("LOOP without DO"); return; }
            int32_t loop_ip = g_lcs[--g_lcsp];
            int32_t chain = g_lcs[--g_lcsp];
            emit_tc(p == P_LOOP ? TC_LOOP : TC_PLOOP);
            emit_tc(loop_ip);
            while (chain >= 0) {
                int32_t next = g_code[chain];
                g_code[chain] = (int32_t)g_cp;
                chain = next;
            }
            break;
        }
        case P_I: {
            if (g_rsp < 1) { f_fail("I outside DO"); return; }
            ds_push(g_rs[g_rsp - 1]); break;
        }
        case P_J: {
            if (g_rsp < 3) { f_fail("J outside nested DO"); return; }
            ds_push(g_rs[g_rsp - 3]); break;
        }
        case P_UNLOOP:
            (void)rs_pop(); (void)rs_pop(); break;
        case P_BACKSLASH: {
            char tmp[1024];
            (void)parse_until_char('\n', tmp, sizeof(tmp));
            break;
        }
        case P_PAREN: {
            char tmp[1024];
            (void)parse_until_char(')', tmp, sizeof(tmp));
            break;
        }
        case P_SQUOTE: {
            char buf[2048];
            size_t len = parse_until_char('"', buf, sizeof(buf));
            uint32_t addr = ram_alloc((uint32_t)len + 1u);
            if (!g_abort) {
                memcpy(g_ram + addr, buf, len);
                g_ram[addr + len] = '\0';
                if (g_compiling) {
                    emit_tc(TC_SLIT);
                    emit_tc((int32_t)addr);
                    emit_tc((int32_t)len);
                } else {
                    ds_push((cell_t)addr);
                    ds_push((cell_t)len);
                }
            }
            break;
        }
        case P_DOTQUOTE: {
            char buf[2048];
            size_t len = parse_until_char('"', buf, sizeof(buf));
            if (g_compiling) {
                uint32_t addr = ram_alloc((uint32_t)len + 1u);
                if (!g_abort) {
                    memcpy(g_ram + addr, buf, len);
                    g_ram[addr + len] = '\0';
                    emit_tc(TC_SLIT);
                    emit_tc((int32_t)addr);
                    emit_tc((int32_t)len);
                    emit_tc(dict_find("TYPE", 4));
                }
            } else {
                fwrite(buf, 1, len, stdout);
            }
            break;
        }
        case P_CHAR:
        case P_BCHAR: {
            char tok[FORTH_NAME_MAX]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n) || n == 0) { f_fail("CHAR missing token"); return; }
            cell_t ch = (unsigned char)tok[0];
            if (p == P_BCHAR || g_compiling) emit_lit(ch);
            else ds_push(ch);
            break;
        }
        case P_INCLUDE: {
            char tok[256]; size_t n = 0;
            if (!parse_next_word(tok, sizeof(tok), &n)) { f_fail("INCLUDE missing filename"); return; }
            if (!include_file(tok)) g_abort = true;
            break;
        }
        case P_EVALUATE: {
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (!ram_ok(addr, len)) { f_fail("EVALUATE out of bounds"); return; }
            (void)eval_buffer((const char *)(g_ram + addr), (size_t)len, "<eval>");
            break;
        }
        case P_DOT: printf("%lld ", (long long)ds_pop()); break;
        case P_UDOT: printf("%llu ", (unsigned long long)(ucell_t)ds_pop()); break;
        case P_EMIT: putchar((int)(ds_pop() & 0xFF)); break;
        case P_CR: putchar('\n'); break;
        case P_SPACE: putchar(' '); break;
        case P_SPACES: {
            cell_t n = ds_pop();
            for (cell_t i = 0; i < n; i++) putchar(' ');
            break;
        }
        case P_TYPE: {
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (!ram_ok(addr, len)) { f_fail("TYPE out of bounds"); return; }
            fwrite(g_ram + addr, 1, (size_t)len, stdout);
            break;
        }
        case P_PARSE_NUM: {
            /* ( c-addr u -- n ok ) */
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (!ram_ok(addr, len)) { ds_push(0); ds_push(0); break; }
            char tmp[64];
            size_t m = len < sizeof(tmp) - 1 ? (size_t)len : sizeof(tmp) - 1;
            memcpy(tmp, g_ram + addr, m); tmp[m] = '\0';
            cell_t v = 0;
            bool ok = parse_number(tmp, m, &v);
            ds_push(v); ds_push(ok ? -1 : 0);
            break;
        }
        /* ---- OS / Platform Primitives ---- */
        case P_SYS_GETENV: {
            /* ( name-addr name-len dst cap -- len|-1 ) */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            ucell_t nlen = (ucell_t)ds_pop(), naddr = (ucell_t)ds_pop();
            if (!ram_ok(naddr, nlen) || !ram_ok(dst, cap)) { ds_push(-1); break; }
            char name[128];
            size_t m = nlen < sizeof(name) - 1 ? (size_t)nlen : sizeof(name) - 1;
            memcpy(name, g_ram + naddr, m); name[m] = '\0';
            const char *v = getenv(name);
            if (!v) { ds_push(-1); break; }
            size_t vl = strlen(v);
            if (vl > (size_t)cap) vl = (size_t)cap;
            memcpy(g_ram + dst, v, vl);
            ds_push((cell_t)vl);
            break;
        }
        case P_SYS_TCP_LISTEN: {
            /* ( host-addr host-len port -- fd|-1 ) */
            int port = (int)ds_pop();
            ucell_t hlen = (ucell_t)ds_pop(), haddr = (ucell_t)ds_pop();
            char host[128] = "127.0.0.1";
            if (hlen > 0 && ram_ok(haddr, hlen)) {
                size_t m = hlen < sizeof(host) - 1 ? (size_t)hlen : sizeof(host) - 1;
                memcpy(host, g_ram + haddr, m); host[m] = '\0';
            }
            int fd = socket(AF_INET, SOCK_STREAM, 0);
            if (fd < 0) { ds_push(-1); break; }
            int one = 1;
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
            struct sockaddr_in sa;
            memset(&sa, 0, sizeof(sa));
            sa.sin_family = AF_INET;
            sa.sin_port = htons((uint16_t)port);
            if (inet_pton(AF_INET, host, &sa.sin_addr) != 1) sa.sin_addr.s_addr = htonl(INADDR_ANY);
            if (bind(fd, (struct sockaddr *)&sa, sizeof(sa)) < 0 || listen(fd, 128) < 0) {
                close(fd); ds_push(-1); break;
            }
            fcntl(fd, F_SETFL, fcntl(fd, F_GETFL, 0) | O_NONBLOCK);
            ds_push((cell_t)fd);
            break;
        }
        case P_SYS_TCP_CONNECT: {
            /* ( host-addr host-len port -- fd|-1 ) */
            int port = (int)ds_pop();
            ucell_t hlen = (ucell_t)ds_pop(), haddr = (ucell_t)ds_pop();
            if (!ram_ok(haddr, hlen) || hlen == 0) { ds_push(-1); break; }
            char host[128];
            size_t m = hlen < sizeof(host) - 1 ? (size_t)hlen : sizeof(host) - 1;
            memcpy(host, g_ram + haddr, m); host[m] = '\0';
            int fd = socket(AF_INET, SOCK_STREAM, 0);
            if (fd < 0) { ds_push(-1); break; }
            struct sockaddr_in sa;
            memset(&sa, 0, sizeof(sa));
            sa.sin_family = AF_INET;
            sa.sin_port = htons((uint16_t)port);
            if (inet_pton(AF_INET, host, &sa.sin_addr) != 1) {
                struct hostent *he = gethostbyname(host);
                if (!he || !he->h_addr_list[0]) { close(fd); ds_push(-1); break; }
                memcpy(&sa.sin_addr, he->h_addr_list[0], sizeof(sa.sin_addr));
            }
            int one = 1;
            setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
            if (connect(fd, (struct sockaddr *)&sa, sizeof(sa)) < 0) {
                close(fd); ds_push(-1); break;
            }
            fcntl(fd, F_SETFL, fcntl(fd, F_GETFL, 0) | O_NONBLOCK);
            ds_push((cell_t)fd);
            break;
        }
        case P_SYS_TCP_ACCEPT: {
            int lfd = (int)ds_pop();
            int cfd = accept(lfd, NULL, NULL);
            if (cfd >= 0) {
                int one = 1;
                setsockopt(cfd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
                fcntl(cfd, F_SETFL, fcntl(cfd, F_GETFL, 0) | O_NONBLOCK);
            }
            ds_push((cell_t)cfd);
            break;
        }
        case P_SYS_READ: {
            /* ( fd buf cap -- n )  -2 = EAGAIN, 0 = EOF, -1 = err */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            int fd = (int)ds_pop();
            if (!ram_ok(dst, cap) || fd < 0) { ds_push(-1); break; }
            ssize_t r = read(fd, g_ram + dst, (size_t)cap);
            if (r < 0) ds_push((errno == EAGAIN || errno == EWOULDBLOCK) ? -2 : -1);
            else ds_push((cell_t)r);
            break;
        }
        case P_SYS_WRITE: {
            /* ( fd buf len -- n )  best-effort full write with short wait */
            ucell_t len = (ucell_t)ds_pop(), src = (ucell_t)ds_pop();
            int fd = (int)ds_pop();
            if (!ram_ok(src, len) || fd < 0) { ds_push(-1); break; }
            size_t sent = 0;
            int tries = 0;
            while (sent < (size_t)len) {
                ssize_t w = send(fd, g_ram + src + sent, (size_t)len - sent, MSG_NOSIGNAL);
                if (w > 0) { sent += (size_t)w; tries = 0; continue; }
                if (w < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) && tries++ < 20) {
                    struct pollfd pfd = { .fd = fd, .events = POLLOUT };
                    poll(&pfd, 1, 5);
                    continue;
                }
                if (sent == 0) { ds_push(-1); return; }
                break;
            }
            ds_push((cell_t)sent);
            break;
        }
        case P_SYS_CLOSE: {
            int fd = (int)ds_pop();
            if (fd >= 0) close(fd);
            break;
        }
        case P_SYS_POLL: {
            /* ( fd-cells-addr revents-addr count timeout-ms -- nready ) */
            int tmo = (int)ds_pop();
            cell_t cnt = ds_pop();
            ucell_t rev_addr = (ucell_t)ds_pop();
            ucell_t fd_addr = (ucell_t)ds_pop();
            if (cnt < 0 || cnt > 64 || !ram_ok(fd_addr, (ucell_t)cnt * 8) ||
                !ram_ok(rev_addr, (ucell_t)cnt * 8)) {
                ds_push(-1); break;
            }
            struct pollfd pfds[64];
            for (int i = 0; i < (int)cnt; i++) {
                cell_t fd; memcpy(&fd, g_ram + fd_addr + (size_t)i * 8, 8);
                pfds[i].fd = (int)fd;
                pfds[i].events = POLLIN;
                pfds[i].revents = 0;
            }
            int r = poll(pfds, (nfds_t)cnt, tmo);
            for (int i = 0; i < (int)cnt; i++) {
                cell_t rv = (cell_t)pfds[i].revents;
                memcpy(g_ram + rev_addr + (size_t)i * 8, &rv, 8);
            }
            ds_push((cell_t)r);
            break;
        }
        case P_SYS_NOW_NS:
            ds_push((cell_t)sys_now_ns());
            break;
        case P_SYS_CLOCK_ADV: {
            cell_t delta_ns = ds_pop();
            g_clock_offset_ns += delta_ns;
            ds_push((cell_t)sys_now_ns());
            break;
        }
        case P_SYS_CLOCK_ADV_OK:
            ds_push(g_clock_advanceable ? -1 : 0);
            break;
        case P_SYS_WALL_UTC: {
            /* ( ns dst cap -- len ) */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            int64_t ns = (int64_t)ds_pop();
            if (!ram_ok(dst, cap) || cap < 34) { ds_push(0); break; }
            time_t sec = (time_t)(ns / 1000000000LL);
            int64_t us = (ns % 1000000000LL) / 1000LL;
            if (us < 0) { sec--; us += 1000000LL; }
            struct tm tm;
            gmtime_r(&sec, &tm);
            int n = snprintf((char *)(g_ram + dst), (size_t)cap,
                             "%04d-%02d-%02dT%02d:%02d:%02d.%06lld+00:00",
                             tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday,
                             tm.tm_hour, tm.tm_min, tm.tm_sec, (long long)us);
            ds_push((cell_t)(n > 0 ? n : 0));
            break;
        }
        case P_SYS_WALL_HMS: {
            /* ( ns -- hh mm ss wday )  wday: 0=Mon..6=Sun */
            int64_t ns = (int64_t)ds_pop();
            time_t sec = (time_t)(ns / 1000000000LL);
            struct tm tm;
            gmtime_r(&sec, &tm);
            int wday = (tm.tm_wday == 0) ? 6 : (tm.tm_wday - 1);
            ds_push(tm.tm_hour); ds_push(tm.tm_min); ds_push(tm.tm_sec); ds_push(wday);
            break;
        }
        case P_SYS_RAND_ULID: {
            /* ( dst -- len=26 ) */
            ucell_t dst = (ucell_t)ds_pop();
            if (!ram_ok(dst, 27)) { ds_push(0); break; }
            static const char c32[] = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
            uint64_t ms = (uint64_t)(sys_now_ns() / 1000000LL);
            for (int i = 9; i >= 0; i--) { g_ram[dst + (size_t)i] = (uint8_t)c32[ms & 31u]; ms >>= 5; }
            uint64_t r1 = xorshift64(), r2 = xorshift64();
            for (int i = 10; i < 26; i++) {
                uint64_t bits = (i < 18) ? r1 : r2;
                g_ram[dst + (size_t)i] = (uint8_t)c32[(bits >> (((i - 10) & 7) * 5)) & 31u];
            }
            g_ram[dst + 26] = '\0';
            ds_push(26);
            break;
        }
        case P_SYS_WS_ACCEPT: {
            /* ( key-addr key-len dst cap -- len ) */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            ucell_t klen = (ucell_t)ds_pop(), kaddr = (ucell_t)ds_pop();
            if (!ram_ok(kaddr, klen) || !ram_ok(dst, cap) || klen > 128) { ds_push(0); break; }
            static const char guid[] = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
            uint8_t msg[200];
            memcpy(msg, g_ram + kaddr, (size_t)klen);
            memcpy(msg + klen, guid, sizeof(guid) - 1);
            uint8_t digest[20];
            sha1_compute(msg, (size_t)klen + sizeof(guid) - 1, digest);
            size_t n = base64_encode(digest, 20, (char *)(g_ram + dst), (size_t)cap);
            ds_push((cell_t)n);
            break;
        }
        case P_SYS_FILE_READ: {
            /* ( path u dst cap -- len|-1 ) */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            ucell_t plen = (ucell_t)ds_pop(), paddr = (ucell_t)ds_pop();
            if (!ram_ok(paddr, plen) || !ram_ok(dst, cap)) { ds_push(-1); break; }
            char path[PATH_MAX];
            size_t m = plen < sizeof(path) - 1 ? (size_t)plen : sizeof(path) - 1;
            memcpy(path, g_ram + paddr, m); path[m] = '\0';
            FILE *fp = fopen(path, "rb");
            if (!fp) { ds_push(-1); break; }
            size_t n = fread(g_ram + dst, 1, (size_t)cap, fp);
            fclose(fp);
            ds_push((cell_t)n);
            break;
        }
        case P_SYS_FILE_WRITE: {
            /* ( path u src len -- ok ) */
            ucell_t len = (ucell_t)ds_pop(), src = (ucell_t)ds_pop();
            ucell_t plen = (ucell_t)ds_pop(), paddr = (ucell_t)ds_pop();
            if (!ram_ok(paddr, plen) || !ram_ok(src, len)) { ds_push(0); break; }
            char path[PATH_MAX];
            size_t m = plen < sizeof(path) - 1 ? (size_t)plen : sizeof(path) - 1;
            memcpy(path, g_ram + paddr, m); path[m] = '\0';
            FILE *fp = fopen(path, "wb");
            if (!fp) { ds_push(0); break; }
            size_t w = fwrite(g_ram + src, 1, (size_t)len, fp);
            fclose(fp);
            ds_push(w == (size_t)len ? -1 : 0);
            break;
        }
        case P_SYS_EXEC: {
            /* ( cmd u -- exit_code ) */
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (!ram_ok(addr, len)) { ds_push(-1); break; }
            char cmd[2048];
            size_t m = len < sizeof(cmd) - 1 ? (size_t)len : sizeof(cmd) - 1;
            memcpy(cmd, g_ram + addr, m); cmd[m] = '\0';
            int rc = system(cmd);
            if (rc == -1) ds_push(-1);
            else if (WIFEXITED(rc)) ds_push((cell_t)WEXITSTATUS(rc));
            else ds_push(-1);
            break;
        }
        case P_SYS_BASE_DIR: {
            /* ( dst cap -- len ) */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            if (!ram_ok(dst, cap)) { ds_push(0); break; }
            size_t n = strlen(g_base_dir);
            if (n > (size_t)cap) n = (size_t)cap;
            memcpy(g_ram + dst, g_base_dir, n);
            ds_push((cell_t)n);
            break;
        }
        case P_SYS_F64_PARSE: {
            /* ( str u -- milli ok ) */
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (!ram_ok(addr, len) || len == 0 || len >= 64) { ds_push(0); ds_push(0); break; }
            char tmp[64];
            memcpy(tmp, g_ram + addr, (size_t)len); tmp[len] = '\0';
            char *end = NULL;
            double v = strtod(tmp, &end);
            while (end && *end && isspace((unsigned char)*end)) end++;
            if (!end || end == tmp || *end != '\0' || isnan(v) || isinf(v)) {
                ds_push(0); ds_push(0); break;
            }
            double scaled = v * 1000.0;
            cell_t m = (cell_t)(scaled >= 0.0 ? (scaled + 0.5) : (scaled - 0.5));
            ds_push(m); ds_push(-1);
            break;
        }
        case P_SYS_F64_CMP: {
            /* ( str u mask above-bits below-bits -- ok ) */
            uint64_t below_u = (uint64_t)ds_pop();
            uint64_t above_u = (uint64_t)ds_pop();
            int mask = (int)ds_pop();
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (!ram_ok(addr, len) || len == 0 || len >= 64) { ds_push(0); break; }
            char tmp[64];
            memcpy(tmp, g_ram + addr, (size_t)len); tmp[len] = '\0';
            char *end = NULL;
            double v = strtod(tmp, &end);
            while (end && *end && isspace((unsigned char)*end)) end++;
            if (!end || end == tmp || *end != '\0' || isnan(v) || isinf(v)) { ds_push(0); break; }
            double above, below;
            memcpy(&above, &above_u, 8);
            memcpy(&below, &below_u, 8);
            bool ok = true;
            if ((mask & 1) && !(v > above)) ok = false;
            if ((mask & 2) && !(v < below)) ok = false;
            ds_push(ok ? -1 : 0);
            break;
        }
        case P_SYS_F64_FMT: {
            /* ( milli force-dot-zero dst cap -- len ) */
            ucell_t cap = (ucell_t)ds_pop(), dst = (ucell_t)ds_pop();
            bool fdz = ds_pop() != 0;
            cell_t milli = ds_pop();
            if (!ram_ok(dst, cap) || cap < 4) { ds_push(0); break; }
            int64_t mag = milli < 0 ? -(int64_t)milli : (int64_t)milli;
            uint64_t whole = (uint64_t)(mag / 1000);
            uint32_t frac = (uint32_t)(mag % 1000);
            int n;
            if (frac == 0) {
                n = snprintf((char *)(g_ram + dst), (size_t)cap, "%s%llu%s",
                             milli < 0 ? "-" : "", (unsigned long long)whole, fdz ? ".0" : "");
            } else {
                char f[4]; snprintf(f, sizeof(f), "%03u", frac);
                size_t fl = 3; while (fl > 1 && f[fl - 1] == '0') fl--;
                f[fl] = '\0';
                n = snprintf((char *)(g_ram + dst), (size_t)cap, "%s%llu.%s",
                             milli < 0 ? "-" : "", (unsigned long long)whole, f);
            }
            ds_push((cell_t)(n > 0 ? n : 0));
            break;
        }
        case P_SYS_FORTH_STATS:
            ds_push((cell_t)g_nwords);
            ds_push((cell_t)g_cp);
            ds_push((cell_t)g_here);
            break;
        case P_SYS_STOP_REQ:
            ds_push(g_stop_req ? -1 : 0);
            break;
        case P_SYS_EXIT:
            exit((int)ds_pop());
        case P_SYS_LOG_ERR: {
            ucell_t len = (ucell_t)ds_pop(), addr = (ucell_t)ds_pop();
            if (ram_ok(addr, len)) {
                fwrite(g_ram + addr, 1, (size_t)len, stderr);
                fputc('\n', stderr);
            }
            break;
        }
        default:
            f_fail("unknown primitive");
            break;
    }
}

static void exec_xt(int32_t xt) {
    Word *w = &g_words[xt];
    switch (w->kind) {
        case WK_PRIM:  exec_prim(w->prim_id); break;
        case WK_COLON: run_colon(w->code_ip); break;
        case WK_CONST: ds_push(w->param); break;
        case WK_VAR:   ds_push(w->param); break;
        case WK_DOES:  ds_push(w->param); run_colon(w->code_ip); break;
    }
}

static bool eval_buffer(const char *src, size_t len, const char *fname) {
    if (g_in_depth >= 16) { f_fail("INCLUDE nesting too deep"); return false; }
    InputSrc *s = &g_in_stack[g_in_depth++];
    s->buf = src;
    s->len = len;
    s->pos = 0;
    s->line = 1;
    snprintf(s->fname, sizeof(s->fname), "%s", fname ? fname : "<eval>");

    char tok[128];
    size_t n = 0;
    while (!g_abort && parse_next_word(tok, sizeof(tok), &n)) {
        int32_t xt = dict_find(tok, n);
        if (xt >= 0) {
            if (g_compiling && !(g_words[xt].flags & WF_IMMEDIATE)) {
                emit_tc(xt);
            } else {
                exec_xt(xt);
            }
        } else {
            cell_t num = 0;
            if (parse_number(tok, n, &num)) {
                if (g_compiling) emit_lit(num);
                else ds_push(num);
            } else {
                char msg[192];
                snprintf(msg, sizeof(msg), "undefined word `%s`", tok);
                f_fail(msg);
                break;
            }
        }
    }
    g_in_depth--;
    return !g_abort;
}

static bool include_file(const char *rel_or_abs) {
    char path[PATH_MAX * 2];
    if (rel_or_abs[0] == '/') {
        snprintf(path, sizeof(path), "%s", rel_or_abs);
    } else {
        snprintf(path, sizeof(path), "%s/%s", g_base_dir, rel_or_abs);
    }
    FILE *fp = fopen(path, "rb");
    if (!fp) {
        char msg[600];
        snprintf(msg, sizeof(msg), "cannot open Forth file `%.512s`", path);
        f_fail(msg);
        return false;
    }
    fseek(fp, 0, SEEK_END);
    long fsz = ftell(fp);
    fseek(fp, 0, SEEK_SET);
    if (fsz < 0 || fsz > 512 * 1024) {
        fclose(fp);
        f_fail("Forth source file too large");
        return false;
    }
    /* Copy source temporarily outside g_ram (stack/static buffer per depth) */
    static char file_bufs[8][131072];
    if (g_in_depth >= 8 || (size_t)fsz >= sizeof(file_bufs[0])) {
        fclose(fp);
        f_fail("Forth source file exceeds 128 KB or depth 8");
        return false;
    }
    char *buf = file_bufs[g_in_depth];
    size_t nr = fread(buf, 1, (size_t)fsz, fp);
    fclose(fp);
    buf[nr] = '\0';
    return eval_buffer(buf, nr, rel_or_abs);
}

static void add_prim(const char *name, int32_t id, uint8_t flags) {
    int32_t idx = dict_add(name, strlen(name), WK_PRIM, flags);
    if (idx >= 0) g_words[idx].prim_id = id;
}

static void init_dictionary(void) {
    add_prim("DUP", P_DUP, 0);         add_prim("DROP", P_DROP, 0);
    add_prim("SWAP", P_SWAP, 0);       add_prim("OVER", P_OVER, 0);
    add_prim("ROT", P_ROT, 0);         add_prim("-ROT", P_MROT, 0);
    add_prim("NIP", P_NIP, 0);         add_prim("TUCK", P_TUCK, 0);
    add_prim("2DUP", P_2DUP, 0);       add_prim("2DROP", P_2DROP, 0);
    add_prim("2SWAP", P_2SWAP, 0);     add_prim("2OVER", P_2OVER, 0);
    add_prim("?DUP", P_QDUP, 0);       add_prim("PICK", P_PICK, 0);
    add_prim("DEPTH", P_DEPTH, 0);
    add_prim(">R", P_TOR, 0);          add_prim("R>", P_RFROM, 0);
    add_prim("R@", P_RFETCH, 0);

    add_prim("+", P_ADD, 0);           add_prim("-", P_SUB, 0);
    add_prim("*", P_MUL, 0);           add_prim("/", P_DIV, 0);
    add_prim("MOD", P_MOD, 0);         add_prim("/MOD", P_DIVMOD, 0);
    add_prim("NEGATE", P_NEGATE, 0);   add_prim("ABS", P_ABS, 0);
    add_prim("MIN", P_MIN, 0);         add_prim("MAX", P_MAX, 0);
    add_prim("1+", P_1PLUS, 0);        add_prim("1-", P_1MINUS, 0);
    add_prim("2*", P_2STAR, 0);        add_prim("2/", P_2SLASH, 0);
    add_prim("AND", P_AND, 0);         add_prim("OR", P_OR, 0);
    add_prim("XOR", P_XOR, 0);         add_prim("INVERT", P_INVERT, 0);
    add_prim("LSHIFT", P_LSHIFT, 0);   add_prim("RSHIFT", P_RSHIFT, 0);
    add_prim("=", P_EQ, 0);            add_prim("<>", P_NEQ, 0);
    add_prim("<", P_LT, 0);            add_prim(">", P_GT, 0);
    add_prim("<=", P_LE, 0);           add_prim(">=", P_GE, 0);
    add_prim("0=", P_0EQ, 0);          add_prim("0<", P_0LT, 0);
    add_prim("0>", P_0GT, 0);          add_prim("U<", P_ULT, 0);

    add_prim("@", P_FETCH, 0);         add_prim("!", P_STORE, 0);
    add_prim("C@", P_CFETCH, 0);       add_prim("C!", P_CSTORE, 0);
    add_prim("W@", P_WFETCH, 0);       add_prim("W!", P_WSTORE, 0);
    add_prim("L@", P_LFETCH, 0);       add_prim("L!", P_LSTORE, 0);
    add_prim("+!", P_PLUSSTORE, 0);
    add_prim("CELL", P_CELL, 0);       add_prim("CELLS", P_CELLS, 0);
    add_prim("HERE", P_HERE, 0);       add_prim("ALLOT", P_ALLOT, 0);
    add_prim("ALIGN", P_ALIGN, 0);     add_prim(",", P_COMMA, 0);
    add_prim("C,", P_CCOMMA, 0);
    add_prim("CMOVE", P_CMOVE, 0);     add_prim("CMOVE>", P_CMOVE_UP, 0);
    add_prim("FILL", P_FILL, 0);       add_prim("ERASE", P_ERASE, 0);
    add_prim("COMPARE", P_COMPARE, 0); add_prim("COMPARE-CI", P_COMPARE_CI, 0);
    add_prim("SEARCH", P_SEARCH, 0);

    add_prim(":", P_COLON, 0);         add_prim(";", P_SEMI, WF_IMMEDIATE);
    add_prim("IMMEDIATE", P_IMMEDIATE, 0);
    add_prim("CONSTANT", P_CONSTANT, 0);
    add_prim("VARIABLE", P_VARIABLE, 0);
    add_prim("VALUE", P_VALUE, 0);     add_prim("TO", P_TO, WF_IMMEDIATE);
    add_prim("CREATE", P_CREATE, 0);   add_prim("DOES>", P_DOES, WF_IMMEDIATE);
    add_prim("BUFFER:", P_BUFFER, 0);
    add_prim("'", P_TICK, 0);          add_prim("[']", P_BTICK, WF_IMMEDIATE);
    add_prim("EXECUTE", P_EXECUTE, 0); add_prim("RECURSE", P_RECURSE, WF_IMMEDIATE);
    add_prim("EXIT", P_EXIT, WF_IMMEDIATE);

    add_prim("IF", P_IF, WF_IMMEDIATE);       add_prim("ELSE", P_ELSE, WF_IMMEDIATE);
    add_prim("THEN", P_THEN, WF_IMMEDIATE);
    add_prim("BEGIN", P_BEGIN, WF_IMMEDIATE); add_prim("AGAIN", P_AGAIN, WF_IMMEDIATE);
    add_prim("UNTIL", P_UNTIL, WF_IMMEDIATE); add_prim("WHILE", P_WHILE, WF_IMMEDIATE);
    add_prim("REPEAT", P_REPEAT, WF_IMMEDIATE);
    add_prim("DO", P_DO, WF_IMMEDIATE);       add_prim("?DO", P_QDO, WF_IMMEDIATE);
    add_prim("LOOP", P_LOOP, WF_IMMEDIATE);   add_prim("+LOOP", P_PLOOP, WF_IMMEDIATE);
    add_prim("I", P_I, 0);                    add_prim("J", P_J, 0);
    add_prim("LEAVE", P_LEAVE, WF_IMMEDIATE); add_prim("UNLOOP", P_UNLOOP, 0);

    add_prim("\\", P_BACKSLASH, WF_IMMEDIATE);
    add_prim("(", P_PAREN, WF_IMMEDIATE);
    add_prim("S\"", P_SQUOTE, WF_IMMEDIATE);
    add_prim(".\"", P_DOTQUOTE, WF_IMMEDIATE);
    add_prim("CHAR", P_CHAR, 0);
    add_prim("[CHAR]", P_BCHAR, WF_IMMEDIATE);
    add_prim("INCLUDE", P_INCLUDE, 0);
    add_prim("EVALUATE", P_EVALUATE, 0);
    add_prim(".", P_DOT, 0);           add_prim("U.", P_UDOT, 0);
    add_prim("EMIT", P_EMIT, 0);       add_prim("CR", P_CR, 0);
    add_prim("TYPE", P_TYPE, 0);       add_prim("SPACE", P_SPACE, 0);
    add_prim("SPACES", P_SPACES, 0);   add_prim("PARSE-NUM", P_PARSE_NUM, 0);

    /* Thin OS / Wire Primitives */
    add_prim("SYS-GETENV", P_SYS_GETENV, 0);
    add_prim("SYS-TCP-LISTEN", P_SYS_TCP_LISTEN, 0);
    add_prim("SYS-TCP-CONNECT", P_SYS_TCP_CONNECT, 0);
    add_prim("SYS-TCP-ACCEPT", P_SYS_TCP_ACCEPT, 0);
    add_prim("SYS-READ", P_SYS_READ, 0);
    add_prim("SYS-WRITE", P_SYS_WRITE, 0);
    add_prim("SYS-CLOSE", P_SYS_CLOSE, 0);
    add_prim("SYS-POLL", P_SYS_POLL, 0);
    add_prim("SYS-NOW-NS", P_SYS_NOW_NS, 0);
    add_prim("SYS-CLOCK-ADV", P_SYS_CLOCK_ADV, 0);
    add_prim("SYS-CLOCK-ADV?", P_SYS_CLOCK_ADV_OK, 0);
    add_prim("SYS-WALL-UTC", P_SYS_WALL_UTC, 0);
    add_prim("SYS-WALL-HMS", P_SYS_WALL_HMS, 0);
    add_prim("SYS-RAND-ULID", P_SYS_RAND_ULID, 0);
    add_prim("SYS-WS-ACCEPT", P_SYS_WS_ACCEPT, 0);
    add_prim("SYS-FILE-READ", P_SYS_FILE_READ, 0);
    add_prim("SYS-FILE-WRITE", P_SYS_FILE_WRITE, 0);
    add_prim("SYS-EXEC", P_SYS_EXEC, 0);
    add_prim("SYS-BASE-DIR", P_SYS_BASE_DIR, 0);
    add_prim("SYS-F64-PARSE", P_SYS_F64_PARSE, 0);
    add_prim("SYS-F64-CMP", P_SYS_F64_CMP, 0);
    add_prim("SYS-F64-FMT", P_SYS_F64_FMT, 0);
    add_prim("SYS-FORTH-STATS", P_SYS_FORTH_STATS, 0);
    add_prim("SYS-STOP?", P_SYS_STOP_REQ, 0);
    add_prim("SYS-EXIT", P_SYS_EXIT, 0);
    add_prim("SYS-LOG-ERR", P_SYS_LOG_ERR, 0);
}

static void init_base_dir(const char *argv0) {
    char exe[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof(exe) - 1);
    if (n > 0) {
        exe[n] = '\0';
        char *slash = strrchr(exe, '/');
        if (slash) {
            *slash = '\0';
            snprintf(g_base_dir, sizeof(g_base_dir), "%s", exe);
            return;
        }
    }
    if (argv0) {
        const char *slash = strrchr(argv0, '/');
        if (slash) {
            size_t dlen = (size_t)(slash - argv0);
            if (dlen < sizeof(g_base_dir)) {
                memcpy(g_base_dir, argv0, dlen);
                g_base_dir[dlen] = '\0';
            }
        }
    }
}

int main(int argc, char **argv) {
    signal(SIGPIPE, SIG_IGN);
    signal(SIGTERM, on_signal);
    signal(SIGINT, on_signal);

    /* Seed PRNG & check MARGE_TEST_CLOCK (advanceable or advanceable+<secs>) */
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    g_rand_state ^= (uint64_t)ts.tv_nsec ^ ((uint64_t)getpid() << 32);
    const char *tc = getenv("MARGE_TEST_CLOCK");
    if (tc && strncmp(tc, "advanceable", 11) == 0) {
        g_clock_advanceable = true;
        if (tc[11] == '+') {
            double ahead = strtod(tc + 12, NULL);
            if (isfinite(ahead)) g_clock_offset_ns = (int64_t)(ahead * 1e9);
        }
    }

    init_base_dir(argc > 0 ? argv[0] : NULL);
    init_dictionary();

    if (argc >= 3 && strcmp(argv[1], "-e") == 0) {
        return eval_buffer(argv[2], strlen(argv[2]), "<cli>") ? 0 : 1;
    }
    if (argc >= 2) {
        return include_file(argv[1]) ? 0 : 1;
    }
    /* Default: boot the self-hosted Forth Home Assistant hub! */
    return include_file("src/main.fth") ? 0 : 1;
}

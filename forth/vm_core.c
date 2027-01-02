/*
 * Marge-Forth Bare-Metal Core VM implementation.
 *
 * Strictly freestanding C99: zero malloc/free, zero stdio, zero POSIX,
 * zero locale-dependent strtod. Compiles cleanly for x86_64, ARM Cortex-M
 * (arm-none-eabi-gcc -ffreestanding), and RISC-V RV32IMC (ESP32-C3/C6).
 */
#include "vm_core.h"

/* ---- Freestanding mini helpers (no libc dependency) ---- */

static void mc_memzero(void *dst, size_t n) {
    uint8_t *p = (uint8_t *)dst;
    while (n--) *p++ = 0;
}

static int mc_strcmp(const char *a, const char *b) {
    while (*a && (*a == *b)) { a++; b++; }
    return (int)(uint8_t)*a - (int)(uint8_t)*b;
}

static void mc_strcopy(char *dst, size_t cap, const char *src) {
    if (cap == 0) return;
    size_t i = 0;
    if (src) {
        while (src[i] && i + 1 < cap) {
            dst[i] = src[i];
            i++;
        }
    }
    dst[i] = '\0';
}

static uint16_t mc_rd_u16(const uint8_t *p) {
    return (uint16_t)((uint16_t)p[0] | ((uint16_t)p[1] << 8));
}

static int16_t mc_rd_i16(const uint8_t *p) {
    return (int16_t)mc_rd_u16(p);
}

static uint32_t mc_rd_u32(const uint8_t *p) {
    return (uint32_t)p[0]
         | ((uint32_t)p[1] << 8)
         | ((uint32_t)p[2] << 16)
         | ((uint32_t)p[3] << 24);
}

static int32_t mc_rd_i32(const uint8_t *p) {
    return (int32_t)mc_rd_u32(p);
}

static double mc_rd_f64(const uint8_t *p) {
    union {
        uint8_t b[8];
        double  d;
    } u;
    for (int i = 0; i < 8; i++) u.b[i] = p[i];
    return u.d;
}

/* Strict finite decimal parser (rejects empty, trailing garbage, NaN/Inf). */
static bool mc_parse_double(const char *s, double *out) {
    if (!s) return false;
    while (*s == ' ' || *s == '\t' || *s == '\r' || *s == '\n') s++;
    if (!*s) return false;

    double sign = 1.0;
    if (*s == '-') { sign = -1.0; s++; }
    else if (*s == '+') { s++; }

    bool any_digit = false;
    double val = 0.0;
    while (*s >= '0' && *s <= '9') {
        any_digit = true;
        val = val * 10.0 + (double)(*s - '0');
        s++;
    }
    if (*s == '.') {
        s++;
        double frac = 0.1;
        while (*s >= '0' && *s <= '9') {
            any_digit = true;
            val += (double)(*s - '0') * frac;
            frac *= 0.1;
            s++;
        }
    }
    if (!any_digit) return false;

    if (*s == 'e' || *s == 'E') {
        s++;
        int esign = 1;
        if (*s == '-') { esign = -1; s++; }
        else if (*s == '+') { s++; }
        if (*s < '0' || *s > '9') return false;
        int exp = 0;
        while (*s >= '0' && *s <= '9') {
            if (exp < 400) exp = exp * 10 + (*s - '0');
            s++;
        }
        double scale = 1.0;
        for (int i = 0; i < exp; i++) scale *= 10.0;
        if (esign > 0) val *= scale;
        else val /= scale;
    }

    while (*s == ' ' || *s == '\t' || *s == '\r' || *s == '\n') s++;
    if (*s != '\0') return false;
    /* Reject NaN / Inf (freestanding check: val - val == 0.0) */
    double res = sign * val;
    if (!((res - res) == 0.0)) return false;
    *out = res;
    return true;
}

static void mc_memcpy(void *dst, const void *src, size_t n) {
    uint8_t *d = (uint8_t *)dst;
    const uint8_t *s = (const uint8_t *)src;
    while (n--) *d++ = *s++;
}

static bool mc_parse_milli(const char *s, int32_t *out) {
    double v = 0.0;
    if (!mc_parse_double(s, &v)) return false;
    double scaled = v * 1000.0;
    if (scaled >= 2147483000.0) { *out = 2147483000; return true; }
    if (scaled <= -2147483000.0) { *out = -2147483000; return true; }
    *out = (int32_t)(scaled >= 0.0 ? (scaled + 0.5) : (scaled - 0.5));
    return true;
}

static void mc_format_milli(int32_t milli, char *out, size_t cap) {
    if (cap == 0) return;
    size_t pos = 0;
    uint32_t mag;
    if (milli < 0) {
        if (pos + 1 < cap) out[pos++] = '-';
        mag = (uint32_t)(-(int64_t)milli);
    } else {
        mag = (uint32_t)milli;
    }
    uint32_t whole = mag / 1000u;
    uint32_t frac  = mag % 1000u;
    char digits[12];
    int n = 0;
    if (whole == 0) {
        digits[n++] = '0';
    } else {
        while (whole > 0 && n < 11) {
            digits[n++] = (char)('0' + (whole % 10u));
            whole /= 10u;
        }
    }
    while (n > 0 && pos + 1 < cap) out[pos++] = digits[--n];
    if (frac != 0 && pos + 1 < cap) {
        out[pos++] = '.';
        char f[3];
        f[0] = (char)('0' + (frac / 100u));
        f[1] = (char)('0' + ((frac / 10u) % 10u));
        f[2] = (char)('0' + (frac % 10u));
        int flen = 3;
        while (flen > 1 && f[flen - 1] == '0') flen--;
        for (int i = 0; i < flen && pos + 1 < cap; i++) out[pos++] = f[i];
    }
    out[pos] = '\0';
}

/* ---- Entity table ---- */

static VmCoreEntity *mc_find_entity(MargeCore *vm, const char *eid) {
    if (!eid || !eid[0]) return NULL;
    for (uint32_t i = 0; i < VMCORE_MAX_ENTITIES; i++) {
        if (vm->entities[i].used && mc_strcmp(vm->entities[i].entity_id, eid) == 0)
            return &vm->entities[i];
    }
    return NULL;
}

static const VmCoreEntity *mc_find_entity_const(const MargeCore *vm, const char *eid) {
    if (!eid || !eid[0]) return NULL;
    for (uint32_t i = 0; i < VMCORE_MAX_ENTITIES; i++) {
        if (vm->entities[i].used && mc_strcmp(vm->entities[i].entity_id, eid) == 0)
            return &vm->entities[i];
    }
    return NULL;
}

static VmCoreEntity *mc_upsert_entity(MargeCore *vm, const char *eid) {
    VmCoreEntity *e = mc_find_entity(vm, eid);
    if (e) return e;
    for (uint32_t i = 0; i < VMCORE_MAX_ENTITIES; i++) {
        if (!vm->entities[i].used) {
            vm->entities[i].used = 1;
            mc_strcopy(vm->entities[i].entity_id, VMCORE_EID_MAX, eid);
            vm->entities[i].state[0] = '\0';
            return &vm->entities[i];
        }
    }
    return NULL;
}

const char *vmcore_str(const MargeCore *vm, uint16_t idx) {
    if (!vm || !vm->rom || idx == NO_STR || idx >= vm->n_strings) return "";
    return (const char *)(vm->rom + vm->str_off[idx]);
}

const char *vmcore_get_state(const MargeCore *vm, const char *eid) {
    const VmCoreEntity *e = mc_find_entity_const(vm, eid);
    return e ? e->state : NULL;
}

/* ---- Forth stack & bytecode execution ---- */

static void mc_push(VmCoreTask *t, int32_t v) {
    if (t->sp < VMCORE_DSTACK_DEPTH) t->dstack[t->sp++] = v;
}

static int32_t mc_pop(VmCoreTask *t) {
    if (t->sp > 0) return t->dstack[--t->sp];
    return 0;
}

static bool mc_numeric_matches(const char *state_s, uint8_t flags, double above, double below) {
    double v = 0.0;
    if (!mc_parse_double(state_s, &v)) return false;
    if ((flags & 1u) && !(v > above)) return false;
    if ((flags & 2u) && !(v < below)) return false;
    return true;
}

static int mc_exec_math_op(MargeCore *vm, VmCoreTask *t, uint8_t op) {
    switch (op) {
        case OP_ADD: {
            uint32_t b = (uint32_t)mc_pop(t), a = (uint32_t)mc_pop(t);
            mc_push(t, (int32_t)(a + b));
            return 1;
        }
        case OP_SUB: {
            uint32_t b = (uint32_t)mc_pop(t), a = (uint32_t)mc_pop(t);
            mc_push(t, (int32_t)(a - b));
            return 1;
        }
        case OP_MUL_FP: {
            int64_t b = (int64_t)mc_pop(t), a = (int64_t)mc_pop(t);
            int64_t prod = a * b;
            /* Round-to-nearest milli-unit */
            int64_t res = (prod >= 0) ? ((prod + 500) / 1000) : ((prod - 500) / 1000);
            mc_push(t, (int32_t)res);
            return 1;
        }
        case OP_DIV_FP: {
            int64_t b = (int64_t)mc_pop(t), a = (int64_t)mc_pop(t);
            if (b == 0) return -1;
            int64_t num = a * 1000;
            int64_t res = num / b;
            mc_push(t, (int32_t)res);
            return 1;
        }
        case OP_MIN: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a < b ? a : b);
            return 1;
        }
        case OP_MAX: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a > b ? a : b);
            return 1;
        }
        case OP_CMP_GT: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a > b ? 1 : 0);
            return 1;
        }
        case OP_CMP_LT: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a < b ? 1 : 0);
            return 1;
        }
        case OP_CMP_GE: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a >= b ? 1 : 0);
            return 1;
        }
        case OP_CMP_LE: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a <= b ? 1 : 0);
            return 1;
        }
        case OP_CMP_EQ: {
            int32_t b = mc_pop(t), a = mc_pop(t);
            mc_push(t, a == b ? 1 : 0);
            return 1;
        }
        case OP_GET_NUM_DEF: {
            if (t->pc + 6 > vm->code_len) return -1;
            uint16_t eid_s = mc_rd_u16(vm->code + t->pc);
            int32_t  def_m = mc_rd_i32(vm->code + t->pc + 2);
            t->pc += 6;
            const char *cur = vmcore_get_state(vm, vmcore_str(vm, eid_s));
            int32_t val = def_m;
            if (cur) (void)mc_parse_milli(cur, &val);
            mc_push(t, val);
            return 1;
        }
        default:
            return 0;
    }
}

static bool mc_eval_cond(MargeCore *vm, uint16_t cond_pc) {
    if (cond_pc == NO_PC) return true;
    VmCoreTask t;
    mc_memzero(&t, sizeof(t));
    t.pc = cond_pc;
    int guard = 4096;
    while (guard-- > 0 && t.pc < vm->code_len) {
        uint8_t op = vm->code[t.pc++];
        vm->vm_ops_executed++;
        switch (op) {
            case OP_EXIT:
                return mc_pop(&t) != 0;
            case OP_CALL_SUB: {
                if (t.pc + 2 > vm->code_len || t.rsp >= VMCORE_RSTACK_DEPTH) return false;
                uint16_t target = mc_rd_u16(vm->code + t.pc);
                t.pc += 2;
                if (target >= vm->code_len) return false;
                t.rstack[t.rsp++] = t.pc;
                t.pc = target;
                break;
            }
            case OP_RET:
                if (t.rsp > 0) {
                    t.pc = t.rstack[--t.rsp];
                    break;
                }
                return mc_pop(&t) != 0;
            case OP_LIT_I32:
                if (t.pc + 4 > vm->code_len) return false;
                mc_push(&t, mc_rd_i32(vm->code + t.pc));
                t.pc += 4;
                break;
            case OP_DUP: {
                int32_t v = t.sp > 0 ? t.dstack[t.sp - 1] : 0;
                mc_push(&t, v);
                break;
            }
            case OP_DROP:
                (void)mc_pop(&t);
                break;
            case OP_AND: {
                int32_t b = mc_pop(&t), a = mc_pop(&t);
                mc_push(&t, (a && b) ? 1 : 0);
                break;
            }
            case OP_OR: {
                int32_t b = mc_pop(&t), a = mc_pop(&t);
                mc_push(&t, (a || b) ? 1 : 0);
                break;
            }
            case OP_NOT: {
                int32_t a = mc_pop(&t);
                mc_push(&t, a ? 0 : 1);
                break;
            }
            case OP_BRANCH: {
                if (t.pc + 2 > vm->code_len) return false;
                int16_t rel = mc_rd_i16(vm->code + t.pc);
                t.pc += 2;
                int32_t next = (int32_t)t.pc + (int32_t)rel;
                if (next < 0 || next > (int32_t)vm->code_len) return false;
                t.pc = (uint16_t)next;
                break;
            }
            case OP_0BRANCH: {
                if (t.pc + 2 > vm->code_len) return false;
                int16_t rel = mc_rd_i16(vm->code + t.pc);
                t.pc += 2;
                if (mc_pop(&t) == 0) {
                    int32_t next = (int32_t)t.pc + (int32_t)rel;
                    if (next < 0 || next > (int32_t)vm->code_len) return false;
                    t.pc = (uint16_t)next;
                }
                break;
            }
            case OP_STATE_EQ: {
                if (t.pc + 4 > vm->code_len) return false;
                uint16_t eid_s = mc_rd_u16(vm->code + t.pc);
                uint16_t st_s  = mc_rd_u16(vm->code + t.pc + 2);
                t.pc += 4;
                const char *cur = vmcore_get_state(vm, vmcore_str(vm, eid_s));
                mc_push(&t, (cur && mc_strcmp(cur, vmcore_str(vm, st_s)) == 0) ? 1 : 0);
                break;
            }
            case OP_STATE_NUM_CMP: {
                if (t.pc + 19 > vm->code_len) return false;
                uint16_t eid_s = mc_rd_u16(vm->code + t.pc);
                uint8_t  mask  = vm->code[t.pc + 2];
                double   above = mc_rd_f64(vm->code + t.pc + 3);
                double   below = mc_rd_f64(vm->code + t.pc + 11);
                t.pc += 19;
                const char *cur = vmcore_get_state(vm, vmcore_str(vm, eid_s));
                mc_push(&t, (cur && mc_numeric_matches(cur, mask, above, below)) ? 1 : 0);
                break;
            }
            default: {
                int mr = mc_exec_math_op(vm, &t, op);
                if (mr <= 0) return false;
                break;
            }
        }
    }
    return false;
}

static void mc_start_auto_run(MargeCore *vm, uint16_t aidx, uint64_t now_ms);
static void mc_enqueue_state_evt(MargeCore *vm, const char *eid,
                                 const char *old_state, const char *new_state);

static void mc_apply_builtin_service(MargeCore *vm, const char *domain,
                                     const char *service, const char *eid,
                                     uint64_t now_ms) {
    (void)now_ms;
    if (mc_strcmp(domain, "switch") == 0 && eid && eid[0]) {
        const char *cur = vmcore_get_state(vm, eid);
        const char *nxt = NULL;
        if (mc_strcmp(service, "turn_on") == 0) nxt = "on";
        else if (mc_strcmp(service, "turn_off") == 0) nxt = "off";
        else if (mc_strcmp(service, "toggle") == 0) nxt = (cur && mc_strcmp(cur, "on") == 0) ? "off" : "on";
        if (nxt) {
            VmCoreEntity *e = mc_upsert_entity(vm, eid);
            if (e) {
                char prev[VMCORE_STATE_MAX];
                bool had = (e->state[0] != '\0');
                mc_strcopy(prev, sizeof(prev), e->state);
                if (!had || mc_strcmp(prev, nxt) != 0) {
                    mc_strcopy(e->state, VMCORE_STATE_MAX, nxt);
                    mc_enqueue_state_evt(vm, eid, had ? prev : NULL, e->state);
                }
            }
        }
    } else if (mc_strcmp(domain, "automation") == 0 && eid && eid[0]) {
        for (uint16_t i = 0; i < vm->n_autos; i++) {
            const char *aeid = vmcore_str(vm, vm->autos[i].entity_id_str);
            if (mc_strcmp(aeid, eid) != 0) continue;
            if (mc_strcmp(service, "turn_off") == 0) {
                vm->autos[i].enabled = 0;
                VmCoreEntity *e = mc_upsert_entity(vm, aeid);
                if (e) mc_strcopy(e->state, VMCORE_STATE_MAX, "off");
            } else if (mc_strcmp(service, "turn_on") == 0) {
                vm->autos[i].enabled = 1;
                VmCoreEntity *e = mc_upsert_entity(vm, aeid);
                if (e) mc_strcopy(e->state, VMCORE_STATE_MAX, "on");
            } else if (mc_strcmp(service, "toggle") == 0) {
                vm->autos[i].enabled = vm->autos[i].enabled ? 0 : 1;
                VmCoreEntity *e = mc_upsert_entity(vm, aeid);
                if (e) mc_strcopy(e->state, VMCORE_STATE_MAX, vm->autos[i].enabled ? "on" : "off");
            }
        }
    }

    if (vm->hooks.on_service_call) {
        vm->hooks.on_service_call(vm->user_ctx, domain, service, eid ? eid : "");
    }
}

static void mc_finish_task(MargeCore *vm, VmCoreTask *t, uint64_t now_ms) {
    uint16_t aidx = t->auto_idx;
    t->active = 0;
    t->sleeping = 0;
    if (aidx < vm->n_autos) {
        VmCoreAuto *a = &vm->autos[aidx];
        if (a->current_runs > 0) a->current_runs--;
        if (a->mode == MODE_QUEUED && a->current_runs == 0 && a->queued_runs > 0) {
            a->queued_runs--;
            mc_start_auto_run(vm, aidx, now_ms);
        }
    }
}

static void mc_run_task(MargeCore *vm, VmCoreTask *t, uint64_t now_ms) {
    int guard = 8192;
    while (guard-- > 0 && t->active && !t->sleeping && t->pc < vm->code_len) {
        uint8_t op = vm->code[t->pc++];
        vm->vm_ops_executed++;
        switch (op) {
            case OP_EXIT:
                mc_finish_task(vm, t, now_ms);
                return;
            case OP_CALL_SUB: {
                if (t->pc + 2 > vm->code_len || t->rsp >= VMCORE_RSTACK_DEPTH) {
                    mc_finish_task(vm, t, now_ms);
                    return;
                }
                uint16_t target = mc_rd_u16(vm->code + t->pc);
                t->pc += 2;
                if (target >= vm->code_len) {
                    mc_finish_task(vm, t, now_ms);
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
                mc_finish_task(vm, t, now_ms);
                return;
            case OP_LIT_I32:
                if (t->pc + 4 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                mc_push(t, mc_rd_i32(vm->code + t->pc));
                t->pc += 4;
                break;
            case OP_DUP: {
                int32_t v = t->sp > 0 ? t->dstack[t->sp - 1] : 0;
                mc_push(t, v);
                break;
            }
            case OP_DROP:
                (void)mc_pop(t);
                break;
            case OP_AND: {
                int32_t b = mc_pop(t), a = mc_pop(t);
                mc_push(t, (a && b) ? 1 : 0);
                break;
            }
            case OP_OR: {
                int32_t b = mc_pop(t), a = mc_pop(t);
                mc_push(t, (a || b) ? 1 : 0);
                break;
            }
            case OP_NOT: {
                int32_t a = mc_pop(t);
                mc_push(t, a ? 0 : 1);
                break;
            }
            case OP_BRANCH: {
                if (t->pc + 2 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                int16_t rel = mc_rd_i16(vm->code + t->pc);
                t->pc += 2;
                int32_t next = (int32_t)t->pc + (int32_t)rel;
                if (next < 0 || next > (int32_t)vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                t->pc = (uint16_t)next;
                break;
            }
            case OP_0BRANCH: {
                if (t->pc + 2 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                int16_t rel = mc_rd_i16(vm->code + t->pc);
                t->pc += 2;
                if (mc_pop(t) == 0) {
                    int32_t next = (int32_t)t->pc + (int32_t)rel;
                    if (next < 0 || next > (int32_t)vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                    t->pc = (uint16_t)next;
                }
                break;
            }
            case OP_STATE_EQ: {
                if (t->pc + 4 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                uint16_t eid_s = mc_rd_u16(vm->code + t->pc);
                uint16_t st_s  = mc_rd_u16(vm->code + t->pc + 2);
                t->pc += 4;
                const char *cur = vmcore_get_state(vm, vmcore_str(vm, eid_s));
                mc_push(t, (cur && mc_strcmp(cur, vmcore_str(vm, st_s)) == 0) ? 1 : 0);
                break;
            }
            case OP_STATE_NUM_CMP: {
                if (t->pc + 19 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                uint16_t eid_s = mc_rd_u16(vm->code + t->pc);
                uint8_t  mask  = vm->code[t->pc + 2];
                double   above = mc_rd_f64(vm->code + t->pc + 3);
                double   below = mc_rd_f64(vm->code + t->pc + 11);
                t->pc += 19;
                const char *cur = vmcore_get_state(vm, vmcore_str(vm, eid_s));
                mc_push(t, (cur && mc_numeric_matches(cur, mask, above, below)) ? 1 : 0);
                break;
            }
            case OP_SVC_CALL:
            case OP_SVC_CALL_ONE: {
                if (t->pc + 6 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                uint16_t dom_s = mc_rd_u16(vm->code + t->pc);
                uint16_t svc_s = mc_rd_u16(vm->code + t->pc + 2);
                uint16_t eid_s = mc_rd_u16(vm->code + t->pc + 4);
                t->pc += 6;
                mc_apply_builtin_service(vm, vmcore_str(vm, dom_s),
                                         vmcore_str(vm, svc_s),
                                         vmcore_str(vm, eid_s), now_ms);
                break;
            }
            case OP_MQTT_PUB: {
                if (t->pc + 6 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                uint16_t top_s = mc_rd_u16(vm->code + t->pc);
                uint16_t pay_s = mc_rd_u16(vm->code + t->pc + 2);
                uint8_t  qos   = vm->code[t->pc + 4];
                uint8_t  ret   = vm->code[t->pc + 5];
                t->pc += 6;
                if (vm->hooks.on_mqtt_publish) {
                    vm->hooks.on_mqtt_publish(vm->user_ctx,
                                              vmcore_str(vm, top_s),
                                              vmcore_str(vm, pay_s),
                                              qos, ret);
                }
                break;
            }
            case OP_DELAY_MS: {
                if (t->pc + 4 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                uint32_t ms = mc_rd_u32(vm->code + t->pc);
                t->pc += 4;
                if (ms > 0) {
                    t->sleeping = 1;
                    t->wake_ms = now_ms + (uint64_t)ms;
                    return;
                }
                break;
            }
            case OP_ASSERT_COND:
                if (mc_pop(t) == 0) {
                    mc_finish_task(vm, t, now_ms);
                    return;
                }
                break;
            case OP_DEC_JNZ: {
                if (t->pc + 2 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                int16_t rel = mc_rd_i16(vm->code + t->pc);
                t->pc += 2;
                /* Unsigned subtraction avoids signed integer overflow UB on INT32_MIN */
                uint32_t u = (uint32_t)mc_pop(t);
                u -= 1u;
                int32_t n = (int32_t)u;
                mc_push(t, n);
                if (n > 0) {
                    int32_t next = (int32_t)t->pc + (int32_t)rel;
                    if (next < 0 || next > (int32_t)vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                    t->pc = (uint16_t)next;
                }
                break;
            }
            case OP_SET_NUM: {
                if (t->pc + 2 > vm->code_len) { mc_finish_task(vm, t, now_ms); return; }
                uint16_t eid_s = mc_rd_u16(vm->code + t->pc);
                t->pc += 2;
                int32_t val = mc_pop(t);
                const char *eid = vmcore_str(vm, eid_s);
                if (eid && eid[0]) {
                    char buf[VMCORE_STATE_MAX];
                    mc_format_milli(val, buf, sizeof(buf));
                    VmCoreEntity *e = mc_upsert_entity(vm, eid);
                    if (e) {
                        char prev[VMCORE_STATE_MAX];
                        bool had = (e->state[0] != '\0');
                        mc_strcopy(prev, sizeof(prev), e->state);
                        if (!had || mc_strcmp(prev, buf) != 0) {
                            mc_strcopy(e->state, VMCORE_STATE_MAX, buf);
                            mc_enqueue_state_evt(vm, eid, had ? prev : NULL, e->state);
                        }
                    }
                }
                break;
            }
            default: {
                int mr = mc_exec_math_op(vm, t, op);
                if (mr <= 0) {
                    mc_finish_task(vm, t, now_ms);
                    return;
                }
                break;
            }
        }
    }
    if (t->active && !t->sleeping) mc_finish_task(vm, t, now_ms);
}

static void mc_cancel_auto_tasks(MargeCore *vm, uint16_t aidx) {
    for (uint32_t i = 0; i < VMCORE_MAX_TASKS; i++) {
        if (vm->tasks[i].active && vm->tasks[i].auto_idx == aidx) {
            vm->tasks[i].active = 0;
            vm->tasks[i].sleeping = 0;
        }
    }
    vm->autos[aidx].current_runs = 0;
    vm->autos[aidx].queued_runs = 0;
}

static void mc_start_auto_run(MargeCore *vm, uint16_t aidx, uint64_t now_ms) {
    if (aidx >= vm->n_autos) return;
    VmCoreAuto *a = &vm->autos[aidx];
    if (!a->enabled) return;

    if (a->mode == MODE_SINGLE && a->current_runs >= 1) return;
    if (a->mode == MODE_RESTART && a->current_runs >= 1) {
        mc_cancel_auto_tasks(vm, aidx);
    }
    if (a->mode == MODE_QUEUED && a->current_runs >= 1) {
        if (a->queued_runs < a->max_runs && a->queued_runs < 250) a->queued_runs++;
        return;
    }
    if (a->mode == MODE_PARALLEL && a->current_runs >= a->max_runs) return;

    VmCoreTask *slot = NULL;
    for (uint32_t i = 0; i < VMCORE_MAX_TASKS; i++) {
        if (!vm->tasks[i].active) { slot = &vm->tasks[i]; break; }
    }
    if (!slot) return;

    mc_memzero(slot, sizeof(*slot));
    slot->active = 1;
    slot->auto_idx = aidx;
    slot->pc = a->act_pc;
    a->current_runs++;
    vm->runs_started++;

    if (vm->hooks.on_auto_triggered) {
        vm->hooks.on_auto_triggered(vm->user_ctx, aidx,
                                    vmcore_str(vm, a->entity_id_str),
                                    vmcore_str(vm, a->alias_str));
    }

    mc_run_task(vm, slot, now_ms);
}

/* ---- Hold timers (`for:`) ---- */

static void mc_cancel_hold(MargeCore *vm, uint16_t trig_idx) {
    for (uint32_t i = 0; i < VMCORE_MAX_HOLDS; i++) {
        if (vm->holds[i].active && vm->holds[i].trig_idx == trig_idx) {
            vm->holds[i].active = 0;
        }
    }
}

static void mc_schedule_hold(MargeCore *vm, uint16_t trig_idx, uint64_t fire_ms) {
    mc_cancel_hold(vm, trig_idx);
    for (uint32_t i = 0; i < VMCORE_MAX_HOLDS; i++) {
        if (!vm->holds[i].active) {
            vm->holds[i].active = 1;
            vm->holds[i].trig_idx = trig_idx;
            vm->holds[i].fire_ms = fire_ms;
            return;
        }
    }
}

/* ---- Iterative event queue & trigger matching ---- */

static void mc_enqueue_state_evt(MargeCore *vm, const char *eid,
                                 const char *old_state, const char *new_state) {
    if (vm->evt_count >= VMCORE_EVT_QUEUE) return;
    VmCoreStateEvt *ev = &vm->evt_q[vm->evt_tail];
    ev->has_old = (old_state != NULL) ? 1 : 0;
    mc_strcopy(ev->eid, VMCORE_EID_MAX, eid);
    mc_strcopy(ev->old_state, VMCORE_STATE_MAX, old_state ? old_state : "");
    mc_strcopy(ev->new_state, VMCORE_STATE_MAX, new_state ? new_state : "");
    vm->evt_tail = (uint8_t)((vm->evt_tail + 1u) % VMCORE_EVT_QUEUE);
    vm->evt_count++;
}

static void mc_process_one_state_evt(MargeCore *vm, const VmCoreStateEvt *ev, uint64_t now_ms) {
    const char *old_s = ev->has_old ? ev->old_state : NULL;
    const char *new_s = ev->new_state;

    for (uint16_t i = 0; i < vm->n_triggers; i++) {
        const VmCoreTrigger *tr = &vm->triggers[i];
        if (tr->auto_idx >= vm->n_autos) continue;
        if (mc_strcmp(vmcore_str(vm, tr->target_str), ev->eid) != 0) continue;

        bool matched = false;
        if (tr->kind == TRIG_STATE) {
            bool changed = (!old_s || mc_strcmp(old_s, new_s) != 0);
            if (!changed) continue;
            bool to_ok = (tr->to_str == NO_STR) ||
                         (mc_strcmp(new_s, vmcore_str(vm, tr->to_str)) == 0);
            bool from_ok = (tr->from_str == NO_STR) ||
                           (old_s && mc_strcmp(old_s, vmcore_str(vm, tr->from_str)) == 0);
            if (!to_ok) mc_cancel_hold(vm, i);
            matched = from_ok && to_ok;
        } else if (tr->kind == TRIG_NUMERIC) {
            bool new_in = mc_numeric_matches(new_s, tr->flags, tr->above, tr->below);
            if (!new_in) {
                mc_cancel_hold(vm, i);
                continue;
            }
            bool old_in = (old_s != NULL) &&
                          mc_numeric_matches(old_s, tr->flags, tr->above, tr->below);
            matched = !old_in;
        }

        if (!matched) continue;
        if (!vm->autos[tr->auto_idx].enabled) continue;

        if (tr->hold_ms > 0) {
            mc_schedule_hold(vm, i, now_ms + (uint64_t)tr->hold_ms);
        } else if (mc_eval_cond(vm, vm->autos[tr->auto_idx].cond_pc)) {
            mc_start_auto_run(vm, tr->auto_idx, now_ms);
        }
    }
}

static void mc_drain_events(MargeCore *vm, uint64_t now_ms) {
    if (vm->dispatching) return;
    vm->dispatching = 1;
    uint32_t budget = VMCORE_MAX_DISPATCH;
    while (vm->evt_count > 0 && budget-- > 0) {
        VmCoreStateEvt ev = vm->evt_q[vm->evt_head];
        vm->evt_head = (uint8_t)((vm->evt_head + 1u) % VMCORE_EVT_QUEUE);
        vm->evt_count--;
        mc_process_one_state_evt(vm, &ev, now_ms);
    }
    /* Drop overflowed queue tail if a runaway loop exhausted dispatch budget */
    if (budget == 0) {
        vm->evt_head = vm->evt_tail = vm->evt_count = 0;
    }
    vm->dispatching = 0;
}

/* ---- CRC32 & Static eBPF-Style ROM Verifier ---- */

uint32_t vmcore_crc32(const uint8_t *data, uint32_t len) {
    uint32_t crc = 0xFFFFFFFFu;
    if (!data) return 0;
    for (uint32_t i = 0; i < len; i++) {
        crc ^= (uint32_t)data[i];
        for (int b = 0; b < 8; b++) {
            uint32_t mask = (uint32_t)(-(int32_t)(crc & 1u));
            crc = (crc >> 1) ^ (0xEDB88320u & mask);
        }
    }
    return ~crc;
}

static bool mc_verify_bytecode(const uint8_t *code, uint16_t code_len, uint16_t n_strings) {
    uint32_t pc = 0;
    while (pc < (uint32_t)code_len) {
        uint8_t op = code[pc++];
        switch (op) {
            case OP_EXIT:
            case OP_RET:
            case OP_DUP:
            case OP_DROP:
            case OP_AND:
            case OP_OR:
            case OP_NOT:
            case OP_ASSERT_COND:
            case OP_ADD:
            case OP_SUB:
            case OP_MUL_FP:
            case OP_DIV_FP:
            case OP_MIN:
            case OP_MAX:
            case OP_CMP_GT:
            case OP_CMP_LT:
            case OP_CMP_GE:
            case OP_CMP_LE:
            case OP_CMP_EQ:
                break;
            case OP_LIT_I32:
            case OP_DELAY_MS:
                if (pc + 4u > (uint32_t)code_len) return false;
                pc += 4u;
                break;
            case OP_BRANCH:
            case OP_0BRANCH:
            case OP_DEC_JNZ: {
                if (pc + 2u > (uint32_t)code_len) return false;
                int16_t rel = mc_rd_i16(code + pc);
                pc += 2u;
                int32_t target = (int32_t)pc + (int32_t)rel;
                if (target < 0 || target > (int32_t)code_len) return false;
                break;
            }
            case OP_CALL_SUB: {
                if (pc + 2u > (uint32_t)code_len) return false;
                uint16_t target = mc_rd_u16(code + pc);
                pc += 2u;
                if (target >= code_len) return false;
                break;
            }
            case OP_STATE_EQ: {
                if (pc + 4u > (uint32_t)code_len) return false;
                uint16_t s1 = mc_rd_u16(code + pc);
                uint16_t s2 = mc_rd_u16(code + pc + 2);
                if (s1 >= n_strings || s2 >= n_strings) return false;
                pc += 4u;
                break;
            }
            case OP_STATE_NUM_CMP: {
                if (pc + 19u > (uint32_t)code_len) return false;
                uint16_t s1 = mc_rd_u16(code + pc);
                if (s1 >= n_strings) return false;
                pc += 19u;
                break;
            }
            case OP_SVC_CALL:
            case OP_SVC_CALL_ONE: {
                if (pc + 6u > (uint32_t)code_len) return false;
                uint16_t dom = mc_rd_u16(code + pc);
                uint16_t svc = mc_rd_u16(code + pc + 2);
                uint16_t eid = mc_rd_u16(code + pc + 4);
                if (dom >= n_strings || svc >= n_strings) return false;
                if (eid != NO_STR && eid >= n_strings) return false;
                pc += 6u;
                break;
            }
            case OP_MQTT_PUB: {
                if (pc + 6u > (uint32_t)code_len) return false;
                uint16_t top = mc_rd_u16(code + pc);
                uint16_t pay = mc_rd_u16(code + pc + 2);
                if (top >= n_strings || pay >= n_strings) return false;
                pc += 6u;
                break;
            }
            case OP_GET_NUM_DEF: {
                if (pc + 6u > (uint32_t)code_len) return false;
                uint16_t eid = mc_rd_u16(code + pc);
                if (eid >= n_strings) return false;
                pc += 6u;
                break;
            }
            case OP_SET_NUM: {
                if (pc + 2u > (uint32_t)code_len) return false;
                uint16_t eid = mc_rd_u16(code + pc);
                if (eid >= n_strings) return false;
                pc += 2u;
                break;
            }
            default:
                return false; /* Reject unknown/corrupt opcodes before loading */
        }
    }
    return true;
}

bool vmcore_validate_rom(const uint8_t *rom, uint32_t rom_len) {
    if (!rom || rom_len < MFB_HEADER_LEN) return false;
    if (rom[0] != 'M' || rom[1] != 'F' || rom[2] != 'B' || rom[3] != '1') return false;

    uint16_t n_strings  = mc_rd_u16(rom + 4);
    uint16_t n_autos    = mc_rd_u16(rom + 6);
    uint16_t n_triggers = mc_rd_u16(rom + 8);
    uint16_t code_len   = mc_rd_u16(rom + 10);
    uint32_t str_bytes  = mc_rd_u32(rom + 12);

    if (n_strings > VMCORE_MAX_STRINGS ||
        n_autos > VMCORE_MAX_AUTOS ||
        n_triggers > VMCORE_MAX_TRIGGERS) {
        return false;
    }

    uint32_t off = MFB_HEADER_LEN;
    for (uint16_t i = 0; i < n_strings; i++) {
        if (off + 2u > rom_len) return false;
        uint16_t slen = mc_rd_u16(rom + off);
        off += 2u;
        if (off + (uint32_t)slen + 1u > rom_len) return false;
        if (rom[off + slen] != 0) return false;
        off += (uint32_t)slen + 1u;
    }
    if (off != MFB_HEADER_LEN + str_bytes) return false;

    for (uint16_t i = 0; i < n_autos; i++) {
        if (off + MFB_AUTO_LEN > rom_len) return false;
        uint16_t cond_pc = mc_rd_u16(rom + off + 10);
        uint16_t act_pc  = mc_rd_u16(rom + off + 12);
        if (cond_pc != NO_PC && cond_pc >= code_len) return false;
        if (act_pc >= code_len && code_len > 0) return false;
        off += MFB_AUTO_LEN;
    }

    for (uint16_t i = 0; i < n_triggers; i++) {
        if (off + MFB_TRIG_LEN > rom_len) return false;
        uint16_t aidx = mc_rd_u16(rom + off + 0);
        if (aidx >= n_autos) return false;
        off += MFB_TRIG_LEN;
    }

    if (off + (uint32_t)code_len > rom_len) return false;
    return mc_verify_bytecode(rom + off, code_len, n_strings);
}

/* ---- Public API ---- */

bool vmcore_init(MargeCore *vm,
                 const uint8_t *rom,
                 uint32_t rom_len,
                 const MargeCoreHooks *hooks,
                 void *user_ctx) {
    if (!vm || !vmcore_validate_rom(rom, rom_len)) return false;
    mc_memzero(vm, sizeof(*vm));
    if (hooks) vm->hooks = *hooks;
    vm->user_ctx = user_ctx;

    uint16_t n_strings  = mc_rd_u16(rom + 4);
    uint16_t n_autos    = mc_rd_u16(rom + 6);
    uint16_t n_triggers = mc_rd_u16(rom + 8);
    uint16_t code_len   = mc_rd_u16(rom + 10);

    uint32_t off = MFB_HEADER_LEN;
    for (uint16_t i = 0; i < n_strings; i++) {
        uint16_t slen = mc_rd_u16(rom + off);
        off += 2u;
        vm->str_off[i] = (uint16_t)off;
        vm->str_len[i] = slen;
        off += (uint32_t)slen + 1u;
    }

    for (uint16_t i = 0; i < n_autos; i++) {
        VmCoreAuto *a = &vm->autos[i];
        a->id_str        = mc_rd_u16(rom + off + 0);
        a->alias_str     = mc_rd_u16(rom + off + 2);
        a->entity_id_str = mc_rd_u16(rom + off + 4);
        a->mode          = rom[off + 6];
        a->initial_state = rom[off + 7];
        a->max_runs      = mc_rd_u16(rom + off + 8);
        a->cond_pc       = mc_rd_u16(rom + off + 10);
        a->act_pc        = mc_rd_u16(rom + off + 12);
        a->enabled       = (a->initial_state != 0) ? 1 : 0;
        off += MFB_AUTO_LEN;
    }

    for (uint16_t i = 0; i < n_triggers; i++) {
        VmCoreTrigger *t = &vm->triggers[i];
        t->auto_idx   = mc_rd_u16(rom + off + 0);
        t->kind       = rom[off + 2];
        t->flags      = rom[off + 3];
        t->target_str = mc_rd_u16(rom + off + 4);
        t->from_str   = mc_rd_u16(rom + off + 6);
        t->to_str     = mc_rd_u16(rom + off + 8);
        t->hold_ms    = mc_rd_u32(rom + off + 10);
        t->above      = mc_rd_f64(rom + off + 14);
        t->below      = mc_rd_f64(rom + off + 22);
        off += MFB_TRIG_LEN;
    }

    vm->rom        = rom;
    vm->rom_len    = rom_len;
    vm->n_strings  = n_strings;
    vm->n_autos    = n_autos;
    vm->n_triggers = n_triggers;
    vm->code       = rom + off;
    vm->code_len   = code_len;
    return true;
}

bool vmcore_reload_preserve_states(MargeCore *vm,
                                   const uint8_t *rom,
                                   uint32_t rom_len,
                                   const MargeCoreHooks *hooks,
                                   void *user_ctx) {
    if (!vm || !vmcore_validate_rom(rom, rom_len)) return false;
    VmCoreEntity saved[VMCORE_MAX_ENTITIES];
    uint32_t prev_ops = vm->vm_ops_executed;
    uint32_t prev_runs = vm->runs_started;
    mc_memcpy(saved, vm->entities, sizeof(saved));
    if (!vmcore_init(vm, rom, rom_len, hooks, user_ctx)) return false;
    mc_memcpy(vm->entities, saved, sizeof(saved));
    vm->vm_ops_executed = prev_ops;
    vm->runs_started = prev_runs;
    return true;
}

/* ---- Dual-Slot A/B Failsafe ROM Manager ---- */

static bool mc_slot_healthy(const VmCoreRomSlot *s) {
    if (!s || s->magic != VMCORE_SLOT_MAGIC) return false;
    if (s->rom_len == 0 || s->rom_len > VMCORE_SLOT_MAX) return false;
    if (s->state != VMCORE_SLOT_CONFIRMED && s->state != VMCORE_SLOT_CANDIDATE) return false;
    if (vmcore_crc32(s->data, s->rom_len) != s->crc32) return false;
    return vmcore_validate_rom(s->data, s->rom_len);
}

bool vmcore_slots_init(MargeDualSlot *ds, const uint8_t *factory_rom, uint32_t factory_len) {
    if (!ds || !factory_rom || factory_len == 0 || factory_len > VMCORE_SLOT_MAX) return false;
    if (!vmcore_validate_rom(factory_rom, factory_len)) return false;
    mc_memzero(ds, sizeof(*ds));
    VmCoreRomSlot *s0 = &ds->slots[0];
    s0->magic = VMCORE_SLOT_MAGIC;
    s0->seq = 1;
    s0->rom_len = factory_len;
    s0->crc32 = vmcore_crc32(factory_rom, factory_len);
    s0->state = VMCORE_SLOT_CONFIRMED;
    s0->boot_attempts = 0;
    mc_memcpy(s0->data, factory_rom, factory_len);
    ds->active_idx = 0;
    ds->last_confirmed_idx = 0;
    return true;
}

bool vmcore_slots_boot(MargeDualSlot *ds, MargeCore *vm,
                       const MargeCoreHooks *hooks, void *user_ctx) {
    if (!ds || !vm) return false;
    uint8_t idx = ds->active_idx & 1u;
    VmCoreRomSlot *act = &ds->slots[idx];

    /* If an unconfirmed candidate already tried to boot once, watchdog tripped -> rollback! */
    bool need_fallback = false;
    if (!mc_slot_healthy(act)) {
        need_fallback = true;
    } else if (act->state == VMCORE_SLOT_CANDIDATE && act->boot_attempts >= 1u) {
        act->state = VMCORE_SLOT_REJECTED;
        need_fallback = true;
    }

    if (need_fallback) {
        if (ds->last_confirmed_idx > 1u) return false;
        VmCoreRomSlot *fb = &ds->slots[ds->last_confirmed_idx];
        if (!mc_slot_healthy(fb)) return false;
        ds->active_idx = ds->last_confirmed_idx;
        ds->rollbacks++;
        return vmcore_init(vm, fb->data, fb->rom_len, hooks, user_ctx);
    }

    if (act->state == VMCORE_SLOT_CANDIDATE) act->boot_attempts++;
    return vmcore_init(vm, act->data, act->rom_len, hooks, user_ctx);
}

bool vmcore_slots_stage(MargeDualSlot *ds, const uint8_t *new_rom,
                        uint32_t new_len, uint32_t expected_crc32) {
    if (!ds || !new_rom || new_len == 0 || new_len > VMCORE_SLOT_MAX) {
        if (ds) ds->rejects++;
        return false;
    }
    uint32_t actual_crc = vmcore_crc32(new_rom, new_len);
    if (expected_crc32 != 0 && actual_crc != expected_crc32) {
        ds->rejects++;
        return false;
    }
    if (!vmcore_validate_rom(new_rom, new_len)) {
        ds->rejects++;
        return false;
    }

    uint8_t target_idx = (uint8_t)(1u - (ds->active_idx & 1u));
    uint32_t next_seq = ds->slots[ds->active_idx & 1u].seq + 1u;
    VmCoreRomSlot *dst = &ds->slots[target_idx];
    dst->magic = VMCORE_SLOT_MAGIC;
    dst->seq = next_seq;
    dst->rom_len = new_len;
    dst->crc32 = actual_crc;
    dst->state = VMCORE_SLOT_CANDIDATE;
    dst->boot_attempts = 0;
    mc_memcpy(dst->data, new_rom, new_len);
    return true;
}

bool vmcore_slots_activate_candidate(MargeDualSlot *ds, MargeCore *vm,
                                     const MargeCoreHooks *hooks, void *user_ctx) {
    if (!ds || !vm) return false;
    uint8_t cand_idx = (uint8_t)(1u - (ds->active_idx & 1u));
    VmCoreRomSlot *cand = &ds->slots[cand_idx];
    if (cand->state != VMCORE_SLOT_CANDIDATE || !mc_slot_healthy(cand)) {
        ds->rejects++;
        return false;
    }
    cand->boot_attempts = 1u;
    if (!vmcore_reload_preserve_states(vm, cand->data, cand->rom_len, hooks, user_ctx)) {
        cand->state = VMCORE_SLOT_REJECTED;
        ds->rejects++;
        return false;
    }
    ds->active_idx = cand_idx;
    return true;
}

bool vmcore_slots_confirm(MargeDualSlot *ds) {
    if (!ds) return false;
    uint8_t idx = ds->active_idx & 1u;
    VmCoreRomSlot *act = &ds->slots[idx];
    if (!mc_slot_healthy(act)) return false;
    act->state = VMCORE_SLOT_CONFIRMED;
    act->boot_attempts = 0;
    ds->last_confirmed_idx = idx;
    return true;
}

bool vmcore_slots_watchdog_rollback(MargeDualSlot *ds, MargeCore *vm,
                                    const MargeCoreHooks *hooks, void *user_ctx) {
    if (!ds || !vm) return false;
    uint8_t idx = ds->active_idx & 1u;
    VmCoreRomSlot *act = &ds->slots[idx];
    if (act->state != VMCORE_SLOT_CANDIDATE) return false;
    if (ds->last_confirmed_idx > 1u || ds->last_confirmed_idx == idx) return false;
    VmCoreRomSlot *fb = &ds->slots[ds->last_confirmed_idx];
    if (!mc_slot_healthy(fb)) return false;

    act->state = VMCORE_SLOT_REJECTED;
    ds->active_idx = ds->last_confirmed_idx;
    ds->rollbacks++;
    return vmcore_reload_preserve_states(vm, fb->data, fb->rom_len, hooks, user_ctx);
}

bool vmcore_set_state(MargeCore *vm, const char *eid, const char *new_state, uint64_t now_ms) {
    if (!vm || !eid || !eid[0] || !new_state) return false;
    VmCoreEntity *e = mc_upsert_entity(vm, eid);
    if (!e) return false;
    char prev[VMCORE_STATE_MAX];
    bool had = (e->state[0] != '\0');
    mc_strcopy(prev, sizeof(prev), e->state);
    if (had && mc_strcmp(prev, new_state) == 0) return true;
    mc_strcopy(e->state, VMCORE_STATE_MAX, new_state);
    mc_enqueue_state_evt(vm, eid, had ? prev : NULL, e->state);
    mc_drain_events(vm, now_ms);
    return true;
}

void vmcore_fire_event(MargeCore *vm, const char *event_type, uint64_t now_ms) {
    if (!vm || !event_type) return;
    for (uint16_t i = 0; i < vm->n_triggers; i++) {
        const VmCoreTrigger *tr = &vm->triggers[i];
        if (tr->kind != TRIG_EVENT || tr->auto_idx >= vm->n_autos) continue;
        if (!vm->autos[tr->auto_idx].enabled) continue;
        if (mc_strcmp(vmcore_str(vm, tr->target_str), event_type) != 0) continue;
        if (mc_eval_cond(vm, vm->autos[tr->auto_idx].cond_pc)) {
            mc_start_auto_run(vm, tr->auto_idx, now_ms);
        }
    }
    mc_drain_events(vm, now_ms);
}

void vmcore_tick(MargeCore *vm, uint64_t now_ms) {
    if (!vm) return;
    /* 1. Fire due `for:` hold timers */
    for (uint32_t i = 0; i < VMCORE_MAX_HOLDS; i++) {
        if (vm->holds[i].active && now_ms >= vm->holds[i].fire_ms) {
            uint16_t tidx = vm->holds[i].trig_idx;
            vm->holds[i].active = 0;
            if (tidx < vm->n_triggers) {
                uint16_t aidx = vm->triggers[tidx].auto_idx;
                if (aidx < vm->n_autos && vm->autos[aidx].enabled &&
                    mc_eval_cond(vm, vm->autos[aidx].cond_pc)) {
                    mc_start_auto_run(vm, aidx, now_ms);
                }
            }
        }
    }
    /* 2. Resume sleeping OP_DELAY_MS tasks */
    for (uint32_t i = 0; i < VMCORE_MAX_TASKS; i++) {
        if (vm->tasks[i].active && vm->tasks[i].sleeping && now_ms >= vm->tasks[i].wake_ms) {
            vm->tasks[i].sleeping = 0;
            mc_run_task(vm, &vm->tasks[i], now_ms);
        }
    }
    mc_drain_events(vm, now_ms);
}

uint32_t vmcore_next_wake_ms(const MargeCore *vm, uint64_t now_ms) {
    uint32_t best = 0xFFFFFFFFu;
    if (!vm) return best;
    for (uint32_t i = 0; i < VMCORE_MAX_HOLDS; i++) {
        if (vm->holds[i].active) {
            if (vm->holds[i].fire_ms <= now_ms) return 0;
            uint64_t d = vm->holds[i].fire_ms - now_ms;
            if (d < best) best = (uint32_t)d;
        }
    }
    for (uint32_t i = 0; i < VMCORE_MAX_TASKS; i++) {
        if (vm->tasks[i].active && vm->tasks[i].sleeping) {
            if (vm->tasks[i].wake_ms <= now_ms) return 0;
            uint64_t d = vm->tasks[i].wake_ms - now_ms;
            if (d < best) best = (uint32_t)d;
        }
    }
    return best;
}

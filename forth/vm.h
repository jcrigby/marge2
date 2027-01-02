/*
 * Marge-Forth: Bare-metal-ready token-threaded Forth VM & Home Assistant
 * state machine header.
 *
 * The entire VM state (ROM image, entities, MQTT bindings, cooperative
 * Forth tasks, stacks, and hold timers) lives in a single static arena
 * with zero dynamic allocation inside the VM execution engine.
 */
#ifndef MARGE_FORTH_VM_H
#define MARGE_FORTH_VM_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

/* ---- MFB1 binary image format (emitted by tools/forth-cc) ---- */
#define MFB_MAGIC        "MFB1"
#define MFB_HEADER_LEN   24u
#define MFB_AUTO_LEN     14u
#define MFB_TRIG_LEN     30u
#define MFB_TRIG_LEN_EXT 32u
#define MFB_FLAG_TRIG_ID 0x00000001u
#define MFB_FLAG_CFG2    0x00000002u

/* ---- CFG2 optional Config-Time Runtime Bundle trailer ---- */
#define CFG2_MAGIC       "CFG2"
#define CFG2_HEADER_LEN  12u
#define CFG2_DEVICE_LEN  42u
#define CFG2_HELPER_LEN  28u
#define CFG2_DST_LEN     12u

#define CFG2_DEV_FLAG_OPTIMISTIC 0x01u
#define CFG2_DEV_FLAG_RETAIN_CMD 0x02u
#define CFG2_DEV_FLAG_HAS_AVAIL  0x04u
#define CFG2_DEV_FLAG_NUMERIC    0x08u
#define CFG2_DEV_FLAG_LIGHT_JSON 0x10u
#define CFG2_DEV_FLAG_HAS_SCALE  0x20u
#define CFG2_DEV_FLAG_DATE_CLS   0x40u

#define CFG2_HLP_KIND_BOOLEAN    1u
#define CFG2_HLP_KIND_NUMBER     2u
#define CFG2_HLP_KIND_SELECT     3u
#define CFG2_HLP_KIND_TEXT       4u
#define CFG2_HLP_KIND_DATETIME   5u

#define CFG2_HLP_FLAG_HAS_INIT   0x01u
#define CFG2_HLP_FLAG_HAS_DATE   0x02u
#define CFG2_HLP_FLAG_HAS_TIME   0x04u

#define NO_STR  0xFFFFu
#define NO_PC   0xFFFFu

/* Token-threaded Forth bytecode opcodes */
enum {
    OP_EXIT          = 0x00,
    OP_LIT_I32       = 0x01, /* + i32 LE */
    OP_DUP           = 0x03,
    OP_DROP          = 0x04,
    OP_AND           = 0x07,
    OP_OR            = 0x08,
    OP_NOT           = 0x09,
    OP_BRANCH        = 0x0E, /* + i16 LE relative to PC after operand */
    OP_0BRANCH       = 0x0F, /* + i16 LE relative to PC after operand */
    OP_STATE_EQ      = 0x10, /* + u16 eid_str, u16 state_str */
    OP_STATE_NUM_CMP = 0x11, /* + u16 eid_str, u8 mask, f64 above, f64 below */
    OP_SVC_CALL      = 0x12, /* + u16 domain_str, u16 service_str, u16 eid_str */
    OP_MQTT_PUB      = 0x13, /* + u16 topic_str, u16 payload_str, u8 qos, u8 retain */
    OP_DELAY_MS      = 0x14, /* + u32 ms LE */
    OP_ASSERT_COND   = 0x15, /* pops flag; if 0 -> abort task */
    OP_DEC_JNZ       = 0x16, /* + i16 LE relative jump */
    OP_SVC_CALL_ONE  = 0x17, /* + u16 domain_str, u16 service_str, u16 eid_str (scalar) */
    OP_CALL_SUB      = 0x18, /* + u16 target_pc LE: push return pc, jump to Forth word / HA script or scene */
    OP_RET           = 0x19, /* pop return pc from return stack (or exit task if rstack empty) */
    OP_TRIG_ID_EQ    = 0x1A, /* + u16 expected_id_str: push 1 if active trigger.id matches */
    OP_SVC_CALL_ARG  = 0x1B, /* + u16 dom, u16 svc, u16 eid, u16 arg_str (option/value/mode) */
    OP_SVC_CALL_NUM  = 0x1C, /* + u16 dom, u16 svc, u16 eid: pop milli value, format, call svc */
    OP_WAIT_STATE    = 0x1D, /* + u16 eid_str, u16 to_str, u32 timeout_ms, u8 continue_on_timeout */
    /* Fixed-point milli-unit (x1000) stack math, sensor transforms & task-local variables */
    OP_ADD           = 0x20, /* a b -- a+b */
    OP_SUB           = 0x21, /* a b -- a-b */
    OP_MUL_FP        = 0x22, /* a b -- (a*b)/1000 (int64 intermediate) */
    OP_DIV_FP        = 0x23, /* a b -- (a*1000)/b (div-by-0 aborts cleanly) */
    OP_MIN           = 0x24, /* a b -- min(a,b) */
    OP_MAX           = 0x25, /* a b -- max(a,b) */
    OP_CMP_GT        = 0x26, /* a b -- (a > b) */
    OP_CMP_LT        = 0x27, /* a b -- (a < b) */
    OP_CMP_GE        = 0x28, /* a b -- (a >= b) */
    OP_CMP_LE        = 0x29, /* a b -- (a <= b) */
    OP_CMP_EQ        = 0x2A, /* a b -- (a == b) */
    OP_GET_NUM_DEF   = 0x2B, /* + u16 eid_str, i32 default_milli: push entity numeric * 1000 */
    OP_SET_NUM       = 0x2C, /* + u16 eid_str: pop milli value, format decimal, update entity */
    OP_LOAD_VAR      = 0x2D, /* + u8 slot: -- locals[slot] */
    OP_STORE_VAR     = 0x2E, /* + u8 slot: val -- (locals[slot] = val) */
    OP_MOD_FP        = 0x2F, /* a b -- a % b (div-by-0 aborts cleanly) */
};

/* Automation run modes */
enum {
    MODE_SINGLE   = 0,
    MODE_RESTART  = 1,
    MODE_QUEUED   = 2,
    MODE_PARALLEL = 3,
};

/* Trigger kinds */
enum {
    TRIG_STATE        = 0,
    TRIG_EVENT        = 1,
    TRIG_NUMERIC      = 2,
    TRIG_TIME         = 3, /* flags = weekday mask (Mon=bit0..Sun=bit6), hold_ms = sec of day */
    TRIG_TIME_PATTERN = 4, /* hold_ms = (sec<<16)|(min<<8)|hr (0xFF=any, 0x80|step=/step) */
};

/* MQTT component kinds */
enum {
    MQTT_COMP_NONE          = 0,
    MQTT_COMP_SENSOR        = 1,
    MQTT_COMP_BINARY_SENSOR = 2,
    MQTT_COMP_SWITCH        = 3,
};

/* ---- Static bare-metal VM arena bounds ---- */
#define VM_ROM_MAX       16384u
#define VM_MAX_STRINGS     512u
#define VM_MAX_AUTOS        64u
#define VM_MAX_TRIGGERS    128u
#define VM_MAX_ENTITIES    128u
#define VM_MAX_MQTT_ENTS    64u
#define VM_MAX_TASKS        32u
#define VM_DSTACK_SIZE      32u
#define VM_RSTACK_SIZE      16u
#define VM_MAX_LOCALS        8u
#define VM_MAX_QUEUED       16u

#define EID_MAX             96u
#define STATE_MAX          260u
#define ATTRS_MAX         1024u
#define TOPIC_MAX          160u
#define SMALL_STR_MAX       96u
#define CTX_ID_MAX          32u
#define TS_STR_MAX          40u

typedef struct {
    uint16_t id_str;
    uint16_t alias_str;
    uint16_t entity_id_str;
    uint8_t  mode;
    uint8_t  initial_state;
    uint16_t max_runs;
    uint16_t cond_pc;
    uint16_t act_pc;
    /* Runtime state */
    bool     enabled;
    uint16_t current_runs;
    uint16_t queued_runs;
    char     last_triggered[TS_STR_MAX]; /* empty = null */
    char     queued_parent[VM_MAX_QUEUED][CTX_ID_MAX];
    uint16_t queued_trig_id[VM_MAX_QUEUED];
} ForthAuto;

typedef struct {
    uint16_t auto_idx;
    uint8_t  kind;
    uint8_t  flags; /* numeric: bit0=above, bit1=below; time: weekday bitmask */
    uint16_t target_str;
    uint16_t from_str;
    uint16_t to_str;
    uint32_t hold_ms;
    double   above;
    double   below;
    uint16_t trig_id_str;
} ForthTrigger;

typedef struct {
    bool     used;
    char     entity_id[EID_MAX];
    char     state[STATE_MAX];
    char     attrs_json[ATTRS_MAX]; /* canonical JSON object, e.g. "{}" */
    char     last_changed[TS_STR_MAX];
    char     last_updated[TS_STR_MAX];
    char     last_reported[TS_STR_MAX];
    char     ctx_id[CTX_ID_MAX];
    char     ctx_parent[CTX_ID_MAX]; /* empty = null */
    char     ctx_user[CTX_ID_MAX];   /* empty = null */
} Entity;

typedef struct {
    bool     used;
    uint8_t  comp; /* MQTT_COMP_* */
    char     discovery_topic[TOPIC_MAX];
    char     entity_id[EID_MAX];
    char     unique_id[SMALL_STR_MAX];
    char     name[SMALL_STR_MAX];
    char     state_topic[TOPIC_MAX];
    char     command_topic[TOPIC_MAX];
    char     availability_topic[TOPIC_MAX];
    char     payload_on[SMALL_STR_MAX];
    char     payload_off[SMALL_STR_MAX];
    char     state_on[SMALL_STR_MAX];
    char     state_off[SMALL_STR_MAX];
    char     payload_avail[SMALL_STR_MAX];
    char     payload_not_avail[SMALL_STR_MAX];
    char     value_template[TOPIC_MAX];
    char     unit_of_meas[SMALL_STR_MAX];
    char     device_class[SMALL_STR_MAX];
    char     state_class[SMALL_STR_MAX];
    bool     optimistic;
    bool     has_state_topic;
    bool     has_avail_topic;
    bool     available;
    bool     retain;
    bool     force_update;
    uint8_t  qos;
    /* Last value received while unavailable, and pending service-call context */
    bool     has_last_value;
    char     last_value[STATE_MAX];
    bool     has_pend_ctx;
    char     pend_ctx[CTX_ID_MAX];
    char     pend_parent[CTX_ID_MAX];
    char     pend_user[CTX_ID_MAX];
} MqttEntity;

typedef struct {
    bool     active;
    bool     sleeping;
    bool     waiting;
    bool     wait_continue;
    bool     had_delay;
    uint16_t auto_idx;
    uint16_t pc;
    uint16_t trig_id_str;
    uint16_t wait_eid_str;
    uint16_t wait_to_str;
    int32_t  dstack[VM_DSTACK_SIZE];
    int32_t  sp;
    uint16_t rstack[VM_RSTACK_SIZE];
    uint8_t  rsp;
    int32_t  locals[VM_MAX_LOCALS];
    uint64_t wake_ns;
    char     run_ctx_id[CTX_ID_MAX];
    char     run_parent_id[CTX_ID_MAX];
    char     run_user_id[CTX_ID_MAX];
} ForthTask;

typedef struct {
    /* Loaded ROM image */
    uint8_t      rom[VM_ROM_MAX];
    uint32_t     rom_total_bytes;
    uint16_t     n_strings;
    uint16_t     n_autos;
    uint16_t     n_triggers;
    uint16_t     code_len;
    uint32_t     str_pool_bytes;
    const char  *strings[VM_MAX_STRINGS];
    uint16_t     string_lens[VM_MAX_STRINGS];
    const uint8_t *code;

    /* Static runtime tables */
    ForthAuto    autos[VM_MAX_AUTOS];
    ForthTrigger triggers[VM_MAX_TRIGGERS];
    Entity       entities[VM_MAX_ENTITIES];
    MqttEntity   mqtt_ents[VM_MAX_MQTT_ENTS];
    ForthTask    tasks[VM_MAX_TASKS];

    /* Telemetry counters */
    uint64_t     ops_executed;
    uint32_t     stack_high_water;
    uint64_t     state_changes;
    uint64_t     events_fired;
    uint64_t     mqtt_published;
} MargeVm;

#endif /* MARGE_FORTH_VM_H */

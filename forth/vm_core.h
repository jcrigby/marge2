/*
 * Marge-Forth Bare-Metal Core VM (freestanding C99, zero malloc, zero libc I/O).
 *
 * The compiled MFB1 ROM stays in read-only Flash (`const uint8_t *rom`).
 * The entire runtime state lives inside `MargeCore` (~4.5 KB SRAM by default)
 * with iterative event dispatch (no recursive C calls on self-triggering loops).
 *
 * Any hardware platform (GPIO, I2C, Zigbee/Thread/BLE/RF co-processor, or MQTT)
 * integrates through two hooks:
 *   - Inbound:  vmcore_set_state(vm, eid, state, now_ms) + vmcore_tick(vm, now_ms)
 *   - Outbound: hooks.on_service_call(user_ctx, domain, service, eid)
 */
#ifndef MARGE_FORTH_VM_CORE_H
#define MARGE_FORTH_VM_CORE_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include "vm.h"

/*
 * Tunable static SRAM bounds:
 *   - Default (Micro profile): fits in ~5 KB SRAM for tiny Cortex-M0/M3 nodes.
 *   - VMCORE_PROFILE_HUB:      128 entities, 64 autos, 128 triggers, 16 tasks,
 *                              8 KB A/B ROM slots (~24 KB SRAM, zero malloc)
 *                              for a standalone ESP32-C3/C6 whole-home hub.
 */
#ifdef VMCORE_PROFILE_HUB
#ifndef VMCORE_MAX_ENTITIES
#define VMCORE_MAX_ENTITIES   128u
#endif
#ifndef VMCORE_MAX_STRINGS
#define VMCORE_MAX_STRINGS    384u
#endif
#ifndef VMCORE_MAX_AUTOS
#define VMCORE_MAX_AUTOS      64u
#endif
#ifndef VMCORE_MAX_TRIGGERS
#define VMCORE_MAX_TRIGGERS   128u
#endif
#ifndef VMCORE_MAX_TASKS
#define VMCORE_MAX_TASKS      16u
#endif
#ifndef VMCORE_MAX_HOLDS
#define VMCORE_MAX_HOLDS      32u
#endif
#ifndef VMCORE_EVT_QUEUE
#define VMCORE_EVT_QUEUE      32u
#endif
#ifndef VMCORE_SLOT_MAX
#define VMCORE_SLOT_MAX       8192u
#endif
#endif

#ifndef VMCORE_MAX_ENTITIES
#define VMCORE_MAX_ENTITIES   16u
#endif
#ifndef VMCORE_MAX_STRINGS
#define VMCORE_MAX_STRINGS    64u
#endif
#ifndef VMCORE_MAX_AUTOS
#define VMCORE_MAX_AUTOS      12u
#endif
#ifndef VMCORE_MAX_TRIGGERS
#define VMCORE_MAX_TRIGGERS   24u
#endif
#ifndef VMCORE_MAX_TASKS
#define VMCORE_MAX_TASKS      8u
#endif
#ifndef VMCORE_MAX_HOLDS
#define VMCORE_MAX_HOLDS      12u
#endif
#ifndef VMCORE_DSTACK_DEPTH
#define VMCORE_DSTACK_DEPTH   16u
#endif
#ifndef VMCORE_RSTACK_DEPTH
#define VMCORE_RSTACK_DEPTH   8u
#endif
#ifndef VMCORE_MAX_LOCALS
#define VMCORE_MAX_LOCALS     8u
#endif
#ifndef VMCORE_EID_MAX
#define VMCORE_EID_MAX        40u
#endif
#ifndef VMCORE_STATE_MAX
#define VMCORE_STATE_MAX      24u
#endif
#ifndef VMCORE_EVT_QUEUE
#define VMCORE_EVT_QUEUE      16u
#endif
#ifndef VMCORE_MAX_DISPATCH
#define VMCORE_MAX_DISPATCH   64u
#endif
#ifndef VMCORE_SLOT_MAX
#define VMCORE_SLOT_MAX       2048u
#endif

typedef struct {
    void (*on_service_call)(void *user_ctx,
                            const char *domain,
                            const char *service,
                            const char *entity_id);
    void (*on_service_call_arg)(void *user_ctx,
                                const char *domain,
                                const char *service,
                                const char *entity_id,
                                const char *arg);
    void (*on_mqtt_publish)(void *user_ctx,
                            const char *topic,
                            const char *payload,
                            uint8_t qos,
                            uint8_t retain);
    void (*on_auto_triggered)(void *user_ctx,
                              uint16_t auto_idx,
                              const char *entity_id,
                              const char *alias);
} MargeCoreHooks;

typedef struct {
    uint8_t used;
    char    entity_id[VMCORE_EID_MAX];
    char    state[VMCORE_STATE_MAX];
} VmCoreEntity;

typedef struct {
    uint16_t id_str;
    uint16_t alias_str;
    uint16_t entity_id_str;
    uint8_t  mode;
    uint8_t  initial_state;
    uint16_t max_runs;
    uint16_t cond_pc;
    uint16_t act_pc;
    uint8_t  enabled;
    uint8_t  current_runs;
    uint8_t  queued_runs;
    uint8_t  _pad;
    uint16_t queued_trig_id;
} VmCoreAuto;

typedef struct {
    uint16_t auto_idx;
    uint8_t  kind;
    uint8_t  flags;
    uint16_t target_str;
    uint16_t from_str;
    uint16_t to_str;
    uint32_t hold_ms;
    double   above;
    double   below;
    uint16_t trig_id_str;
} VmCoreTrigger;

typedef struct {
    uint8_t  active;
    uint8_t  sleeping;
    uint8_t  waiting;
    uint8_t  wait_continue;
    uint16_t auto_idx;
    uint16_t pc;
    uint16_t trig_id_str;
    uint16_t wait_eid_str;
    uint16_t wait_to_str;
    uint8_t  sp;
    uint8_t  rsp;
    uint64_t wake_ms;
    int32_t  dstack[VMCORE_DSTACK_DEPTH];
    uint16_t rstack[VMCORE_RSTACK_DEPTH];
    int32_t  locals[VMCORE_MAX_LOCALS];
} VmCoreTask;

typedef struct {
    uint8_t  active;
    uint8_t  _pad;
    uint16_t trig_idx;
    uint64_t fire_ms;
} VmCoreHold;

typedef struct {
    uint8_t has_old;
    char    eid[VMCORE_EID_MAX];
    char    old_state[VMCORE_STATE_MAX];
    char    new_state[VMCORE_STATE_MAX];
} VmCoreStateEvt;

typedef struct {
    const uint8_t *rom;          /* Lives in Flash; zero RAM copy */
    uint32_t       rom_len;
    const uint8_t *code;
    uint16_t       code_len;
    uint16_t       n_strings;
    uint16_t       n_autos;
    uint16_t       n_triggers;
    uint16_t       str_off[VMCORE_MAX_STRINGS];
    uint16_t       str_len[VMCORE_MAX_STRINGS];

    VmCoreEntity   entities[VMCORE_MAX_ENTITIES];
    VmCoreAuto     autos[VMCORE_MAX_AUTOS];
    VmCoreTrigger  triggers[VMCORE_MAX_TRIGGERS];
    VmCoreTask     tasks[VMCORE_MAX_TASKS];
    VmCoreHold     holds[VMCORE_MAX_HOLDS];

    /* Iterative state-change queue (eliminates recursive stack overflow) */
    VmCoreStateEvt evt_q[VMCORE_EVT_QUEUE];
    uint8_t        evt_head;
    uint8_t        evt_tail;
    uint8_t        evt_count;
    uint8_t        dispatching;

    MargeCoreHooks hooks;
    void          *user_ctx;

    const uint8_t *cfg2;         /* Points to Flash-resident CFG2 trailer (NULL if absent) */
    uint16_t       n_devices;
    uint16_t       n_helpers;
    uint16_t       n_dst;
    uint16_t       _cfg2_pad;

    uint32_t       last_wall_sec; /* Deduplicates wall-clock triggers within same second */
    uint32_t       vm_ops_executed;
    uint32_t       runs_started;
} MargeCore;

/* Unpacked zero-copy views over Flash-resident CFG2 device/helper records. */
typedef struct {
    const char *entity_id;
    uint8_t     domain;       /* 1..10 */
    uint8_t     flags;        /* CFG2_DEV_FLAG_* */
    const char *state_topic;
    const char *cmd_topic;
    const char *avail_topic;
    const char *payload_on;
    const char *payload_off;
    const char *avail_on;
    const char *avail_off;
    const char *tpl_path;
    const char *friendly_name;
    const char *unit;
    const char *dev_class;
    int16_t     scale_num;
    int16_t     scale_den;
    int32_t     offset_milli;
    uint8_t     qos;
    const char *attrs_json;
    const char *state_on;
    const char *state_off;
} VmCoreDevice;

typedef struct {
    const char *entity_id;
    uint8_t     kind;         /* CFG2_HLP_KIND_* */
    uint8_t     flags;        /* CFG2_HLP_FLAG_* */
    const char *friendly_name;
    const char *icon;
    const char *initial;
    const char *options_json;
    const char *unit;
    const char *mode;
    int32_t     min_milli;
    int32_t     max_milli;
    int32_t     step_milli;
} VmCoreHelper;

/* ---- Dual-Slot A/B Failsafe ROM Manager (Phase 2) ---- */

#define VMCORE_SLOT_MAGIC 0x5342464Du /* "MFBS" */

enum {
    VMCORE_SLOT_EMPTY     = 0,
    VMCORE_SLOT_CONFIRMED = 1,
    VMCORE_SLOT_CANDIDATE = 2,
    VMCORE_SLOT_REJECTED  = 3,
};

typedef struct {
    uint32_t magic;
    uint32_t seq;
    uint32_t rom_len;
    uint32_t crc32;
    uint8_t  state;
    uint8_t  boot_attempts;
    uint16_t _pad;
    uint8_t  data[VMCORE_SLOT_MAX];
} VmCoreRomSlot;

typedef struct {
    VmCoreRomSlot slots[2];
    uint8_t       active_idx;         /* 0 or 1 */
    uint8_t       last_confirmed_idx; /* 0, 1, or 0xFF if none */
    uint16_t      _pad;
    uint32_t      rollbacks;
    uint32_t      rejects;
} MargeDualSlot;

/* Standard IEEE 802.3 CRC32 (tableless, ~55 B Flash, zero RAM). */
uint32_t vmcore_crc32(const uint8_t *data, uint32_t len);

/* Static eBPF-style verifier: checks MFB1 header, NUL strings, tables, and bytecode bounds. */
bool vmcore_validate_rom(const uint8_t *rom, uint32_t rom_len);

/* Validate and bind a Flash-resident MFB1 ROM image. Returns false on any error. */
bool vmcore_init(MargeCore *vm,
                 const uint8_t *rom,
                 uint32_t rom_len,
                 const MargeCoreHooks *hooks,
                 void *user_ctx);

/* Hot-reload a validated ROM while preserving live entity states (zero sensor loss). */
bool vmcore_reload_preserve_states(MargeCore *vm,
                                   const uint8_t *rom,
                                   uint32_t rom_len,
                                   const MargeCoreHooks *hooks,
                                   void *user_ctx);

/* Dual-slot A/B OTA manager API */
bool vmcore_slots_init(MargeDualSlot *ds, const uint8_t *factory_rom, uint32_t factory_len);
bool vmcore_slots_boot(MargeDualSlot *ds, MargeCore *vm,
                       const MargeCoreHooks *hooks, void *user_ctx);
bool vmcore_slots_stage(MargeDualSlot *ds, const uint8_t *new_rom,
                        uint32_t new_len, uint32_t expected_crc32);
bool vmcore_slots_activate_candidate(MargeDualSlot *ds, MargeCore *vm,
                                     const MargeCoreHooks *hooks, void *user_ctx);
bool vmcore_slots_confirm(MargeDualSlot *ds);
bool vmcore_slots_watchdog_rollback(MargeDualSlot *ds, MargeCore *vm,
                                    const MargeCoreHooks *hooks, void *user_ctx);

/* Read current entity state (returns NULL if unknown). */
const char *vmcore_get_state(const MargeCore *vm, const char *eid);

/* Update an entity's state and synchronously drain triggered Forth tasks (iteratively). */
bool vmcore_set_state(MargeCore *vm, const char *eid, const char *new_state, uint64_t now_ms);

/* Fire a named event trigger (for TRIG_EVENT). */
void vmcore_fire_event(MargeCore *vm, const char *event_type, uint64_t now_ms);

/* Advance hold timers (`for:`), sleeping delays, and `wait_for_trigger` timeouts to `now_ms`. */
void vmcore_tick(MargeCore *vm, uint64_t now_ms);

/* Fire `time:` and `time_pattern:` triggers for local wall time (weekday_idx: 0=Mon..6=Sun). */
void vmcore_tick_wall(MargeCore *vm, uint64_t now_ms,
                      uint8_t hh, uint8_t mm, uint8_t ss, uint8_t weekday_idx);

/* Milliseconds until next scheduled hold/delay/wait timer (or UINT32_MAX if none). */
uint32_t vmcore_next_wake_ms(const MargeCore *vm, uint64_t now_ms);

/* Lookup string pool entry by index (returns "" if out of range / NO_STR). */
const char *vmcore_str(const MargeCore *vm, uint16_t idx);

/* Zero-copy CFG2 Runtime Bundle accessors (reads straight from Flash). */
bool vmcore_get_device(const MargeCore *vm, uint16_t idx, VmCoreDevice *out);
bool vmcore_get_helper(const MargeCore *vm, uint16_t idx, VmCoreHelper *out);

/* Pre-computed 10-year DST UTC offset lookup (seconds east of UTC; 0 if no DST table). */
int32_t vmcore_tz_offset_sec(const MargeCore *vm, int64_t utc_epoch_sec);

/* Convert UTC epoch seconds -> local wall time via CFG2 DST table and run wall triggers. */
void vmcore_tick_utc(MargeCore *vm, uint64_t now_ms, int64_t utc_epoch_sec);

#endif /* MARGE_FORTH_VM_CORE_H */

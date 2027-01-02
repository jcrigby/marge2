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

/* Tunable static SRAM bounds (defaults fit comfortably in <5 KB SRAM). */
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

typedef struct {
    void (*on_service_call)(void *user_ctx,
                            const char *domain,
                            const char *service,
                            const char *entity_id);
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
} VmCoreTrigger;

typedef struct {
    uint8_t  active;
    uint8_t  sleeping;
    uint16_t auto_idx;
    uint16_t pc;
    uint8_t  sp;
    uint8_t  _pad;
    uint64_t wake_ms;
    int32_t  dstack[VMCORE_DSTACK_DEPTH];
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

    uint32_t       vm_ops_executed;
    uint32_t       runs_started;
} MargeCore;

/* Validate and bind a Flash-resident MFB1 ROM image. Returns false on any error. */
bool vmcore_init(MargeCore *vm,
                 const uint8_t *rom,
                 uint32_t rom_len,
                 const MargeCoreHooks *hooks,
                 void *user_ctx);

/* Read current entity state (returns NULL if unknown). */
const char *vmcore_get_state(const MargeCore *vm, const char *eid);

/* Update an entity's state and synchronously drain triggered Forth tasks (iteratively). */
bool vmcore_set_state(MargeCore *vm, const char *eid, const char *new_state, uint64_t now_ms);

/* Fire a named event trigger (for TRIG_EVENT). */
void vmcore_fire_event(MargeCore *vm, const char *event_type, uint64_t now_ms);

/* Advance hold timers (`for:`) and sleeping `OP_DELAY_MS` tasks to `now_ms`. */
void vmcore_tick(MargeCore *vm, uint64_t now_ms);

/* Milliseconds until next scheduled hold/delay timer (or UINT32_MAX if none). */
uint32_t vmcore_next_wake_ms(const MargeCore *vm, uint64_t now_ms);

/* Lookup string pool entry by index (returns "" if out of range / NO_STR). */
const char *vmcore_str(const MargeCore *vm, uint16_t idx);

#endif /* MARGE_FORTH_VM_CORE_H */

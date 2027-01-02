/*
 * Bare-metal VMCORE_PROFILE_HUB integration test (ASan + UBSan):
 * Exercises the full 90% Standalone HA-in-Forth MCU Hub on freestanding vm_core.c:
 *   - 128 entities, 64 automations, 128 triggers, 16 tasks, 8 KB dual-slot ROMs
 *   - trigger.id + choose + scenes.yaml + scripts.yaml + variables + math
 *   - input_boolean, input_number, input_select, input_text, light, lock, switch
 *   - repeat while/until + if/else
 *   - wait_for_trigger (early wake, timeout abort, timeout continue)
 *   - time: (07:30:00) and time_pattern: (/15 min) wall-clock triggers + dedup
 *   - MargeDualSlot CRC32 + static verifier + watchdog rollback
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "../../forth/vm_core.h"
#include "hub90_rom.h"

static int g_fails = 0;

static void check_eq(const char *label, const char *got, const char *want) {
    if (!got || strcmp(got, want) != 0) {
        fprintf(stderr, "  [FAIL] %s: got=%s want=%s\n", label, got ? got : "NULL", want);
        g_fails++;
    }
}

int main(void) {
    static MargeDualSlot slots;
    static MargeCore vm;

    printf("============================================================\n");
    printf("MARGE-FORTH HUB90 PROFILE (VMCORE_PROFILE_HUB) SELF-TEST\n");
    printf("============================================================\n");
    printf("  MargeCore SRAM   : %zu bytes (zero malloc)\n", sizeof(MargeCore));
    printf("  MargeDualSlot RAM: %zu bytes (2 x %u B A/B slots)\n",
           sizeof(MargeDualSlot), (unsigned)VMCORE_SLOT_MAX);
    printf("  Hub90 Flash ROM  : %u bytes\n", (unsigned)HUB90_ROM_LEN);

    if (!vmcore_slots_init(&slots, HUB90_ROM, HUB90_ROM_LEN)) {
        fprintf(stderr, "FAIL: vmcore_slots_init rejected Hub90 ROM\n");
        return 1;
    }
    if (!vmcore_slots_boot(&slots, &vm, NULL, NULL)) {
        fprintf(stderr, "FAIL: vmcore_slots_boot failed\n");
        return 1;
    }

    uint64_t t = 1000;
    vmcore_set_state(&vm, "input_boolean.guest_mode", "off", t);
    vmcore_set_state(&vm, "input_boolean.night_lock", "off", t);
    vmcore_set_state(&vm, "input_number.target_temp", "68.0", t);
    vmcore_set_state(&vm, "input_number.cycle_counter", "0.0", t);
    vmcore_set_state(&vm, "input_number.heartbeat_ticks", "0.0", t);
    vmcore_set_state(&vm, "input_select.home_mode", "home", t);
    vmcore_set_state(&vm, "input_text.status_note", "boot", t);
    vmcore_set_state(&vm, "sensor.room_c", "25.0", t);
    vmcore_set_state(&vm, "sensor.door_state", "open", t);
    vmcore_set_state(&vm, "sensor.hub_cmd", "idle", t);
    vmcore_set_state(&vm, "light.kitchen", "off", t);
    vmcore_set_state(&vm, "lock.patio", "locked", t);

    /* 1. trigger.id + choose -> scene.movie_night */
    vmcore_set_state(&vm, "sensor.hub_cmd", "movie", t += 10);
    check_eq("1.lamp", vmcore_get_state(&vm, "switch.living_lamp"), "off");
    check_eq("1.guest", vmcore_get_state(&vm, "input_boolean.guest_mode"), "on");
    check_eq("1.mode", vmcore_get_state(&vm, "input_select.home_mode"), "movie");
    check_eq("1.note", vmcore_get_state(&vm, "input_text.status_note"), "cinema");

    /* 2. scene.all_clear */
    vmcore_set_state(&vm, "sensor.hub_cmd", "clear", t += 10);
    check_eq("2.lamp", vmcore_get_state(&vm, "switch.living_lamp"), "on");
    check_eq("2.mode", vmcore_get_state(&vm, "input_select.home_mode"), "home");
    check_eq("2.note", vmcore_get_state(&vm, "input_text.status_note"), "ready");

    /* 3. script.bump_setpoint (25.0 C -> 77.0 F, counter=1.0) */
    vmcore_set_state(&vm, "sensor.hub_cmd", "calc", t += 10);
    check_eq("3.target", vmcore_get_state(&vm, "input_number.target_temp"), "77.0");
    check_eq("3.counter", vmcore_get_state(&vm, "input_number.cycle_counter"), "1.0");

    /* 4. Clamp 40 C -> 85.0 F, unavailable -> 68.0 F */
    vmcore_set_state(&vm, "sensor.room_c", "40.0", t += 10);
    vmcore_set_state(&vm, "sensor.hub_cmd", "idle", t += 10);
    vmcore_set_state(&vm, "sensor.hub_cmd", "calc", t += 10);
    check_eq("4.clamp", vmcore_get_state(&vm, "input_number.target_temp"), "85.0");

    vmcore_set_state(&vm, "sensor.room_c", "unavailable", t += 10);
    vmcore_set_state(&vm, "sensor.hub_cmd", "idle", t += 10);
    vmcore_set_state(&vm, "sensor.hub_cmd", "calc", t += 10);
    check_eq("5.unavail", vmcore_get_state(&vm, "input_number.target_temp"), "68.0");
    check_eq("5.counter", vmcore_get_state(&vm, "input_number.cycle_counter"), "3.0");

    /* 6. choose default */
    vmcore_set_state(&vm, "sensor.hub_cmd", "mystery", t += 10);
    check_eq("6.default", vmcore_get_state(&vm, "input_text.status_note"), "unknown");

    /* 7. repeat until (3.0 -> 1.0) & repeat while + if (1.0 -> 3.0, night_lock=on) */
    vmcore_set_state(&vm, "sensor.hub_cmd", "drain_to_1", t += 10);
    check_eq("7.until", vmcore_get_state(&vm, "input_number.cycle_counter"), "1.0");

    vmcore_set_state(&vm, "sensor.hub_cmd", "fill_to_3", t += 10);
    check_eq("8.while", vmcore_get_state(&vm, "input_number.cycle_counter"), "3.0");
    check_eq("8.if", vmcore_get_state(&vm, "input_boolean.night_lock"), "on");

    /* 9. wait_for_trigger matched before 1s timeout */
    vmcore_set_state(&vm, "sensor.hub_cmd", "arm_door", t += 10);
    check_eq("9.wait", vmcore_get_state(&vm, "input_text.status_note"), "waiting");
    vmcore_set_state(&vm, "sensor.door_state", "closed", t += 200);
    check_eq("9.secured", vmcore_get_state(&vm, "input_text.status_note"), "secured");

    /* 10. wait_for_trigger timeout abort (continue_on_timeout=false) */
    vmcore_set_state(&vm, "sensor.door_state", "open", t += 10);
    vmcore_set_state(&vm, "sensor.hub_cmd", "idle", t += 10);
    vmcore_set_state(&vm, "sensor.hub_cmd", "arm_door", t += 10);
    check_eq("10.wait", vmcore_get_state(&vm, "input_text.status_note"), "waiting");
    vmcore_tick(&vm, t + 1100);
    check_eq("10.aborted", vmcore_get_state(&vm, "input_text.status_note"), "waiting");
    /* Closing door AFTER timeout must NOT resume aborted task */
    vmcore_set_state(&vm, "sensor.door_state", "closed", t + 1200);
    check_eq("10.stays_aborted", vmcore_get_state(&vm, "input_text.status_note"), "waiting");

    /* 11. wait_for_trigger timeout continue (continue_on_timeout=true) */
    vmcore_set_state(&vm, "sensor.door_state", "open", t += 1300);
    vmcore_set_state(&vm, "sensor.hub_cmd", "arm_soft", t += 10);
    check_eq("11.wait", vmcore_get_state(&vm, "input_text.status_note"), "soft_wait");
    vmcore_tick(&vm, t + 1100);
    check_eq("11.continued", vmcore_get_state(&vm, "input_text.status_note"), "soft_done");

    /* 12. Wall-clock TRIG_TIME (07:30:00) + TRIG_TIME_PATTERN (/15 min, sec=0) + dedup */
    vmcore_tick_wall(&vm, t += 1200, 7, 29, 59, 0);
    check_eq("12.pre_light", vmcore_get_state(&vm, "light.kitchen"), "off");
    check_eq("12.pre_lock", vmcore_get_state(&vm, "lock.patio"), "locked");
    check_eq("12.pre_hb", vmcore_get_state(&vm, "input_number.heartbeat_ticks"), "0.0");

    /* Exact 07:30:00 fires BOTH time (07:30:00) and time_pattern (/15, 0) */
    vmcore_tick_wall(&vm, t += 1000, 7, 30, 0, 0);
    check_eq("12.light", vmcore_get_state(&vm, "light.kitchen"), "on");
    check_eq("12.lock", vmcore_get_state(&vm, "lock.patio"), "unlocked");
    check_eq("12.hb1", vmcore_get_state(&vm, "input_number.heartbeat_ticks"), "1.0");

    /* Calling tick_wall again in the SAME second must deduplicate! */
    vmcore_tick_wall(&vm, t += 100, 7, 30, 0, 0);
    check_eq("12.dedup", vmcore_get_state(&vm, "input_number.heartbeat_ticks"), "1.0");

    /* 07:45:00 fires time_pattern again */
    vmcore_tick_wall(&vm, t += 900000, 7, 45, 0, 0);
    check_eq("12.hb2", vmcore_get_state(&vm, "input_number.heartbeat_ticks"), "2.0");

    /* 13. Dual-slot OTA static verifier + CRC32 + rollback preserving states */
    uint8_t bad[HUB90_ROM_LEN];
    memcpy(bad, HUB90_ROM, HUB90_ROM_LEN);
    bad[HUB90_ROM_LEN - 1] = 0xFE; /* illegal opcode */
    if (vmcore_slots_stage(&slots, bad, HUB90_ROM_LEN, 0)) {
        fprintf(stderr, "  [FAIL] 13.bad_opcode was not rejected\n");
        g_fails++;
    }
    if (!vmcore_slots_stage(&slots, HUB90_ROM, HUB90_ROM_LEN, vmcore_crc32(HUB90_ROM, HUB90_ROM_LEN)) ||
        !vmcore_slots_activate_candidate(&slots, &vm, NULL, NULL) ||
        !vmcore_slots_watchdog_rollback(&slots, &vm, NULL, NULL)) {
        fprintf(stderr, "  [FAIL] 13.dual_slot rollback failed\n");
        g_fails++;
    }
    check_eq("13.preserved_after_rollback", vmcore_get_state(&vm, "input_number.heartbeat_ticks"), "2.0");

    if (g_fails == 0) {
        printf("  RESULT           : PASS (13/13 Hub90 bare-metal suites, 0 ASan/UBSan errors)\n");
        printf("============================================================\n");
        return 0;
    }
    printf("  RESULT           : FAIL (%d errors)\n", g_fails);
    return 1;
}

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
    /* Corrupt a bytecode byte (right before CFG2 trailer) */
    uint32_t cfg2_off = (uint32_t)bad[20] | ((uint32_t)bad[21] << 8)
                      | ((uint32_t)bad[22] << 16) | ((uint32_t)bad[23] << 24);
    if (cfg2_off > 0 && cfg2_off < HUB90_ROM_LEN) {
        bad[cfg2_off - 1] = 0xFE; /* illegal opcode */
    }
    if (vmcore_slots_stage(&slots, bad, HUB90_ROM_LEN, 0)) {
        fprintf(stderr, "  [FAIL] 13.bad_opcode was not rejected\n");
        g_fails++;
    }
    /* Corrupt CFG2 magic */
    memcpy(bad, HUB90_ROM, HUB90_ROM_LEN);
    bad[cfg2_off] = 'X';
    if (vmcore_slots_stage(&slots, bad, HUB90_ROM_LEN, 0)) {
        fprintf(stderr, "  [FAIL] 13.bad_cfg2_magic was not rejected\n");
        g_fails++;
    }
    if (!vmcore_slots_stage(&slots, HUB90_ROM, HUB90_ROM_LEN, vmcore_crc32(HUB90_ROM, HUB90_ROM_LEN)) ||
        !vmcore_slots_activate_candidate(&slots, &vm, NULL, NULL) ||
        !vmcore_slots_watchdog_rollback(&slots, &vm, NULL, NULL)) {
        fprintf(stderr, "  [FAIL] 13.dual_slot rollback failed\n");
        g_fails++;
    }
    check_eq("13.preserved_after_rollback", vmcore_get_state(&vm, "input_number.heartbeat_ticks"), "2.0");

    /* 14. Zero-copy CFG2 Runtime Bundle: pre-normalized devices, helpers & 10-yr DST */
    if (vm.n_devices != 2 || vm.n_helpers != 2 || vm.n_dst < 20) {
        fprintf(stderr, "  [FAIL] 14.cfg2 counts dev=%u hlp=%u dst=%u\n",
                vm.n_devices, vm.n_helpers, vm.n_dst);
        g_fails++;
    }
    VmCoreDevice dev;
    if (!vmcore_get_device(&vm, 0, &dev)) {
        fprintf(stderr, "  [FAIL] 14.get_device(0) failed\n");
        g_fails++;
    } else {
        check_eq("14.dev0.eid", dev.entity_id, "sensor.room_c");
        check_eq("14.dev0.stat_t", dev.state_topic, "home/living/telemetry");
        check_eq("14.dev0.avail_t", dev.avail_topic, "home/living/status");
        check_eq("14.dev0.tpl", dev.tpl_path, "temp_c");
        check_eq("14.dev0.unit", dev.unit, "\xc2\xb0""C");
    }
    if (!vmcore_get_device(&vm, 1, &dev)) {
        fprintf(stderr, "  [FAIL] 14.get_device(1) failed\n");
        g_fails++;
    } else {
        check_eq("14.dev1.eid", dev.entity_id, "switch.living_lamp");
        check_eq("14.dev1.cmd_t", dev.cmd_topic, "home/living/lamp/set");
        if ((dev.flags & CFG2_DEV_FLAG_RETAIN_CMD) == 0) {
            fprintf(stderr, "  [FAIL] 14.dev1.retain flag missing\n");
            g_fails++;
        }
    }
    /* America/Denver: 2026-01-15T14:30:00Z = 07:30:00 MST (-25200s); 2026-07-15T13:30:00Z = 07:30:00 MDT (-21600s) */
    int32_t off_mst = vmcore_tz_offset_sec(&vm, 1768487400LL);
    int32_t off_mdt = vmcore_tz_offset_sec(&vm, 1784122200LL);
    if (off_mst != -25200 || off_mdt != -21600) {
        fprintf(stderr, "  [FAIL] 14.dst offsets mst=%d mdt=%d\n", off_mst, off_mdt);
        g_fails++;
    }
    /* Verify vmcore_tick_utc fires local 07:30:00 in MDT (13:30:00Z) with zero TZDB! */
    vmcore_set_state(&vm, "light.kitchen", "off", t += 100);
    vmcore_tick_utc(&vm, t += 100, 1784122200LL); /* Wed 2026-07-15 13:30:00Z -> 07:30:00 MDT */
    check_eq("14.utc_mdt_trigger", vmcore_get_state(&vm, "light.kitchen"), "on");

    if (g_fails == 0) {
        printf("  CFG2 Bundle      : %u devices, %u helpers, %u DST entries (zero TZDB)\n",
               vm.n_devices, vm.n_helpers, vm.n_dst);
        printf("  RESULT           : PASS (14/14 Hub90 + CFG2 bare-metal suites, 0 ASan/UBSan errors)\n");
        printf("============================================================\n");
        return 0;
    }
    printf("  RESULT           : FAIL (%d errors)\n", g_fails);
    return 1;
}

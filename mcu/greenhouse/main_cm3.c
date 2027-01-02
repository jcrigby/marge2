/*
 * Bare-Metal ARM Cortex-M3 Lean-To Greenhouse Controller
 *
 * Zero OS. Zero libc. Zero malloc. Zero Python. Zero Raspberry Pi.
 * Links ONLY `forth/vm_core.c` + compiled Flash-resident `GREENHOUSE_ROM[]`
 * generated directly from `greenhouse.yaml` via `marge-forth-cc`.
 *
 * Runs live on QEMU:
 *   qemu-system-arm -M lm3s6965evb -nographic \
 *     -semihosting-config enable=on,target=native \
 *     -kernel greenhouse_cm3.elf
 */
#include <stdint.h>
#include <stdbool.h>
#include "../../forth/vm_core.h"
#include "greenhouse_rom.h"

/* LM3S6965 hardware UART0 registers (real memory-mapped peripheral in QEMU) */
#define UART0_DR  (*(volatile uint32_t *)0x4000C000u)
#define UART0_FR  (*(volatile uint32_t *)0x4000C018u)

static void uart_putc(char c) {
    while (UART0_FR & (1u << 5)) {} /* Wait while TXFF full */
    UART0_DR = (uint32_t)(uint8_t)c;
}

static void uart_puts(const char *s) {
    while (*s) {
        if (*s == '\n') uart_putc('\r');
        uart_putc(*s++);
    }
}

static void uart_put_u32(uint32_t v) {
    char buf[12];
    int i = 0;
    if (v == 0) { uart_putc('0'); return; }
    while (v > 0 && i < 11) { buf[i++] = (char)('0' + (v % 10u)); v /= 10u; }
    while (i > 0) uart_putc(buf[--i]);
}

static int str_eq(const char *a, const char *b) {
    while (*a && (*a == *b)) { a++; b++; }
    return *a == '\0' && *b == '\0';
}

/* Simulated hardware GPIO relay register (bit 0 = heater, bit 1 = vent fan, bit 2 = freeze alarm) */
typedef struct {
    uint8_t gpio_port_a;
    uint32_t relay_toggles;
} GreenhouseBoard;

#define PIN_HEATER       (1u << 0)
#define PIN_VENT_FAN     (1u << 1)
#define PIN_FREEZE_ALARM (1u << 2)

static void board_on_service(void *ctx, const char *domain,
                             const char *service, const char *eid) {
    GreenhouseBoard *b = (GreenhouseBoard *)ctx;
    if (!str_eq(domain, "switch")) return;

    uint8_t mask = 0;
    if (str_eq(eid, "switch.gh_heater"))            mask = PIN_HEATER;
    else if (str_eq(eid, "switch.gh_vent_fan"))     mask = PIN_VENT_FAN;
    else if (str_eq(eid, "switch.gh_freeze_alarm")) mask = PIN_FREEZE_ALARM;
    else return;

    uint8_t before = b->gpio_port_a;
    if (str_eq(service, "turn_on"))       b->gpio_port_a |= mask;
    else if (str_eq(service, "turn_off")) b->gpio_port_a &= (uint8_t)~mask;
    else if (str_eq(service, "toggle"))   b->gpio_port_a ^= mask;

    if (b->gpio_port_a != before) {
        b->relay_toggles++;
        uart_puts("    [GPIO] ");
        uart_puts(eid);
        uart_puts(" -> ");
        uart_puts((b->gpio_port_a & mask) ? "HIGH (ON)\n" : "LOW  (OFF)\n");
    }
}

static void board_on_auto(void *ctx, uint16_t aidx, const char *eid, const char *alias) {
    (void)ctx; (void)aidx; (void)eid;
    uart_puts("    [FORTH] triggered: ");
    uart_puts(alias);
    uart_puts("\n");
}

/* Single static VM instance + Dual-Slot Flash store in SRAM — zero malloc! */
static MargeCore g_core;
static MargeDualSlot g_slots;
static GreenhouseBoard g_board;
static uint8_t g_scratch_rom[sizeof(GREENHOUSE_ROM)];

typedef struct {
    const char *clock_label;
    uint32_t    t_sec;
    const char *entity_id;
    const char *value;
    uint8_t     expect_gpio;
} DayStep;

/* 24-hour lean-to greenhouse thermal profile + door safety test */
static const DayStep DAY_TRACE[] = {
    /* Boot baseline: cool 50F, door closed, all relays OFF */
    { "00:00",    0, "binary_sensor.gh_door", "off", 0 },
    { "00:01",    1, "sensor.greenhouse_temp", "50.0", 0 },
    /* 03:30 AM: pre-dawn chill drops below 45F -> HEATER ON */
    { "03:30", 12600, "sensor.greenhouse_temp", "43.5", PIN_HEATER },
    /* 05:00 AM: sudden frost snap < 36F -> FREEZE ALARM ON (heater stays ON) */
    { "05:00", 18000, "sensor.greenhouse_temp", "34.2", PIN_HEATER | PIN_FREEZE_ALARM },
    /* 06:30 AM: heater recovers temp above 40F -> FREEZE ALARM CLEARS (heater stays ON) */
    { "06:30", 23400, "sensor.greenhouse_temp", "42.0", PIN_HEATER },
    /* 08:15 AM: morning sun warms past 52F -> HEATER OFF */
    { "08:15", 29700, "sensor.greenhouse_temp", "53.4", 0 },
    /* 12:30 PM: lean-to solar gain spikes > 78F -> VENT FAN ON */
    { "12:30", 45000, "sensor.greenhouse_temp", "80.8", PIN_VENT_FAN },
    /* 15:45 PM: afternoon clouds cool below 72F -> VENT FAN OFF */
    { "15:45", 56700, "sensor.greenhouse_temp", "70.5", 0 },
    /* 21:00 PM: evening freeze drops < 45F -> HEATER ON */
    { "21:00", 75600, "sensor.greenhouse_temp", "44.0", PIN_HEATER },
    /* 21:10 PM: human pops door open for 60s (< 2m hold) -> HEATER STAYS ON */
    { "21:10", 76200, "binary_sensor.gh_door", "on",  PIN_HEATER },
    { "21:11", 76260, "binary_sensor.gh_door", "off", PIN_HEATER },
    /* 21:15 PM: door propped open > 2 minutes -> SAFETY CUTOFF TURNS HEATER OFF */
    { "21:15", 76500, "binary_sensor.gh_door", "on",  PIN_HEATER },
    { "21:18", 76680, NULL, NULL,                     0 },
};

static void print_step_summary(const DayStep *st, uint8_t gpio) {
    uart_puts("  ");
    uart_puts(st->clock_label);
    uart_puts("  ");
    if (st->entity_id) {
        uart_puts(st->entity_id);
        uart_puts("=");
        uart_puts(st->value);
    } else {
        uart_puts("(tick +180s hold check)");
    }
    uart_puts("  | HEATER=");
    uart_puts((gpio & PIN_HEATER) ? "ON " : "OFF");
    uart_puts(" VENT=");
    uart_puts((gpio & PIN_VENT_FAN) ? "ON " : "OFF");
    uart_puts(" FREEZE=");
    uart_puts((gpio & PIN_FREEZE_ALARM) ? "ON " : "OFF");
    uart_puts("\n");
}

static int test_dual_slot_resilience(const MargeCoreHooks *hooks) {
    uart_puts("\n[PHASE 2] Dual-Slot A/B CRC32 & Watchdog Rollback Self-Test:\n");
    uint32_t rom_len = (uint32_t)sizeof(GREENHOUSE_ROM);
    uint32_t good_crc = vmcore_crc32(GREENHOUSE_ROM, rom_len);

    /* 1. Reject bit-flipped OTA via CRC32 mismatch */
    for (uint32_t i = 0; i < rom_len; i++) g_scratch_rom[i] = GREENHOUSE_ROM[i];
    g_scratch_rom[rom_len - 1u] ^= 0x5Au;
    if (vmcore_slots_stage(&g_slots, g_scratch_rom, rom_len, good_crc)) {
        uart_puts("  FAIL: corrupt CRC ROM was accepted!\n");
        return 1;
    }
    uart_puts("  [PASS] 1/4 Corrupt CRC32 OTA rejected (Slot A untouched)\n");

    /* 2. Reject invalid opcode even with matching CRC (static verifier) */
    for (uint32_t i = 0; i < rom_len; i++) g_scratch_rom[i] = GREENHOUSE_ROM[i];
    g_scratch_rom[rom_len - 1u] = 0xFEu; /* invalid opcode in bytecode tail */
    uint32_t bad_op_crc = vmcore_crc32(g_scratch_rom, rom_len);
    if (vmcore_slots_stage(&g_slots, g_scratch_rom, rom_len, bad_op_crc)) {
        uart_puts("  FAIL: invalid opcode ROM passed static verifier!\n");
        return 1;
    }
    uart_puts("  [PASS] 2/4 Invalid bytecode opcode rejected by static verifier\n");

    /* 3. Stage valid candidate into Slot B, activate preserving states, then trip watchdog */
    if (!vmcore_slots_stage(&g_slots, GREENHOUSE_ROM, rom_len, good_crc) ||
        !vmcore_slots_activate_candidate(&g_slots, &g_core, hooks, &g_board)) {
        uart_puts("  FAIL: valid candidate activation failed!\n");
        return 1;
    }
    if (g_slots.active_idx != 1u ||
        !vmcore_get_state(&g_core, "sensor.greenhouse_temp")) {
        uart_puts("  FAIL: Slot B not active or entity state lost on hot swap!\n");
        return 1;
    }
    if (!vmcore_slots_watchdog_rollback(&g_slots, &g_core, hooks, &g_board)) {
        uart_puts("  FAIL: watchdog rollback failed!\n");
        return 1;
    }
    if (g_slots.active_idx != 0u || g_slots.rollbacks != 1u ||
        g_slots.slots[1].state != VMCORE_SLOT_REJECTED) {
        uart_puts("  FAIL: post-rollback slot state incorrect!\n");
        return 1;
    }
    uart_puts("  [PASS] 3/4 Watchdog tripped -> atomic rollback to Slot A (states preserved)\n");

    /* 4. Stage valid candidate again, activate, and confirm promotion */
    if (!vmcore_slots_stage(&g_slots, GREENHOUSE_ROM, rom_len, good_crc) ||
        !vmcore_slots_activate_candidate(&g_slots, &g_core, hooks, &g_board) ||
        !vmcore_slots_confirm(&g_slots)) {
        uart_puts("  FAIL: candidate promotion failed!\n");
        return 1;
    }
    if (g_slots.active_idx != 1u || g_slots.last_confirmed_idx != 1u ||
        g_slots.slots[1].state != VMCORE_SLOT_CONFIRMED) {
        uart_puts("  FAIL: Slot B not promoted to CONFIRMED!\n");
        return 1;
    }
    uart_puts("  [PASS] 4/4 Candidate promoted cleanly to CONFIRMED (Slot B active)\n");
    return 0;
}

int main(void) {
    uart_puts("\n============================================================\n");
    uart_puts("MARGE-FORTH BARE-METAL ARM CORTEX-M3 — LEAN-TO GREENHOUSE\n");
    uart_puts("============================================================\n");
    uart_puts("  MargeCore SRAM : "); uart_put_u32((uint32_t)sizeof(MargeCore)); uart_puts(" bytes (zero malloc)\n");
    uart_puts("  MFB1 Flash ROM : "); uart_put_u32((uint32_t)sizeof(GREENHOUSE_ROM)); uart_puts(" bytes\n");

    MargeCoreHooks hooks = {
        .on_service_call   = board_on_service,
        .on_mqtt_publish   = NULL,
        .on_auto_triggered = board_on_auto,
    };

    if (!vmcore_slots_init(&g_slots, GREENHOUSE_ROM, (uint32_t)sizeof(GREENHOUSE_ROM)) ||
        !vmcore_slots_boot(&g_slots, &g_core, &hooks, &g_board)) {
        uart_puts("FATAL: dual-slot boot failed!\n");
        return 1;
    }

    /* Seed initial switch states to off */
    vmcore_set_state(&g_core, "switch.gh_heater", "off", 0);
    vmcore_set_state(&g_core, "switch.gh_vent_fan", "off", 0);
    vmcore_set_state(&g_core, "switch.gh_freeze_alarm", "off", 0);

    uart_puts("  Automations    : "); uart_put_u32(g_core.n_autos);
    uart_puts("  Triggers: "); uart_put_u32(g_core.n_triggers);
    uart_puts("  Bytecode: "); uart_put_u32(g_core.code_len); uart_puts(" bytes\n\n");

    int failures = 0;
    uint32_t n_steps = (uint32_t)(sizeof(DAY_TRACE) / sizeof(DAY_TRACE[0]));
    for (uint32_t i = 0; i < n_steps; i++) {
        const DayStep *st = &DAY_TRACE[i];
        uint64_t now_ms = (uint64_t)st->t_sec * 1000ULL;
        vmcore_tick(&g_core, now_ms);
        if (st->entity_id) {
            vmcore_set_state(&g_core, st->entity_id, st->value, now_ms);
        }
        vmcore_tick(&g_core, now_ms);
        print_step_summary(st, g_board.gpio_port_a);

        if (g_board.gpio_port_a != st->expect_gpio) {
            uart_puts("  *** MISMATCH! expected gpio=");
            uart_put_u32(st->expect_gpio);
            uart_puts(" got=");
            uart_put_u32(g_board.gpio_port_a);
            uart_puts("\n");
            failures++;
        }
    }

    failures += test_dual_slot_resilience(&hooks);

    uart_puts("\n------------------------------------------------------------\n");
    uart_puts("  VM ops executed : "); uart_put_u32(g_core.vm_ops_executed); uart_puts("\n");
    uart_puts("  Auto runs fired : "); uart_put_u32(g_core.runs_started); uart_puts("\n");
    uart_puts("  GPIO transitions: "); uart_put_u32(g_board.relay_toggles); uart_puts("\n");
    uart_puts("  OTA rejects/rb  : "); uart_put_u32(g_slots.rejects); uart_puts(" / "); uart_put_u32(g_slots.rollbacks); uart_puts("\n");
    if (failures == 0) {
        uart_puts("  RESULT          : PASS (13/13 greenhouse + 4/4 dual-slot OTA)\n");
    } else {
        uart_puts("  RESULT          : FAIL\n");
    }
    uart_puts("============================================================\n");
    return failures == 0 ? 0 : 1;
}

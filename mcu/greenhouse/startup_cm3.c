/* Minimal bare-metal ARM Cortex-M3 startup & vector table (zero libc, zero RTOS). */
#include <stdint.h>
#include <stddef.h>

void *memcpy(void *dst, const void *src, size_t n) {
    uint8_t *d = (uint8_t *)dst;
    const uint8_t *s = (const uint8_t *)src;
    while (n--) *d++ = *s++;
    return dst;
}

void *memset(void *dst, int v, size_t n) {
    uint8_t *d = (uint8_t *)dst;
    while (n--) *d++ = (uint8_t)v;
    return dst;
}

extern uint32_t _estack;
extern uint32_t _sidata, _sdata, _edata, _sbss, _ebss;
extern int main(void);

void Reset_Handler(void);
static void Default_Handler(void) {
    while (1) { __asm__ volatile ("wfi"); }
}

__attribute__((section(".isr_vector"), used))
const uint32_t g_vectors[16] = {
    (uint32_t)&_estack,
    (uint32_t)Reset_Handler,
    (uint32_t)Default_Handler, /* NMI */
    (uint32_t)Default_Handler, /* HardFault */
    (uint32_t)Default_Handler, /* MemManage */
    (uint32_t)Default_Handler, /* BusFault */
    (uint32_t)Default_Handler, /* UsageFault */
    0, 0, 0, 0,
    (uint32_t)Default_Handler, /* SVCall */
    (uint32_t)Default_Handler, /* DebugMon */
    0,
    (uint32_t)Default_Handler, /* PendSV */
    (uint32_t)Default_Handler, /* SysTick */
};

void Reset_Handler(void) {
    uint32_t *src = &_sidata;
    uint32_t *dst = &_sdata;
    while (dst < &_edata) *dst++ = *src++;
    for (uint32_t *b = &_sbss; b < &_ebss; b++) *b = 0;

    int rc = main();

    /* Cleanly exit QEMU via ARM Cortex-M semihosting SYS_EXIT_EXTENDED (0x20) */
    uint32_t args[2] = { 0x20026u, (uint32_t)rc }; /* ADP_Stopped_ApplicationExit + exit code */
    __asm__ volatile (
        "mov r0, #0x20\n"
        "mov r1, %0\n"
        "bkpt #0xAB\n"
        :
        : "r"(args)
        : "r0", "r1", "memory"
    );
    while (1) {}
}

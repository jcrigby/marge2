ARM_CC   ?= arm-none-eabi-gcc
ARM_SIZE ?= arm-none-eabi-size
RV_CC    ?= riscv64-unknown-elf-gcc
RV_SIZE  ?= riscv64-unknown-elf-size
FORTH_CC ?= ../../tools/forth-cc/target/release/marge-forth-cc

CM3_CFLAGS = -std=c99 -Os -ffreestanding -mcpu=cortex-m3 -mthumb \
             -ffunction-sections -fdata-sections -Wall -Wextra -Werror
CM3_LDFLAGS = -T cm3.ld -nostdlib -Wl,--gc-sections

all: greenhouse_cm3.elf

greenhouse.mfb greenhouse.fth: greenhouse.yaml
	$(FORTH_CC) greenhouse.yaml greenhouse.mfb --fth greenhouse.fth

greenhouse_rom.h: greenhouse.mfb
	python3 -c 'import pathlib; b=pathlib.Path("greenhouse.mfb").read_bytes(); \
	  rows=[", ".join(f"0x{x:02x}" for x in b[i:i+12]) for i in range(0,len(b),12)]; \
	  pathlib.Path("greenhouse_rom.h").write_text("/* Auto-generated from greenhouse.yaml via marge-forth-cc */\nstatic const uint8_t GREENHOUSE_ROM[] = {\n  " + ",\n  ".join(rows) + "\n};\n")'

greenhouse_cm3.elf: startup_cm3.c main_cm3.c greenhouse_rom.h ../../forth/vm_core.c ../../forth/vm_core.h ../../forth/vm.h cm3.ld
	$(ARM_CC) $(CM3_CFLAGS) $(CM3_LDFLAGS) -o $@ startup_cm3.c main_cm3.c ../../forth/vm_core.c -lgcc
	$(ARM_SIZE) $@

qemu: greenhouse_cm3.elf
	qemu-system-arm -M lm3s6965evb -nographic -monitor none \
	  -semihosting-config enable=on,target=native \
	  -kernel greenhouse_cm3.elf

size-report: greenhouse_cm3.elf
	@echo "=== Bare-Metal ARM Cortex-M3 (full firmware: startup + greenhouse + vm_core + ROM) ==="
	$(ARM_SIZE) greenhouse_cm3.elf
	@echo "=== Bare-Metal RISC-V RV32IMC (ESP32-C3 / ESP32-C6 ISA: vm_core.o) ==="
	$(RV_CC) -std=c99 -Os -ffreestanding -march=rv32imc -mabi=ilp32 -Wall -Wextra -Werror \
	  -c ../../forth/vm_core.c -o vm_core_rv32.o
	$(RV_SIZE) vm_core_rv32.o
	@rm -f vm_core_rv32.o

clean:
	rm -f greenhouse.mfb greenhouse.fth greenhouse_rom.h greenhouse_cm3.elf vm_core_rv32.o

.PHONY: all qemu size-report clean

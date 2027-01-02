FORTH_CC := ../../tools/forth-cc/target/release/marge-forth-cc
RISCV_CC := riscv64-unknown-elf-gcc
RISCV_SZ := riscv64-unknown-elf-size

.PHONY: all test size-rv32 clean

all: test size-rv32

hub90.mfb hub90.fth: automations.yaml scripts.yaml scenes.yaml devices.json helpers/input_boolean.yaml $(FORTH_CC)
	$(FORTH_CC) automations.yaml hub90.mfb --scripts scripts.yaml --scenes scenes.yaml --devices devices.json --helpers helpers --tz America/Denver --fth hub90.fth

hub90_rom.h: hub90.mfb
	python3 -c 'd=open("hub90.mfb","rb").read(); print(f"#ifndef HUB90_ROM_H\n#define HUB90_ROM_H\n#include <stdint.h>\n#define HUB90_ROM_LEN {len(d)}u\nstatic const uint8_t HUB90_ROM[{len(d)}] = {{\n  " + ", ".join(f"0x{b:02x}" for b in d) + "\n};\n#endif")' > hub90_rom.h

test_hub90: test_hub90.c hub90_rom.h ../../forth/vm_core.c ../../forth/vm_core.h ../../forth/vm.h
	cc -std=c99 -O1 -g -Wall -Wextra -Werror -DVMCORE_PROFILE_HUB \
	   -fsanitize=address,undefined -fno-omit-frame-pointer \
	   -o test_hub90 test_hub90.c ../../forth/vm_core.c

test: test_hub90
	ASAN_OPTIONS=detect_leaks=0:halt_on_error=1 ./test_hub90

size-rv32:
	@echo "=== RISC-V RV32IMC (ESP32-C3/C6) VMCORE_PROFILE_HUB Size ==="
	$(RISCV_CC) -std=c99 -Os -ffreestanding -march=rv32imc -mabi=ilp32 \
	  -Wall -Wextra -Werror -DVMCORE_PROFILE_HUB -c ../../forth/vm_core.c -o vm_core_hub_rv32.o
	$(RISCV_SZ) vm_core_hub_rv32.o
	@rm -f vm_core_hub_rv32.o

clean:
	rm -f hub90.mfb hub90.fth hub90_rom.h test_hub90 vm_core_hub_rv32.o

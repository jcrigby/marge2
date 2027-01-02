# Build & verify the ESP32-C3/C6 Hybrid Greenhouse portable core:
#   1. ASan + UBSan host integration test (offline autonomy, watchdog cutoffs,
#      dual-slot OTA rollback, Phone UI HTML, and HA MQTT Discovery emission)
#   2. Bare-metal RISC-V RV32IMC (ESP32-C3/C6 ISA) cross-compile & size report

CC       := cc
RV_CC    := riscv64-unknown-elf-gcc
RV_SIZE  := riscv64-unknown-elf-size

COMMON_SRCS := main/greenhouse_app.c main/discovery_json.c ../../forth/vm_core.c
HOST_SRCS   := host_test/test_esp32_app.c main/http_ui.c $(COMMON_SRCS)
INCS        := -Imain -I../../forth -I../greenhouse

.PHONY: all host-test rv32-size clean

all: host-test rv32-size

../greenhouse/greenhouse_rom.h:
	$(MAKE) -C ../greenhouse greenhouse_rom.h

host_test/test_esp32_app: $(HOST_SRCS) ../greenhouse/greenhouse_rom.h
	$(CC) -std=c99 -O1 -g -Wall -Wextra -Werror \
	  -fsanitize=address,undefined -fno-omit-frame-pointer \
	  $(INCS) $(HOST_SRCS) -o $@

host-test: host_test/test_esp32_app
	ASAN_OPTIONS=detect_leaks=0:halt_on_error=1 UBSAN_OPTIONS=halt_on_error=1 ./host_test/test_esp32_app

rv32-size: ../greenhouse/greenhouse_rom.h
	@echo "=== RISC-V RV32IMC (ESP32-C3 / ESP32-C6 ISA) Portable Core Footprint ==="
	$(RV_CC) -std=c99 -Os -ffreestanding -march=rv32imc -mabi=ilp32 -Wall -Wextra -Werror \
	  $(INCS) -c ../../forth/vm_core.c -o /tmp/esp_vm_core.o
	$(RV_CC) -std=c99 -Os -ffreestanding -march=rv32imc -mabi=ilp32 -Wall -Wextra -Werror \
	  $(INCS) -c main/greenhouse_app.c -o /tmp/esp_gh_app.o
	$(RV_CC) -std=c99 -Os -ffreestanding -march=rv32imc -mabi=ilp32 -Wall -Wextra -Werror \
	  $(INCS) -c main/discovery_json.c -o /tmp/esp_disc.o
	$(RV_SIZE) /tmp/esp_vm_core.o /tmp/esp_gh_app.o /tmp/esp_disc.o
	@rm -f /tmp/esp_vm_core.o /tmp/esp_gh_app.o /tmp/esp_disc.o

clean:
	rm -f host_test/test_esp32_app

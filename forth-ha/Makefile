CC := cc
CFLAGS := -std=c99 -D_POSIX_C_SOURCE=200809L -O2 -Wall -Wextra -Werror \
          -fno-asynchronous-unwind-tables -ffunction-sections -fdata-sections
LDFLAGS := -Wl,--gc-sections -s -lm

.PHONY: all asan test-kernel clean

all: forth-ha

forth-ha: kernel.c
	$(CC) $(CFLAGS) -o $@ $< $(LDFLAGS)

forth-ha-asan: kernel.c
	$(CC) -std=c99 -D_POSIX_C_SOURCE=200809L -O1 -g -Wall -Wextra -Werror \
	  -fsanitize=address,undefined -fno-omit-frame-pointer -o $@ $< -lm

asan: forth-ha-asan

test-kernel: forth-ha-asan
	ASAN_OPTIONS=detect_leaks=0:halt_on_error=1 ./forth-ha-asan -e \
	  ': FACT DUP 1 <= IF DROP 1 EXIT THEN DUP 1- RECURSE * ; 6 FACT . : T-DO 0 10 0 DO I + LOOP ; T-DO . : T-STR S" hello" S" hello" COMPARE 0= . ; T-STR CR'

clean:
	rm -f forth-ha forth-ha-asan

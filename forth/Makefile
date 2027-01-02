CC      ?= cc
CFLAGS  ?= -std=c99 -D_POSIX_C_SOURCE=200809L -Os -Wall -Wextra -Werror -fno-asynchronous-unwind-tables -ffunction-sections -fdata-sections
LDFLAGS ?= -Wl,--gc-sections -s
LDLIBS  ?= -lm

all: marge-forth vm_core.o

marge-forth: marge_forth.c vm.h
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ marge_forth.c $(LDLIBS)

asan: marge-forth-asan

marge-forth-asan: marge_forth.c vm.h
	$(CC) -std=c99 -D_POSIX_C_SOURCE=200809L -O1 -g -Wall -Wextra -Werror \
	  -fsanitize=address,undefined -fno-omit-frame-pointer -o $@ marge_forth.c $(LDLIBS)

vm_core.o: vm_core.c vm_core.h vm.h
	$(CC) -std=c99 -Os -ffreestanding -Wall -Wextra -Werror -c -o $@ vm_core.c

clean:
	rm -f marge-forth marge-forth-asan vm_core.o

.PHONY: all asan clean

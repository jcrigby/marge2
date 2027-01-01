CC      ?= cc
CFLAGS  ?= -std=c99 -D_POSIX_C_SOURCE=200809L -Os -Wall -Wextra -Werror -fno-asynchronous-unwind-tables -ffunction-sections -fdata-sections
LDFLAGS ?= -Wl,--gc-sections -s
LDLIBS  ?= -lm

all: marge-forth

marge-forth: marge_forth.c vm.h
	$(CC) $(CFLAGS) $(LDFLAGS) -o $@ marge_forth.c $(LDLIBS)

clean:
	rm -f marge-forth

.PHONY: all clean

CFLAGS = -O2 -Wall -Wextra -std=gnu11

arena-replay: main.c arena.c report.c arena.h report.h
	$(CC) $(CFLAGS) -o $@ main.c arena.c report.c

test: arena-replay
	./arena-replay < sample.trace | diff - sample.out

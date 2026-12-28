CC ?= cc
CFLAGS ?= -std=gnu11 -O1 -g -Wall -Wextra

lisp: $(wildcard src/*.c) src/lisp.h
	$(CC) $(CFLAGS) -o $@ $(wildcard src/*.c)

clean:
	rm -f lisp

test: lisp
	@for f in examples/*.lisp; do ./lisp $$f | diff -u $${f%.lisp}.out - || exit 1; echo ok $$f; done

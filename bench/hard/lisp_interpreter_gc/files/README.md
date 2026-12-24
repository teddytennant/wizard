# lisp

A small Lisp interpreter with a precise, generational, non-moving mark and sweep collector. `make` builds it,
`./lisp file.lisp` runs a program, `make test` runs the examples.

The collector must never free or lose an object the program can still reach, and a program's output must not
depend on when collections happen. Two environment variables control that, and both must work down to 1:

- `LISP_NURSERY`: how many objects are allocated between minor collections.
- `LISP_HEAP`: how many old objects trigger the first major collection.

It stays generational: the cost of a minor collection must not grow with the number of old objects the program
has accumulated.

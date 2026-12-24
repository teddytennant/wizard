The Lisp interpreter in this directory works on short programs, but longer ones start failing: `unbound variable` for
things that are defined, values that change on their own, crashes. `make test` shows one case.

README.md says what the collector promises. Make the interpreter keep it, for every built-in and every construct, not
only in the programs under `examples/`. We will run other programs with many settings of `LISP_NURSERY` and
`LISP_HEAP`, also built with AddressSanitizer. Sources stay in `src/*.c` and `src/*.h` (built with `-std=gnu11`).

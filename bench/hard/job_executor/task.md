`executor.c` is a thread pool used in production, and it has been a source of hangs, crashes and wrong results.
The contract is written in `executor.h`. Make `executor.c` satisfy all of it, under every thread interleaving.
You may rewrite `executor.c` completely; do not change `executor.h` or `sync.h`.

The implementation must do all of its threading through `sync.h` (no direct pthread calls, no `_Thread_local` or
`__thread`, no sleeping or spin-waiting). The tests link `executor.c` against another implementation of `sync.h` that
runs the threads one at a time, picking the next one at random from a seed at every `sy_*` call, wakes waiters
spuriously, lets `sy_signal` wake whichever waiter it likes, and uses a virtual clock. It reports deadlocks, and the
build also runs under AddressSanitizer and checks that nothing is leaked.

`make test` runs the small existing test against real threads.

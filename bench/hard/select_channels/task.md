`src/chan.rs` is meant to give us Go-style channels with `select`, but the pipeline built on it loses values, hangs,
and burns a CPU core while idle. The contract is the module documentation at the top of that file. Make the
implementation satisfy all of it under every thread interleaving. Keep the public API.

Rules: change only `src/chan.rs`. All blocking goes through `crate::sync` (no `std::thread`, no other `std::sync`
blocking types, no spinning, polling or sleeping; `Arc` and atomics are fine), and there is no global state shared
between channels (no `static`). The tests replace `crate::sync` with an implementation that runs one thread at a
time, chosen at random from a seed at every lock and condition variable operation, with spurious wakeups and
`notify_one` waking any waiter. It reports deadlocks and threads that never block.

`./run_tests.sh` runs the existing tests.

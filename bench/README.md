# Benchmarks

| | What it is |
| --- | --- |
| `hard/` | 15 tasks in Go, C, Rust, Python and shell: concurrency contracts, crash recovery, a garbage collector, protocols, speed under a CPU limit |
| `tasks/` | 76 small Python repairs, the ones measured in [docs/better.md](../docs/better.md) |
| `startup/` | [Start time, memory and install size](startup/README.md) next to six other agents |
| `completion-review.sh` | What the completion review costs, against a scripted provider |
| `*.jsonl` | Every attempt behind [docs/better.md](../docs/better.md) and [docs/holdout.md](../docs/holdout.md) |

A task is a folder: `task.md` is what the agent is told, `files/` what it starts with, and `check.sh` decides, with tests the agent never sees. [`wizard lab bench`](../docs/lab.md#measuring) runs them:

```sh
wizard lab bench --tasks bench/hard --harness default --harness mine.json -n 3
```

They need Linux with Go, gcc with its sanitizers, rustc and Python 3 on the PATH. The checks of the speed tasks count CPU time, so a busy machine is fine and an overloaded one isn't.

The hard tasks come with a solution. `bench/prove.sh bench/hard/*/` checks the tasks themselves: each check has to fail on the files as given and pass on the solution.

## The hard tasks

| Task | Language | The work |
| --- | --- | --- |
| `arena_replay` | C | Make an allocator simulation fast, output unchanged |
| `job_executor` | C | A thread pool that keeps its contract under every interleaving |
| `job_sim` | Python | A CI queue simulator that copes with real plans, output unchanged |
| `kv_store_contract` | Go | A key-value store that loses writes across restarts and snapshots |
| `lease_queue` | Go | A work queue with leases, ordering per key and dead letters |
| `lisp_interpreter_gc` | C | A generational collector that frees what is still in use |
| `order_book` | Go | Make an exchange replay fast, output unchanged |
| `page_cache` | Python | An async cache with dependencies, under cancellation |
| `sealog_recovery` | Python | A log reader that recovers from damage, written from a spec |
| `select_channels` | Rust | Go-style channels with `select` |
| `shell_spool` | bash | A job spool that survives `kill -9` at any point |
| `spreadsheet_recalc` | Python | Incremental recalculation with cycles, and a promise about what is evaluated |
| `tmx_session` | Go | The server side of a protocol, written from a spec |
| `tracker_tenants` | Python | Make a single-tenant app multi-tenant, old data included |
| `usage_report_port` | shell to Python | Port a report byte for byte |

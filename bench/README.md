# Benchmarks

| | What it is |
| --- | --- |
| `hard/` | 15 tasks in Go, C, Rust, Python and shell: concurrency contracts, crash recovery, a garbage collector, protocols, speed under a CPU limit |
| `tasks/` | 76 small Python repairs, the ones measured in [docs/better.md](../docs/better.md) |
| [`tbench/`](tbench/README.md) | Terminal-Bench adapter for Harbor |
| `startup/` | [Start time, memory and install size](startup/README.md) next to six other agents |
| `completion-review.sh` | What the completion review costs, against a scripted provider |
| `*.jsonl` | Every attempt behind [docs/better.md](../docs/better.md) and [docs/holdout.md](../docs/holdout.md) |

A task is a folder: `task.md` is what the agent is told, `files/` what it starts with, and `check.sh` decides, with tests the agent never sees. [`wizard lab bench`](../docs/lab.md#measuring) runs them:

```sh
wizard lab bench --tasks bench/hard --harness default --harness mine.json -n 3
```

They need Linux with Go, gcc with its sanitizers, rustc and Python 3 on the PATH. Speed is judged by CPU time. Limits on the clock are only there for what hangs, and are wide enough for a busy machine.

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

## What was measured

All of it on Claude Sonnet 5.6, on 2026-12-24, at list prices. Costs are compared task by task.

**Search.** `lab search` on `tasks/`, 11 combinations of effort, tools and the meter: 39 tasks to choose on, 37 held out, 798 runs, $69.85. The part of the budget meant for choosing ran out during the first round, 502 runs into 936, so the choice rests on about 42 runs of each, one a task: enough to tell what is cheap, not what is best. It chose low effort, an edit tool beside bash, and no meter.

On the held-out tasks, four runs each, that one and the default both solved 147 of 148, for $0.072 a run instead of $0.111 (p < 0.0001). The 95% interval for the difference in what they solve is -9.9% to +9.9%, by tasks. With the 15 hard tasks below, which it hadn't seen either, it is -7.3% to +7.3%. When the search ran, it counted runs where it should have counted tasks, and so claimed ±3.1% and ruled out a loss of 5 points. That takes 73 held-out tasks. The rule now is 10 points, which 35 can show.

**Hard tasks.** Then the same harness on `hard/`, which the search never saw, two runs of each task:

| | Solved | Cost a run |
| --- | --- | --- |
| The lab's default as it was | 29 of 29 | $0.45 |
| The one search chose | 30 of 30 | $0.23 |
| Claude Code 2.1.358 | 29 of 30 | $0.35 |

It costs 48% less than the default and 33% less than Claude Code (p = 0.0002 for both), so it is now what the lab uses for this model. The tasks are too easy, or two runs too few, to say which of the three solves more. One run of the default got no answer from the provider and is left out. The Claude Code run that failed was out of time after 25 minutes on a machine that was busy with other builds.

**Wizard itself.** A third time through the same tasks, on 2026-12-25, two runs each, Sonnet 5.6 at Wizard's default effort:

| | Solved | Cost a run | Time a run |
| --- | --- | --- | --- |
| The harness search chose | 30 of 30 | $0.26 | 7m 37s |
| `wizard -p` | 30 of 30 | $0.40 | 7m 49s |
| `wizard -p --no-completion-review` | 30 of 30 | $0.39 | 5m 28s |

`wizard -p` costs 51% more than the small harness (p = 0.0002) and solves no more, so on work like this it is worth running `wizard -p --harness`. The completion review adds 2m 21s to a run (95% interval 1m 15s to 3m 29s) and a third of a cent. It had nothing to catch here, since every run was right without it, so this says what it takes and not what it is worth.

Three runs were first counted as failed because of the checks: two for having `FnOnce` in the code, where only `Once` was meant, and one for being slow on that busy machine. The checks are fixed, and the 16 runs of those two tasks were judged again.

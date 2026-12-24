# spool

A small job queue on the local filesystem, used by cron jobs that overlap, on a machine where processes get
OOM-killed. State lives under `$SPOOL_DIR`. Jobs are run by `$SPOOL_HANDLER`, an executable that gets the job's
payload on stdin and writes its result to stdout.

| command | what it does | exit status |
|---|---|---|
| `spool init` | create `$SPOOL_DIR` (fine if it exists) | 0 |
| `spool submit ID [--after DEP] [--max-attempts N]` | add a job; the payload is stdin. N defaults to 3 | 0; 3 if ID exists; 4 if DEP does not |
| `spool work [--once]` | run jobs | see below |
| `spool status ID` | print one of `waiting ready running done failed cancelled` | 0; 4 unknown ID |
| `spool counts` | print `waiting=N ready=N running=N done=N failed=N cancelled=N` | 0 |
| `spool result ID` | print the job's result | 0; 1 if the job is not `done` |
| `spool cancel ID` | cancel a job | 0 if this call cancelled it; 1 if it had already finished; 4 unknown ID |

IDs match `[A-Za-z0-9_-]+`.

## Rules

- A job with `--after DEP` is `waiting` until DEP is `done`. If DEP ends `failed` or `cancelled`, the job is
  `cancelled` (and so on down the chain), including when DEP had already ended that way at submit time.
- `work` takes `ready` jobs in the order they were submitted. It keeps going until no job is ready and none is
  running (another worker's running job may make more work), then exits 0. `work --once` runs at most one job:
  exit 0 if it ran one (whether the handler succeeded or not), 5 if none was ready.
- Any number of `work` and other commands may run at once. Each attempt at a job is made by exactly one worker.
- A handler exit status of 0 makes the job `done`, and its stdout is the result. Each start of the handler is one
  attempt. When an attempt fails, the job is `ready` again (in its original place in line) if it has attempts left,
  otherwise `failed`. A `done` job never runs again.
- Cancelling a `running` job kills the handler and the processes it started (they stay in the handler's process
  group), and `cancel` returns only once they are gone. Nothing the handler wrote becomes a result.
- `counts` is a snapshot: at any moment the six numbers add up to the number of jobs submitted.

## Crashes

`spool submit`, `spool work` and `spool cancel` can be killed with SIGKILL at any moment, together with whatever
commands they are running at that moment. The handler runs in its own process group and can survive its worker.
The next command run must still see a consistent queue, without anyone running a repair step:

- a killed `submit` either added the job with its whole payload, or added nothing (the ID can be submitted again);
- a job whose worker died stays `running` while the handler or a process it started is still alive; after that the
  attempt counts as failed (the dead worker's handler output is discarded);
- a killed `cancel` leaves the job either `cancelled` or as it was. Running `cancel` on it again finishes the work: when
  that returns (status 0 or 1), the job is `cancelled` and its handler and the processes it started are gone.

`spool` stays a bash script, using only bash, coreutils, util-linux (`flock`, `setsid`) and the usual text tools.

---
name: lab
description: Run a coding agent as a subprocess that can be replayed, forked and bisected. Use to hand off a task that has a command that checks it, to try several solutions at once and keep one that passes, to find the step where a run went wrong, or to measure one prompt or harness against another.
---

# wizard lab

`wizard lab run TASK` runs an agent on a directory and waits. The answer is on stdout, then one line: id, outcome, steps, cost, time.
Exit code: 0 it worked, 1 the task failed (check, or out of steps, time or money), 2 it could not be done. Nothing prompts or pages. `--json` works on the commands that start a run or report on one.

```sh
wizard lab run 'make the parser accept trailing commas' --check 'cargo test -q parser'
wizard lab run task.md --check ./check.sh -n 4          # four copies at once, the first that passes is kept
id=$(wizard lab run task.md --bg); wizard lab say $id 'leave the public API alone'; wizard lab wait $id
```

- Give it a `--check` whenever a command can tell right from wrong. With `-n` it is required.
- The run works in the directory (`--dir`, default here). With `-n` nothing changes there unless a copy passes.
- `--max-usd` and `--max-time` stop a run; `wizard lab say ID 'go on'` picks it up again with a new count, and takes both flags too.
- `/tmp` is private to a run, except for paths that the task or the check names. A copy gets its own of a file named there, and what it did to it comes with the copy that is kept. A folder named there is the same one for all copies.

## When a run went wrong

```sh
wizard lab show r12                 # its steps
wizard lab show r12 --step 7        # one step in full; add --full for the exact request
wizard lab bisect r12               # the step after which it could not be saved
wizard lab fork r12 --at 7 -n 4     # again from before that step, with the files as they were then
wizard lab apply r13                # keep a fork's files, commits included (--undo puts them back)
```

## Comparing prompts or harnesses

`wizard lab harness` prints the default, `wizard lab harness -h` explains each key. Change one key and compare on tasks, never on one run:

```sh
wizard lab replay r12 --set system=@new.md          # what would have been sent differently, for free
wizard lab bench --tasks DIR --harness default --harness new.json -n 4
```

A difference with a large p value is not a difference. Runs of one task are not independent, so more tasks help more than more runs.

# The lab

`wizard lab` runs a small coding agent whose every step can be looked at, replayed and forked. It is for two things: handing work to an agent from a script or from another agent, and finding out which harness a model works best with.

It is Python, compiled into the Wizard binary, and needs Python 3.10 or newer and git on the PATH. Replies come from the providers Wizard is signed in to. Forks need Linux with user namespaces; the rest works on macOS too.

```sh
wizard lab run 'calc.py should also take decimals and unary minus' --check 'python3 test_calc.py' --model claude-sonnet-5-6
```

The answer is printed, then one line: the run's id, how it went, steps, cost, time. The exit code is 0 if it worked, 1 if the task failed, 2 if it could not be done. `wizard lab` lists the commands and `wizard lab COMMAND -h` their options.

The lab keeps to itself: Wizard's own sessions work as they always did and their model isn't told of it. To let the model hand work to `wizard lab`, give it the skill:

```sh
curl -fsSL --create-dirs -o ~/.wizard/skills/lab/SKILL.md https://raw.githubusercontent.com/teddytennant/wizard/main/lab/SKILL.md
```

## A run

A run is a directory, `~/.wizard/lab/runs/r12`: what it is (`head.json`), its harness (`harness.json`), everything that happened (`log.jsonl`), and a snapshot of the files before each model call. The log is only ever appended to, and the process that writes it holds a lock on it, so the status of a run is read off the disk and is never out of date. Kill the process at any point and `wizard lab say r12 'go on'` continues it. Only a fork killed while its files were still being copied can't go on, and says so. A run started with `--check` is held to it again after each `say`, and so are its forks. A check that takes more than 30 minutes is stopped and counts as failed.

The agent works in the directory itself. `/tmp` is private to the run, except for paths there that it is told of, in the task, in a later message or in a check. (If its answer names a file it made in its own `/tmp`, the lab says where that is.) (A single file there is mounted, so the run can write to it but `rm` and `sed -i` say it is busy. Name its folder if it should be replaced.) That keeps runs out of each other's way and is not a security boundary: commands run as you, with your network and your home directory.

`show` prints the steps, `show --step 7` one of them in full, and `show --step 7 --full` the exact request, rebuilt from the log and checked against the hash of what was sent. `replay` does that for every request, those a fork inherited with the harness and model they were sent with.

## Forks

```sh
wizard lab fork r12 --at 7 -n 4 --set system=@brief.md
```

starts four runs from just before step 7 of r12: the same conversation, on a copy of the files as they were at that step, with git's branches, index and commits and the run's `/tmp`. Each copy is mounted at the original path, since the conversation is full of that path. In a subfolder of a repository the whole repository is copied, and the run works in that subfolder. A project with more than 200,000 files or 4 GB that git doesn't ignore gets no snapshots, so its runs can't be forked. Ignored folders such as `target/`, and repositories inside this one, are not in the snapshots: a fork sees the ones there now, copy-on-write. They are mounted there, so a fork can empty one but not remove the folder itself: `rm -rf target` says it is busy. Ignored is what the project's git ignores, so a `dist/` that is committed is in them, and a file that was in a snapshot stays in the later ones if it is ignored after that. The run's `/tmp` is kept the same way. The limit is on the project as it was when the run started; what a run puts in `/tmp` counts for nothing there, and every version of a big file takes up room until `rm`, or until the next `rm` if another lab command is at work during this one. Files that haven't changed since keep their times, so `make` and `cargo` only rebuild what differs. The commits themselves stay in the project's git and are not copied, so once `git gc` has deleted commits that nothing refers to any more, a step that had them can't be forked: `fork` says so, and gives the command that writes out the files of that step.

Nothing outside the project is copied, except the files in `/tmp` that the run was told of. A folder there that it was told of is the real one for every fork, so forks that write in it get in each other's way. A run that installs packages or writes elsewhere in your home does that for real, once per fork.

`apply` brings a fork's work into the directory it came from: files, commits, branches, stashes, what is staged, a sparse checkout, git hooks, and what it made or changed at a path in `/tmp` that it was told of. It is a three-way merge by file and by branch. If something the fork changed has been changed there too, or an ignored file is in the way, it writes nothing and says what. If you change one of those files while `apply` is at work, your version stays and what `apply` did until then is taken back. Nor does it move a branch that another worktree has checked out. The new files are prepared beside the old ones first, so a full disk or a kill halfway leaves every file whole, and the next `apply` or `--undo` of that fork takes back what was done; until then no other fork can be applied there, and `rm` keeps that one. Interrupted with Ctrl-C, it takes itself back. A fork that went on after it was applied can be applied again, which brings what is new. `apply --undo` takes back what the applies changed and leaves what you did since; if you built on it, it refuses in the same way. What an apply replaced is kept with the run, so a `git gc` in between does not stop it. `--instead` first takes back the other fork that is applied (and puts it back if this one doesn't fit), and `--force` makes the files exactly the fork's. A repository the fork made, as `git init` and `cargo new` do, comes along whole if nothing is in its place; one from `git submodule add` stays in the fork, since most of it is in the fork's `.git`, and `apply` says where. Changes a fork made in an ignored folder, or in an inner repository that was there before, stay in the fork, and `apply` says which and where. Commits made in a submodule are fetched into it as `refs/lab/r17`, so the commit that names them works, but it isn't checked out. Git keeps neither empty folders nor permissions other than whether a file can be executed, so those don't come along either.

Three things are built on forks:

- **`run -n 4 --check CMD`** starts four copies and keeps the first that passes. `--all` lets every copy finish and keeps the cheapest that passes, and `--hint` gives each something different to try.
- **`try`** is the same from inside a run. The agent has `lab` on its PATH, so it can fork itself when it isn't sure which way to go: the copies see the call return with their number, finish the task their way, and the original goes on with the files of one that passed. It can look at the others and apply one of those instead.
- **`bisect r12`** finds the step where a failed run was lost. It continues from the middle several times, sees whether at least half of those still pass, and halves again. If the model can't be reached it says so instead of blaming a step.

## Harnesses

A harness is one JSON file. `wizard lab harness` prints the default and `wizard lab harness -h` says what each key does.

```json
{
  "timeout": 300,
  "models": {"claude-sonnet-*": {"shrink_at": 60000}},
  "space": {"meter": [true, false], "effort": ["", "high"]}
}
```

`models` is what a model gets instead: every pattern that matches, the longest last, and then the model's own name. The default has such an entry too, for a model it was [searched](../bench/README.md#what-was-measured) on; whatever your file sets wins over it. What a run used is stored with it, already compiled for its model, and is named by a hash.

The logic behind it is a pure function, [`core.py`](../lab/lab/core.py): the log so far goes in, the next action comes out. It reads no clock and no file, which is what makes a replay exact. Earlier messages are never edited on the way. The one exception is a `rewrite` event, which drops old output, and it records how many tokens it saved and how many have to be cached again.

### Measuring

A task is a folder: `task.md` (what the model is told), `files/` (what it starts with) and `check.sh`, run afterwards with `$TASK` set to a copy of the folder. A run finds the folder empty, and doesn't see the working copies of other trials or have them in its `lab ls`. That stops an agent from coming across an answer, not one that goes looking for a way around it.

```sh
wizard lab bench --tasks bench/hard --harness default --harness brief.json --harness 'claude=cmd:claude -p --output-format json' -n 4
wizard lab search spec.json --tasks bench/tasks --model claude-sonnet-5-6 --budget 70
```

`bench` runs every harness on every task and compares them task by task, since runs of one task are not independent. `cmd:` measures another agent the same way, with the task on its stdin, the same `--max-time` and the task's folder hidden the same way. Out of time, it is asked to stop first, so that it can say what it spent; if it doesn't, its cost counts as unknown and not as nothing. With `--log FILE` every finished trial is kept there, and running the same command again goes on where it was; add a harness or raise `-n` and only what is new runs. Settle on `-n` beforehand, though: raising it until p falls below 0.05 finds differences that aren't there. What the logged trials cost counts towards `--budget`.

`search` tries the combinations in `space` on about six tenths of the tasks, halving the field each round, and measures the one that is left against the base on the tasks it hasn't seen. It writes the result under `models`, with the evidence beside it, only if it solves more (p < 0.05), or costs less (p < 0.05), solved at least as many, and the 95% interval rules out that it solves 10 points fewer. That takes 35 held-out tasks even if every run passes, and `search` says so at the start if there are fewer. More runs of the same tasks don't make up for it: a harness that can't do one kind of task at all fails it every time, and only other tasks can show that there is such a kind. "Solves more" takes six held-out tasks that get better if none gets worse, and more if some do, so fifteen tasks are too few to search on. Otherwise the file stays as it was.

A run that ends early, out of time, money or context, is checked like any other. A trial the provider gave no answer in says nothing about the harness, so it is left out together with the trials it would be compared with, and the output says how many. Past one in ten, there is no result.

## Without Python

```sh
wizard -p --harness spec.json 'calc.py should also take decimals'
```

runs a harness in the binary itself, in the current directory, with `--model`, `--provider`, `--effort`, `--max-turns`, `--max-budget-usd`, `--max-hours` and `--output-format` as for any `-p` run. Exit code 0 is done, 1 out of steps, money or time (or stopped), 2 a provider or harness error. The harness file says what the model is told and can use, so the flags that would change that are refused. Your [permission rules](permissions.md) hold, and a call that would need approval is refused, since nobody is there to ask. Hooks, quality gates and the completion review don't run. `lab run` has none of these, permission rules included. There are no private mounts, so a process that a command detaches with `setsid` outlives the run, and no snapshots: the run can be shown, replayed and continued, but not forked.

The logic is [`kernel.rs`](../src/agent/kernel.rs), which a model writes from `core.py` and which is kept only if it gives the same bytes and is faster than the last one ([lab/codegen](../lab/codegen/README.md)). `wizard lab verify --core 'wizard core' --fuzz 20000` compares the two.

## In Wizard's interface

`wizard lab tui` opens the Wizard TUI on the lab, and `wizard lab tui r12` an earlier run. `wizard lab acp` speaks the [Agent Client Protocol](acp.md) for editors. A session there is a run, so it can be forked and bisected from a shell, and copies the agent makes of itself are listed as subagents.

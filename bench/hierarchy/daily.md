# Daily trial, 2026-12-27

I picked `deferred.json` for the Python launcher. It starts with bash and can turn on delegation with `lab ctx agent on`. I want the option to split a job without paying for a team on every turn. There's no clear speed winner.

One run per cell, elapsed seconds, GPT-6.3 Astra at low effort. Every populated cell passed the task's check. Missing cells weren't tested.

| Task | baseline | deferred | Freehand | Pi with Freehand | forced engineers |
|---|---:|---:|---:|---:|---:|
| tiny | 13.4 | 13.4 | 14.7 | 13.1 | |
| split | 26.1 | 21.3 | 24.0 | 44.7 | 66.3 |
| spreadsheet_recalc | 166.6 | 193.7 | | | |

Deferred used zero workers in those three runs. Forcing three engineers on split cost about four times as much as deferred by Lab's model cost estimate. It ran separately. Tasks shared a busy host and the external clients load their own extensions and instructions. Don't infer a ranking from differences of a few seconds. The spreadsheet task is a fixture, not a production project. The longest live task took just over three minutes.

I also had Astra keep the last line of a 1,500-line log across two more calls. Both variants passed `grep -qx retained result`. Replacing step 1 via `lab ctx replace 1` brought the final prompt down from 10,852 tokens to 395 but lost 10,723 cached reads on that call. Solo took 21.5s and the edit took 22.7s. Leave automatic rewrites off. The cache horizon, recovery after a kill, nested workers, conflicting patches, cancellation, spending limits and dependent goal checks have scripted tests, not days of live evidence.

From `54aaa461`, with `LAB_MODEL=gpt-6.3-astra` and `WIZARD_BIN` pointing at the Lab build with `sample`:

```sh
JOBS=2 PROFILES='baseline deferred' EXTERNAL=1 bash bench/hierarchy/pilot.sh --log tiny.jsonl
JOBS=2 PROFILES='baseline deferred' TASKS=bench/hard LIMIT=220s bash bench/hierarchy/pilot.sh --only spreadsheet_recalc --log hard.jsonl
JOBS=1 PROFILES=parallel-engineer LIMIT=150s bash bench/hierarchy/pilot.sh --only split --log parallel.jsonl
```

## Launcher

`bash bench/hierarchy/stage.sh /absolute/new/directory /absolute/path/to/wizard` stages a private copy for this machine. The second argument needs `sample`. Review the current global hooks and config before staging. The adapter supports this installation's session start and execute hooks, not arbitrary Wizard settings. It keeps the user's high effort, depth and shell timeout rather than adopting the benchmark's low effort. The timings above don't measure that change. Run `python lab/tests/test_daily.py` to exercise both entry points with a fake provider.

Try `source /absolute/new/directory/path.fish` in a disposable fish. A bare `wizard` on a terminal uses the installed UI with Python ACP. `wizard -p 'prompt'` accepts a terminal or `/dev/null` as stdin. Extra flags, piped input, other commands, project settings, services and changed global config or hooks use the original binary. The Lab interface doesn't implement native permission switching, native session history or the full native command set. Use `WIZARD_NATIVE=1 wizard` for those. Resume a Lab root with `wizard-daily rN` in the original directory. Sessions live in the staged directory under `sessions`.

On the test machine the only startup change is `~/.config/fish/conf.d/wizard-lab.fish`. Remove that link and open a fresh shell from the original environment to roll back. In a shell that already inherited the path, use `~/.local/bin/wizard` directly or set `WIZARD_NATIVE=1`. Don't delete the staged copy while sessions are running.

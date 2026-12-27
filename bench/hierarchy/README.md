# How much of Wizard should a worker see?

These are Python Lab experiments, not release harnesses. From the repository root on Linux with private mounts, Python 3.10+ and a signed-in `wizard` that has `sample`:

```sh
export PYTHONPATH=$PWD/lab LAB_MODEL=gpt-6.3-astra
export LAB_HOME=$(mktemp -d)
# Set WIZARD_BIN to a checkout build if the installed binary lacks sample.
python -m lab run --dir /path/to/work --provider chatgpt \
  --harness bench/hierarchy/team.json --max-usd 1 --max-time 10m \
  --check 'python -m unittest' 'Fix the failing tests'
python -m lab tree r1
python -m lab show r1 --json --full
python -m lab replay r1
```

`run` edits the directory. Use a disposable checkout. Mounts isolate snapshots and private temporary files, not the host, credentials or network. A reviewer gets a disposable workspace, not a read-only shell. Use trusted tasks and checks. Goal checks are visible to the agent. `bench` keeps the separate task grader out of the conversation.

## Arms

`baseline` is the normal Python Lab prompt, not the installed Rust agent. `solo` has a short prompt and bash. `team` adds `agent`. `deferred` starts with bash and a hint to run `lab ctx agent on`. Only profiles that can delegate get the hint. All four profiles here use low effort and no meter.

The root can run a task itself or start workers on snapshots. The `agent` tool takes `task`, optional `check`, `background` and `role` (`engineer` or `reviewer`). With `action`, it can list, wait, send a follow-up in `task`, stop, resume or apply. Send queues a message, not a receipt from the child. An engineer can delegate again. A reviewer can't delegate or merge its work. `worker` selects `engineer` (bash and exact edit), `minimal` (bash) or `adaptive` (opt into edit). These are Lab tools, not the production tool registry. The `parallel-*` prompts explicitly ask for concurrent workers.

For competing approaches, start two background workers before applying either. Wait for both and apply the chosen id. Reports include changed paths, a revision, the answer and any check. Conflicting patches are refused. Run a root check after integration. `lab tree` includes descendants in each parent's cost, so don't sum the rows. `lab say r1 'continue'` reopens the root. Have it resume an existing child by id rather than redoing the assignment. Stopping a parent cancels its live children. This isn't an unattended restart service.

By default `depth=3`, `agents=12`, `concurrency=4` (simultaneous model calls). Waiting on a worker doesn't hold a slot. `reserve_pct=15` keeps the last part of the time and dollar budgets for the root and review. `max_tokens` counts input and output throughout the tree, including resumed history; zero means unlimited. The time and dollar limits start over on `say`. Limits are checked between calls; in-flight replies can overshoot. No accounting for external programs a shell starts separately.

## Context and acceptance

Inside the agent shell:

```sh
lab ctx ls
lab ctx pin 1
echo 'Parser tests pass. See tests/parser.py.' | lab ctx replace 2:5 --stage
lab ctx preview
lab ctx apply --horizon 10
lab ctx restore 3
```

`--horizon` leaves the edit staged if estimated refill tokens divided by tokens saved exceeds the number of turns. It's a proxy, not provider cache telemetry. `lab ctx export` prints original assistant/tool steps; `import` reads a JSON map of step to summary, empty string to drop, null to restore. Edits take effect on the next request. System and user messages stay put. `adaptive=true` allows `lab ctx edit on` and `off`. `rules` is always in the prompt, including workers. `references` maps names to text loaded with `lab ctx read NAME`. These don't automatically split project instructions.

Add a `goals` array to a profile to require evidence, for example:

```json
[
  {"id":"compile","task":"Compile the package","check":"python -m compileall -q pkg"},
  {"id":"tests","after":["compile"],"task":"Pass the unit suite","check":"python -m unittest"}
]
```

List dependencies first. The gate runs on a copy, records each command, exit and candidate tree, and blocks checks whose dependencies failed. `review` is `off`, `always` or `conditional`. Conditional skips the critic for an unchanged tree or at most two changed paths with a passing explicit check, unless there are goals. The critic gets a fresh transcript. A successful shell command and a leading `PASS` are required, not proof of thorough inspection. `repairs` bounds retries after failure. The `conditional` arm also enables adaptive editing and one repair, so differences aren't attributable only to review.

## Repeat the pilot

These commands use live inference. `EXTERNAL=1` also invokes the installed `pi` and `freehand`. They use their own provider settings and can't be stopped by Lab's dollar cap. Use new log names when changing external installations.

```sh
EXTERNAL=1 JOBS=2 bash bench/hierarchy/pilot.sh --log "$LAB_HOME/small.jsonl"
PROFILES='deferred solo team' JOBS=3 bash bench/hierarchy/pilot.sh --log "$LAB_HOME/lazy.jsonl"
TASKS=bench/tasks PROFILES='baseline parallel-engineer parallel-minimal parallel-adaptive' \
  LIMIT=175s bash bench/hierarchy/pilot.sh --only agenda
cp bench/hierarchy/search.json "$LAB_HOME/search.json"
python -m lab search --provider chatgpt --tasks bench/tasks --only connect --only capped_split \
  --only take_history --only kiln_runs --only margin_wrap --only jig_setup -n 1 -j 3 \
  --max-time 120s --max-usd .32 --budget 1.35 --log "$LAB_HOME/search.jsonl" "$LAB_HOME/search.json"
```

`search` can update the copy for the model if the held-out comparison passes. Use separate specs per workload. The six cases here are now public pilot data, not a fresh validation set.

## First results

[47 attempts](results.jsonl), one attempt per arm and task in each batch. GPT-6.3 Astra, low effort, Wizard via ChatGPT. The external commands ran Freehand 0.1.6 and Pi 1.12.0 using this machine's Pi configuration (Freehand, goal-x, Vim), noninteractive, no goal started. No stock Pi arm. These were not matched endpoints. Different batches overlapped and the machine was busy. `secs` is Lab's logged model/tool time vs process time for external arms. Don't treat those as matched wall times. `wall` where recorded is elapsed before hidden grading. `usd` is estimated, null for missing external usage. Results span development revisions, not a single frozen build.

| Batch | Result |
|---|---|
| `small`: tiny edit and three modules | All 10 passed. Mean `secs`: team 17.05, solo 17.30, baseline 17.40, Freehand 20.80, Pi stack 21.60. |
| `first` and `team`: agenda, batch_gate, banner_tiles | All 12 passed. Freehand 45.13, Pi stack 52.93, solo 55.60. Team ran separately at 51.20. |
| `parallel`: agenda | All four passed. Baseline 46.6 s, $0.099. Two workers each: minimal 60.9 s, $0.230; engineer 63.5 s, $0.263; adaptive 64.5 s, $0.258. |
| `search`: six repairs | Both 6/6. Mean wall time solo 56.05 s vs team 59.76 s. Cost $0.1028 vs $0.1090 (paired p=0.3125). Search declined to promote team. |
| `lazy`: tiny and split | All six passed. Deferred added 9 first-request tokens over solo on both tasks vs 104 for the eager schema. Mean elapsed 19.23 s deferred, 17.65 solo, 16.51 eager. |
| `hard`: usage_report_port | All three patches passed the hidden grader. Solo and team completed. Conditional rejected its patch: the first critic found compatibility cases involving tiny exponents and account filenames containing `=`, then the second ran out of time after repair. The reserve rule changed afterward to allow review to use the reserve. |

No optional team chose to spawn on these tasks. The forced parallel result measures a different prompt as well as delegation. There's no evidence here of a speedup from nesting, or of performance over hours or days.

Separate live checks: both eager and deferred roots delegated twice down the tree, applied both patches and passed a check for `lab42`. On a directed log-replacement test the prompt fell from 11,094 to 695 tokens, with a cache miss. The agent enabled edit, wrote the retained line and passed the check. That shows the mechanism works, not how often a model will use it unaided.

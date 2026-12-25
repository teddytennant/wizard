# Harness comparison

The scripts named here (`bench/better.py` and its task files) are gone from the tree. [`wizard lab bench`](lab.md) runs comparisons now, and its [76 small tasks](../bench/README.md) are the ones measured below. To repeat an old round exactly, check out `236f1d10`, the last commit with the scripts. Every attempt they recorded is still in `bench/*.jsonl`.

## R17 to R23: project instructions and harder repairs

Wizard direct finished faster and cost less on average than native Codex and Microsoft FreeHand. It passed one more trial than FreeHand and two more than Codex. That's too few failures to establish an accuracy lead.

| 48 Python repairs, three trials each | Passed | Mean wall time | Estimated cost per attempt |
| --- | ---: | ---: | ---: |
| Wizard direct | 144/144 | 42.05s | $0.1138 |
| Codex | 142/144 | 45.10s | $0.1315 |
| FreeHand | 143/144 | 47.27s | $0.1243 |

This combines batches, not one run of a single binary. It uses the first comparison on each task except the four `CLAUDE.md` repairs, where R23 repeats R13 after the cache fix. Using R13 instead gives Wizard 41.96s/$0.1276, Codex 45.15s/$0.1319 and FreeHand 47.30s/$0.1239. On that first look Wizard cost more than FreeHand. Pass counts didn't change. FreeHand returned zeros instead of the expected range totals on `tape_valuation` once. The two Codex failures are below.

Resampling whole tasks with their repeats gives 95% intervals of 1.17 to 4.50 seconds saved against Codex and 3.52 to 6.69 against FreeHand. Estimated savings range from $0.0104 to $0.0239 and $0.0039 to $0.0162 respectively. Both pass-rate intervals include a tie. These intervals describe this task mix, not the effects of selecting a profile across rounds.

### What changed

In fast mode, ChatGPT subscription requests now send the project section as the first developer message if it's at least 8 KiB. Wizard marks it during prompt assembly, not by looking for a heading. Other system policies stay in `instructions`. The provider can reuse the project text across calls. This doesn't raise the existing file import limits. R17 included a failed wire-format experiment (four incomplete runs with no usage) and preliminary cache probes, not new repairs.

* **Same notes for everyone:** R19 put domain rules near the end of a 32 KiB `AGENTS.md` with `--shared-notes`. FreeHand trusted only the temporary benchmark project. All three passed 12/12. R22 repeated these tasks with the final marker check and stock Wizard. All four passed 12/12. Direct averaged 34.01s/$0.1469, Codex 40.62s/$0.1964, FreeHand 37.03s/$0.1614 and stock 60.36s/$0.7686. Stock cost comes from reported usage, not a native dollar total.
* **Unequal imports:** R23 kept the 47,831-byte `CLAUDE.md` with `--project-notes`. Wizard fell from $0.3214 to $0.1560 but still cost more than Codex ($0.1014) and FreeHand ($0.1023). Don't assume all three load this file. Excluding this condition entirely leaves 44 tasks: Wizard 132/132 at 43.22s/$0.1100, Codex 130/132 at 46.17s/$0.1342 and FreeHand 131/132 at 48.30s/$0.1263.

R18 and R18b tested layout and transaction repairs on the R11 binary. R19 used the structured project split. R20 (codecs), R21 (incremental queries), R22 and R23 used `09ba14e2`. The new batches used matched blocks with randomized arm order. Serial regrading confirmed the outcomes, including after removing an undocumented list mutation and excluding measurement overhead in R21. The grader now checks that private assertions ran to completion, not just that Python exited successfully. No child agents ran in the new trials.

[316 further attempts](../bench/better-context.jsonl) include the probes, failures and repeats. Recompute the table at `236f1d10` with:

```sh
python3 -B bench/paired_report.py bench/better-direct.jsonl bench/better-context.jsonl \
  --batches r11data r11bdata r12data r16data r18data r18bdata r19data r20data r21data r23data
```

## R9 to R16: direct mode

Run `WIZARD_FAST=1 wizard --no-completion-review -p 'Fix the failing tests and verify the fix'` to try the measured profile. It keeps project instructions and skips the separate reviewer. Fast mode is now the default. Skipping review still requires the flag. Use `WIZARD_FAST=0` to turn fast mode off.

We tested 28 previously unseen Python repairs three times per harness. Wizard used `4e454dca`, Codex CLI 0.179.0 and Microsoft FreeHand `3a712af` used their native harnesses. All requested the same GPT model and low effort. Means include failed attempts. Dollars estimate token costs, not subscription charges.

| Harness | All 28: pass | Mean time | Mean cost | Without the four large-note tasks: pass | Mean time | Mean cost |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Wizard direct | 84/84 | 42.82s | $0.1379 | 72/72 | 45.27s | $0.1073 |
| Codex | 82/84 | 45.46s | $0.1296 | 70/72 | 47.39s | $0.1334 |
| FreeHand | 84/84 | 47.66s | $0.1198 | 72/72 | 49.55s | $0.1235 |

Codex hit the 15s grading limit on `shift_flex` once and failed an assertion on `caption_rail` once. A serial regrade reproduced both failures. The 2.64s mean lead over Codex is uncertain: a paired 95% bootstrap interval spans -0.36 to +4.85s saved (10,000 draws, seed 91, resampling whole tasks with repeats). Against FreeHand the interval is +2.14 to +7.08s. Passing the hidden tests measures behavior, not maintainability.

**Large project notes reversed the cost result.** R13 added a 47.8 KB `CLAUDE.md` of public reference material to four multi-file tasks. Wizard reread much of it at uncached rates. All three passed 12/12. Wizard averaged $0.3214, Codex $0.1065 and FreeHand $0.0978. R14 repeated them with `--no-claude-md` and Wizard fell to $0.0800. This diagnostic can drop real instructions. R15 kept the file and tried a subscription cache routing key. Wizard still averaged $0.3145, so the change was reverted. Neither repeat counts as unseen.

[All 342 attempts](../bench/better-direct.jsonl) have complete usage. R9 and R10 used the old `kiln_runs` and `trace_pack` cases to tune verification. Both passed 6/6. A simpler repair prompt with three-second limits for small probes averaged 39.9s versus 57.0s. R11 added bounded draining of health responses for connection reuse. The live runs do not isolate its effect.

To reproduce the table with the runner below, use `--models gpt --arms direct codex freehand --repeat 3 --timeout 240` and pass the task names from each batch in the JSONL to `--tasks`. R11 and R11b shuffled individual jobs. R12, R13 and R16 used `--paired` to shuffle the arms inside each task and trial. Only R13 used `--project-notes` in the table. All 252 saved outputs gave the same verdict on regrade with a common environment and the corrected replay workloads, which now fit their advertised call limits.

The runs above also used three switches (`WIZARD_DESCRIPTIVE_PROMPT`, `WIZARD_MINIMAL_TOOLS`, `WIZARD_RESOURCE_METER`) that are gone since: a [harness file](lab.md#harnesses) changes the prompt, the tools and the meter without a build.

`compact` accepts `{"action":"list"}` and `{"action":"forget","ids":["call_123"]}`. Use the actual IDs from the list. This frees working context, not disk space. Resuming can restore the original results. Keep cached results unless space is tight. In three pairs of short probes, forgetting a 9 KB result cut average cache reads from 101k to 30k tokens and raised estimated cost from $0.275 to $0.299. The probes failed the strict sequence check, so treat that as a warning, not a controlled estimate. The traces confirmed all three forget operations after a fix for providers that populate unused fields.

## Fast profile

`WIZARD_FAST=1 wizard -p 'Fix the failing test and verify the fix'` uses a shorter prompt and advertises `execute`, `task_output`, `task_kill` and `tool_search` first. Other tools load on demand. Permissions and headless completion review are unchanged. The runner's `direct` arm adds the existing `--no-completion-review` flag, skipping the independent check.

**Cost warning:** Headless `result.usage` formerly omitted completion reviewer tokens. It now includes them. Earlier Wizard costs with review, including R1, R2, R4 stock and the older comparisons below, are lower bounds. Wall time included review.

### Fast ablations

Each cell shows passes, mean wall seconds and mean estimated dollars per attempt, including graded failures. R1 to R3 ran `frames capped_split bind_sql stock_moves` once each. R4 and R5 ran four harder repairs twice each. All used `gpt` with low effort requested.

| Round | Wizard change | Candidate | Stock | FreeHand | Codex |
| --- | --- | --- | --- | --- | --- |
| R1 | Initial fast | 4/4, 35.8s, $0.1124 | | 4/4, 22.9s, $0.0648 | 4/4, 26.9s, $0.0814 |
| R2 | Fast introduces compact tool schemas | 4/4, 36.1s, $0.0601 | | | |
| R3 | Direct: R2 without review | 4/4, 21.4s, $0.0540 | | 4/4, 23.4s, $0.0654 | 4/4, 25.0s, $0.0838 |
| R4 | Same direct, harder tasks | 8/8, 46.4s, $0.1158 | 8/8, 75.6s, $0.2651 | 8/8, 51.3s, $0.1309 | 7/8, 50.2s, $0.1438 |
| R5 | Direct, shorter prompt | 8/8, 45.4s, $0.1149 | | | |

R1 also tested `prompt` and `key` (4/4 each), plus `light` and `route` (one timeout each). Codex failed one `edit_batch` grade in R4. R5 reran only Wizard. These small, repeated samples don't establish a winner.

### R6 to R8: matched repairs

The primary comparison pools R7 and R8: the same Wizard `direct` binary (`12f9cbfe`), Codex CLI 0.179.0 and FreeHand `3a712af` ran 11 distinct tasks three times each on `gpt` with low effort requested. R6 used an older Wizard alias policy, so its four tasks stay separate.

| Round | Arm | Passed | Wall seconds (mean / median) | Estimated USD (mean / median) |
| --- | --- | ---: | ---: | ---: |
| R7 + R8 | Direct | 32/33 | 50.32 / 42.39 | $0.1062 / $0.1032 |
| R7 + R8 | Codex | 33/33 | 44.90 / 45.49 | $0.1248 / $0.1228 |
| R7 + R8 | FreeHand | 32/33 | 48.84 / 45.09 | $0.1188 / $0.1152 |
| R6 | Direct | 12/12 | 39.76 / 37.86 | $0.0960 / $0.0928 |
| R6 | Codex | 12/12 | 44.30 / 42.44 | $0.1182 / $0.1174 |
| R6 | FreeHand | 12/12 | 43.65 / 42.09 | $0.1098 / $0.1102 |

Pass counts and wall times include all [33 attempts per arm](../bench/better-fast.jsonl) in R7 + R8. FreeHand failed the R7 `trace_pack` grade on trial 0. On R8 `kiln_runs` trial 0, Wizard got stuck testing its own implementation and timed out at 240s without reporting final usage. For cost only, we excluded that trial from **all three arms**, leaving 32 complete matches by round, model, task and trial.

Serially regrading all 99 saved outputs reproduced every verdict. The failed Wizard solution looped while reconstructing an infeasible result. Six completed responses cost an estimated $0.154641 before timeout, counted once per message ID. This is partial usage, not a final bill. The run also exposed a separate bug: `task_output` ignored `wait_secs: 30` with `wait: true`. The branch now honors that limit. These results predate the fix.

Direct had the lowest matched cost and median wall time in R7 + R8, but the highest mean wall time. Only Codex passed every attempt. There was no overall winner.

### Rerun the harder repairs

Use a trusted local machine and trusted tasks only. The prompt's “No network” is not an isolation boundary. Agents have network access and credentials. Use Linux, bubblewrap, Git, Python 3.11+, uv, matching Wizard builds and the Codex CLI on PATH. Sign into ChatGPT in Wizard and Codex. The runner calls Microsoft FreeHand's CLI via its Responses provider with the current Codex access token.

The runner and its helpers are at `236f1d10`, so run these from a checkout of it.

```sh
d=$(mktemp -d)
git clone https://github.com/microsoft/FreeHand "$d/FreeHand" && git -C "$d/FreeHand" checkout 3a712af
(cd "$d/FreeHand" && uv export --frozen --no-dev --no-emit-project --no-hashes) > "$d/requirements.txt"
uv pip install --python "$(command -v python3)" --target "$d/deps" -r "$d/requirements.txt"
python3 bench/better.py "$d/results" --stock /path/to/stock --candidate /path/to/candidate \
  --freehand "$d/FreeHand" --freehand-deps "$d/deps" --models gpt --arms direct stock freehand codex \
  --tasks agenda batch_gate edit_batch overprint --repeat 2
```

Use the candidate binary from the round you want to repeat. For R5 use `--arms direct`. For R1 to R3 substitute the first task list and `--repeat 1`. Use `--arms fast freehand codex` for the R1 table, `--arms fast` for R2 and `--arms direct freehand codex` for R3.

For R6 to R8 use a fresh output directory per round, `--arms direct freehand codex --repeat 3 --timeout 240` and one of these task lists:

- R6: `--tasks rom_patch pulse_sheet iceberg take_history`
- R7: `--tasks trace_pack render_slots bridge_works snapshot_feed merge_map`
- R8: `--tasks crew_radius kiln_runs scope_search quota_log session_wire image_pump`

## Controlled rerun

The stock comparison includes a change to the compact tool schema. To isolate the prompt, compare `100` with `000` on the same candidate binary (`1d1b9360`). To isolate the meter, compare `101` with `100`. Each arm passed all eight repairs on the same backend. These are means from one run per task, not a speed guarantee.

| Arm | Seconds | Estimated dollars per task |
| --- | ---: | ---: |
| Stock | 37.9 | 0.1468 |
| Control 000 | 36.4 | 0.1529 |
| Prompt 100 | 34.6 | 0.1252 |
| Prompt and meter 101 | 37.6 | 0.1394 |

Control cost 4% more than stock. The prompt saved 18% against control. Adding the meter cost 11% more than the prompt alone. The older stock comparisons below measure the whole branch, not individual changes.

### What forgetting costs

`bench/better_cache.py` (at `236f1d10`) produces six 9 KB results, then asks the agent to keep all six or forget the oldest. `bench/better_review.py` extracts the next five matching echo calls. The traces diverged later, so the comparison stops there. The probes did not pass the end-to-end task check.

Three pairs had a long cached suffix in both arms. On the first request after forgetting, cache reads fell to 4,886 tokens versus about 36,200 when keeping the result. Reads recovered to about 31,100 on the second request. The five calls cost $0.307 versus $0.120 on average. Pair 1 had a much shorter prefix in the forget run. Including it gives $0.246 versus $0.120. Don't rewrite early results just to save money.

### Delegation and verification

The held-out `ledger` task asks for an independent review across a CSV parser, reconciliation logic and a CLI. The grader tests all three in a separate directory. `--project-notes` adds a 47,831-byte CLAUDE.md from public docs rather than copying private instructions.

Four of ten attempts timed out before the first response. Six passed. In a separate four-arm rerun, all four invoked the agent tool. Control and tools passed. Prompt and both exited with code 6, so neither counts as a pass. The sample is too small to compare reliability.

| Rerun | First input tokens | Cost including delegation |
| --- | ---: | ---: |
| Control | 16,427 | $1.2255 |
| Tools | 12,223 | $1.1133 |
| Prompt | 15,905 | $1.3076 |
| Both | 11,701 | $1.3469 |

Deferral saved 4,204 tokens on the first request with either prompt. It didn't consistently reduce total cost. The result event already includes child usage: the totals matched the sum of the usage records in each isolated run. Don't add them twice.

[All 54 follow-up attempts](../bench/better-review.jsonl) include timeouts and the five-call token windows in uncached input, cache read, cache write, output order.

## Same backend, eight Python repairs

The 18 trials per harness repeat the same tasks, not 18 independent problems. The comparison uses the `gpt` backend in the runner, low effort requested, Codex CLI 0.179.0, stock `91b4b9ad` and candidate `819985bd`. The later compact argument fix passed two further repair runs outside this table.

| Harness | Passed | Median wall | Mean wall | Mean estimated cost with usage |
| --- | ---: | ---: | ---: | ---: |
| Stock | 16/18 | 35.4s | 56.0s | $0.1474 |
| Descriptive prompt | 18/18 | 35.8s | 35.6s | $0.1145 |
| Codex | 18/18 | 24.6s | 24.3s | $0.0852 |

Two stock timeouts explain most of the mean speed difference. Completed stock runs averaged 36.7s. No completed run failed grading across the 162 attempts, so these tasks tell us little about accuracy differences. The prompt is worth trying for cost. It did not beat Codex.

## First six repairs, one run per cell per task

Each cell shows mean wall seconds and estimated dollars. `tools` defers tools without changing the prompt. `both` combines that with the new prompt. `meter` adds the meter to the new prompt alone. `all` enables all three switches.

| Backend | Stock | Prompt | Tools | Both | Meter | All |
| --- | --- | --- | --- | --- | --- | --- |
| gpt | 32.5 / .126 | 35.1 / .109 | 37.1 / .127 | 43.9 / .154 | 33.9 / .132 | 35.4 / .163 |
| grok | 124.4 / .095 | 106.0 / .097 | 100.6 / .067 | 116.8 / .081 | 117.6 / .117 | 103.2 / .077 |
| opus | 28.7 / .076 | 31.0 / .067 | 29.1 / .075 | 33.2 / .077 | 29.9 / .069 | 29.8 / .065 |

Stock timed out once on grok. All other cells passed 6/6. Tool deferral helped there but cost more on gpt. The small samples, shared load and provider caching rule out a universal default.

[Raw rows](../bench/better-results.jsonl) include timeouts in wall time and pass counts. Five timeouts lack final usage and are excluded from price averages. Token order is uncached input, cache read, cache write, output. Prices use short-context rates from the runner, not subscription charges. `matrix` covers the six repairs above, `codex` runs them separately, `hard` repeats connect and roster twice, and `confirm` runs all eight once including a candidate control with all switches off. The hard and confirmation batches include Codex alongside Wizard. Timing includes CLI startup and excludes grading.

## Rerun

Build both binaries with the same Cargo profile. Use Linux with bubblewrap, Python 3, provider logins and the CLIs on PATH. The runner mounts login files read-only and allows network access for inference. Use a trusted machine and keep output directories private. Runs consume provider quota.

From a checkout of `236f1d10`:

```sh
python3 bench/better.py /tmp/new-comparison --stock /path/to/stock --candidate /path/to/candidate \
  --models gpt --arms stock control prompt codex --workers 4 --timeout 210
```

Use `--models gpt grok opus --arms stock prompt tools both meter all` for the switch comparison. The default suite grades only `solution.py`. Use `--tasks ledger --project-notes` for the three-file check. Pass run directories to `bench/better_review.py` to extract usage.

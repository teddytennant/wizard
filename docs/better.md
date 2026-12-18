# Harness comparison

Try `WIZARD_DESCRIPTIVE_PROMPT=1` first. It keeps the tool surface and lets the agent choose how to work, including writing temporary scripts. `WIZARD_MINIMAL_TOOLS=1` defers more tools. `WIZARD_RESOURCE_METER=1` shows live usage and elapsed time. Each switch defaults to off.

`compact` accepts `{"action":"list"}` and `{"action":"forget","ids":["call_123"]}`. Use the actual IDs from the list. This frees working context, not disk space. Resuming can restore the original results. Keep cached results unless space is tight. In three pairs of short probes, forgetting a 9 KB result cut average cache reads from 101k to 30k tokens and raised estimated cost from $0.275 to $0.299. The probes failed the strict sequence check, so treat that as a warning, not a controlled estimate. The traces confirmed all three forget operations after a fix for providers that populate unused fields.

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

`bench/better_cache.py` produces six 9 KB results, then asks the agent to keep all six or forget the oldest. `bench/better_review.py` extracts the next five matching echo calls. The traces diverged later, so the comparison stops there. The probes did not pass the end-to-end task check.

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

The 18 trials per harness repeat the same tasks, not 18 independent problems. The comparison uses the `gpt` backend in [the runner](../bench/better.py), low effort requested, Codex CLI 0.179.0, stock `91b4b9ad` and candidate `819985bd`. The later compact argument fix passed two further repair runs outside this table.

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

```sh
python3 bench/better.py /tmp/new-comparison --stock /path/to/stock --candidate /path/to/candidate \
  --models gpt --arms stock control prompt codex --workers 4 --timeout 210
```

Use `--models gpt grok opus --arms stock prompt tools both meter all` for the switch comparison. The default suite grades only `solution.py`. Use `--tasks ledger --project-notes` for the three-file check. Pass run directories to `bench/better_review.py` to extract usage.

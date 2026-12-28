# Upstream holdout

Before running: keep Wizard at 02df98cf (binary SHA-256 `5a3d1d52a2a4c41036e7b15d858119607f2b512184c21b66609c13e7fc6492ec`). Test the previous fast configuration (`direct`) and the same binary with experimental flags off and completion review enabled (`control`). Compare both with Codex CLI 0.179.0 and Microsoft FreeHand 3a712af. Use the same GPT model, low reasoning effort and prices from `bench/better.py` (at `236f1d10`, like the other scripts named here).

Take two public bug fixes per language from different repositories. Require offline tests that fail before and pass after the upstream change. Each harness sees the pre-fix source tree without git history, a problem report and the same verification request. No generated starter or hints about the upstream patch. Use native project instructions, including FreeHand directory trust. The harnesses need network for inference. The grading process has none.

One attempt per harness per bug, five minutes each. Randomize harness order within each bug (seed 2401), four bugs at a time. Count all attempts. Require successful completion and a passing hidden check. Compare mean wall time excluding grading and token-priced cost, not subscription fees. Flag missing usage. No reruns, replacements or tuning after launch. Report separately from earlier trials.

## First attempts

| Configuration | Passed | Mean time | Mean estimated cost |
|---|---:|---:|---:|
| Wizard fast, completion review off | 8/8 | 38.76 s | $0.0973 |
| FreeHand | 8/8 | 41.12 s | $0.1245 |
| Codex | 8/8 | 45.02 s | $0.1504 |
| Wizard control, completion review on | 8/8 | 58.50 s | $0.3049 |

Fast mode took less time than Codex on eight tasks and FreeHand on five. It cost less than Codex on eight and FreeHand on seven. The control comparison changes several settings together, so it cannot isolate the cost of review.

All eight tests failed on the original revision and passed on the upstream fix before the first model call. Two sandbox setup checks failed before launch. Neither started any harness. All 32 attempts finished with usage data. These are targeted checks, not full project test suites. The public fixes could have appeared in training data. Eight small bug fixes with no failures cannot distinguish accuracy.

[Cases, prompts, revisions and grader hashes](../bench/holdout-cases.json) and [attempts](../bench/holdout.jsonl). The runner (`bench/holdout.py` at `236f1d10`) needs local case directories with `base/`, `fixed/`, `case.json` and `hidden/check.sh`. The upstream source archives and test files are not bundled.

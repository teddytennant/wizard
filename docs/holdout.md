# Upstream holdout

Before running: keep Wizard at 02df98cf (binary SHA-256 `5a3d1d52a2a4c41036e7b15d858119607f2b512184c21b66609c13e7fc6492ec`). Test the previous fast configuration (`direct`) and the same binary with experimental flags off and completion review enabled (`control`). Compare both with Codex CLI 0.179.0 and Microsoft FreeHand 3a712af. Use the same GPT model, low reasoning effort and prices from `bench/better.py`.

Take two public bug fixes per language from different repositories. Require offline tests that fail before and pass after the upstream change. Each harness sees the pre-fix source tree without git history, a problem report and the same verification request. No generated starter or hints about the upstream patch. Use native project instructions, including FreeHand directory trust. The harnesses need network for inference. The grading process has none.

One attempt per harness per bug, five minutes each. Randomize harness order within each bug (seed 2401), four bugs at a time. Count all attempts. Require successful completion and a passing hidden check. Compare mean wall time excluding grading and token-priced cost, not subscription fees. Flag missing usage. No reruns, replacements or tuning after launch. Report separately from earlier trials.

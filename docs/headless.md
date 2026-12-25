# Headless output formats and exit codes

A sovereign run (`wizard --mode sovereign -p "task"`, or any `-p` run without a terminal) reports on stdout and stderr. `--output-format` selects how:

## `text` (default)

stdout is the model's answer, written once when the run ends, and nothing else: `answer=$(wizard -p "...")` and `wizard -p "..." > out.txt` hold what `claude -p` would hold. The answer is the text of the last model reply. Text the model said before a tool call is progress, not the answer, and so is a reply the run asked past: one that ended over a background command still running, one a `Stop` hook sent back, one that was cut off. Under `json`, `result` is that last reply and `text` is every reply, a blank line between them.

A plain `wizard -p` writes nothing else to stderr unless something went wrong: errors, warnings and notices still show, as with `claude -p` and `pi -p`. Progress goes to stderr as it happens when you pass `--verbose`, and in a run nobody is watching (`--mode sovereign`, `--continuous`, `--loop`, `--max-hours`), so a log that captures both streams (`2>&1`, a service's journal) still shows a long run live:

```
wizard sovereign — model grok-4.7 @ https://api.x.ai/v1 — task: fix the build
Let me look at the failing test.
→ execute {"command":"cargo test"}
← execute [ok]
~ review: PASS — the review found the request satisfied
All tests pass.
[finished: 1200 prompt + 240 completion tokens]
```

That is the banner, the model's text before each tool call, dimmed reasoning, `→ tool {args}` / `← tool [ok]` one-liners (`[error]` on a failure, `[denied]` when a permission rule or hook refused the call), notices such as the completion review's verdict, retries, a `[finished]` line for each turn that another one follows, the trailer above, a busy spinner on terminals, and warnings such as project hooks or MCP servers that were skipped because the project is not trusted. ANSI codes appear only when stderr is a terminal and `NO_COLOR` is unset.

When a run produces no answer (a failed call, a run stopped at a step limit after a tool call), stdout is empty and the exit code says why. A reply that a retry throws away is dropped, never printed. A reply cut short by a stop or a limit is still written, as far as it got. A run that ends in a hard error writes the reply it was holding to stderr instead. A closed stdout (`| head -1`) does not stop the run or change its exit code. Any other failure to write it (a full disk) is said on stderr and the exit code is 2.

With `--loop` or `--continuous` the same rule holds: each turn's closing text is held until something else happens. A later turn (a rework after a review, the next cycle) moves it to stderr as progress, so stdout carries only the final turn's answer, at the end of the run.

The trailer says in words how the run ended: `finished`, `stopped at the step limit (--max-turns)`, `stopped at the time limit (--max-hours)`, `stopped` or `gave up after repeated failures`. The structured formats spell the same things `completed`, `max_steps`, `time_limit`, `stopped` and `circuit_breaker`. The token clause is dropped when both counts are zero, and a run without `--verbose`, a loop or a deadline prints no trailer when it finishes.

A subagent's tool calls print inline on stderr under the subagent's name (`→ researcher ▸ web_fetch {…}` / `← researcher ▸ web_fetch [ok]`); the TUI puts them on its [subagent rail](usage.md#the-subagent-rail) instead. The structured formats below label them the same way in their `name` fields.

A malformed stream (the server sends data that is not JSON and then ends the reply without a finish marker) is tried three times in all, then the run fails with `giving up after 3 attempts`. A reply that is only cut off, or an HTTP error, keeps the full retry ladder. A 429 or 503 that carries `Retry-After` is waited at least that long, and the retry notice says what the server asked for.

Both structured formats follow Claude Code's headless shapes (captured from 2.1.314, which is the version `claude_code_version` reports; the details and the differences are in [claude-code-parity.md](claude-code-parity.md#headless-output)). Wizard's own fields ride along on the `result` object.

## `json`

Silent until the run ends, then exactly one JSON object on stdout. It carries Claude Code's `result` keys (`type`, `subtype`, `is_error`, `num_turns`, `result`, `session_id`, `total_cost_usd`, `duration_ms`, `usage`, `modelUsage`, `permission_denials`, `terminal_reason`, `errors`) and these of Wizard's. `modelUsage` has an entry for each model the run called, such as the small one the completion review runs on, and each is priced at its own rate:

```json
{
  "result": "the last reply's text",
  "text": "every reply's text, step after step",
  "reason": "completed",
  "turns": 1,
  "steps": 3,
  "usage": {"prompt_tokens": 1200, "completion_tokens": 240},
  "tool_calls": [{"name": "execute", "calls": 2, "errors": 0}],
  "errors": [],
  "images": []
}
```

`images` collects, in order, every image the run announced (`generate_image`, an image-carrying tool result, a subagent's), as a reference to where it was written, so a script consuming the summary can pick the files up.

`permission_denials` lists each tool call that policy refused (a deny rule, a hook's veto, or an ask nobody was there to answer), as Claude Code does: `{"tool_name": "Bash", "tool_use_id": "toolu_...", "tool_input": {...}}`, with the id of the matching `tool_use` block. In the text format such a call shows as `← execute [denied]`.

`reason` is one of `completed | max_steps | time_limit | stopped | circuit_breaker`. `max_steps` only appears when the config caps the turn with a positive `max_steps`; the default budget (`max_steps = 0`) has no ceiling to hit.

## `stream-json`

One JSON object per line (JSONL) as events arrive, in Claude Code's shapes, ending with the `result` object:

```
{"type":"system","subtype":"init","session_id":"...","model":"...","tools":["Bash",...],"slash_commands":[...],...}
{"type":"assistant","message":{"id":"msg_...","role":"assistant","content":[{"type":"tool_use","id":"toolu_...","name":"Bash","input":{"command":"cargo test"}}],"usage":{...}},"session_id":"..."}
{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_...","content":"...","is_error":false}]},"session_id":"..."}
{"type":"assistant","message":{"content":[{"type":"text","text":"All tests pass."}],...}}
{"type":"result","subtype":"success","is_error":false,"result":"All tests pass.","reason":"completed","num_turns":2,"total_cost_usd":0.0003,"usage":{"input_tokens":400,"cache_read_input_tokens":1800,"cache_creation_input_tokens":200,"output_tokens":240,"prompt_tokens":2400,"completion_tokens":240},...}
```

As in Claude Code, `input_tokens` is the part of the prompt read fresh, and the cache reads and writes are counted beside it; `prompt_tokens` is the whole prompt.

The `init` line's `tools` names every tool the model can call: the ones each request carries and the ones that are only named in the prompt and load on demand (as Claude Code's does for its deferred tools). `mcp_servers` has one entry per server the run configured, with `status` `connected` or `failed`, plus a project's `.mcp.json` servers that are waiting for approval as `pending`; those are not started. `claude_code_version` is the Claude Code release whose message shapes these follow (2.1.314), not Wizard's version, which is `wizard_version`.

Each content block is its own `assistant` message, as in Claude Code. `--include-partial-messages` adds the `stream_event` lines (`message_start`, `content_block_start`, `content_block_delta`, `content_block_stop`, `message_delta`, `message_stop`) and a `system` `status` line before each model call. `--include-hook-events` writes hook activity as `system` `hook_response` lines instead of Wizard's `hook` lines. `--replay-user-messages` echoes user input lines back (with `isReplay`) when reading `--input-format stream-json`.

Lines Claude Code has no message for are still written, each with its own `type`: `notice`, `error`, `stream_retrying`, `hook`, `plan` (auto-approved, with the plan text; `omakase: true` on the chef's-choice path), `interview`, `todo`, `images`, `task_started` / `task_finished`, `subagent_started` / `subagent_finished`, `command_requested`, `ultra_guidance`, and `console_opened` / `console_output` / `console_closed`. Earlier versions wrote `tool_call`, `tool_result`, `text_delta`, `usage`, `step`, `turn_done` and a closing `done` line; the Claude-shaped lines and the `result` object replace them (`result` carries `reason` and `usage.prompt_tokens` / `completion_tokens`, the fields `done` had).

`--input-format stream-json` turns stdin into a conversation: one turn per `{"type":"user"}` line, each answered with its own `init` and `result`, until stdin closes. `control_request` lines get a `control_response` (`initialize`, `interrupt`, `set_model`; others are refused by name).

A hard error (a bad config, a provider that refuses the key or cannot be reached) still ends a structured run with its `result`: `subtype` is `error_during_execution`, `is_error` is true, `result` says what went wrong, and the exit code is 1. When it happens before the session starts, that line is all stdout holds: no `init`, and `session_id` is empty. An argument Wizard cannot parse gets only the usage error on stderr. A run that ends on a limit writes its `result` too: `--max-budget-usd` gives `error_max_budget_usd` (exit 1), `--json-schema` that never validates gives `error_max_structured_output_retries` (exit 1). A run that answered but whose [gate](modes.md#quality-gates) or [completion review](#the-claim-of-done-is-reviewed) still fails (exit 5 or 6) keeps its answer in `result`, with `subtype` `error_during_execution`, `is_error` true and the failure in `errors`.

In both structured formats the spinner and decorative headers are suppressed and stdout is pure JSON. Failures a run survives arrive in-band (the `errors` array in the `result`, `{"type":"error"}` lines in `stream-json`), and tracing diagnostics go to the log file under `~/.wizard/logs/` (see [logging.md](logging.md)). Stderr carries the `error: …` line a hard failure prints on its way to exit 1 and, when a gate or the review still fails at the end of a run, the line saying which. Do not discard it with `2>/dev/null`.

## The claim of done is reviewed

A headless run ends when the model replies without calling a tool. That reply is
a claim, and on its own nothing checks it: a run that wrote no file and said
"Completed" used to exit 0 and look exactly like one that did the work.

So every headless run, one-shot or `--continuous` or started by the scheduler,
reviews the claim once before acting on it. A fresh subagent reads the original
request and the machine, checks that what the request named exists and is not
empty, runs the request's own acceptance command when it states one, and returns
`PASS` or `FAIL`. A `FAIL` goes back to the agent as one more turn, with what is
wrong; the rework turn does not consume `--loop`, which is the budget for the
work itself. The review's own bound is one round of feedback.

A `FAIL` is not cleared by the agent saying "fixed". When the rework turn of a
one-shot run changed anything, the reviewer looks once more, and that verdict is
final. If it fails again, or the rework changed nothing, the run ends with
`review still failing after its rework round: ...` and exit code 6.

The review is skipped when the turn wrote nothing and ran nothing, when the claim
has already had its round, when the answer itself says what it did not verify
("clippy never ran", "the tests have not run"), and in the last minute of
`--max-hours`. A review gets at most five minutes; one that runs out gives no
verdict and the claim stands unreviewed. The verdict arrives as a notice, so it
shows up in every output format: `~ review: PASS ...` under `text`, a
`{"type":"notice"}` line under `stream-json`. `--no-completion-review` turns it off, and
so does `completion_review = false`. See
[modes.md](modes.md#completion-review).

## Exit codes

The process exit code encodes why the run ended:

| Code | Meaning |
|------|---------|
| 0 | completed (or gracefully stopped via `.wizard/loop-control`) |
| 1 | hard error (config, provider unreachable, ...) |
| 2 | step budget exhausted (only when a positive `max_steps` caps the turn), stdout could not be written, or the command line cannot be run as written (a refused value, no prompt, an unknown subcommand) |
| 3 | circuit breaker |
| 4 | `--max-hours` time limit |
| 5 | a quality gate (`--gate`) was still failing when the run ended, whatever ended it (see [modes.md](modes.md#quality-gates)) |
| 6 | the completion review said `FAIL` and no later review passed (one-shot runs) |
| 130 / 143 | a one-shot run stopped by SIGINT / SIGTERM (`128 + signal`; SIGHUP is 129) |

Exit 3 covers three breakers: a sovereign run's same call *faulting* identically 6 times in a row, any one tool failing 8 times in a row by repeating a command or an error, and the provider breaker opening after 8 consecutive transient model-call failures. Only a fault, a tool that could not be run at all, reaches the first one; a tool that ran and reported a non-zero exit or a missing file is diagnostic signal and never trips it, and 3 identical repeats are the nudge to change approach rather than the trip. A failure with a new command and a new error is an attempt, not a repeat, so a compile-and-fix or proof loop is not cut off. The first trip in a turn only warns the model and asks it to save its notes; the next one ends the run. Exit 0 also covers a signal that stops a `--continuous` run, not only `.wizard/loop-control`.

A model that returns nothing at all, four times in a row, is a hard error (exit 1), not a finished run.

## Signals

SIGINT, SIGTERM and SIGHUP stop a headless run within a few seconds, whatever it is doing: waiting on the provider, sleeping between retries, running a command, a subagent or a gate. The command in flight is killed with everything it started, its call is saved with a result saying it was interrupted, and the session can be resumed. Background tasks the run started are killed too. A service started with `nohup <cmd> > log 2>&1 &` is left running. A second signal exits at once.

In the structured formats a stopped run, whether by a signal or by `.wizard/loop-control`, is not a success: its `result` has `subtype` `error_during_execution`, `is_error` true and `terminal_reason` `aborted_streaming`.

A one-shot run exits `128 + signal`. A `--continuous` run stops the same way and exits 0, with `mission.toml` stamped, so a service manager stopping a mission does not read it as a failure.

So a CI invocation can distinguish "the agent finished" from "the agent gave up":

```sh
wizard --mode sovereign -p "make the tests pass" --output-format json > result.json
case $? in
  0) echo ok ;;
  2) echo "ran out of steps" ;;
  *) echo "failed" ;;
esac
```

A real TUI session and the gateway are unaffected by `--output-format`; they exit 0 on a clean quit. Note that `wizard -p "task"` with no terminal on stdin/stdout falls through to the headless runner, which does honor `--output-format` and these exit codes; that is what makes the format usable from a pipe or a CI job without `--mode sovereign`.

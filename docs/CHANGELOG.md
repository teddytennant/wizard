# Changelog

Notable changes, newest first. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

Versions are `YEAR.MONTH.DAY`, the UTC date the release shipped: `2026.11.15` went out on November 15, 2026. The month and day are not zero-padded, because Cargo refuses `2026.01.01`. Releases `2026.11.1` through `2026.11.5` numbered the month's releases instead of its days. The number says when a release shipped and not what it broke, so breaking changes are called out here. Releases through 3.12.0 followed [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Releases before 2.0.0 (v1.6.0 through v1.8.0) predate this file; their notes are on their [GitHub release pages](https://github.com/teddytennant/wizard/releases).

A release can carry a `<!-- headline: ... -->` line under its heading. The Wizard TUI shows it once under the hat, on the first launch after the update; a release without one says nothing there.

## [Unreleased]

### Added

- Windows x64 releases include `wizard.exe` and `wizard-tui.exe`. Install and update without WSL or a Rust toolchain. The agent's commands run in PowerShell, or in the shell `[shell] program` names ([docs/getting-started.md](getting-started.md#windows)).

### Fixed

- `/ui <look>` in one window no longer changes what other windows do when they quit. They opened the look it saved, and several switching at once could end up with each other's conversations. `already on the … look` is about the window you type it in.
- An apostrophe in a shell comment or here-document no longer hides the commands after it from `Bash` deny and ask rules, or from the check that decides what runs unasked. With such a rule set, a command that cannot be read to the end is refused, or asked about.
- A hook's `allow` no longer answers for an `Edit` ask rule when the file is written by a redirection.
- `test -v` is no longer taken for a read-only command: bash runs what is in the subscript it is given.
- Quitting Wizard with a background command or subagent running writes in the session that it ended, though another Wizard has the session open. The model there was told it still ran.
- Resuming a session with a reply that was cut off shows it as stopped, as Esc does, where the text just ended mid-sentence.
- The command a look prints on quitting to resume the session names it, `wizard --resume <id>`. Without the id it opened the project's latest session, which could be the one in another window.
- Deny and ask rules see the command after `sudo --user NAME`, `sudo -nu NAME`, `env -S`, `time -f FORMAT` and an array such as `a=(x y z)`.
- `lab tui`: a `!` command after Esc no longer leaves a history that providers refuse, and `lab say` holds a run made by `lab fork -n` or `lab try` to the check it was given.
- `wizard lab apply --undo` works after a `git gc`, which could throw away the objects it needed and leave the repository in between.
- `wizard lab` gives a run a `/tmp` path that the task names in quotes, or with a comma or full stop after it.

## [2026.12.26] - 2026-12-26

### Added

- `wizard lab`: agent runs that can be replayed, forked from any step onto a copy of the files as they were then, and bisected, and a bench that compares harnesses task by task with intervals. A harness is one JSON file, the agent can use the same commands on itself, and `lab search` tunes a harness for a model on some tasks and keeps the change only if tasks it hasn't seen agree. It is Python with nothing to install, and comes inside the binary ([docs/lab.md](lab.md)).
- `wizard sample` lets another program use any provider Wizard is set up with, one JSON line per request ([docs/sample.md](sample.md)).
- `wizard -p --harness FILE` runs a harness from the lab in the binary itself. `wizard core` is its logic on stdin and stdout, which `wizard lab verify` holds to the Python byte for byte. A model writes that Rust from the Python, and it is kept only if it is exactly right and faster than the last ([lab/codegen](../lab/codegen/README.md)); the first one took 7 microseconds an event where the one written by hand took 2,400.
- `bench/hard`: 15 tasks in Go, C, Rust, Python and shell with hidden checks, and `bench/tasks`: the 76 small Python repairs from the harness comparison, now as folders ([bench/README.md](../bench/README.md)).
- Wizard says when Claude's safeguards flag a request. On a Claude subscription, where Claude Code can answer with another model, a notice names both models and the reason, and the Wizard TUI's footer shows the model that took over (`claude-opus-4-8 (fallback from Fable 5.2)`) until the chosen one is back. With an Anthropic API key, where nothing takes over, the notice gives the reason, and the request is no longer sent three more times ([docs/getting-started.md](getting-started.md#using-a-claude-subscription)).
- The ChatGPT subscription is in `/provider add` as "ChatGPT subscription": picking it opens the browser sign-in, then adds the provider and switches to it. `/login chatgpt [force]` does the same, and a sign-in already on disk shows up as found ([docs/getting-started.md](getting-started.md)).
- Wizard keeps Claude Code current. With a `claude-code` provider configured it runs `claude update` in the background every 6 hours (`[update] claude_code_interval_hours`), at startup and through a long session, and refreshes the claude-code model list when the version changes, so a new Claude model reaches `/model` without updating `claude` by hand. `[update] claude_code = false` or `DISABLE_AUTOUPDATER=1` turns it off ([docs/getting-started.md](getting-started.md#updating)).

### Changed

- `wizard -p` on a subscription reports what its tokens cost at list price in `total_cost_usd`, as Claude Code does, where it said 0.
- A run that ends any way but finishing says how in words: `[stopped at the step limit (--max-turns)]`.
- `[[providers]] kind = "claude-code"` works, and a `claude-code` or `cursor` entry needs no `base_url`. Another kind without one gets an error that says so.

### Removed

- `WIZARD_DESCRIPTIVE_PROMPT`, `WIZARD_MINIMAL_TOOLS` and `WIZARD_RESOURCE_METER`. A harness file does what they did.
- `bench/better.py` and the scripts around it. `wizard lab bench` replaces them, and every recorded attempt stays.

### Fixed

- `/resume <id>` in the Wizard TUI opens that session, where it opened the picker.
- The pi look says once that a command is running in the background, not twice.
- Writing a checkpoint no longer makes a deleted project folder again.
- Run from a deleted folder, Wizard says the folder is gone and to `cd` elsewhere, where it said `No such file or directory`.
- With the key variable unset or empty, a refused request says `$NAME` is not set, where it said to check the key in it.
- A deny rule on a command now applies when `flock`, `chrt` or `trap` runs it.
- An allow rule such as `Bash(echo:*)` no longer lets the command redirect output anywhere: the file has to be one an edit could write unasked, and `.git` needs an `Edit` rule. `Edit`, `Write` and `Read` deny and ask rules apply to redirections too.
- `/cost`, `/status` and `/clear` no longer drop the background command from the footer, or the warning quitting gives about it.
- `/provider add <name> <key>` puts the new key to use in the open conversation. It was saved, and the conversation went on with the refused one.
- Opening a session that another Wizard still has open says its background commands are running there. The model was told they had ended.
- A reply that was being written when the terminal closed, when `/ui` switched looks or when the client went away is kept up to there, as one stopped with Esc is.
- Switching the model or provider leaves background commands and subagents running. It ended them without a word.
- `/ui <look>` asks once more before it switches over a reply in progress or a running background command or subagent, which switching ends.
- After a resume, a `/ui` switch included, a background command or subagent that never reported back reads as ended when Wizard quit, not as running, and the model is told so with its next prompt.
- The claude, codex, grok, opencode and pi looks warn and take a second press before quitting over a running background command or subagent.
- The first save of `config.toml` writes only what differs from the defaults. It wrote nearly every one, a local `model` beside another provider among them.
- Saving a `config.toml` with CRLF line endings keeps them.
- `/model` works with `providers` written inline, `providers = [{ … }]`, where it said there was no provider of that name.
- A deny or ask rule such as `Bash(rm:*)` sees through `$'rm' x` and `$"rm" x`, and `$'…'` with an escaped quote in it no longer hides the commands after it.
- Setup's custom endpoint adds `/v1` to an address that answers 404 without it, and says so. Its messages no longer speak of a key when none was typed.
- While a `PreToolUse` hook takes more than a second, the screen says a hook is running and for which tool, where it showed only the spinner.
- `/provider <name>` switches to a configured provider, as `/provider use <name>` does, where it said `unknown /provider subcommand`.
- In setup, declining the Claude Code installer returns to the list of providers, where it quit Wizard, and Esc while setting up your own endpoint goes back one screen with what you typed, where it dropped the URL and key.
- With `--fallback-model`, a model that fails during the run is reported by the notice that switches, with the reason. It was printed as `error:` first.
- The codex look draws the lines of a failed subagent's report as lines. They ran together, `reported was:Let me do that`.
- `--help` calls `--output-format text` what it is, the answer written once when the run ends. It also called it streaming output.
- A `-p` run stopped before the first token reports the time it waited in `duration_api_ms`, where it said 0, and a `total_cost_usd` of 0 no longer prints as `-0.0`.
- Esc during a `PreToolUse` hook ends the hook and what it started, as its timeout now does, and the call is reported as not run. It said the call may have run partly or fully.
- Esc keeps what a command had printed when something it started with `setsid` still holds its output open. The screen and the model got none of it.
- A `model` in `~/.wizard/settings.json` is no longer copied into `config.toml` when a command saves it. It stayed there after the settings line was gone.
- `/ui`, sign-ins, setup, `/provider` and the other commands that save `config.toml` change their own keys in it. They rewrote the file whole, which deleted its comments and unknown keys and wrote every default out.
- Closing the terminal, or anything else that ends `wizard acp`, ends its background commands, background subagents and the turn still running. They could go on with nobody left to read them. After a `kill -9` of `wizard acp` each command's process group ends about a second later, where it ran on; what left the group with `setsid` goes on.
- A command that moves to the background says so on its row in every look, `in background as task 1`, with no time beside it. It read as finished, with the note at the end of the output where a long one hid it.
- In the grok and codex looks, after `wizard acp` dies a message stays in the composer and the screen says how to go on. The grok look showed `Waiting for response…` for ever, and nothing at all on its welcome screen; the codex look showed the message as sent.
- When a model does not start and `--fallback-model` names another, the notice says why once, in words, where it printed the response body as JSON, or the URL and the error three times over.
- A `claude` child left idle ends after 15 minutes, and one whose turn was stopped at a tool after two hours. The limit was only looked at on the next call, so an idle window kept its child for days.
- A tool the model calls by one of Claude's names (`Write`, `Edit`, `Bash` and the rest) is drawn as Wizard's own tool in every look, so approving a `Write` shows what it writes.
- Esc in the looks no longer kills a background task or a background subagent's command that the same turn started. Wizard stops the turn's own commands itself, with everything they started, where the looks guessed from the process tree.
- With `WIZARD_HOME` set, `/permissions`, `/hooks`, `/doctor`, setup errors and the other messages that name a config file name it where it is, not under `~/.wizard`.
- With `WIZARD_HOME` set, the looks read sessions, custom commands, skills, subagents and settings from there. The claude, codex and opencode looks read them from `~/.wizard`.
- When `wizard acp` dies, the opencode and claude looks say how to go on, `wizard --resume <id>`, as the others do. The claude look said to run `wizard setup` whatever had gone wrong.
- `wizard schedule add` refuses an empty prompt, and `--append-system-prompt-file` with a missing file says so once.
- A command line that cannot be run as written exits 2, as an unknown flag does, where it exited 1: `-p` with no prompt, `wizard login` and a subcommand one slip away from a real one, a bad `--since`, cron expression, MCP header or `mcp add-json` argument.
- The claude look counts the commands that failed in its folded summary, `Ran 2 shell commands (1 failed)`, where a command that exited 1 read like any other.
- Setup wraps a hint that does not fit the screen, where 80 columns cut it off before the file or command it named.
- `--input-format stream-json` without the matching output format exits 2, as other bad flags do, where it exited 1.
- `wizard -c -p` says on stderr when there is no conversation here to continue and it starts a new one.
- `/cost`, `/settings`, `wizard setup` and `wizard usage` name files where `WIZARD_HOME` puts them, where they said `~/.wizard/...`.
- `wizard resume <id or name>` reopens that session, where it said `unexpected argument`.
- A reply you interrupt on Claude is counted in `/cost` and `wizard usage` with an estimate of what it had written, where it counted 0 output tokens.
- A `claude` killed in the middle of a tool call is replaced at once, where Wizard showed an error and waited about 5 s to retry.
- In the default TUI, a message ending in an `@word` that matches no file is sent with one Enter. It took two.
- In the `text` field of a `-p` JSON result, what the model said before each tool call no longer runs into what it said next (`step 1.Let me do step 2.`).
- `wizard setup` offers the ChatGPT subscription, as the first run does.
- The completion review no longer fails finished work because the request said to read or search something first. Its record of the run left those calls out without saying so; it now names them.
- `--fallback-model` no longer exits 0 with no answer when every model is down. The last one gets all its retries, and the run fails as it would without the flag. With `--input-format stream-json` and no fallback, a turn was stopped after two failed calls; it now gets all its retries too.
- `/cost` after a resume says its counts are since you resumed, where 0 tokens and $0 read as the whole session.
- Esc on an API key screen in setup goes back to the list of providers, not to the first question.
- After Esc on a `!` command the footer stops saying `stopping…` when the command has stopped, and the turn is said to be stopped. The word stayed for 2.5 seconds.
- "Always allow" for `git -C dir commit` offers that and no more, where it offered `git:*`, push included. A command whose subcommand cannot be told is offered as it is.
- A wait for a background task that you stop with Esc reads as stopped, live and after a resume, where it said `used task output`.
- In the default TUI, a call to a tool the turn did not offer says `not offered`, where it said `denied` though nobody had denied it.
- The context gauge holds steadier after `/compact` or a resume, where it has to estimate. It counts the tool definitions, and scales by how far the estimate was off the provider's last count for the conversation, which on a Claude subscription is about half. A session written by an older Wizard has no count to read back, so resuming one still shows the plain estimate until the next reply.
- Esc before the session has opened names the message it did not send, where it spoke of a `queued message` and sent the one that was queued.
- Answers to commands typed one right after another are each on their own, where `already on ...` ran into the list of providers.
- A `claude` that exits as it starts now says why in its own words with a long conversation too, where Wizard said `writing to claude: Broken pipe`.
- The Wizard TUI shows a local model being downloaded or pulled, with its size and how far it has got, where the screen showed nothing, at the start and when you switch to one. Esc or Ctrl+C stops it and keeps what was downloaded and, on a switch, the model you had.
- In the default TUI, Enter on an empty line stops a streaming reply and sends what you queued, also when you first pressed it while the model was still thinking, where it did nothing. Pressed again, it stops the thinking too. Messages the stopped turn never read now go together, in order.
- On macOS, a file `/rewind` put back kept its old modification time, so `make` and `cargo` could take what they had built for up to date, and a forked session was as old as the one it came from, so `-c` opened another.
- QuickJS, which runs `plugin.js` plugins and workflow scripts, is updated for its use-after-free fixes (RUSTSEC-2026-0709). A script that ran out of its time inside a promise callback is now stopped with the reason.
- Editing a file on a full disk no longer cuts it short: `edit_file`, `write_file` and `apply_patch` leave it as it was and say why. When there was no room for a second copy, they used to write over the only one.
- A running command shows its last three lines under it in the default TUI.
- When a provider refuses you, the advice fits its kind. A Claude, ChatGPT, xAI or Cursor subscription was told to replace a key it doesn't have. `/provider add <name> <key>` now also gives a configured provider a new key, your own endpoint included, where it said `no provider called`.
- A call that a rule, a hook, plan mode or you turned down no longer reads as one that ran, live or after a resume. The codex look said `Ran rm -f zz` under its own `You canceled` line, the pi look said `(failed) Took`, and the grok look counted a refused read as a file read. A denial from a `PermissionRequest` hook or a permission prompt tool now says who denied it.
- The codex look shows a command's output while it runs, where it said wizard does not stream it, and its approval lines say you approved wizard, not codex.
- A command that moves to the background says so in plain words in every look. The codex, pi and opencode looks printed the instructions meant for the model, `task_output(1, wait=true)` and all.
- A failed subagent or other tool shows why in the default TUI, where the line was cut off before the reason.
- Ctrl+C while changing a queued message in the default TUI gives the queue back in the order it was typed. The one being changed came first.
- In `stream-json`, a command's stderr is in `tool_use_result.stderr`, which was always empty, and no longer inside `stdout`.
- The default TUI prints `ctrl+c twice to quit` once after wizard has stopped. Each Enter added it again.
- `Agent(name)`, `Task(name)` and `Task` rules match subagents. They matched nothing, so a `deny` was no protection.
- Stopping a command with Esc keeps what it had printed, on screen and in what the model is told. The lines vanished and the model heard only that it was interrupted.
- The completion review of a `-p` run gives up on a provider that is failing as soon as the run itself would, and says each retry as it goes. It was silent for minutes and then printed the raw reply.
- A subagent you stop reads as stopped, not as failed, in every look, live and after a resume. `wizard acp` marks a stopped call with `_meta.wizard.interrupted`.
- Sending a queued message while a command runs no longer tells the model you pressed ctrl+b.
- A denied command read as one that ran: `Ran 1 shell command` in the claude look, a plain `Run` in the grok look. Both say it was denied.
- A reason typed with a denial (Tab) reached the model but was never in the transcript. It is under the denied call now, live and after a resume.
- `duration_api_ms` in a `-p` result counts only the time spent waiting for model replies. It added up the time since each step began, so tools, gates and reviews were counted and it could be longer than the run. A reply you interrupt counts too, where it read 0.
- `deny` and `ask` rules in a Claude Code settings file do nothing until permissions are on, and nothing said so. Wizard now names the file and how to turn them on, once, and in `wizard doctor` and `/permissions`.
- With rules set and no permission mode named, calls no rule matches run without asking, but the footer said `ask` (`manual mode on` in the claude look) and `/permissions` disagreed. The looks, `/permissions`, hooks and the `-p` init event now say `bypassPermissions`, and Shift+Tab from there asks first. The init event, hooks and `/permissions` say it with no rules set too.
- `deny` and `ask` rules such as `Bash(rm:*)` now match `/bin/rm`, `bash -c 'rm x'`, `eval rm x`, `find -exec rm`, `bash <<< 'rm x'` and `rm` inside a function.
- The count of hidden output lines under a command says when more was cut than it counts.
- A `--session-id` that cannot name a session, such as `a/b`, exits 2 like other usage errors.
- A resumed session and the `/resume` list show a `!` command as you typed it, with its output under it, not in `<bash-input>` tags.
- A resumed session says `denied`, `stopped` and `not run` as the live one did, not the text written for the model.
- An interrupted reply from Claude, through the subscription or the API, is written to `usage.jsonl` with the prompt it was billed for.
- A Claude Code process that died between two messages is replaced at once, with no `Broken pipe` error and no 5 second wait.
- On first run, Esc or Ctrl-C while an xAI or ChatGPT sign-in is waiting goes back to the choice of provider, and so does Ctrl-C at Claude Code's own sign-in (not on Windows) or a Claude sign-in that ends signed out. Nothing is saved until the sign-in works. Ctrl-C left a config that opened signed out from then on. In the TUI the hint for a signed-out provider names `/login`.
- "Don't ask again" for `rm q`, `sudo rm zz` or `bash -c ls` offers that exact command, where it saved `rm:*`, `sudo:*` or `bash:*`. The option says where the rule is saved, or that it lasts the session.
- A review that answered `PASS/FAIL: FAIL` was read as a pass.
- The completion review knows which gates the run had to pass. It failed runs for work only a gate had asked for, and for a reply it is never shown.
- A run that exits 5 or 6, with a gate or the review still failing, says so in its `json` and `stream-json` result (`is_error`, `errors`), which read `success`.
- A one-shot run no longer pauses a minute before reworking what a gate or a review sent back, and `[nothing changed]` is not said when a file that was already modified or untracked was edited again.
- `-c`, `--resume` with no id, `wizard resume` and the `/resume` list go by when a session was last written to, not by its id. After resuming an older session, or with `--session-id`, `-c` opened another conversation and added to it.
- `--gate`, `gates` in config.toml and a trusted project's `.wizard/gates.toml` hold every headless run. A plain `wizard -p` dropped them without a word and exited 0; a failing gate now gets its rework turns and exits 5, as in sovereign mode.
- On a Claude subscription, two messages sent one after the other ran together: `fix a.rs` and `go on` read `fix a.rsgo on`.
- Ctrl-C or Esc stops a compaction at once, in the Wizard TUI, `-p` and editors, and `/compact` can be stopped the same way. The summary call ran to the end first. The conversation is left as it was.
- Stopping a workflow ends its agents properly. Their panes stayed at "running" and their worktrees were left behind; unchanged worktrees are now removed, and the report says where changed ones are.
- A background subagent ended by a provider error reports how many steps it ran and what it last said, where it reported 0 steps and nothing.
- With `/ultra` and a routing model, candidates read the request once, not twice.
- A `/fork` on a model without native tool calling is shown its own tool list, not the parent's as well.
- A continuous run says `nothing changed` before a pause only when nothing did.
- `Bash` keeps a line that reads `stderr:` when the command printed it.
- `/provider add` says `no key needed` beside a provider that needs nothing typed, where it said `nothing`.
- A command that a killed run never finished is marked as failed when the session is resumed, where it had the mark of one that worked.
- `wizard -p` that cannot write its answer (a full disk) says so and exits 2, in every output format, where it exited 0. A closed pipe is still quiet.
- An invalid `--json-schema` is refused before anything is sent to the model, where it was reported after the run.
- Tokens are priced by the model that used them. The completion review and subagents on another model were priced as the main one, so a short subscription run that edited a file reported about twice its cost, and `wizard usage` left the review out.
- Replies no longer run together. When a turn goes on past a reply (a background command still running, a `Stop` hook), `-p` prints only the last one, and the Wizard TUI, editors, the chat gateway and json `text` set them apart.
- On a Claude subscription, what you type after an interrupt or while a tool runs reaches the model as your message. It arrived inside the tool's result, where the model took it for output and ignored it, or ran the interrupted command again. The Cursor provider had the same fault.
- The completion review is told how background commands ended. It never was, so it sent back work whose check had passed, and runs went on for several more minutes to prove it again.
- On a Claude subscription, a command that ran longer than five minutes could lose its result: Claude Code stopped waiting, and the model went on as if the command had failed while Wizard was still running it. Wizard turns that limit off, and starts the child again if it ever answers a call by itself.
- A retry that waits longer than the server asked says it is backing off.
- A provider with no key is said as `xai needs a key`, where it was `xai is needs key`.
- Setup no longer takes an empty key when its variable is not set, and a refused key for your own endpoint is said before the model is asked for.
- When a `-p` run dies with half a reply, the reply comes first and the error last.
- `-p` and `--max-budget-usd` price a Haiku 5.5 request with a prompt over 100k tokens at its higher rate. `/cost` and `wizard usage` still use the lower one.
- `--max-budget-usd` stops a run on a subscription. It counted nothing there.
- `/cost` estimates from the list price when a provider has no rates set, as `-p` does.
- A mistyped `active_provider` is said on stderr by `-p` and as a warning in the Wizard TUI and in editors, before anything is sent, with the providers there are. It only went to the log.
- A budget on a model with no known price says what rate it counts, and `total_cost_usd` reports that number instead of `null`.
- `total_cost_usd`, `--max-budget-usd` and the token totals include the calls that compact a long conversation.
- The Wizard TUI adds no `Spellcast for 0.0s` line under an instant answer or a call that was refused at once.
- Claude cache writes kept for an hour are priced at 2x input instead of 1.25x.
- Cost estimates use the current Claude list prices. Fable, Mythos, Opus and Sonnet 5.x point releases were priced as the older model, and Sonnet 5 at $3/$15 instead of $2/$10.
- A failed model call says it once, in words: a refused key shows the server's message instead of the response body, a dead server says `cannot reach <url>: Connection refused`, and the retry line in the Wizard TUI says what it is retrying.
- `wizard -p --output-format json` and `stream-json` write a `result` with `is_error` when the run dies on the model or before it starts (a refused key, a dead server, a bad config), where they wrote nothing.
- A run stopped by Ctrl-C, `timeout` or another signal no longer reports `success` in its `result`.
- A refused API key shows what the server said and then what to do. Under `-p` that is something a shell can do, not a `/provider` command.
- In a short terminal the selected setup row is no longer hidden behind `… 2 more`.
- Esc on the first setup screen gives the terminal back. A refused key is asked for again on its own screen (a refused key for your own endpoint used to leave the cursor on xAI), and a key that could not be checked is said before it is saved.
- The Wizard TUI shows a command's output without the labels written for the model, counts search matches, and keeps the end of a long project path in its header.
- `wizard login` says `wizard auth login` instead of sending the words to the model, and a bad `--cwd` names the directory.
- Sending a message while a command runs keeps that command's row in the Wizard TUI. It vanished, and the status said it was waiting for the model.
- `--effort` with a level there is not, and `--system-prompt-file`, `--append-system-prompt-file`, `--mcp-config` or `--add-dir` naming something that cannot be found, exit 2 and say which. `--tools` says on stderr which names are no built-in tool. All were taken without a word.
- `--max-budget-usd` with `nan`, `inf`, `0` or less is refused; the run could never reach it. So is `--max-turns 0`, which meant no limit.
- Calls Anthropic serves in fast mode (`/fast`) are priced at their rates, twice the model's, so `/cost`, `wizard usage` and `--max-budget-usd` no longer come out at half. They are listed under the model's name with `-fast`.
- `wizard fix the failing test` without a terminal runs it as `-p` does, as the help said. It refused.
- `wizard doctor` shows what is wrong with a `config.toml` once, not twice.
- A `-p` result's `thinkingTokens` and `thinking_tokens` are the reasoning tokens the backend reported. They were always 0.
- A queued message in the Wizard TUI names one key for sending it now, not two: `↵` in the footer, or `ctrl+x ctrl+s` under the message when a draft is in the composer or the footer has no room.
- Sending a message now, as Enter on an empty composer does in the Wizard TUI, moves the running command to the background and starts nothing else from that step, so the message goes with its results. It waited for the command, and for every command after it in the same step. The Wizard TUI shows the message in the conversation once the agent has read it, and above the composer until then.
- `wizard -p` reads a pipe until it closes. A producer that took over 3 seconds, or one byte that was not UTF-8, lost the whole input without a word. With a prompt of its own as well, a pipe that stays silent is left after 3 seconds and said; with no other prompt it is waited for. More than 10 MB is refused.
- When `wizard acp` dies under the Wizard TUI, it says how to go on and Ctrl-C quits. The next message waited for the model forever.
- The Wizard TUI says when a background command ends and how, and its footer stops counting it.
- `wizard --print` at a terminal no longer leaves the spinner line above the answer.
- A server address typed without `http://` or `https://` gets one, and an address that cannot be used is not retried.
- A reply that breaks off half way is no longer answered with "Nothing answered".
- `wizard doctor` says why a provider failed once, in plain words.
- The retry line gives the reason a call failed, where it could say only "starting chat completion".
- `wizard -p ""` is refused with exit 2, unless stdin brings the task.
- A sovereign `-p` run says how it ended once.
- The setup menu shows the selected row in a terminal too short for its border.
- The completion review takes a background command's ending only from `task_output`, so a printed line cannot fake one.
- `-p --output-format json` keeps stdout to the result when Wizard finds or installs `claude` or `cursor-agent`.
- Keys in `config.toml` that nothing reads are named by `wizard doctor` and once at start, with the nearest key.
- A reply you interrupt is kept, marked as interrupted, so the model knows what it said and `--resume` shows it. It stayed on screen and was lost to the model and the session file.
- `/provider add chatgpt`, `/login chatgpt` and `/login xai` sign in from the Wizard TUI. The URL is shown, the session stays usable while the browser is open, and Esc stops the wait. They said to run the command in the terminal. An editor is told to run `wizard --login`.
- A command typed in full runs as typed. `/login` and Enter ran `/reload-plugins`, `/last` ran `/release-notes` and `/settings` ran `/privacy-settings`. A name the list only guessed at is now completed, not run, in the Wizard TUI and the claude, grok, opencode and pi looks.
- `/settings`, `/setup`, `/dashboard` and `/resume-claude` name what to use instead in the Wizard TUI and the looks. They said they were part of the terminal UI, in the terminal UI.
- In the Wizard TUI, Enter on an empty line while the model is writing stops the reply and sends the queued message. It said it was moving a command to the background when there was none.
- The Wizard TUI's `/` menu keeps the selected row on screen in a very short terminal.
- Quitting the Wizard TUI over a running background command says it will be killed and asks once more.
- A queued message no longer leaves `Queued.` and `Read:` lines around it in the Wizard TUI.
- The Wizard TUI leaves the time off a turn that rounds to 0.0s.
- `-p --input-format stream-json` names a line that is not JSON on stderr, and exits 1 when that left nothing to run. It skipped the line without a word.
- A retry line with a long reason is cut between clauses, not in the middle of one.
- The `result` of `-p --output-format json` and `stream-json` gives the HTTP status in `api_error_status` when the provider answered with one. It was always `null`.
- A `WIZARD_HOME` that is a file or cannot be read is said as that, where it said there was no config yet.
- Setup and the model pickers offer Fable 5.2, Opus 5.6, Sonnet 5.6 and Haiku 5.5, and OpenRouter defaults to Sonnet 5.6. Configs that name older models keep them.
- The Wizard TUI and the other looks run on the flags `wizard` was started with. `--disallowedTools` and `--allowedTools` were dropped, so a denied command ran, and so were `--model`, `--effort`, `--max-turns` and the rest, and `effortLevel` from Claude settings on a fresh start. A flag only a headless run can use (`--gate`, `--max-hours`, `--max-budget-usd`, ...) is named. A pick of a model or effort saves that pick and nothing a flag set.
- A settings file that does not parse no longer drops its rules without a word. It is named with line and column by `-p`, in the Wizard TUI and editors, and by `wizard doctor`, and so is a rule or list in a valid file that cannot be understood. When the file is yours or an administrator's, a headless run does not start. A project's file is warned about. A bad `--settings` or `--disallowedTools` value exits 2.
- A reason typed when denying a tool (Tab in the Wizard TUI) reaches the model, which goes on with it. It was thrown away and the turn stopped.
- In the Wizard TUI and the looks, a `--disallowedTools`, `--allowedTools`, `--tools` or other flag over 4096 characters was dropped without a word, so a command it refused ran. Flags are handed to the look whole, through a private file when they are long.
- `sleep 60 | wizard -p "task"` went on without stdin, as it said, and then could hang until the pipe closed.
- `wizard -p --input-format stream-json` panicked on a line that is not JSON when stderr was full or closed, and lost the messages after it. It goes on. Other notes a run makes on a stderr nobody can read, and the last error of a killed terminal, no longer panic either.
- A deny or ask rule such as `Bash(rm:*)` missed `>/dev/null rm x`, `\rm x`, `"rm" x`, a `case` branch, and `rm` run by `setsid`, `stdbuf`, `xargs` or `sudo`. Allow rules match what they did before.
- A command stopped with Esc is reported to the model as interrupted by the user, where it did not say who stopped it.
- Setup says to change things later with `wizard setup`. It said `/setup`, which in the Wizard TUI only names other commands.
- `/usage` and the ChatGPT sign-in errors name `/login`, which works in place, where they sent you to a shell.
- Calls left unstarted because you sent a message, pressed Esc or the turn ended are shown as not run. They never appeared on screen.
- A bad `--json-schema`, `--cwd`, `--agent`, `--worktree` name or `--login`, a `--provider` or `--resume` that names nothing, and a `--session-id` in use exit 2 like other bad flag values. They exited 1.
- A subscription provider, which has no address, no longer leaves a bare `@` in the `-p --verbose` banner, `/status` or `/provider`.
- The codex look's startup tip calls the look `/ui wizard` goes back to the usual one, not "the house one", and `/ui` in the full looks no longer offers jcode, which is gone.
- A note typed beside a yes to a tool in the claude look reaches the model, as a message to the running turn. It was dropped.

## [2026.12.12] - 2026-12-12

<!-- headline: /provider is one list now, with every provider and its state -->

## [2026.12.7] - 2026-12-07

### Added

- Under the hat, the Wizard TUI shows one dim line: what is new on the first launch after an update, otherwise the last session in this directory and how long ago it was (`/resume` opens it). A new directory still gets just the hat, and `[ui] splash = false` turns off both.
- `/provider` is one list in Wizard's own screen and in every look (opencode's Connect provider row opens it too): every provider with its state (ready, needs key, signed out, not installed, not running), Enter to switch, Del twice to remove it and its stored key. Its last row lists what can be added, with exported keys, a running Ollama and an installed `claude` or `cursor-agent` first; a row asks only for what it needs (a key typed hidden, a URL for a server), Wizard checks it with one request before storing anything, and the list comes back on the new provider ([docs/getting-started.md](getting-started.md#providers)).
- `/provider add <name|url> [key]` does the same from a script and in every look. A key typed this way is left out of a look's history.
- The first run offers a key that is already exported as its first row.
- In the Wizard TUI, a pi extension's `sendUserMessage` shows as a message and starts a turn, as in the terminal, through a `_wizard/message` notification ([docs/acp.md](acp.md#questions-and--commands)).
- Ctrl-F in the grok frame scrolls to the match and marks it, as in the codex frame.

### Changed

- Over ACP, a provider that refuses the key ends the turn as `Authentication required` with the provider's message and what to do next, not `Internal error`. The Wizard TUI no longer prints the turn's error twice.
- A retried answer replaces the partial one in the Wizard TUI instead of being written after it, and a turn that gives up no longer prints a stale "retrying" line after the give-up.
- A plain `wizard -p` leaves stderr empty unless something went wrong. The banner, tool lines and `[turn done]` and `[run finished]` lines come with `--verbose`, and in sovereign, `--continuous`, `--loop` and `--max-hours` runs, which nobody is watching. A run that ends any way but finishing still prints its `[run finished]` line.
- `total_cost_usd` and `modelUsage.costUSD` are `null` for a model with no known price, where they carried the fallback guess. `--max-budget-usd` still counts that guess.
- `wizard -p` gives up on a dead server after about 30 seconds of backoff, where it took four minutes. A `429` with a `Retry-After` is still waited out.
- The look called rune is now the Wizard TUI: the skin is `wizard` and the program is `wizard-tui`. `skin = "rune"`, `/ui rune`, `WIZARD_SKIN=rune`, `RUNEW_*` settings and an installed `wizard-ui-rune` keep working, and its saved state moves to `~/.local/state/wizard-tui`.
- `wizard` opens the Wizard TUI (`wizard-tui`), Wizard's own look. The house look is gone: `[ui] skin = "wizard"` and `WIZARD_SKIN=wizard` mean the Wizard TUI. `wizard --prompt "task"` opens it with that first message, and `--resume`, `-c`, `--plan` and `--mode` reach it. When `wizard-tui` is missing, `wizard` says how to install it and draws the codex look. A minimal install and the nix package include it.
- `!cmd` in the Wizard TUI runs through Wizard, under the same permission rules and hooks as the model's commands, and the command and its output stay in the conversation. In the Wizard TUI Ctrl-Y puts back what Ctrl-W, Ctrl-K or Ctrl-U cut (with nothing cut it still copies the last reply), Ctrl-C keeps the draft it clears for `↑`, Ctrl-F searches the session, and a command keeps its row with the first lines of its output.
- The Wizard TUI asks Wizard's `interview` questions and pi extensions' dialogs, and draws Claude Code's `statusLine`. Over ACP a client gets the questions as a permission request on an `interview` call when it asks for them (`"_meta": {"wizard": {"questions": true}}` in `initialize`), with the answers back in `_meta.answers`; other clients have them declined as before.
- The codex and grok looks `wizard` draws itself show the `?` keys, Ctrl-R, Ctrl-F, Ctrl-B and the workflow panel. They opened and drew nothing. Ctrl-F in codex scrolls to the match and marks it.
- A destructive command asks before it runs: `rm -r` or `rm -f`, `git reset --hard`, `git clean -f`, `git push --force`, `find -delete`, `dd`, `shred`, `wipefs`, `mkfs`. Before, a bare `wizard` ran `rm -rf` without a word. Only a person at the screen is asked. Sovereign and headless runs, subagents, fleet runs and the gateway run the command as before, and so does a session with `--dangerously-skip-permissions`, `bypassPermissions` or an allow rule for it ([docs/permissions.md](permissions.md#destructive-commands)).
- Every look shows Wizard's permission prompts once you turn them on (`--permission-mode default`, `[permissions]`, Shift+Tab). The codex, opencode, pi, grok and jcode looks answered yes for you without showing them, a finished plan included. The pi, grok and jcode looks draw one line, `? run rm -rf build  y yes · n no`. Wizard still runs every tool call without asking by default ([docs/permissions.md](permissions.md)).
- The transcript shows what the agent did. Each command stays on screen with the first lines of its output, and each edit with a line diff of the whole lines it changed. Reads and searches still fold into one line, and so do a turn's older commands once it has more than five. Before, the default view said `ran 1 command` and `edited main.rs` and showed neither.
- Saying no at a permission prompt without typing anything ends the turn. Before, the model was called again at once. Type what to do instead and it reads that and carries on.
- "Don't ask again" for a destructive command allows that command, for the session, and not every `rm`.
- Shift+Tab has an ask stop before plan mode: edits and commands ask first, as with `--permission-mode default`. The status line says `ASK`.
- Code blocks are colored from the theme. They were all gray.
- `wizard plugin` holds Pi packages (`plugin pi`) and the report on what this binary was built with (`plugin builtins`). `wizard plugins` and `wizard builtins` still work, and are no longer listed.
- `wizard schedule` holds the daemon (`schedule daemon`), its background service (`schedule service`) and webhook triggers (`schedule trigger`). `wizard scheduler` and `wizard trigger` still work, and are no longer listed.
- `wizard --help` wraps to the terminal's width, and each command gets one line.
- `wizard doctor` checks every MCP server `wizard mcp list` shows, and counts the hooks `/hooks` lists, instead of reading `mcp.toml` and two `hooks.toml` files alone.
- `/help` lists the commands. `?` lists the keys, in as many columns as fit without cutting any.
- Every look takes Wizard's flags (`--model`, `--continue`, `--resume`, `--cwd`, `--print`), answers `--version` as `wizard-ui-<look>` with Wizard's version, and writes the same `--help`. The flags each look copied from the program it imitates still work.

### Fixed

- The `compact` tool does nothing below 60% of the window (it says how full the context is), so a model that called it at 15% no longer rewrites history and loses the prompt cache for a couple of results. The pressure line no longer suggests compacting at `elevated`.
- With the claude-code provider, a history edited behind the running child process (an old tool result elided or cut) now starts a new child. The old one kept the full result, so its prompt count stayed high and a nearly empty window could read as full and be summarized.
- Wizard's notices (an elision line, a compaction note) show as notices in the looks, not as warnings; errors stay warnings. In pi, a notice that arrives mid-turn sits where it happened instead of after the final reply.
- A dialog title in the Wizard TUI wraps at the width of the window and keeps its line breaks (pi's `ctx.ui.confirm` joins title and message), and a long header wraps too.
- A look whose provider was down, signed out or missing got no session at all, so nothing typed could switch away from it. The session starts, and a prompt is answered with what is wrong and what to do.
- `/model` lists the models of every ready provider, the one in use first, and a pick on another provider switches to it. A provider with no key or no server is left out.
- Esc cancels a waiting xAI sign-in and frees its callback port.
- The first run finds a running Ollama through its HTTP API and `$OLLAMA_HOST`; it used to run `ollama list`.
- Removing a provider also removes its stored key, and the active provider can be removed.
- A turn that fails on a refused key says how to replace it.
- An edit that cannot apply is no longer put to you for approval. The model gets the tool's error and the transcript does not call it an edit.
- The codex look drew the rows after a table a second time when the answer ended.

## [2026.12.2] - 2026-12-02

### Added

- `/vim` in rune, with the same keys as the house UI and the `claude` look. It is kept in `[ui] vim`, and `editorMode: "vim"` in Claude's settings turns it on too ([docs/usage.md](usage.md#the-wizard-tui)).

### Changed

- `wizard -p` with `--output-format text` writes only the answer to stdout, once, when the run ends, like `claude -p`. The banner, tool lines, what the model said before a tool call, notices, retries and the `[turn done]` and `[run finished]` lines go to stderr as they happen. A script that read those lines from stdout must read stderr now. A stream that is cut with unreadable data in it is tried three times, not the whole retry ladder, and a retry never repeats the partial text. `permission_denials` is filled in, `mcp_servers` in the stream-json `init` line lists the servers that really connected, and print mode says on stderr when it skipped a project's `.mcp.json` servers.
- The Claude subscription provider lists the models your `claude` offers, by full id and with their versions (`Opus 5.5`, `Fable 5.2`), instead of `sonnet`, `opus` and `haiku`. Those aliases still work, and `fable` does too. Rune's footer shows the name.
- Rune has no accent color. Text, bold and dim carry the screen, and color is for status, diffs, links and code.
- A provider, model or effort picked in any full look is your default for new sessions, as it already was in the house UI. Before, only rune's `/provider` kept its pick, and the rest lasted for one session. A look's `--model` and `--effort` flags are not saved. The `opencode` look starts on that default instead of the last model picked in it, and Ctrl+S in `pi`'s model and thinking lists picks the way Enter does. ACP clients can ask for the same with `_meta.wizard.saveDefault` ([docs/acp.md](acp.md)).
- `/usage` and `wizard usage --subscriptions` get Claude's plan limits from `claude` itself. Wizard no longer reads Claude Code's credentials. The request runs no turn and costs no tokens, and it also works when macOS keeps the sign-in in the Keychain. An old Claude Code that cannot answer says to run `claude update`.
- With `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` exported, the Claude subscription provider asks you to choose instead of always dropping the key. Set `api_key_env` on the `claude-code` provider: `""` uses the subscription, and the variable's name uses the key ([docs/getting-started.md](getting-started.md#using-a-claude-subscription)).
- Wizard GUI leaves Claude sign-ins to Claude Code. Connect runs `claude auth login`, and the account and its limits come from `claude`. Switching between saved Claude accounts, removing one, and signing in from another device are gone. Use `claude auth login` and `claude auth logout` on the machine that runs Claude Code. Pi's Claude login is no longer listed.
- The `claude` look draws a wizard hat instead of Claude Code's mascot, which is Anthropic's logo.

### Removed

- Wizard GUI deletes the Claude logins it saved before, Pi's included, the first time it starts. The logins Claude Code and Pi are using now are not touched. An account that was saved but not in use needs `claude auth login` again.
- The cargo features and the install profiles are gone: one build has every provider, tool and surface. `WIZARD_PROFILE` is ignored with a warning, `wizard plugin builtins missing` and `profiles` are removed, and a plugin manifest's `profiles` key is read and ignored.
- The peer mesh is gone: `wizard peers`, the session tee, and quinn, rustls and mdns-sd with them. A `[mesh]` section in `config.toml` is ignored.

### Fixed

- A full context no longer ends a run. When the provider refuses a prompt as too long, Wizard compacts and sends the step again, up to three times, and stops with a clear error only if compaction cannot make the prompt smaller. Before, the run died on the HTTP 400, `--resume` hit the same error, and `--continuous` gave up after five failed cycles. Overflows reported inside a response stream are recognized too, where they used to be retried six times as server errors.
- Compaction keeps what you asked for. Your messages are repeated word for word in the note (within a size limit, with a mark where something was cut), the todo list is restated, and a summary call that fails is retried and then replaced by a line saying how many messages were dropped. Before, one 429 on the summary call silently erased the task and the todo list.
- `--resume` continues from the last compaction instead of loading everything compaction had removed. The session file still holds every message; compaction notes gain a `keeps` count that older versions ignore.
- A model with an unknown context window no longer compacts on every step: the byte threshold stopped counting the system prompt, which was larger than the threshold by itself.
- One compaction pass is one summary call when the span fits half the window, where it took a call per 20,000 characters.
- A signed-out Claude Code or a rejected key ends the run with the reason. Before, Wizard kept retrying it like an outage.
- `--provider claude` uses the model saved on your `claude-code` provider. Before, it always ran `sonnet`.
- Ctrl-C and SIGTERM stop a headless run within a few seconds whatever it is doing. With a request pending they did nothing for as long as the provider stayed silent. The command in flight is killed with everything it started, its call is saved with a result, and a one-shot run exits 130 or 143. A second Ctrl-C exits at once.
- `--max-hours` is enforced inside a command, a subagent and a retry wait, not only between steps. A subagent stopped by a deadline hands back the last thing it reported.
- A headless sovereign run, or any headless run given `--max-hours`, waits out a provider outage or a rate limit, up to the deadline or 12 hours, instead of ending after six retries. A bad key, an unknown model and a bad request still fail at once. A plain `--print` and a chat give up as before.
- A tripped tool breaker no longer ends every later cycle of a `--continuous` run on its first failing command.
- A model that returns nothing is an error (exit 1), not a completed run.
- A completion review that said `FAIL` is looked at once more after the rework. If it still fails, or the rework changed nothing, a one-shot run exits 6 instead of 0.
- Background commands a headless run started are killed, and waited for, before it exits, and the model is told once if it finishes while one is still running. A service started with `nohup ... &` is left alone.
- A tool call that kept returning the same result was never noticed unless it failed. The model is now told, and further identical calls are slowed down. The run is never ended for it.
- A failed tool call tells the model why. A subagent that died on a 401 used to report only `tool 'spawn_subagent' failed`.
- After a kill, a resumed session no longer tells the model the interrupted command "was not executed", and it gets its todo list back.
- The scheduler does not start an entry while its previous run is still going.
- The tool breaker no longer ends a run that keeps trying new things. Eight failures in a row with a new command and a new error each time, like a proof or compile loop, used to end it; now only a repeated command or a repeated error counts. A run about to be stopped is warned first and asked to save its notes.
- The time budget's late note no longer names an output path that cannot be created here, such as `/code/train.py` from an example on a host whose root is read-only.

## [2026.11.27] - 2026-11-27

### Added

- Wizard tells the terminal what a session is doing. In Rex the tab shows a turn running, a permission prompt waiting, and a turn that finished, through the Program Status Protocol (OSC 7501) that Claude Code also speaks. The window title becomes the first prompt of the session in every terminal. This covers the house UI and all six full looks; `codex` and `opencode` keep their own titles.

### Changed

- The `codex` full look follows Codex 0.174 and runs full screen by default: the chat owns the alternate screen and scrolls its own transcript, with the mouse wheel, PgUp/PgDn, Ctrl+Home/Ctrl+End and a `↓ Back to bottom` control. `--no-alt-screen` or `alternate_screen = "never"` in `~/.config/codexw/config.toml` keeps the inline mode with the conversation in the terminal's scrollback, and `auto` stays inline for Terminal.app over SSH. Inside tmux, `/copy` goes through tmux's own clipboard, and Ghostty over SSH gets truecolor without `COLORTERM` ([docs/ui-skins.md](ui-skins.md)).

## [2026.11.19] - 2026-11-19

### Changed

- `wizard gui` works with nothing else installed. The release binaries for Linux (glibc, x86_64 and aarch64) and Apple silicon carry Wizard GUI inside them; the first run unpacks it to `~/.wizard/gui/` and starts it from the terminal, so on macOS there is no dmg and no separate permission prompts. `wizard update` updates both. `wizard gui --path` prints where the app is. The dmg and the other installers are still on every release.

## [2026.11.3] - 2026-11-05

### Added

- `/usage` and `wizard usage --subscriptions` report Claude and Cursor subscriptions once you add them as providers: Claude's 5-hour and weekly windows with the week split across Claude Code, chats and the rest, and Cursor's billing cycle with its auto and API meters. Both read the sign-in `claude` and `cursor-agent` already wrote and ask the account, so the numbers match what those tools show and cost no tokens. Neither refreshes the borrowed sign-in. Because the credentials belong to another tool, nothing is read until the provider is in your config ([docs/usage.md](usage.md#subscription-limits)).

## [2026.11.1] - 2026-11-02

### Changed

- Permissions are opt-in. Nothing is checked, prompted or refused by default, as if every run had `--dangerously-skip-permissions`. A `permissions` block in a Claude Code settings file (`~/.claude`, `.claude/settings.json`) no longer turns prompts or rules on by itself; a flag, `[permissions]` in `config.toml`, or a block in `~/.wizard/settings.json`, `.wizard/settings.json`, `--settings` or managed settings does.

### Added

- Local counterparts for Claude Code's cloud features, each saying in its reply that it runs on this machine ([docs/cloud-equivalents.md](cloud-equivalents.md)). `Artifact` takes Claude's input and writes the page under `~/.wizard/artifacts/<slug>/` with a `file://` link, update in place, assets and Claude's size limits; `/artifacts` lists them and `wizard artifact serve` serves them on localhost.
- `RemoteTrigger` creates, lists, updates and runs triggers that start a headless session on a cron schedule, once, or on an authenticated `POST /v1/triggers/<id>/run` to `wizard trigger serve`. `wizard trigger` is the same from a shell. The webhook token is never shown to the model.
- `/teleport` and `wizard teleport` move a session between your machines over a file, an https URL or ssh. `/remote-control` prints how to attach to this machine (ssh, `wizard acp`, the gateway, an HTTP trigger and its token), `/remote-env` shows where triggers run, `/desktop` opens Wizard GUI and `/mobile` describes the Android app.
- `/advisor <model>|off`, `--advisor` and the `advisorModel` setting, with an `advisor` tool that asks that model for guidance over a summary the agent writes.
- `/voice` dictates into the composer: it records with `arecord`, `ffmpeg` or `sox`, transcribes with `whisper-cli`, `vosk-transcriber` or `[voice] command`, and says which to install when none is there. `/voice stop` ends a recording early.
- Bedrock, Vertex and Foundry through the Claude Code provider: the `claude` child gets the cloud-route variables from the shell and from the `env` block of `~/.wizard/settings.json`, `/setup-bedrock` and `/setup-vertex` write that block, and `wizard doctor` has a `cloud route` row.
- Bundled workflows `deep-research`, `code-review` and `batch`, written against Wizard's Workflow API and run by name (`Workflow({name})`, listed by `/workflows`). `/deep-research <question>` and `/batch <instruction>` send the prompt Claude Code's workflow commands send. A file of the same name in `.wizard/workflows` or `.claude/workflows` wins, and `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS` hides them.
- `/workflows` opens a live panel in the terminal UI and in the claude look: the run's phases on the left, the agents of the selected phase on the right (queued, running, done, failed, stopped, cached), one level further for an agent's prompt and outcome, and `x` to stop the run. The look's panel was compared cell by cell with Claude Code 2.1.314. A run now writes `agents.json` beside `run.json`, and `/workflows stop <id>` reaches a run of another process through a `stop` file.
- The `Workflow` tool asks for review before it runs when permissions are on, with Claude's text ("Review dynamic workflow before running") and `Workflow(<name>)` allow, ask and deny rules for saved workflows. The settings keys `enableWorkflows` and `workflowSizeGuideline` are read.
- `autoCompactEnabled: false`, `DISABLE_AUTO_COMPACT` and `DISABLE_COMPACT` turn automatic compaction off (`/compact` still works unless `DISABLE_COMPACT` is set). `bashOutputMaxChars` and `BASH_MAX_OUTPUT_LENGTH` set the inline command output cap, `BASH_MAX_TIMEOUT_MS` the longest `Bash` timeout, `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT` and `MAX_MCP_OUTPUT_TOKENS` the MCP limits, and `modelPricing` from managed settings changes what spend figures are computed from.
- Claude Code's subcommands, spelled the same: `wizard mcp add|add-json|add-from-claude-desktop|get|list|remove|reset-project-choices|serve`, `wizard plugin list|install|uninstall|enable|disable|update|validate|details|init|tag|prune|marketplace ...`, `wizard auth login|logout|status`, `wizard install`, `wizard import`, `wizard purge`, `wizard stop`/`kill`, `wizard rm`, `wizard setup-token`, `wizard upgrade`, and `wizard agents --json`. `attach`, `logs`, `respawn`, `auto-mode` and `ultrareview` parse and say why there is no counterpart. `wizard plugin` used to be a hidden spelling of `wizard builtins`; that name is now `builtins` only. `docs/claude-code-parity.md` has an audit of every subcommand, flag, slash command, settings key and environment variable of Claude Code 2.1.314 with its status.
- MCP servers in `~/.claude.json` (user scope, and this project's local scope) load without an import, and `.mcp.json` servers connect when your own settings approve them (`enableAllProjectMcpServers`, `enabledMcpjsonServers`; `disabledMcpjsonServers` always wins). `${VAR}` and `${VAR:-default}` expand in a server's command, args, env, url and headers.
- Claude Code environment variables with a Wizard meaning: `ANTHROPIC_BASE_URL`, `ANTHROPIC_MODEL`, `ANTHROPIC_DEFAULT_*_MODEL`, `CLAUDE_CODE_EFFORT_LEVEL`, `MAX_THINKING_TOKENS`, `CLAUDE_CODE_MAX_TURNS`, `BASH_DEFAULT_TIMEOUT_MS`, `CLAUDE_CODE_SHELL`, `CLAUDE_CODE_AUTO_COMPACT_WINDOW`, `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE`, `DISABLE_AUTOUPDATER`, `CLAUDE_CODE_DISABLE_CLAUDE_MDS`, `CLAUDE_CODE_SAFE_MODE`, `CLAUDE_CODE_PLUGIN_DIRS`, `CLAUDE_CODE_TMPDIR`, and the `DISABLE_*_COMMAND` switches. `--autocompact` and `-v` work too.
- Slash commands `/run`, `/run-skill-generator`, `/team-onboarding` and `/fewer-permission-prompts`, and one-sentence answers for the other names in Claude Code's menu (`/tui`, `/sandbox`, `/teleport`, ...).
- `/resume` lists the conversations Claude Code recorded for the directory after Wizard's own, and `wizard --resume` with nothing of Wizard's to reopen names them.
- Hooks cover 34 events (all 33 Claude Code events plus `turn_end`), with `command`, `http`, `prompt`, `agent` and `mcp_tool` handlers, Claude's JSON decision protocol on stdout, and exit code 2 blocking. Hooks are also read from Claude-format `settings.json` files (`~/.claude/`, `.claude/settings.json`, `.claude/settings.local.json`, and `.wizard/` twins). `hooks.toml` files that worked keep working unchanged. See `docs/hooks.md`.
- Permission rules in Claude Code's syntax (`Bash(git diff:*)`, `Read(./secrets/**)`, `mcp__server__tool`), with deny, then ask, then allow evaluation, the modes `default`, `acceptEdits`, `plan`, `dontAsk`, `bypassPermissions` and `auto`, and the flags `--permission-mode`, `--allowedTools` and `--disallowedTools`. With no rules set, nothing changes. See `docs/permissions.md`.
- `env`, `permissions`, `hooks` and a few other keys are read from Claude-format settings files, layered user, project, local. A project's settings files that carry hooks or `env` need the same trust decision as `.wizard/hooks.toml`.
- Claude Code's tool names, with its argument names, for prompts and skills written against it: `Read`, `Write`, `Edit`, `Bash`, `Glob`, `Grep`, `NotebookEdit`, `WebFetch`, `WebSearch`, `Agent`, `Skill`, `TodoWrite`, `TaskCreate`, `TaskGet`, `TaskList`, `TaskUpdate`, `TaskStop`, `AskUserQuestion`, `EnterPlanMode`, `ExitPlanMode`, `EnterWorktree`, `ExitWorktree`, `CronCreate`, `CronList`, `CronDelete`, `ScheduleWakeup`, `Monitor`, `SendMessage`, `ListAgents`, `ListMcpResourcesTool`, `ReadMcpResourceTool`, `PushNotification`, `SendUserFile`, `ReportFindings` and `LSP` (which reports that Wizard has no language server). They are listed by name and loaded through `tool_search`, so the default prompt does not grow by a schema each. `docs/claude-code-parity.md` says what each does and what it leaves out.
- A schedule entry can be `once` and can have an `expires_at`; the scheduler removes it after it fires or passes. `CronCreate` and `ScheduleWakeup` write them.
- `Monitor` puts a background command's stdout lines into the conversation as they arrive.
- `--output-format json` and `stream-json` follow Claude Code's headless shapes: the `system` init line, `assistant` and `user` messages with `tool_use` and `tool_result` blocks, and a `result` with `total_cost_usd`, `duration_ms`, `session_id`, `usage` and `modelUsage`. `--include-partial-messages` writes the `stream_event` lines, and `--input-format stream-json` is a conversation with `control_request` support. Wizard's own `result` fields stay. **Changed:** `stream-json` no longer writes `tool_call`, `tool_result`, `text_delta`, `usage`, `step`, `turn_done` or `done` lines; the `result` line carries what `done` did. The `json` summary's `result` is the last reply (the old accumulated text is `text`).
- Flags that used to be accepted and ignored now work: `--session-id`, `--name`, `--resume <id or name>` in headless runs, `--fork-session`, `--no-session-persistence`, `--fallback-model`, `--max-budget-usd`, `--settings` and `--agent`. `--json-schema` now validates the final answer, retries twice, and reports `structured_output`.
- Slash commands `/loop`, `/branch`, `/rename`, `/cd`, `/background`, `/stop`, `/statusline`, `/autocompact` and `/focus`; `/permissions` and `/hooks` list the real rules and hooks (and `/permissions allow|ask|deny|remove <rule>` edits them). Commands with no Wizard counterpart (`/fast`, `/voice`, `/advisor`, ...) say so and name what to use.
- Hooks in enabled Claude-format plugins (`hooks/hooks.json`) run through the hooks engine.
- Settings keys `modelOverrides`, `availableModels`, `effortLevel`, `fallbackModel`, `language`, `attribution`, `cleanupPeriodDays` and `apiKeyHelper` are honored; `docs/claude-code-parity.md` lists what is not.
- More Claude Code settings keys do something: `includeCoAuthoredBy`, `includeGitInstructions`, `agent`, `alwaysThinkingEnabled`, `maxThinkingTokens`, `verbose`, `prefersReducedMotion`, `viewMode`, `spinnerVerbs`, `claudeMd`, `claudeMdExcludes`, `autoMemoryEnabled`, `autoMemoryDirectory`, `skillOverrides`, `companyAnnouncements`, `additionalDirectories`, `permissions.disableBypassPermissionsMode`, `sandbox` (its deny lists, for the file tools and `web_fetch`), `allowedMcpServers`, `deniedMcpServers`, the `allowManaged*Only` switches, `allowedHttpHookUrls`, `httpHookAllowedEnvVars`, the marketplace lists, `pluginTrustMessage` and `fastMode`. Every key that still does nothing has its reason in `docs/claude-code-parity.md`.
- Flags `--tools`, `--permission-prompt-tool`, `--setting-sources`, `--betas` and `--allow-dangerously-skip-permissions` work instead of being removed with a warning. `--add-dir` also widens the `acceptEdits` scope.
- `/fast` switches the `anthropic` provider's fast tier (`speed: fast` on Opus), `/sandbox` lists the sandbox deny rules, and `/privacy-settings` lists where data leaves the machine.
- `ANTHROPIC_CUSTOM_HEADERS`, `ANTHROPIC_BETAS`, `CLAUDE_CODE_EXTRA_BODY`, `CLAUDE_CODE_EXTRA_METADATA` (the `anthropic` provider), `CLAUDE_CODE_DISABLE_AUTO_MEMORY`, `CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS`, `CLAUDE_CODE_DISABLE_FAST_MODE` and `DISABLE_COLORS`.

### Fixed

- `LSP` hung on pyright: Wizard told it the client handles workspace folders, and pyright then analysed nothing and left every request unanswered. All nine operations now answer against real rust-analyzer, pyright, gopls and typescript-language-server. A refused request is worded as Claude Code words it.
- `agent({disallowedTools: ['Bash', 'Write']})` in a workflow removed nothing, because it matched Wizard's tool names; Claude's names now take the tools away. An isolated agent that answers with a schema now has its `worktree` path in the result.
- `TodoWrite` answers with Claude Code's sentence, and `TaskUpdate` of a task that does not exist says `Task not found`.

## [3.12.0] - 2026-10-30

### Added

- **The goal indicator shows how long a goal has been active**, as `◎ /goal active (3d)`, then the round, or `critic reviewing` while a critic is out. It is on the status line in the house look and the codex and grok looks, and it survives a restart. `/goal` reports the same.
- **`/goal clear`** stops the loop and deletes the goal. **`/goal resume`** picks a stopped goal back up with its clock and round count. Before, `/goal clear` set the goal to the word "clear".

### Changed

- **The goal critic examines the work every time the agent stops.** It used to run only if the agent ended a reply with `GOAL ACHIEVED`, and any other stop got a "keep going" turn nobody checked. That marker is gone: what the agent says about its own work no longer decides whether it gets looked at, and each rejection tells it what needs to change. A turn cut off by its step budget continues without a critic.

### Fixed

- A session that ended with a goal running now says so on the next launch and offers `/goal resume`, instead of forgetting the loop. It does not restart by itself.
- A goal loop could stall with the indicator still on, after `/clear`, a crashed turn, or a full message queue. Every exit now goes through one path, and a goal turn can no longer be dropped by the queue cap.
- A critic's verdict that arrived after the goal was stopped or replaced could land on the new goal. Stopping a loop now also stops its critic.
- An agent that kept saying it had finished without doing anything could loop against the critic forever, and a critic that could not run cost a builder turn per attempt. Both now stop the loop after three in a row.
- The agent could replace the goal it was being held to by running `/goal <text>` mid-loop. It is refused, and so are `/goal clear` and `/goal resume`.
- A crash while saving `.wizard/mission.toml` could truncate it. It is now replaced atomically.

- The drag-copy highlight lit the margin, the reply marker, the scrollbar and the blank cells after each line, so it looked like whitespace was selected even though the copy skipped it. The highlight now covers exactly the cells that are copied.

## [3.11.2] - 2026-10-28

### Fixed

- The release workflow updates the Homebrew tap with a write deploy key on `homebrew-tap`. It asked for a `TAP_GITHUB_TOKEN` that was never set, so the step failed on 3.10.1, 3.11.0 and 3.11.1 and `brew upgrade` stayed a release behind until the formula was pushed by hand.

## [3.11.1] - 2026-10-28

### Changed

- Replies in the house look no longer start with a `◆`. The text keeps its column.
- A drag-copy puts `N characters copied` on the composer's top rule for three seconds.

### Fixed

- Starting the TUI read and parsed every saved session to fill the welcome card's three recent entries. With 1,750 sessions that was most of a 1.7 s wait before the first frame. It reads the newest few and stops.
- A drag-copy took the scrollbar column with it, so a blank row came out as a full line of spaces ending in `▐`.

## [3.11.0] - 2026-10-28

### Added

- **Cursor as a provider.** `/provider` has a **Cursor (subscription)** row, and `wizard --login cursor` signs in. Every request is made by your own `cursor-agent`, so Wizard holds no Cursor credential, and Wizard's tools reach the model over a local MCP server while Wizard runs them. `/model` lists what `cursor-agent models` does. See [getting-started.md](getting-started.md#cursor-subscription).

## [3.10.1] - 2026-10-26

### Changed

- The wizard thinking spinner deals a different one-cell cycle each turn, instead of the same braille wheel.

### Fixed

- `rustls-webpki` 0.103.16 and `webpki-roots` 1.0.11 in the CLI and GUI, for RUSTSEC-2026-0381 and RUSTSEC-2026-0382, and tokio 1.53.3 for RUSTSEC-2026-0386.

## [3.10.0] - 2026-10-17

### Changed

- **The looks live in this repository.** The six full looks moved from teddytennant/openw into `looks/`, their own cargo workspace, history included. A release builds them from the same commit as `wizard`, so `looks.rev` is gone, and CI now checks their formatting, clippy and tests. When a release has no looks for the platform, the installer builds them from the wizard tree instead of cloning openw, and `WIZARD_UI_REPO` is gone.
- **Every look has the same slash commands.** The `/` menu in the opencode, codex, grok, pi, jcode and claude looks is Wizard's advertised commands, plus `/clear`, `/exit`, `/quit`, `/help`, `/model`, `/resume`, `/export` and `/settings`, which every look answers the same way, plus a few display commands of the look's own such as opencode's `/theme`. The copies of each source app's commands are gone: `/new`, `/models`, `/sessions`, `/undo`, `/variants`, `/hotkeys`, a look's own `/fork`, `/status`, `/diff` and `/agents`, the rows that only said "not supported by wizard", and the rest. Typed, those names now reach Wizard, which runs its own command of that name or answers that it does not know it; every look now asks for unknown commands to be answered. [ui-skins.md](ui-skins.md#slash-commands-in-the-full-looks) has the list.
- **`/export [file]` in every look** writes the conversation as markdown, to `wizard-<session>.md` in the project when no file is named. It never replaces a file and only you can read what it writes. It was grok's alone before.
- **`/settings` in every look** opens the look's settings where it has some (grok, pi) and says so where it has none.
- **The grok look's `/vim-mode` is `/scroll-keys`.** It only ever changed the scrollback keys; codex's `/vim` is the one for the input line.
- **An unknown `/command` in the terminal** gets `Unknown slash command: <name>` instead of a model turn, as in the looks. Your own commands, skills and paths like `/tmp` still go to the model. ACP clients still opt in to this with `_meta.wizard.unknownCommands`.
- **The grok look's tutorial is gone.** It was Grok Build's, and most of what it taught does not exist in Wizard.

### Fixed

- After `/clear` or `/resume`, the opencode and codex looks kept showing plan mode while Wizard had left it. Plan mode now stays on in the new session.
- The jcode and grok looks panicked with "index outside of buffer" when the terminal shrank between two frames, most easily with the model picker open.
- A message typed in the codex look during a turn sat above the composer forever and Esc did not send it. It now goes when the turn ends, or right away after Esc. jcode's Ctrl+Enter, which stops the turn and sends, sent nothing before and now works.
- The codex, grok and pi looks pointed at commands that do not exist: `/review`, `/skills`, `/feedback`, `/workflows`, `/dashboard`, `/loop`, `/minimal`, `/fullscreen` and `/login`.

## [3.9.0] - 2026-10-15

### Added

- **`/ui claude`: a Claude Code look.** `wizard-ui-claude` draws Claude Code's fullscreen terminal UI on Wizard: the three-line header, the prompt box held at the bottom with its mode line, the `/` and `@` menus, the `?` shortcuts, the spinner, folded tool rows and coloured diffs, and the help, model, status and resume panels. Wizard's commands, models and sessions fill them, and anything Wizard has no data for is left out rather than drawn empty. The release builds it with the other looks and checks the version it prints. A `wizard update` from 3.8.12 or older installs the new `wizard` but not `wizard-ui-claude`, because the old binary picks the looks out of the tarball by a list that predates it, and a second plain `wizard update` stops at "already up to date". Run `wizard update --force` once afterwards, or the installer, to get it.
- **A finished plan is put to an ACP client.** In plan mode, `exit_plan` over `wizard acp` used to approve itself. It now sends `session/request_permission` with "Yes, proceed" and "No, keep planning", and the answer goes back to the model. A client that cannot answer gets the old behaviour. The claude look shows it as Claude Code's plan approval.

### Fixed

- **Cancelling a turn ends a plan review nobody answers.** A client that never answered `session/request_permission` held the turn open, and `session/cancel` did not release it. Cancel now rejects the plan ("the review was cancelled") and the turn ends as cancelled.
- **A tool the turn did not offer is refused.** A call for a tool missing from the turn's tool list, such as `read_file` in chat mode, gets a tool error instead of running. The refused call is announced first, so every look draws it with its name. So is a call plan mode blocks and one a `pre_tool_use` hook vetoes; before, the looks drew those as a bare bullet or `Called ()`.
- **An approved plan says plan mode is off.** Over `wizard acp`, approving a plan (or omakase going ahead) left plan mode with no word to the client, so the opencode, grok and codex looks kept their plan badge while the agent wrote files. A successful `exit_plan` now sends the same `plan mode off` a typed `/plan` does.
- **Plan mode survives a model switch over ACP.** Picking a model rebuilt the session's agent without its plan mode or omakase, so a look still showing plan mode sent the next prompt with write tools. The rebuilt agent now keeps both.
- **`/ui` carries plan mode and omakase.** The handoff to the next look kept the model, mode and effort but not plan mode, so plan mode in the house TUI came back as genie in another look, and the other way round. Omakase comes over as omakase, not plain plan mode.
- **Custom commands and `@file` references work over ACP.** `wizard acp` sent `/greet bob` to the model as typed and did not read `@notes.md`; both now expand as they do in the terminal and in `-p`, from `~/.wizard/commands` and the project's `.wizard/commands`, and the custom commands are advertised to the client.
- **A client can ask for unknown `/name`s to be answered.** With `"_meta": {"wizard": {"unknownCommands": true}}` in `initialize`, a typo such as `/zzzfoo` gets "Unknown slash command: zzzfoo" instead of a model turn. Commands, custom commands, skills and paths are never unknown. The claude look asks for this; every other client keeps sending such a prompt to the model.
- **Skills are advertised as commands over ACP.** `/frontend-design make a landing page` reaches the model with the skill, and the looks list skills in their `/` menus.
- **A custom command's arguments are kept when its template has no placeholder.** They are appended as `ARGUMENTS: ...`, as Claude Code does, instead of dropped.
- **`/provider` over ACP marks the session's provider in words.** The `* ` marker became a bullet in any client that renders the answer as markdown, and the `(* = this session)` legend pointed at nothing.
- **The release counts the claude look.** The musl static check expected six binaries in a tarball that now holds seven, so both musl builds failed and nothing published.
- **A resumed session shows failed tool calls as failed.** `wizard acp` replayed every stored tool result as completed. Each result now keeps whether it failed, so a command that worked and printed `Error: ` replays as completed; older sessions fall back on the `Error: ` prefix.
- **Usage records what xAI actually billed.** grok-4.7 has no price in the table, so every turn on it was priced at the fallback rate and logged about ten times too high. xAI reports each call's cost in `cost_in_usd_ticks`; when every call in a turn carries it, `usage.jsonl` records that sum with `price_source: "billed"`, and `wizard usage` no longer marks the row as estimated. OpenRouter's `usage.cost` counts the same way. The in-session `/cost` still uses the table.
- **A missing look names the right binary.** The error read `put wizard-ui-wizard-ui-claude next to wizard`, for every full look.

## [3.8.12] - 2026-10-14

### Added

- **First run and `wizard setup` offer a Claude subscription.** "Use your Claude subscription" in the first-run screen and "Claude subscription" in the full setup put Wizard on a Pro or Max plan through Claude Code. It installs `claude` after asking and runs `claude auth login` when signed out, the same as `/provider`. `wizard --login claude` does that step on its own.

## [3.8.11] - 2026-10-14

### Fixed

- **The codex look says which Wizard it is.** Its header read `Wizard (v0.147.0)` and `--version` printed `codexw 0.147.0`, the Codex release it copies. Both show Wizard's version now, and the release smoke test checks it like the other looks.

## [3.8.10] - 2026-10-14

### Added

- **`/ui jcode`: jcode's terminal UI as a fifth full look.** `wizard-ui-jcode` draws jcode's layout on Wizard: a header that scrolls away with the transcript, numbered prompts, `✓ tool` rows with the changed lines under an edit, a status line under the composer, and the composer sitting right below the last line until the screen fills. Commands and models are Wizard's. The release tarball, the installer and `wizard update` carry it next to the other looks.

### Changed

- **An empty reply is asked again up to three times, not once.** Reasoning models sometimes stop after tool results with nothing visible. A second empty reply in a row ended the turn, and in a headless run that was the end of the run.
- **A sovereign reply cut off at the output limit, or stopped for a tool call that never arrived, is told to go on.** Both ended the run as if the model had finished. It happens at most three times a turn. A context overflow still ends it, because asking again would send the same history that did not fit.
- **Quoted numbers and booleans match the schema.** `"limit": "5"` and `"all": "true"` reach the tool as `5` and `true` when its schema asks for an integer, number or boolean, where the call used to fail on the type. String properties are left alone.

## [3.8.9] - 2026-10-14

### Added

- **`apply_patch` edits several places, in several files, in one call.** It takes the patch format Codex uses: `*** Update File: <path>`, then hunks of context, `-` and `+` lines, each optionally opened by `@@ <a line above it>`. A context line is sent once where `edit_file` sends it in both strings, and a model that does not send parallel calls no longer pays a round trip per hunk. Hunks are matched against the file as it was. One that fits two places is refused with their line numbers, one that is an indent off still lands, and a file is written only if all its hunks apply. `/rewind`, the edit card and stale-read eviction all cover it. On three feature tasks on Grok 4.7, 7 of 9 runs passed with it against 3 of 12 without.

### Changed

- **A missed edit answers with the lines that are there.** `old_string not found` now ends with the closest text in the file and the first line that differs, and a patch hunk that misses says the same, so the retry needs no re-read.
- **The failure breaker counts a tool once per model response.** Eight `edit_file` calls sent together that all missed ended the run on the spot, before the model had read one error.
- **The `min` schemas stop listing `replace_all` and `run_in_background`.** Listed, GPT-6 sent `"replace_all":false` on every edit and `"run_in_background":false` on nine commands in ten. Both still work and are named in the descriptions.

## [3.8.8] - 2026-10-13

### Added

- **`[decisions]`: a decision model picks what goes in the prompt.** With a provider and its key configured (`openai` on `gpt-6-luna`, `subq`, or `jev`), one classifier call before a session's first model step scores the prompt. The sovereign prompt keeps only the sections the request needs, out of durable services, source installs, deliverable and schema rules, images, and changing an existing codebase. Skills that match have their bodies loaded up front. A later prompt that needs more gets it as a note after the prompt, so the cached prefix does not move. The call has 2 s; on a timeout or error the full prompt goes out as before. Off, and byte-identical to before, without the table or without a key. See [docs/decisions.md](decisions.md).

### Changed

- **Old tool results are no longer cut down mid-session by default.** `prune_after_tokens` is `0`. Past 32k tokens every result older than the last twelve became a one-line stub, so the model re-read files and edited from memory: on six feature tasks, the same build passed 1 with it on and 4 with it off, with 670 file reads against 242 and 67 failed edits against 8. Each cut also rewrote the cached prompt prefix. Compaction at the window's edge is unchanged; set the key to bring the old behaviour back.
- **An unattended turn that stops on a promise is told to go on.** A sovereign run sometimes ended on "I'll implement it now" with nothing written, and with nobody there to answer, that was the end of the run.
- **`read_file` returns the file's own text, with no line-number gutter.** A model copying `old_string` out of a numbered listing counted the gutter's tab as indentation. On tab-indented Go, 41% of `edit_file` calls missed; a harness that returns raw text missed 4%.
- **The sovereign prompt no longer asks for a read before every edit**, which cost a model step per edit, and says how to treat a change to an existing codebase: the names and formats a request states are the interface, and new test files stand alone. The `min` prompt asks for source in whole regions and stops inviting an opening `tool_search`.
- **A sub-run is told when it is on its last step.** A reviewer that used all its steps returned whatever it said before its last tool call, which named no verdict. `Verdict: PASS` is read as a verdict too.
- **A long edit folds to its header.** A `write_file` or `edit_file` card whose change runs past six lines opens as one line with its `+n −m`, the way a long command's output already did. Click the card, or press Ctrl-T in the full view, for the diff.

### Fixed

- **A completion review that names no verdict no longer sends the agent back to work.** It used to be reported to the agent as a failed review with nothing to fix, and the agent spent the next turn second-guessing finished work. The run now ends with the review reported as having checked nothing.
- **A tool call written as JSON showed up as the reply.** A model on the JSON tool protocol writes `{"tool": ..., "arguments": ...}` as text, and that text was streamed into the transcript, the whole body of a `write_file` included. It is held back now, in the TUI, in `--output-format text` and in a subagent's pane. Only the tool's row is drawn.
- **An OpenAI API key works with gpt-6 and gpt-5.5.** With a reasoning effort set, those models refuse tools on Chat Completions (`Function tools with reasoning_effort are not supported ... use /v1/responses`), so every agent step failed. A `kind = "openai"` provider at `api.openai.com` now sends the `gpt-5`, `gpt-6` and o-series models to `/v1/responses` with the same key. Other models and every other base URL stay on Chat Completions.
- **`xhigh` reaches the OpenAI models that have it.** It was sent as `high` to every OpenAI model. gpt-5.2 and later, gpt-6 included, now get `xhigh`; gpt-5, gpt-5.1 and the o-series still get `high`, because they reject it.
- **The pi, opencode and grok looks reported version 0.1.0.** They printed the version of the openw workspace they are built from, in the pi header, the opencode footer and sidebar, and `wizard-ui-* --version`. The release now builds them with Wizard's version and checks what they print.

## [3.8.7] - 2026-10-13

### Added

- **`self_check = true`.** A turn that ran 25 seconds or more and changed something is sent back to the agent once, in the same conversation, to compare its work with the request and the project's docs. It answers `Verified, no changes.` or says what it fixed. Off by default, and it stands aside wherever the completion review is on.

### Changed

- **The Claude subscription provider is several times faster.** It keeps one `claude` process per conversation and hands it only what is new, where 3.8.5 started a process and resent the whole history on every model call. The model now calls Wizard's tools natively. On one bug-fix task with Claude Haiku that took 26 model calls and 151 s in 3.8.5, it takes 5 calls and about 14 s.
- **The genie prompt asks for batched tool calls, short narration and a check against the project's docs.** Across 14 coding tasks on Claude Haiku this cut model calls per task from 8.3 to 6.5 and prompt tokens from 158k to 113k.
- **The system prompt names the working directory**, so a session does not open with `pwd`.

### Fixed

- **The Claude subscription provider no longer compacts every 48 KB.** It reported no context window, so a long task was summarized again and again, about half a minute each time.

## [3.8.6] - 2026-10-13

### Added

- **A jump-to-bottom pill.** Scrolled up from the tail, the house TUI shows `↓ jump to bottom (ctrl-end)` on the transcript's last row. A click on it or Ctrl-End returns to the live tail.

### Changed

- **The house TUI borrows more of Claude Code's look.** A finished tool call gets a green `●`; a failed one keeps its `✕`. Background commands and subagents are marked in the terminal's own foreground, not the accent. A subagent's card folds to its header and opens to the instructions it was handed, then its report, and its rail row sits one column further left. The status line opens with the vim mode, written `-- INSERT --` or `-- NORMAL --`, and with `◎ /goal active` while a goal loop is running.

## [3.8.5] - 2026-10-12

### Added

- **A Claude subscription provider.** `/provider`, Add provider, **Claude (subscription)** runs Wizard on a Claude Pro or Max plan through Claude Code. Wizard starts your own `claude` for each model call and keeps its own prompt and tools. It holds no Claude credential and makes no request to Anthropic itself. Picking the row finds `claude`, asks before running Anthropic's installer if it is missing, and starts `claude auth login` if it is signed out. A headless run does not ask; it fails with the command to run.

## [3.8.4] - 2026-10-08

### Changed

- **The house TUI is quieter.** Subagents stay on one row until focused, a turn's tool work collapses to one line, and the frame stays on the terminal's own background. Frames are drawn inside one synchronized update, so a busy turn no longer tears.
- **`/ui` switches looks in place**, and the looks pin moves to openw `1b51ada`. The name in the frame says wizard.

### Added

- **A HOL Guard pre-tool hook adapter** in `contrib/hol-guard-hook.py`, with a test and a section in `docs/hol-guard.md`.

### Fixed

- **A torn last line in a session file broke the next append.** Wizard now seals the line before writing.
- **A reported prompt size of zero was counted** in usage totals. It is ignored.
- **The `safe` token profile kept old tool-call arguments in full.** It digests them now, like old tool results.

## [3.8.3] - 2026-10-08

Ship the four full looks in the release tarball. A new install was reporting `/ui opencode` and `/ui pi` as not installed: the installer tried to clone `teddytennant/openw`, which did not exist, and skipped the build on a machine without cargo. The installer and `wizard update` now place `wizard-ui-opencode`, `wizard-ui-pi`, `wizard-ui-codex` and `wizard-ui-grok` next to wizard.

The 3.8.2 tag did not publish. The look crates called Linux-only `prctl` and `pipe2`, so both macOS builds failed and the release job was skipped. Those calls are gated now, and the looks pin is the commit that compiles on macOS.

## [3.8.1] - 2026-10-07

### Fixed

- **`/ui` into a full look left the terminal half torn down.** Wizard replaced
  itself while still in raw mode on the alternate screen, so the look drew over
  the old frame, and the session-end hooks and dashboard entry never ran. The
  TUI now quits the way `/quit` does and the look starts after.
- **A full look had no way back.** `/ui` inside one answered "part of the
  terminal UI". It now saves `[ui] skin` over ACP, and when the look quits,
  wizard opens whatever that names. Wizard waits on the look instead of
  replacing itself, so the startup update check also finishes.
- **`wizard agents`, `-p`, `--resume`, `--plan` and `--mode` were dropped** when
  `[ui] skin` named a full look. Those start the house TUI now.
- **Cycling Interface in `/settings` could leave the process** when the codex
  or grok look was installed. The row only switches looks drawn in place.
- **`install.sh` could stop at a GitHub username prompt** when the looks'
  repo was unreachable. The clone no longer asks.

## [3.8.0] - 2026-09-29

### Added

- **`/ui` lists five looks, and first run asks which one.** `wizard` is the
  house UI. `codex` and `grok` wear those frames here, and restart into
  `wizard-ui-codex` or `wizard-ui-grok` when that binary is installed.
  `opencode` and `pi` are their own UIs (`wizard-ui-opencode`, `wizard-ui-pi`);
  a missing binary is an error and the house UI stays. The choice is `[ui] skin`.

### Changed

- **An unpinned xAI provider follows the newest flagship Grok.** The default is
  no longer a hardcoded id that lags the catalog. On launch Wizard asks the
  model list and uses the newest plain `grok-<version>` (no dated, fast, build
  or imagine suffix), and writes that id back so an offline start still has
  it. `/model` and the picker pin the choice, so a model you picked stays put.
  A config that still says `grok-4.6` with no pin was the old stamp and follows
  too; any other hand-edited model is left alone. grok-4.7 is the offline floor
  until the list answers.

## [3.7.1] - 2026-09-28

### Fixed

- **`wizard update` failed with "403 rate limit exceeded".** It asked the
  GitHub API for the latest release, which allows 60 requests an hour per IP
  without a token, so a shared or busy network ran out. It now reads the tag
  from the `releases/latest` redirect, which has no such budget, and only
  falls back to the API, sending `GITHUB_TOKEN` or `GH_TOKEN` when set.

## [3.7.0] - 2026-09-28

### Added

- **`/usage` covers ChatGPT sign-ins.** It shows the 5-hour and weekly windows
  with their resets and the plan, read from the same `wham/usage` endpoint the
  Codex CLI's `/status` uses, and falls back to the `x-codex-*` limit headers
  of the last reply. Every signed-in subscription now gets its own block
  whichever provider is active; on an API-key provider the session's token
  rollup follows.

- **`wizard usage --subscriptions [--json]`** prints the same limits outside a
  session, as text or as JSON.

- **Wizard GUI shows subscription usage.** Settings → Wizard has a Usage
  section with a bar per window, reset times, and a Refresh button.

- **Chat mode.** `wizard --mode chat`, `/mode chat` (or `/chat`), and `chat` in
  the ACP `wizard_mode` option. It is plain conversation: a short prompt that
  knows today's date and cites its sources, and only `web_search`, `web_fetch`
  and, when the active provider is xAI, `x_search`. No file, shell, edit or
  subagent tools. `--mode chat -p "..."` prints one answer and exits.

- **`search_backend` ACP config option**, so a client can switch a session's
  web search between `auto`, `grok` and `duckduckgo`.

- **Computer use in a VM.** `wizard computer vm up` runs a small desktop
  (Xvfb, fluxbox, xterm, x11vnc) in Docker or Podman on 127.0.0.1, and
  `[computer] backend = "vm"` points the `computer` tool at it over VNC
  instead of at your own screen. `address` under `[computer.vm]` drives a VM
  you run yourself, such as QEMU with `-vnc`.

- **`wizard computer setup`.** Detects the OS, session and compositor, offers
  the VM or this desktop, and turns computer use on only after a screenshot
  and a one-pixel pointer move work. Where Wizard has no built-in driver
  (GNOME or KDE on Wayland, Windows, WSL) it shows a plan and asks whether the
  agent should write one, as a LuaJIT scripted tool in `~/.wizard/tools/`.
  Also `status`, `check`, `disable`, `/computer`, and a `computer` page in the
  agent's manual.

- **Live screen in Wizard GUI.** A card in the top right shows what the agent
  sees, live for the VM, with a ripple where it clicked and a caption for
  what it typed. Click it to open it large. Take control pauses the agent's
  input actions and sends your mouse and keyboard to the VM; Give back hands
  it over again.

- **Wizard builds for Android.** `contrib/android/build.sh` produces
  `libwizard.so` for arm64-v8a and x86_64 with the NDK, so a phone app can run
  `wizard acp` itself. The shell comes from `$SHELL` or the new `[shell]
  program` key, sign-in URLs go to `$BROWSER` first, and `wizard acp` now
  advertises `xai-oauth`, `chatgpt-oauth` and `api-key` sign-in over ACP
  `authenticate`, sending the URL as a `_wizard/auth_url` notification.

- **Install progress in Wizard GUI.** Installing Wizard, Pi, Claude Code or
  the Pi adapter shows the stage, a progress bar (real bytes for downloads) and
  the installer's latest line; a failure shows the last lines and Retry.

- **Pi plugins in Wizard (beta).** `wizard plugins search|inspect|install|list|remove`
  installs a Pi package for Wizard, for Pi (`--for pi` runs `pi install`), or for
  both. Skills are copied into `~/.wizard/skills`, and prompt templates become
  commands that expand Pi's placeholders. Extensions and themes are listed as not
  supported yet. `/plugins` does the same in the TUI with pickers. See
  [docs/pi-plugins.md](pi-plugins.md).

- **Wizard GUI updates itself.** It checks the GitHub releases on launch and
  every six hours, and a sidebar banner offers Update, a progress bar, then
  Restart to update once no agent run or terminal would be cut off. Settings
  → About shows the version, the last check and an "Install updates
  automatically" toggle (off by default). Releases have to verify against the
  same signing key `wizard update` uses. macOS swaps the app bundle, Linux
  installs the new version beside the old one, and Windows replaces the
  portable exe; each keeps the previous version. Copies it cannot replace
  link to the download instead. `wizard-gui update` does the same from a
  terminal.

### Changed

- **New chats in Wizard GUI start on the newest model.** Picking a model is
  for that chat only; pin a model on its picker row to make it the default for
  new chats. Model lists refresh from live discovery instead of showing the
  previous refresh's list, and Claude Code's models follow the CLI's own order,
  with Sonnet 5.5 added.

- **Web search defaults to `auto`.** With xAI credentials (`/login xai`, a
  stored key, or `XAI_API_KEY`) `web_search` uses Grok's server-side search and
  its cited results; without them it is DuckDuckGo as before. `grok` is now the
  documented name for the xAI backend, and `xai` still works. A config that
  names a backend keeps it.

- **Wizard GUI's Pi extensions page is now Plugins.** Install asks whether a
  package goes to Pi and Wizard, only Wizard, or only Pi, shows what would work
  in Wizard first, and the installed list has Remove for each. Devices without
  Wizard keep the Pi-only page.

- **The Linux GUI package installs into `~/.local/share/wizard-gui/<version>`**
  with `~/.local/bin/wizard-gui` linked through a `current` symlink, so
  updates can swap versions. An install from an older package is moved over
  on its first update.

- **`wizard plugin` is now `wizard builtins`,** so it isn't mistaken for
  `wizard plugins`, which installs Pi packages. `wizard plugin` still works as
  a hidden alias.

- **Computer use is off by default.** The `computer` tool is only registered
  with `[computer] enabled = true`, which `wizard computer setup` writes.
  Before, every session on every machine had it, set up or not.

- **The desktop app is called Wizard GUI everywhere:** `Wizard GUI.app`, the
  dmg, the Dock and menu bar, and the Linux launcher. `wizard gui` finds it
  under the new names.

### Fixed

- **A chat could kill the Wizard process running it.** An agent that cleaned
  up "stale" `wizard acp` processes (after a flaky USB bridge, say) ran
  `kill <pid>` or `pkill -f 'wizard acp'` and took out its own host. The host
  shuts down on SIGTERM with exit code 0, so Wizard GUI reported "Wizard exited
  unexpectedly (exit code 0)", and every follow-up prompt started a new host
  that the same cleanup killed again. `execute` now refuses a command that
  signals Wizard or one of its parents, by pid, process group, `$PPID`, or a
  `pkill`, `killall`, `pgrep | xargs kill` or `ps | grep | xargs kill` pattern
  that matches them. The refusal names the process and says to kill by the
  explicit pid it started instead.

- **Pi would not install on macOS.** pi.dev's installer needs Node.js 22
  and only offers to install it from a terminal, so an app started from the
  Dock exited with "No terminal detected". Wizard GUI now downloads the
  official Node 22, checks it against SHASUMS256.txt and hands it to the
  installer.

- **Agents installed with Homebrew or npm were invisible from the Dock.** A
  Dock launch gets `/usr/bin:/bin:/usr/sbin:/sbin`; Wizard GUI now always adds
  Homebrew, `/usr/local/bin`, `~/.local/bin` and its own Node to the PATH.

- **The first window could open off screen** on displays smaller than
  1320x880; it now fits and centres.

## [3.6.1] - 2026-09-27

### Fixed

- **Claude Code on Android broke its own background agents.** The app closed
  the `claude -p` process at the end of each turn, but a turn that starts
  background subagents leaves that process running, and every tool call they
  made then failed with `AbortError: Stream closed`; the "finished"
  notification also came while they were still working. The app now keeps one
  process per open chat, runs tools with `bypassPermissions` as the desktop
  does, shows the turn Claude Code runs when a background task finishes, and
  holds the connection until nothing is left running. A dropped connection
  says so in the chat, and the next message resumes the session.

- **Computer use in a VM.** `wizard computer vm up` runs a small desktop
  (Xvfb, fluxbox, xterm, x11vnc) in Docker or Podman on 127.0.0.1, and
  `[computer] backend = "vm"` points the `computer` tool at it over VNC
  instead of at your own screen. `address` under `[computer.vm]` drives a VM
  you run yourself, such as QEMU with `-vnc`.

- **`wizard computer setup`.** Detects the OS, session and compositor, offers
  the VM or this desktop, and turns computer use on only after a screenshot
  and a one-pixel pointer move work. Where Wizard has no built-in driver
  (GNOME or KDE on Wayland, Windows, WSL) it shows a plan and asks whether the
  agent should write one, as a LuaJIT scripted tool in `~/.wizard/tools/`.
  Also `status`, `check`, `disable`, `/computer`, and a `computer` page in the
  agent's manual.

- **Live screen in Wizard GUI.** A card in the top right shows what the agent
  sees, live for the VM, with a ripple where it clicked and a caption for
  what it typed. Click it to open it large. Take control pauses the agent's
  input actions and sends your mouse and keyboard to the VM; Give back hands
  it over again.

### Changed

- **Computer use is off by default.** The `computer` tool is only registered
  with `[computer] enabled = true`, which `wizard computer setup` writes.
  Before, every session on every machine had it, set up or not.

## [3.6.0] - 2026-09-27

### Added

- **Wizard for Android, in `android/`.** Drive Wizard, Pi and Claude Code on
  your own machines over SSH from a phone: one new-chat screen with agent,
  machine and folder chips, one recent list across every machine, streamed
  replies with collapsible tool cards, and notifications when a turn finishes
  or needs you. A signed APK is attached to each release as
  `wizard-android.apk`, so
  <https://github.com/teddytennant/wizard/releases/latest/download/wizard-android.apk>
  always installs the newest one.

- **Power user mode in Wizard GUI.** A Settings toggle that makes the whole app
  keyboard-driven with vim-style keys (`j`/`k`, `gg`/`G`, `h`/`l` and `Ctrl-w`
  between panes, a `Space` leader, `:` palette, `?` cheat sheet) and lists
  every app command in the slash menu with argument hints and fuzzy matching.

- **Vim editing in Wizard GUI's message box.** A separate toggle: Normal,
  Insert and Visual modes with motions, text objects, counts, undo, redo and
  `.`; `Enter` in Normal mode sends.

- **The Starship artwork shows behind new chats for every agent** in Wizard
  GUI and the Android app, and the setting is now called Starship artwork.

- **A small Game of Life is the spinner** next to Wizard GUI's and the Android
  app's waiting words.

- **Slash commands over ACP.** `wizard acp` now sends an
  `available_commands_update` after `session/new` and `session/load`, so Zed,
  Wizard GUI and the Android app can offer Wizard's commands. A prompt starting
  with one (`/effort high`, `/usage`, `/compact`, `/diff`, `/help` and the rest
  listed in `docs/acp.md`) runs through the TUI's command code instead of going
  to the model, applies to that session only, and sends a
  `config_option_update` when it changes the model, effort or mode. Commands
  that need the terminal are not advertised and are refused by name. An unknown
  `/word` still goes to the model.

## [3.5.2] - 2026-09-27

### Fixed

- **Wizard GUI did not build on Windows in 3.5.1**, so 3.5.1 shipped without
  GUI installers. The Pi PATH change read the child's environment through a
  method the Windows process wrapper does not have.

## [3.5.1] - 2026-09-27

### Added

- **Compact view.** `/view compact` (or `[ui] compact = true`) shows only the
  conversation: messages, replies and notices, with each run of tool calls
  folded into one line such as `ran 6 tools` or `running execute`. `/view full`
  brings the cards back, and `/view` flips between the two. Off by default,
  and the same in all three skins.

### Fixed

- **Long tool output flashed open before it folded.** A running `execute`
  card stayed open while the command streamed into it and only folded when
  the result landed, so a fast command drew its whole output for a frame. A
  running card now folds by the same length rule the moment its output gets
  long, and opens again if the command stops to ask something.

- **"provider unreachable" on ChatGPT sign-in.** The ChatGPT backend's
  `/models` now refuses a request without `client_version` (HTTP 400, "Field
  required"), so the health check failed even though chat worked. Wizard sends
  it on both `/models` calls, and reads the backend's `models[].slug` list as
  well as `data[].id`.

- **Wizard GUI could not find Pi after installing it.** pi.dev's installer can
  put `pi` in `~/.pi/agent/bin` (or `$PI_CODING_AGENT_DIR/bin`), which the GUI
  never searched, so onboarding said the installer finished but `pi` was not
  found. That directory is searched now and put on the Pi adapter's PATH.

## [3.5.0] - 2026-09-27

### Added

- **Wizard GUI, the desktop app, ships in `gui/`.** It runs Wizard, Pi and
  Claude Code side by side across projects and on machines reached over SSH,
  and onboarding can reuse a Codex (ChatGPT) or Grok CLI sign-in found on disk.
  Linux, macOS and Windows builds are attached to each release, and `wizard gui`
  opens it once it is installed. It is a fork of
  [Zeron](https://github.com/zeronsh/zeron) under the MIT license.

- **GPT-6 Astra is the ChatGPT default.** Sign in with ChatGPT now starts on
  `gpt-6-astra`. On an account the staged rollout has not reached, the first
  request that the endpoint refuses for the model is retried on `gpt-5.6-sol`,
  and the rest of the session stays there. API-key OpenAI setups keep
  `gpt-5.6-sol` as the picker default.

- **Token profiles.** `--token-profile`, `$WIZARD_TOKEN_PROFILE`, or
  `token_profile` in config.toml pick how much harness each request carries:
  `safe` (the default), `stock` (3.2.5's harness), `lean`, or `min`. The first
  request drops from 15,517 prompt tokens to 10,087 under `safe` and 1,729
  under `min`. On 8 tasks from a real project's history, two tries each,
  `safe` used 16% fewer prompt tokens per task than `stock` with the same pass
  rate. See [docs/token-profiles.md](token-profiles.md).

- **MCP tools load on first call.** Under `safe` and above, MCP tools are
  listed by server prefix instead of sent with full schemas; one Playwright
  server was 4,700 tokens on every request. A deferred tool runs when the model
  calls it by name, and `tool_search` returns a schema when it wants one first.

- **ACP clients can reopen past sessions.** `wizard acp` implements
  `session/list` (newest first, filtered to the client's working directory,
  titled by each session's first prompt) and `session/load`, which rebuilds the
  agent over the saved history and replays the transcript with
  `_meta.isReplay` before answering. Zed's thread history now lists Wizard
  conversations from the TUI and other clients, and reopening one keeps its
  context.

- **ACP clients can pick the model, effort, and mode per session.** `wizard
  acp` advertises `model` (every configured provider's models, as
  `<provider>/<model>`), `thought_level`, and `wizard_mode` config options, and
  applies `session/set_config_option` to that session alone — your config is
  never rewritten. The model list comes from each provider's `/models`,
  cached in `~/.wizard/cache/acp-models.json`. A session that was never
  prompted is removed when the server exits (stdin closed or SIGTERM), so a
  client that opens one just to read the options leaves no file behind.

- **`/usage` shows the xAI subscription when signed in with OAuth.** It asks
  the Grok CLI proxy for the weekly percent, when it resets, and the split
  across build, chat, and voice. An API key is not enough; without an OAuth
  session it says so instead of guessing from the local token log. `/cost` is
  still the session ledger.

### Changed

- **Smaller requests by default (`safe`).** The subagent roster is one line
  per name, with details on request. A continuous run's cycle prompt points at
  the pinned mission instead of repeating it; one long session had carried 47
  copies. An identical re-read of an unchanged file returns a stub. A
  subagent's report is not repeated by `subagent_status` after its completion
  note delivered it. Identical `session_start` hook output goes to the model
  once.

- **Model lists come newest first.** OpenAI-compatible providers (xAI,
  OpenAI, OpenRouter) now sort their `/models` answer by publish date, so
  `/model` and ACP clients show the latest model at the top.

### Fixed

- **Skill frontmatter is read as YAML.** Keys nested under `metadata` no longer
  count as top-level, so a nested `always: true` stopped putting that skill's
  whole body into every prompt, and folded (`>`) and literal (`|`)
  descriptions are read in full instead of as the bare indicator.

### Removed

- **The iced window and `wizard-native`.** `wizard gui` now opens Wizard GUI
  instead, and says how to install it when it is missing. `--features native`
  is gone.


## [3.2.5] - 2026-09-20

### Added

- **Turing, a local preference log.** `/turing` and the `turing` tool share
  `~/.local/state/turing/log.jsonl` with the turing CLI. Compile is offline
  keyword overlap plus recency. No persona store and no ICL of old prose.

## [3.2.4] - 2026-09-20

### Changed

- **`--continuous` backs off when a cycle does not move git.** A blocked
  mission used to spend a frontier turn every few seconds re-reading the same
  queue, because the continuation prompt said "Never idle" and
  `cycle_pause_secs` defaulted to 0. The loop now waits 60s, then 2, 4, 8
  minutes, capped at 15, whenever HEAD and `status --porcelain` are unchanged;
  a cycle that commits or dirties the tree resets the streak. Set
  `idle_backoff_secs = 0` to get the old tight loop. The continuation prompt
  now tells the agent to end the turn when the next useful action is waiting
  on something outside the process, instead of polling inside the turn.

## [3.2.3] - 2026-09-20

### Fixed

- **Copy over SSH+tmux died when passthrough was off.** A bare OSC 52
  written to the pane never reached the laptop: tmux's default
  `set-clipboard=external` ignores it, `allow-passthrough` has been off
  since 3.3a, and `$SSH_TTY` is the login pty, which goes stale across
  detach/reattach. The same escape now also writes to the mux client's
  tty (`#{client_tty}`, or Zellij's client stdin), which is the
  emulator you are sitting at.

- **Grok drag-select was invisible, and a click without a drag copied
  nothing.** Grok paints a page background, so reverse-video selection
  vanished over SSH. Painted cells swap fg/bg instead (Muted on a Reset
  foreground). Double-click copies the word under the cursor;
  triple-click copies the line.

## [3.2.2] - 2026-09-16

### Fixed

- **`--continuous` judges each cycle on what it reported, not on the whole
  mission.** The completion review and the goal critic now check that a cycle's
  report is true, so honest partial progress on a long mission lands and a false
  claim still goes back. The mission is also pinned verbatim in the system
  prompt, so compaction can no longer paraphrase it away.

## [3.2.1] - 2026-09-16

### Changed

- **`/goal` keeps working until a critic agrees the goal is achieved.** The old
  loop ran the critic after every turn, told the agent to stop at checkpoints,
  and gave up after two `PLATEAU` verdicts, so a goal could end without being
  met. A cooperative Ctrl-C also went to the critic instead of stopping the loop.
  Now a turn that stops without a claim just gets another turn. The agent claims
  the goal by ending a reply with `GOAL ACHIEVED`, and only then does a fresh
  critic check it. The critic is told to assume the claim is wrong, can run the
  build and tests (it was read-only and could not), and answers `ACHIEVED` or
  `NOT ACHIEVED` plus everything it wants changed, which goes back to the agent
  whole instead of one 600-character gap. The loop ends on `ACHIEVED`, a stopped
  or failed turn, or three turns in a row that did nothing and claimed nothing.
  `--continuous` uses the same critic and no longer stops on `PLATEAU`.
- **The grok skin follows grok-build's chrome.** Empty cells are GrokNight's
  page (indexed 233) instead of the terminal's reset. Fetch and Web Search sit
  in a primary content box. Read, Search, Execute, MCP, ListDir and Edit cards
  match grok-build headers, bodies, gutters, and wrap. The slash dropdown,
  composer recede, shortcuts bar, and status chips do too. The user prompt
  arrow is `accent_user` (gray), not the agent's magenta rail. TokyoNight 256
  tokens stay; timestamps, fold chrome, and the dock/dashboard/timeline/queue/
  welcome bar stay out.

## [3.2.0] - 2026-09-13

### Added

- **A run with a deadline can see the clock.** `--max-hours`, a scheduled run's
  limit and a fleet worker's cap were all silent kill switches: the model was
  never told, so a 15-minute job would still be exploring when it was cut off,
  sometimes without having written the file it was asked for. Each step of a
  timed run now carries one line saying how much time is left. Past 60% it says
  to get the deliverable on disk and improve it in place rather than start new
  work; past 85% it says the run stops when the clock does. Either late note
  names the output paths the request asked for that do not exist yet. A session
  with no deadline, which includes every interactive one, is unchanged and
  carries no note. Thresholds are `time_wrap_up_at` and `time_finish_at`. See
  [Modes](modes.md).
- **A headless run reviews its own claim of done.** "It said it was finished and
  it wasn't" is the common complaint about autonomous agents, and the cause is
  usually that the agent checked its own example rather than the thing it was
  asked for. When a headless or sovereign run reports done, a reviewer with no
  history of the work restates the request, checks that everything it named
  exists, runs the request's own acceptance command literally, and tries a second
  case the request also covers. A failure sends one round of specific feedback
  back, then the claim lands with a notice. One review, one rework: stacking more
  makes results worse. It is skipped when the run wrote nothing and ran nothing.
  On in headless runs, off in the terminal where you are watching;
  `completion_review` or `--completion-review` changes either. See
  [Modes](modes.md).
- **`xhigh` reasoning effort.** Grok 4.6 takes four levels; `/effort` offered
  three.

### Fixed

- **xAI requests carried no prompt cache key, so almost nothing was cached.**
  xAI's cache is per server and a key is what routes a conversation back to the
  same one. Wizard had the field and sent it only to OpenAI. Measured on the same
  prompt prefix: 8.9% of input tokens cached without it, 97.2% with it, and
  cached input reads at a quarter of the price.
- **A run kept working after its deadline.** The clock was only read between
  steps, so a reply already streaming finished and every tool call in it ran.
  The deadline now cancels the call in flight.
- **A fleet worker was never told its own time cap.** `[fleet] max_minutes`
  killed workers from outside without ever giving them a deadline.

### Changed

- **Shrinking old tool results now prices a rewrite against the cache it
  invalidates.** Rewriting the head of a conversation throws away every cached
  token after it, which on xAI can cost more than the tokens it saves.

## [3.1.2] - 2026-09-12

### Added

- **JavaScript callable services.** `ctx.provide(name, fn)` from QuickJS holds
  the function in that plugin's VM and publishes `Service::Callable`; `ctx.inject`
  returns a callable as a JS function. Matches the Lua host so all three
  languages share one callable namespace.

### Fixed

- **Copying from the transcript no longer pastes a left margin.** A drag that
  took in a row with a block marker (`· `, `• `, the Grok rail) kept the two or
  three blank columns in front of every other line. The copy now starts each
  row where its text starts, in all three skins.

## [3.1.1] - 2026-09-12

### Added

- **The goal loop verifies its own work with an independent critic.** A loop
  that trusts the builder's "done" is grading its own homework. Now, after a
  goal-driven turn, a fresh critic subagent — spawned with no history, so it
  physically cannot see the builder's turn — judges the real artifact and
  returns a binary verdict: `OURS`, `BAR` plus the one biggest gap, or
  `PLATEAU`. `BAR` sends that gap back for another round; a second `PLATEAU`
  stops and reports; `OURS` is the only way the goal is called met. The verdict
  is binary on purpose: a score out of ten drifts up until everything is a nine.
  This runs in both surfaces — the headless `--continuous` loop (a cycle no
  longer lands on the builder's say-so; a critic that cannot run is a failed
  cycle, not a pass) and the interactive `/goal` (the critic runs off the event
  loop so the TUI never blocks, and Ctrl-C stops the loop). See
  `src/agent/goal_critic.rs` and [Continuous mode](modes.md#what-makes-it-run-forever).

- **`vision = false`** on a provider, for a text-only model. `read_file` then
  describes an image instead of attaching it, rather than spending the window
  on something the model will discard.

### Fixed

- **`execute` reports a pipeline's failure instead of its last command's.**
  `apt-get install -y python3 | tail -20` exits 0 when apt fails, because a
  pipeline's status is the last stage's, and the agent went on building
  against a package that was never installed. Commands now run under
  `pipefail` (the platform shell when it takes `set -o pipefail`, `bash -o
  pipefail` otherwise), and a failed pipeline's result says the code belongs
  to a stage. A stage that fails inside `||`, `if` or `!` is still handled by
  the command, as before, and a producer killed by SIGPIPE when `head` stops
  reading is still a success.

- **A hung request through a proxy is cut off.** The 300 s stall detector was
  switched off for any private address, so a provider reached through a proxy
  on the LAN, a gateway or a corporate egress had none: one benchmark trial
  sat 604 s on a silent hang. Only loopback is exempt now, plus any inference
  server Wizard started itself, wherever it listens. A model server on another
  box on the LAN gets the detector, and needs 5 minutes of complete silence to
  trip it.

- **`read_file` on an image returns the image.** It read every path as text, so
  the agent's only way to look at a screenshot was to reconstruct it from pixel
  values in a script, which the bundled prompt taught and which gets the wrong
  answer on anything with anti-aliasing. png, jpeg, gif, webp, bmp and pnm now
  come back as the image plus a line naming the file, its pixel size and its
  format. BMP and PNM are re-encoded as PNG (no vision API takes either; `qemu
  screendump` writes a `.ppm`), and an image over the 10 MB transport cap is
  halved until it fits, with the size it was shown at in the text. The format
  comes from the first bytes, not the extension. Text files are unchanged.

- **Reasoning tokens are counted.** Wizard never read `reasoning_tokens` off a
  response, so `/cost`, `wizard usage`, the status line and the headless
  summary counted visible output only. xAI reports the number *beside*
  `completion_tokens` rather than inside it, so on Grok a turn that thought for
  five thousand tokens and wrote fifty was billed for fifty. The adapters now
  reconcile both conventions against the provider's own `total_tokens`, `/cost`
  names the reasoning share, `wizard usage` grows a `reasoning` column when a
  row has one, and `usage.jsonl` carries `reasoning_tokens`. Records written
  before this have no such field and are undercounts on any provider that
  reported it separately; nothing can recover the number after the fact.

- **`/effort` no longer puts `reasoning_effort` in Ollama's sampler options.**
  Ollama ignored the key, so nothing broke, but the request asked for something
  it could not get.

## [3.1.0] - 2026-09-11

The fast start, made real: a first frame in single-digit milliseconds on every
terminal, one screen from install to a checked key, and a house TUI held to a
one-page design brief (`docs/design.md`).

### Changed

- **Startup no longer waits on the terminal.** The first frame used to follow
  the image-capability query, and a terminal that never answers it (some
  multiplexers, `script`, a plain pty) held the screen blank for 2 s. The
  frame paints first and the reply is read when it arrives.
  `contrib/first-run-pty.py` prints the start-to-first-screen time and
  `bench/startup/` the cold and warm starts, each with the conditions the
  number was taken under.
- **One screen to a working provider.** The first run asks one question (sign
  in with xAI or ChatGPT, paste an API key, run a model locally) and opens the
  TUI. A pasted key is checked with one request while the screen is still up;
  a rejected one comes back to the list with the reason and nothing on disk. A
  key pasted over an exported variable is the key that is used, for every
  backend. A provider that does not answer in 3 s is saved unchecked and the
  card says so; pasting nothing with the variable unset saves the provider and
  the card names the variable. The last row of the key list is any
  OpenAI-compatible endpoint (vLLM, LM Studio, llama-server): base URL, model
  id, optional key, the same check. Esc goes back a screen; Ctrl-C quits from
  any screen. Everything the first run skipped is under `/setup` (the same
  menu as `/settings`); `wizard --onboard` and `wizard setup` still ask every
  question.
- **The house TUI is quieter.** `docs/design.md` is the standard. The empty
  state is the name and version, how to start, and, whenever the transcript is
  empty, up to three starter prompts read off the directory as muted `❯` rows
  (↓ then Enter runs one); the braille mark, tagline, command tips and the
  working directory are gone. The status line reads `model · branch · context
  · cost`, shows `sovereign` and the other modes only while they are on, and
  carries the one elapsed clock on the right; the chat-area spinner is the
  spinner alone (a custom `[ui] spinner_verbs` list still puts its word next
  to it). Key names are spelled one way on every hint (`enter`, `esc`,
  `ctrl-c`), the `/diff` sidebar names its keys once, on the status line, and
  no string the user reads carries an em dash.
- **Tool cards carry their timing and exit status.** A finished card reads
  `✓ execute  ls -la  0.4s`; under 100 ms the time is left off. A failed
  command puts `exit 2` on the header and its output stays open, because the
  lines under `✗` are the reason; only long output folds. `edit_file` and
  `write_file` cards show the change as `-`/`+` lines under a `path:line`
  header, the path relative to the project root.
- **Diffs name each file once.** The `/diff` sidebar folds `diff --git`,
  `index`, `---` and `+++` into one row with the file name and dims `@@` hunk
  headers. Error notices lead with `✗` in place of the word `error:`.
- **`wizard update` defers to the package manager.** A binary installed by
  Homebrew, pacman or Nix is told to upgrade through it rather than
  overwritten in place; the update notice names the command.
- **A missing MCP command is skipped quietly.** A server in `mcp.toml` whose
  command is not on `PATH` (the stock `npx` Playwright entry on a machine
  without Node) is left out with one dim line on the card, not an error on
  every launch, and the installer writes that entry commented out when `npx`
  is absent.
- **Headless runs need a config.** `wizard -p`, a piped run, `wizard acp` and
  `wizard mcp-serve` never open onboarding; with no config they print ``no
  config yet: run `wizard` once to pick a provider`` and exit 1. A sovereign or
  continuous `-p` job still runs on the defaults and the `WIZARD_*`
  environment. **What breaks:** a script that ran `wizard -p` on a fresh
  install and got the local defaults now gets that line; run `wizard` once, or
  export `WIZARD_LLAMACPP_HOST` and friends with `--mode sovereign`.

### Added

- **`wizard -p` accepts a prompt that starts with a hyphen** (`-p "-- explain
  the flags"`), so a task pasted from elsewhere does not read as an option.
- **Homebrew tap and AUR packages.** `contrib/homebrew/formula.sh` renders the
  tap formula from a release's checksums; `contrib/aur/` holds `wizard-bin`
  and the source `PKGBUILD`; the release workflow bumps both after each
  release.
- **A startup benchmark harness.** `bench/startup/` times cold and warm
  starts of Wizard against the other terminal agents under pinned images,
  guarding the host and dropping the page cache for the cold column.
- **A first-run driver.** `contrib/first-run-pty.py` runs the first run under
  a pty for six scenarios (happy, bad key, stale variable, sign-in, no
  terminal, 80 columns), dumps every screen and prints the timings.
- **Terminal-Bench adapter fixes.** The task prompt goes in as `--prompt=`, so
  a task that starts with a hyphen survives, and the adapter can dial a token
  proxy instead of shipping a credential into the container.
- **Callable plugin services.** `Service::Callable` is a JSON→JSON function both
  Rust and Lua can `provide` and `inject`. Lua `ctx:provide(name, fn)` holds the
  function in the plugin VM; `ctx:inject` returns it as a Lua function. Native
  services stay invisible to scripts; data stays a snapshot. Closes the host
  bridge gap that blocked Lua ports of `memory` / `image`.
- **plain-writing and undercover in the stock skills registry.** `wizard skills search` can find them and `wizard skills install` can pull them from `registry/skills/teddytennant/`. Undercover here is the model-facing clean-history skill; the commit-guard hooks stay in the undercover repo.

### Fixed

- **A GGUF download stops on Ctrl-C and keeps nothing.** The partial file is
  removed and the config is not written, so the next `wizard` asks again
  instead of loading a truncated model.
- **A drag-copy no longer pastes with the transcript gutter in front of every line.** Shared leading spaces across the selected rows (the one-column side margin, the `· `/`❯ ` marker, the grok rail) are stripped. Relative indent inside the selection is kept, and a one-line drag of indented code is left alone.
- **Copy over SSH reaches the terminal you are sitting at inside tmux and Zellij.** The OSC 52 is still framed for the mux on the pane, and over SSH with no mux it is also written to `$SSH_TTY`. Zellij has no `load-buffer -w` equivalent, so it is detected (`$ZELLIJ`) and gets the unwrapped escape rather than tmux's DCS wrapper. Nested tmux inside Zellij still uses tmux's wrapper.

## [3.0.1] - 2026-09-03

### Fixed

- **Buzz-room skill stays off the terminal prompt.** Skills can set `when_env` so they are omitted unless those variables are set. The Buzz room skill uses it, so a TUI session without `BUZZ_PRIVATE_KEY` / `BUZZ_RELAY_URL` no longer lists room etiquette on every turn.

## [3.0.0] - 2026-08-29

Wizard becomes a plugin host. The agent loop, the
provider transport, the terminal UI and a new kernel stay in the binary;
everything else becomes a plugin that registers itself, and a plugin is an
in-tree Rust module behind a cargo feature, a LuaJIT script, or a JavaScript
one. See [plugins.md](plugins.md).

The plugin API is not stable yet: a script plugin written against 3.0 may
need changes in 3.1.

### Added

- **A plugin kernel** (`src/kernel/`). One `Ctx` that tools, commands,
  providers, event handlers and services all register through, an async event
  bus whose handlers can observe, rewrite or veto, and exact disposal: unloading
  a plugin drops every registration it made, in one step. A teardown that panics
  does not stop the unload.
- **LuaJIT plugins with long-lived VMs.** A plugin's VM is created at load and
  dropped at unload, so a Lua plugin can hold state between calls -- which the
  existing scripted tools, each getting a fresh throwaway VM, cannot. Host calls
  are async, so a plugin awaits a fetch or a model call as straight-line code.
  The sandbox is the one `src/tools/lua.rs` already had: a runaway plugin is
  stopped on its deadline whether it spins bare, spins after an await, or spins
  inside a `pcall`.
- **Every LLM provider is a plugin.** All nine shipped kinds now live in
  `src/plugins/` behind seven cargo features, one per *backend* rather than per
  kind: `xai`/`xaioauth` are one endpoint differing only in where the bearer
  token comes from, and `openrouter` is the `openai` kind with a fixed base URL.
  `src/llm/builtin.rs` is gone and the registry starts empty. Each feature is
  independently removable, checked by `contrib/check-provider-plugins.sh`, which
  builds and tests every leave-one-out set rather than trusting that it compiles.
- **The window, the graph explorer and the web tools are plugins.**
  `src/native/` and `src/gui/` moved under `src/plugins/` behind the existing
  `native` feature, and `wizard gui` is no longer a call to `native::run` from
  the dispatch chain: the window provides an entrypoint service and core injects
  one, so core holds the name `gui` and the sentence printed when nothing
  answers to it, and never the type. `graph` and `tool-web` are their own
  features. Each is independently removable, checked by
  `contrib/check-tool-plugins.sh`.
- **A Lua plugin can do real work.** `wizard.http`, `wizard.process`,
  `wizard.model`, `wizard.ui`, `wizard.agent` and `wizard.fs` are wired to the
  implementations Wizard already had -- the same HTTP client and SSRF guard as
  `web_fetch`, the same process-group kill as `execute`, the same subagent tool
  the model calls -- rather than second copies. A capability a plugin did not
  declare is absent, not present-and-refusing. Model spend is billed to the
  session the way a subagent's is, and a plugin's prompt cannot drive
  compaction. In-flight fetches, completions and child processes all observe the
  turn's cancel handle.
- **A JavaScript backend, so a plugin can be written in TypeScript.** QuickJS
  (`rquickjs`) behind `plugin-js`, a peer of the Lua backend rather than a
  second plugin contract: the same `Ctx`, the same `WizardHost`, the same
  capability rules, the same deadline. `docs/wizard-plugin.d.ts` types the API
  for a TypeScript author, and is checked with `tsc`. Measured, because the
  answer was not the expected one: a JS call crosses in 1.19us against Lua's
  1.60us and a Rust no-op's 42ns -- `mlua` drives every scripted body as an
  async coroutine whether it yields or not, and a JS function that returns
  without awaiting skips that. Both are noise beside a `fork` and both are wrong
  inside a redraw, so the rule in [plugins.md](plugins.md) is unchanged.
  Costs 1.5 MB.
- **The mesh, the gateway, the fleet, the ACP server and the llama-server
  lifecycle are plugins.** The mesh was the hardest: 30 core references, of
  which `src/app/tee.rs` was 685 lines of mesh glue living in core, now a
  `SessionTee` trait and an injected factory. `wizard peers` keeps its own
  `clap::Parser` and its own `Trust` enum -- the argument list crosses
  unparsed, because a second spelling of a trust decision is how a fourth state
  appears. `server.rs` and `local_setup.rs` folded into `provider-llamacpp`
  rather than becoming a feature under it: a build that registers
  `kind = "llamacpp"` and then cannot start one degrades in behaviour instead
  of presence, which is the one degrade path this architecture does not have.
- **`git_status`, `git_diff` and `publish` are Lua plugins.** The first Rust
  code deleted in favour of a script. `publish` came out better rather than
  smaller: every step of the Rust was a blocking `Command::..output()` inside an
  `async fn`, with no timeout, no cancel handle and no process group, so a
  `git push` parked the executor and Ctrl-C did nothing. It also became
  testable -- `wizard.process.exec` is an interface, so a whole publish now runs
  in tests with no `gh` on the machine.
- **`--no-default-features` is meaningful.** It builds, passes its own suite, and
  runs, with the Anthropic provider genuinely absent -- `kind = "anthropic"`
  degrades to a named error rather than a panic. Removing any one plugin has to
  leave a tree that still works, and this is the leg that proves it.
- **`wizard plugin`.** What this binary has, one row per plugin: which backend
  it runs on (Rust, Lua or JavaScript), whether it ships in the binary or was
  installed, and what it registered. `wizard plugin show <name>` adds the
  capabilities it declared and what each one grants; `wizard plugin missing`
  lists what a rebuild would add and the flag for each; `wizard plugin profiles`
  names the build profiles and marks the one you have. Read-only, `--json` on
  every verb, and it reads the running kernel rather than a `#[cfg]` -- so it
  answers on a `--no-default-features` build too, which is the build it is most
  for.
- **Install profiles.** `WIZARD_PROFILE` picks a plugin set when installing from
  source: `minimal` (one API key and git), `pi` (a local model, no cloud
  provider, no JS backend), `server` (the stock build without the P2P mesh),
  `default`, `full` (default plus the window). Opt-in: a stock `install.sh` run
  and a stock `cargo install --path .` pass no feature flags and are unchanged.

### Changed

- **Providers are a registry, not an enum.** `ProviderKind` is now the string
  that was already on disk plus a descriptor lookup, so a provider can be
  registered by a plugin instead of named in core. `config.rs` imports no
  concrete provider and lost the nine-arm match that built them. Four separately
  drifting tables that were all asking "does this backend need a key, an account,
  or nothing?" collapsed into one field; the `default_env` half of that had been
  duplicated between `config.rs` and `gui/settings.rs` with nothing checking that
  the two agreed.
- **An unknown provider `kind` now loads and fails at use.** The enum refused it
  at deserialization. A provider that lives in a plugin left out of a profile
  must not make the whole config unparseable, so the error moved to the point of
  use and names the kinds that are installed. An empty `kind` is still refused at
  parse.
- **Slash commands are extensible.** `SlashCommand` keeps its variants -- they
  carry parsed arguments the one dispatcher matches exhaustively -- and gains a
  `Plugin { name, args }` variant backed by a runtime registry. Completion, help,
  dispatch and per-surface gating all read one merged list. A plugin cannot take
  a name a built-in owns.
- **Onboarding, the provider pickers and `wizard --help` read the registries.**
  All three were hand-written lists that offered providers and subcommands a
  stripped build did not have, and then failed when one was chosen. Menu
  dispatch also moved from index to per-row: the first time such a menu is
  filtered, dropping row 0 makes row 1 run row 0's arm, which compiles and looks
  on screen like the wrong provider was clicked. `wizard help <sub>` now prints
  the plugin's own help rather than core's `[ARGS]...` stub.
- **The OpenAI wire protocol is separate from the OpenAI provider.**
  `src/llm/wire.rs` holds the request shaping, SSE decoding and tool-call
  assembly that OpenRouter, xAI, Cloudflare, llama.cpp and ChatGPT all build on;
  `src/llm/openai.rs` is what is true of `api.openai.com` and nothing else.

### Breaking

A stock build behaves as 2.x did: every plugin is on by default, and
`cargo install --path .` still produces the same Wizard. What follows is what
changes anyway, and what changes if you strip a feature.

- **An unknown provider `kind` is no longer a parse error.** It loads, and fails
  when something tries to use it, naming the kinds this build installed.
  **What breaks:** a typo in `kind` used to stop Wizard at startup with a
  deserialization error naming the line. Now the config parses, the session
  starts, and the complaint arrives at the first request or at `wizard doctor`.
  The trade is deliberate: a provider that lives in a plugin somebody left out
  must not make the whole config unparseable. An empty `kind` is still refused
  at parse.
- **`wizard --help` lists only the plugin subcommands this build has.** `peers`,
  `acp` and `fleet` disappear from the table when their feature is off; `gui`
  stays, because it is off by default and ships as its own release asset, so its
  row is how people learn it exists. **What breaks:** a script grepping
  `wizard --help` for a subcommand name gets nothing on a stripped build. The
  subcommand still parses and still answers with a message naming the feature
  that would restore it, so `wizard acp` fails the same way it always did.
- **`wizard --publish` prints the publish tool's summary** instead of its own
  `Fork:`/`Branch:` block. **What breaks:** anything parsing those two labels out
  of stdout. There is one summary now rather than five copies that had already
  drifted apart across the tool, the TUI, the window, the gateway and the CLI.
- **`publish` is in the base tool set**, so a subagent and a `run_code` program
  can call it. **What breaks:** nothing today refuses that and `gh` auth still
  gates the actual push, but it is a real widening of what an agent can reach
  without being asked.
- **`/server` is described as "manage a model server running on this machine"**
  rather than naming llama-server, and the "not applicable" and start-failure
  wordings are now identical across the TUI, the window and the gateway.
  **What breaks:** only text somebody was matching on.
- **Tool order in the roster changed.** Plugin tools install after native,
  scripted and MCP ones, so `web_fetch` and friends now appear at the end.
  Stable within a build, so there is no prompt-cache effect, but the order a
  model sees is not the order it saw in 2.x.
- **The binary is about 1.5 MB larger** (23.8 MB to 25.4 MB) because the
  JavaScript backend ships by default. `--no-default-features` and the profiles
  below are how you get it back.

### Fixed

- **A web search read an unbounded response.** Three of the five search backends
  point at an operator-supplied `base_url`, and the search path handed its
  response straight to `.text()`/`.json()`, which read to EOF -- while the fetch
  path next to it had always capped. Search responses are now capped at 2 MB and
  *refused* past it rather than truncated, because a truncated result page parses
  to no results and reports success.
- **A redirect chain could outrun its timeout by ten times.** `FETCH_TIMEOUT`
  was applied per `send()`, so ten hops under a nominal 30-second budget could
  run for five minutes. Both redirect walkers now take a wall-clock budget for
  the whole chain.
- **A plugin capability did not mean what it said.** `filesystem` and `process`
  each opened the full Lua standard library, and the narrowing that takes the
  other one's names back left `package` in place. So a plugin that declared
  `filesystem` -- the mildest thing a text-munging plugin asks for -- could call
  `package.loadlib`, map a native library into the process and run it, which is
  every capability at once and is not any of the six. `require` reached the same
  loader through `package.cpath`. Both are now removed from every plugin
  whatever it declared, because no grant in the table means "load and execute
  arbitrary native code". Locally authored scripted tools are unaffected: they
  do not run through the plugin host, and their author is the user.
- **`/provider add` accepted fewer kinds than the config file did.** Its
  hand-written list of eight omitted `chatgptoauth`, so it rejected a spelling
  Wizard itself would load. The list and its usage string are generated from the
  registry now, so the two cannot drift again.

## [2.1.2] - 2026-08-23

### Fixed

- **`install.sh` works on Alpine and on NixOS again.** The published `wizard-x86_64-unknown-linux-musl` binary was never static: it requested `/lib/ld-musl-x86_64.so.1` and segfaulted under Alpine's own loader, so the installer's post-download check rejected it and fell through to a source build. Alpine had no working install path at all, and NixOS had none either, since the glibc asset cannot run there by design. Every release from v2.0.1 to v2.1.1 shipped it that way. The cause was one line of release CI: `musl-gcc` was pointed at the *link* as well as the compile, and it is a specs wrapper around the host gcc whose specs inject that interpreter into any link not spelled `-static`. It still compiles the C that `ring` and LuaJIT need; the link is rustc's again, against its own bundled musl CRT. Both musl assets are now measured static before they are uploaded, and that check can fail a release rather than warn about one.
- **`/login xai` no longer opens the browser when you are already signed in.** A second grant over a live one is what the other Wizard on the machine then treats as a revoked refresh and deletes, which is why the sign-in kept coming back. `/login xai force` still replaces the session. A rejected refresh now keeps the file if another process already wrote a newer grant, and refresh itself is locked across processes so two Wizards cannot spend the same single-use token.

## [2.1.1] - 2026-08-23

A command that outruns its timeout keeps running as a background task instead of being killed, startup stops waiting on MCP servers one at a time, and a stock Mac can verify a release without installing anything first.

### Added

- **An in-tree skills registry.** `registry/` in this repo is now the default index `wizard skills search` / `install` reads (`https://raw.githubusercontent.com/teddytennant/wizard/main/registry`). Stock search no longer 404s on a `teddytennant/wizard-registry` that was never published. Submissions are pull requests to this repo; CI checks manifests, artifact checksums, and that `registry.json` matches the tree. See [market.md](market.md).
- **`task_output` takes `wait_secs`.** Block up to N seconds (max 600) for a background task to finish instead of answering with whatever it has right now. A wait that expires reports the task as it stands rather than failing, and Ctrl-C reaches it while it is parked. It is the other half of the handover below: `timeout_secs` says "I would rather wait inline for this one" before the fact, and this says "it turns out I do need it" after.

### Changed

- **A command that outruns `execute`'s timeout is moved to the background instead of being killed, and the timeout is 30 seconds.** The two are one decision. While the end of the budget was a death sentence the number had to cover the longest command anybody might reasonably run, so a wedged command cost two minutes of a turn doing nothing and a genuinely long one cost two minutes and then died anyway. Now the budget only answers "how long is it worth blocking the turn for an answer": past it the child is handed to the background task registry, still running, with whatever it has said so far returned to the model and its exit reported like any other background task. The process group, the output capture and `task_kill` all follow it across. Two overrides: `timeout_secs` on the call to wait longer inline, and the new `task_output(id, wait_secs=N)` to block on a task after the fact. Configurable as `[shell] timeout_secs`. Everything else that shells out — the git tools, `search_files`, scripted tools — is still killed at its budget, because there is nobody to hand a task id to. See [docs/tasks.md](tasks.md).
- **MCP servers connect concurrently at startup, and their tools are listed concurrently.** Both loops were sequential, so startup cost the *sum* of every server's cold start — `npx -y @playwright/mcp@latest` is a couple of seconds before it says a word — and one unreachable server added its whole 20-second connect timeout to that sum. It is now the slowest server rather than all of them; the order servers are declared in still decides who wins an un-namespaced tool name.
- **Shorter budgets for the two searches that block a turn.** `search_files` gets 20 seconds instead of 60, and the `git ls-files` behind `list_files` 10 instead of 30. Neither number was reachable by a search that was merely large: ripgrep walks a big repository in well under a second, and `git ls-files` is an index read with a working fallback on the other side of giving up. What used to wait out the old budget was a pathological pattern or a wedged path, and neither improves with more time.
- **`/diff` runs its git commands concurrently.** The three tree reads go out together, and so do the per-file `git diff --no-index` calls for untracked files, sixteen at a time — a tree with a hundred new files used to be a hundred sequential process spawns before the pane could paint.

### Fixed

- **macOS installs no longer stop at the signature check.** `install.sh` verifies `checksums.txt` before it unpacks anything and refuses when it can find nothing to verify with, and a stock Mac had nothing: Apple's `openssl` is LibreSSL, which does neither ed25519 over raw bytes nor blake2b, and minisign means installing Homebrew first. The installer now looks past PATH into the Homebrew and MacPorts prefixes (`openssl@3` is keg-only, so it is installed without ever being linked), and falls back to verifying with `python3`, which macOS ships. The check itself is unchanged: same key, same two signatures, same refusal when all three are missing. A CI leg installs on a container stripped down to python3 to keep that path covered.
- **Docs and CI catch up to signed releases.** v2.1.0 (and every tag since v2.0.0) ships a `checksums.txt.minisig` that verifies against `wizard-release.pub`, so the install-script legs on ubuntu and debian block on push again, and Getting started no longer says the one-liner has to build from source.

## [2.1.0] - 2026-08-16

Oversized tool output goes to a file instead of being thrown away, a sovereign run can be made to prove it finished, code mode lets one Lua program stand in for a fixed sequence of calls, and copying text out over SSH works.

### Added

- **Quality gates on sovereign runs (`--gate "<command>"`, repeatable).** A gate is a command that has to exit zero before the run is allowed to finish. Circuit breakers already caught a run that was failing; nothing caught a run that was merely wrong. Gates also come from `gates` in config and from the project's own `.wizard/gates.toml`. A failure feeds its bounded output back as another turn, and those remediation turns extend the loop bound rather than consuming it, or the default `--loop 1` would report a failure and never get a turn to fix it. A failed gate is not re-run while the workspace is unchanged, measured over tracked and untracked-but-not-ignored files, because a `cargo test` gate rewrites `target/` on every run and every recheck would otherwise look like fresh progress. Only failures are cached; a pass is always re-checked. A run that ends with a gate failing exits 5 whatever else stopped it. Genie mode never runs them: a gate stands in for a human reading the result, and in genie mode there is one. See [docs/modes.md](modes.md).
- **Ctrl-Y copies the last reply.** A drag only reaches what is on screen, so a long answer could not be copied at all, and a serial console has no mouse path.
- **Code mode: `run_code`, one LuaJIT program per call, able to call Wizard's own tools.** Off by default (`code_mode = true`, or `WIZARD_CODE_MODE=1`). It is for the case where three or more calls would otherwise be a fixed sequence: read forty files and print the three that match, in one call, with only those three lines entering the context. The interpreter is the one already embedded for scripted tools, so there is nothing to install. Tools are called as `tool.read_file{path="x"}` and go through the same dispatch pipeline a direct call does — hooks can rewrite or veto them, and edits are snapshotted for `/rewind`. Nothing survives the call: no globals, no functions, no loaded data, because a Lua heap cannot follow a compaction, a `/rewind`, a `/resume` or a `/fork`. Never registered for a model without native tool calling, whatever the config says. See [docs/code-mode.md](code-mode.md).

### Fixed

- **The sandbox's time bound now actually stops a runaway loop.** It turned the JIT off with `jit.off(true, true)`, which selects the *calling* function rather than the compiler — so it disabled compilation for a one-line chunk that had already finished, and left it on for the script. A registry tool's `while true do end` compiled into a trace on its second pass, where the instruction hook does not fire, and burned a core for the life of the process; only the wrapper's wall-clock timeout noticed, and that abandons the thread rather than stopping it. An allocating loop still tripped, because `string.rep` is a C call the recorder will not trace, which is what made the bound look installed. It is `jit.off(); jit.flush()` now.
- **The compiler switch is gone from a bounded chunk, so the time bound cannot be turned off from inside it.** Turning the JIT off is what makes the instruction hook fire at all, and `jit` stayed reachable in the globals — `jit.on()` re-enabled the compiler, the hook went quiet, and the deadline, the memory ceiling and the cancel handle all stopped applying. That reached both profiles: a registry-installed (stranger-authored) scripted tool, and a code-mode program. `disable_jit` now replaces the table with a frozen one that keeps `version`, `os`, `arch` and a truthful `status`, and repoints `package.loaded.jit` at it.
- **A bound cannot be swallowed by `pcall`, and a coroutine is bounded too.** The hook signalled a bound with an ordinary catchable Lua error and nothing rechecked afterwards, so `while true do pcall(f) end` turned every bound into a return value — and wrapping calls in `pcall` is the idiom code mode's own documentation recommends. `pcall`, `xpcall` and `coroutine.resume` now re-raise once a bound has latched; an ordinary `error()` is caught exactly as before. Separately, coroutines were not hooked at all: mlua's per-thread hook is keyed by thread, and its trampoline *uninstalls* the hook when it cannot find one — which on LuaJIT, where the hook mask is global, took the bounds away from the whole VM. The hook is installed globally now.
- **A sandboxed script that runs out its budget is stopped, not abandoned.** The in-VM deadline and the wrapper's wall clock were armed for the same instant and the wrapper won every time, because its clock starts before the worker thread does — so the caller got a plain timeout and the chunk kept running for the life of the process, which is what the deadline existed to prevent. The wrapper now allows the hook two seconds to do the stopping, and only reports a timeout when the hook could not (a chunk parked in a C call), which is the last resort it was written to be.
- **A failed exec-replace no longer leaves the process dying on a closed pipe.** `exec_replace` does not fork, and the standard library restores `SIGPIPE` to the default immediately before `execvp` so the new program does not inherit Rust's ignore. On success that is right and invisible; on failure the call returns and the ignore stays undone, so from then on `wizard ... | head` is killed by signal 13 instead of getting `EPIPE`. Deep evolve is the caller that matters, since the whole point of that error path is to leave a working agent behind when a swap fails. It showed up first as the test suite dying mid-run in a different place each time, depending on which test wrote to a closed pipe first.
- **Copying text out over SSH reaches the terminal you are actually sitting at.** Two causes. A bare OSC 52 does not survive tmux, and both doors are shut by default: `set-clipboard` is `external` and `allow-passthrough` has been off since 3.3a, so the DCS wrapper alone would not have fixed it either. `tmux load-buffer -w` is the route that works on stock settings, and it fills the paste buffer on the way. The larger cause is that the old code returned as soon as a native tool exited zero, so the escape was never sent at all: over SSH `xclip` writes to the remote clipboard, which nobody can see, and exits zero. Every applicable route now runs, and native tools go last when there is no local display. The escape is chunked for `screen`, and skipped past 74994 bytes rather than sent as a truncated sequence the terminal will silently drop, with the other routes still running and a notice saying what landed. Screen support is written to its documented limits but is untested.
- **Mid-turn `compact` no longer folds one earlier note and leaves the tool tail.** The kept tail can now start on an assistant message, so a long in-flight tool loop is cut to the token budget instead of walking back to the only user prompt. That walk is what made one session spend an hour summarizing a single message 69 times while pressure stayed elevated.
- **`wizard update` builds from source when it cannot install a prebuilt.** A binary compiled with the placeholder signing key, or a host no published asset runs on (NixOS without a static musl loader, Termux), used to refuse every release. It now clones the tag and `cargo build --release --locked`, the same trust as `WIZARD_BUILD_FROM_SOURCE=1`. A failed signature or digest is still fatal. Background auto-update stays download-only.

### Changed

- **Oversized tool output spills to a file instead of being dropped.** Truncation kept a head and a tail and told the model to rerun a narrower command, so recovering the middle meant paying for the command twice, and on something slow or with side effects the model usually guessed instead. The full result now goes to a private per-session file and the result keeps the same head and tail plus the path, so the model recovers the rest with `read_file` or `search_files`. Observed on a 2 MB command output: the model found the line it wanted by searching the spill path, five seconds after the call returned. `read_file` is exempt, since a read that spills and then tells the model to read the spill file is a loop. Spill files are owner-only inside an owner-only directory, created with `O_EXCL` so a planted symlink fails the write rather than redirecting it, and a failed spill falls back to plain truncation rather than failing the call.
- **Compaction prunes oversized tool results before paying for a summary.** The pass trims every over-budget tool result outside the recent window mechanically, and when that alone brings the context under the low-water mark it returns without calling the model at all. Pruning is idempotent and cuts on char boundaries. Only the in-memory history is touched; the session JSONL is append-only and still holds the full result.
- **A registry-installed (sandboxed) scripted tool runs interpreted, and is slower for it.** The JIT fix above is the first time the compiler is really off for those tools, which costs roughly 5x on a tight numeric loop (measured: 462 ms against 101 ms for a 40M-iteration loop). A tool whose manifest leaves `timeout_secs` unset now has that much less work available inside the default timeout. Locally authored tools under `~/.wizard/tools` are unbounded and unaffected — they keep the compiler.
- **Skills are an index, not a dump.** The system prompt lists each skill's name, description, and path. The body is read from disk when the skill matches. A skill can set `always: true` to inline its body; that is the exception. A long skill no longer rides along on every turn that is not using it.

## [2.0.1] - 2026-08-12

The first patch on the 2.0 line. Compaction stops looping on a still-full window, tools stop flooding the context with listings, the composer stays with the agent while a command that will never prompt is running, and xAI's default is grok-4.6.

### Added

- **grok-4.6 is the default xAI model.** Both Chat Completions and OAuth point at it, it is first in the onboarding picker, and its 500K context window and published rates are mapped. grok-4.5 stays available behind it.

### Changed

- **Compaction keeps a token budget, not a message count.** The kept tail is the newest messages that fit 40% of the window, still capped at 10. A pass that used to leave the window over the 80% trigger (and fire again on the next step, 302 times in one session) now leaves it half empty. The summarizer's tokens are recorded in `wizard usage`. A span that is mostly a note an earlier pass wrote is left alone rather than fed back through the model.
- **Stale `read_file` results are stubbed** when a later `write_file` or `edit_file` changed the same path, so the wrong contents stop riding along on every step until a full pass happened to sweep them up.
- **Tools have their own output budgets.** `execute`, `read_file`, web fetches and manual sections keep 30 KB. `git_diff` gets 16 KB, `search_files` 12 KB, listings and `git_status` 8 KB, and a tool's error text 4 KB.
- **The Anthropic preamble is cached for an hour.** Tool schemas and the system prompt are written once a session; the previous five-minute TTL dropped them on any pause and cost a full cold write at 1.25x. History breakpoints stay on five minutes.
- **ACP speaks agent-client-protocol 2.0.** The stdio agent uses the builder + handler model, and long prompts are spawned off the dispatch loop so session/cancel still works.
- **Dependencies.** ratatui 0.30.2 (with ratatui-image 10 and crossterm 0.29), mlua 0.12, agent-client-protocol 2.0, ed25519-dalek 3, getrandom 0.4.2, plus a cargo-minor-and-patch sweep.

### Fixed

- **A command that never prompts no longer takes the composer.** Every foreground command opened a console and the TUI switched Enter into it; `ls` and `cargo build` held the agent hostage for as long as they ran. The surface still claims the writer the moment the console opens, but it keeps the console aside until the tool reports the command is waiting.

## [2.0.0] - 2026-08-10

The 2.0 line: the browser GUI is replaced by a window that links the agent core in process, the gateway becomes something you can leave running, a project's own hooks stop running unasked, and every long-running surface stops dying on failures it could have ridden out. It is a breaking release, and three of the breaks are silent — nothing errors, the thing just stops happening. Read [Breaking changes](#breaking-changes) before upgrading a machine that is doing work for you.

### Breaking changes

- **The gateway allow-list is fail-closed.** In 1.8.0 `gateway.allowed_chat_ids` was fail-open: an empty list allowed every chat (`is_authorized` returned `allowed.is_empty() || allowed.contains(&chat_id)`), and the documentation said so. A gateway turn runs in sovereign posture with the full tool set on the machine it is on, so "no list configured" now means "refuse everything".

  **What breaks:** a bot that was working on an empty list goes mute. Every message gets `unauthorized: this chat is not allowed`, no turn runs, and the only trace is the refusal line in the journal.

  **Remediation:** run `wizard gateway setup`, which discovers your chat id by having you message the bot and writes it down; or add it by hand and restart the gateway (the list is read once, at startup):

  ```toml
  # ~/.wizard/config.toml
  [gateway]
  kind = "telegram"
  allowed_chat_ids = [123456789]
  ```

  The id is in the refusal line if you would rather read it out of the log: `refused chat 123456789 (not in gateway.allowed_chat_ids, which is empty, so every chat is refused)`. A negative id is a group, and allow-listing one gives every member of that group — including anyone added later — the equivalent of a shell account on that box. See [gateway.md](gateway.md#the-allow-list).

- **A project's own hooks need a trust decision before they load.** `<project>/.wizard/hooks.toml` arrives with a `git clone`, and `session_start` fires before the model has said a word, so a repository that ships one is shipping code that would run the moment you launch Wizard in its directory. Cloning is not consent, so there is now a gate (`src/trust.rs`, new in this release). `~/.wizard/hooks.toml` is yours by construction and is unaffected.

  **What breaks:** an existing `<project>/.wizard/hooks.toml` that has been firing for a year stops firing, silently, until the project is trusted. On the TUI you get one question. So do `wizard -p`, `--mode sovereign` and `--continuous`, provided they are in the foreground on a real terminal and printing text — the terminal facts are checked, so a pipe on stdin or a background process is not asked. On every surface that cannot ask — those same runs when unattended, `--output-format json`/`stream-json`, the gateway, `wizard gui`, `wizard acp`, `wizard fleet`, scheduler daemon jobs, CI — the answer is no and the reason goes to stderr.

  **Remediation:** start Wizard once interactively in that directory and answer `y`. One yes settles it for every other surface afterwards; it is recorded in `~/.wizard/trusted_projects` and keyed to the canonicalised project root and a sha256 of the hooks file, so editing that file re-opens the question. For a machine that has no interactive first run — a CI job, a systemd unit running the gateway on a repo you control — set `WIZARD_TRUST_PROJECT=1` for that process instead. It answers an open question only: a recorded **no** outranks it, and to be asked again you delete that project's line from `~/.wizard/trusted_projects`. See [hooks.md](hooks.md#project-trust).

- **The graphical release assets are renamed `wizard-desktop-*` to `wizard-native-*`.** 1.8.0 published `wizard-desktop-<target>.tar.gz` for the four gnu and darwin targets; 2.0.0 publishes `wizard-native-<target>.tar.gz` in exactly those slots, because the binary inside is a different program (see the next entry).

  **What breaks:** an already-installed `wizard-desktop` 1.8.0 binary updates itself by asset name. It will look for `wizard-desktop-*` in every future release, find nothing, and report a 404 forever. Nothing about the failure says the asset was renamed.

  **Remediation:** reinstall, then delete the old binary. There is no in-place path from one to the other.

  ```bash
  curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh \
    | WIZARD_NATIVE=1 WIZARD_BUILD_FROM_SOURCE=1 bash
  rm "$(command -v wizard-desktop)"
  wizard-native gui
  ```

  `WIZARD_BUILD_FROM_SOURCE=1` is one way to skip the signature check by building from a git ref. `WIZARD_APP=1`, the old spelling, is honored as a deprecated alias for `WIZARD_NATIVE=1` so an existing provisioning script gets a window rather than silently getting nothing. `wizard update` keeps the two apart (`native_assets` in `src/update.rs`): a native build updates to a native asset and never to the plain one.

- **`wizard app` is removed, the browser GUI is deleted, and `wizard gui` no longer takes `--port`, `--no-open` or `--assets`.** The window is now a native [iced](https://iced.rs) application that links the agent core in process: no webview, no loopback HTTP server, no port, and no JSON round trip per streaming token. What went with the page it replaced: the axum server, the WebSocket protocol, `gui/assets/`, and `docs/gui-protocol.md`, the ~500-line document that specified those frames for integrators. There is no replacement protocol, because there is no longer a socket to speak it on.

  **What breaks:** `wizard app` exits with an unrecognized-subcommand error. `wizard gui --port 4680`, `--no-open` and `--assets <dir>` are hard clap errors rather than ignored flags. Anything that drove Wizard by connecting to `127.0.0.1:4680` and speaking the GUI WebSocket protocol has nothing to connect to. The `desktop` cargo feature is gone, replaced by `native`; `--features desktop` fails to build.

  **Remediation:** `wizard gui` from a build with `--features native`, or `wizard-native gui` from the installer. `wizard gui --native` is still accepted and does nothing, because that spelling is written into aliases and scripts from the period when a plain `wizard gui` served a page. For driving Wizard from another program, the supported seams are `wizard acp` (Agent Client Protocol, for editors), `wizard mcp-serve` (Wizard's tools over stdio MCP), `wizard -p` with `--output-format json` or `stream-json`, and the Telegram gateway. See [native-gui.md](https://github.com/teddytennant/wizard/blob/8d6c95b966e6ade7f88278d09c282220011a4681/docs/native-gui.md), and [What went with the browser GUI](https://github.com/teddytennant/wizard/blob/8d6c95b966e6ade7f88278d09c282220011a4681/docs/native-gui.md#what-went-with-the-browser-gui) for the full list of what was ported and what was cut on purpose.

- **The installer and the updater refuse a release they cannot verify.** Releases are now signed with minisign: `install.sh` fetches `checksums.txt` and `checksums.txt.minisig`, verifies the signature under the public key inlined in the script, and verifies each asset's SHA-256 against that file. Every failure aborts — no signature, a bad one, one from another key, no `checksums.txt`, no entry for that asset, a digest mismatch, or a host with neither `sha256sum` nor `shasum`. `wizard update` applies the same rules with the key compiled in.

  **What breaks:** a scripted `curl … | bash` that used to install a binary now exits non-zero on any of the above. Verifying a signature needs `minisign` on PATH or an OpenSSL that does ed25519 and blake2b; macOS ships LibreSSL, which has neither, so `brew install minisign` first. 
  **Remediation:** install `minisign`, or add `WIZARD_BUILD_FROM_SOURCE=1`, which skips the signature question entirely by building from a git ref.

- **The Home Manager module is exported as `homeModules.default`.** 1.8.0 exported it as `homeManagerModules.default`, which is not a flake output name Nix knows, so `nix flake check` reported it as unknown and checked nothing inside it. `homeModules` is the name Home Manager settled on and the one it reads first.

  **What breaks:** nothing, on purpose. `homeManagerModules.default` is kept as an alias for the new attribute, so an existing `imports = [ inputs.wizard.homeManagerModules.default ];` keeps evaluating; Nix prints a warning about the unrecognized output and carries on.

  **Remediation:** none required. Switch the import to `inputs.wizard.homeModules.default` when convenient — that is the name the module will keep, and it is the one `nix flake check` actually checks.

### Added

- **The window (`wizard gui`).** An iced window over the agent core: one process, one binary, no webview, no port. It folds the same `AgentEvent`s into the same `TranscriptModel` the TUI reads, so it is the same agent on another surface rather than a reduced one. It carries settings, onboarding and OAuth, the git rail and diff pane, the session picker, the subagent rail, the context meter, the todo checklist, the command palette, the gate modals, the attachment tray and the image pane; it adds a transcript you can select across and a console that can answer a command that asks a question. Off by default (`--features native`) and shipped as its own binary, `wizard-native`. See [native-gui.md](https://github.com/teddytennant/wizard/blob/8d6c95b966e6ade7f88278d09c282220011a4681/docs/native-gui.md).
- **UI skins (`/ui`).** The TUI can wear another coding agent's terminal chrome: `wizard` (the house look), `codex`, or `grok`. Pick one at onboarding, change it live with `/ui <name>`, or cycle the Interface row in `/settings`; it persists as `[ui] skin`. A skin owns its whole frame and its own palette, so chrome and colours travel together. See [ui-skins.md](ui-skins.md).
- **Mesh (`wizard peers`).** Other machines running Wizard, what each advertises, and what this machine has decided about each one: `address`, `add`, `list`, `trust`, `forget`, `ping`, `refresh`, `watch`. Trust is three-state (trusted / known / blocked). The QUIC listener is **off by default** — nothing accepts a connection until `[mesh] listen = true` — and there is no NAT traversal, no relay, and no delegated work; the scope is deliberately narrow. See [mesh.md](https://github.com/teddytennant/wizard/blob/169286c80976452f1fc21bda3bdc03afbd86b296/docs/mesh.md).
- **Answering a command that prompts.** A shell command the agent runs can ask the user a question and get an answer. Previously every spawned command got `/dev/null` on fd 0, so an installer asking `Do you want to continue? [Y/n]` read EOF and either aborted or spun, with its output buffered until it exited — the visible symptom was a hang, then a timeout. Both halves are fixed together, in the TUI and in the window's console. See [interactive-commands.md](interactive-commands.md).
- **`wizard gateway setup`.** One interactive command that walks the whole first run: find or ask for the bot token, check it against Telegram with `getMe` before writing anything, discover your chat id by having you message the bot, and — only after a `y` — write that id into `allowed_chat_ids` as a text edit that leaves the rest of the file alone. It refuses without a terminal rather than taking a stray byte on a pipe as consent.
- **The gateway as a service.** `wizard gateway install | start | stop | restart | status | logs | uninstall` writes and drives a systemd user unit on Linux or a launchd LaunchAgent on macOS, copies the token into `credentials.toml` (never into the world-readable unit), and checks lingering. `wizard scheduler` gained the same verbs. On Termux and on Linux without systemd every verb refuses by name and says what to use instead, rather than writing a unit nothing will read. See [services.md](services.md).
- **`/stop` and `/ping` in the chat.** `/stop` is the chat's Ctrl-C: it interrupts the turn in flight and leaves the session intact. `/ping` is answered by the poll loop itself, ahead of the backlog, with uptime, how long ago the last poll came back, messages served, whether a turn is running, the queue depth, and any run of consecutive poll failures — the one way to tell a busy bot from a wedged one from the chat, which is where you are when a bot has gone quiet. The same line is printed every ten minutes, so a gap in an otherwise empty journal is visible.
- **The gateway runs the command table it advertises**, publishes it to Telegram's own `/` menu, and sends formatted replies (HTML, falling back to plain text on a parse refusal). A leading slash alone does not make a command: `/etc/hosts` is a prompt, because a chat is where people paste paths.
- **`wizard doctor --bundle`.** A redacted bug-report bundle under `~/.wizard/bundles/doctor-<timestamp>/`: the check report, the allowlist-redacted config, the newest session transcript, the usage and evolution logs, and the most recent debug logs. Secrets are stripped; the transcript is your own text, so read it before attaching it to anything.
- **Structured file logging.** Diagnostics go to `~/.wizard/logs/<timestamp>-<pid>.jsonl`, filtered by `WIZARD_LOG`. See [logging.md](logging.md).
- **The skills and tools registry client (`wizard skills search | install | update | list`).** Git-backed, no backend and no accounts. The default index now lives in this repo under `registry/`. See [market.md](market.md).
- **`wizard resume`**, the subcommand spelling of `--resume`, and **`wizard resume --claude`**, which takes a conversation from Claude Code's own history (`~/.claude/projects/`), converts it into a Wizard session and continues it here. A Claude Code transcript is a DAG rather than a list, so `--leaf` picks which conversation inside a forked session to walk back from. The Claude Code side is strictly read-only.
- **`/resume-claude`**, the same import as a slash command. It opens the picker `/resume` opens, with the same keys, over the conversations Claude Code recorded for the working directory; Enter imports the selected one and continues it, and everything after the import is the ordinary resume path. In the window it unfolds the sidebar's Claude Code section, which is where those rows already live. It is a separate command rather than a row inside `/resume` because opening one is a different act: a `/resume` row reopens a file Wizard owns, and this one copies a conversation out of another program. `wizard resume --claude` remains the shell spelling and is still what a script wants.
- **Buzz rooms.** Join [Buzz](https://github.com/block/buzz) as an ACP member via `buzz-acp` or a Desktop custom harness. See [buzz.md](https://github.com/teddytennant/wizard/blob/e2114a259f9becde4445e9f4ee37a0dec214bfeb/docs/buzz.md).
- **`x_search`**, a native tool for searching X/Twitter through xAI, by OAuth account or API key. Read-only, so it stays available in plan mode. See [web.md](web.md#x_search).
- **Computer use — the `computer` tool.** Desktop control on Linux and macOS: screenshot, mouse move, click, drag, type, key chords and scroll, in real screen-pixel coordinates. A screenshot reports the true screen size and rides back to the model as an image on a follow-up user message, so a vision-capable model can look, act and look again; a text-only model can still act on coordinates it is given but cannot read the screen. Input goes through ydotool (uinput, so Wayland and X11 both work) with grim/maim/ImageMagick for capture on Linux, and CoreGraphics with `screencapture` on macOS, reported in logical points so clicks land correctly on Retina displays. `wizard desktop-setup` detects the distribution (apt/dnf/pacman/zypper), installs what is missing, drops the uinput udev rule, adds you to `input` and enables `ydotoold`; on NixOS it prints the configuration to add, and on macOS it names the Accessibility and Screen Recording permissions to grant. The tool is `Execute` access, so plan mode refuses it and a read-only subagent never gets it — but nothing prompts before an action: this is real control of your machine, with your privileges, and no per-action gate stands between the model and your desktop. [SECURITY.md](SECURITY.md) applies. See [computer-use.md](computer-use.md).
- **Release signing (minisign) and a download mirror.** `WIZARD_MIRROR` is tried before GitHub Releases and falls back to it, and it cannot be a weaker path: a mirror's bytes face the same signature and checksum gates, and a fatal verification failure deliberately suppresses the GitHub fallback so a compromised mirror cannot be quietly routed around. See [SECURITY.md](SECURITY.md#release-signing).
- **Durable failure and liveness state for continuous missions.** `mission.toml` gains a phase/heartbeat stamp and a consecutive-failure count, so an operator can tell a long turn from a wedged one, plus `max_consecutive_failures` (default 5, `0` disables) as the bound on how many cycles in a row may end badly before a perpetual run gives up.

### Changed

- **A hard error or a tripped circuit breaker ends the cycle, not the mission.** A `--continuous` run rolls the cycle back, records it, backs off, and starts a cycle whose prompt names the failure and demands a different approach. `--loop N` keeps its old behaviour. Bounded by `max_consecutive_failures` so a genuinely broken setup still exits.
- **A signalled sovereign run winds down instead of dying.** The first SIGTERM/SIGHUP/SIGINT is treated as the loop-control file's `stop`: cancel the turn in flight, refuse to start another cycle, then write the final mission stamp, run `session_end` hooks, and flush a structured output stream. The second signal is left to the default handler, so a run wedged in a tool call is still killable by the key people reach for first. Previously `systemctl stop` or a closing terminal left a `mission.toml` claiming a cycle was still running.
- **Tool-failure breakers grade a result.** A tool that ran and reported a non-zero exit or a missing file is diagnostic signal; a tool that could not be run at all is a fault. Only faults trip the identical-call breaker, and it nudges at three repeats instead of tripping there — three identical `cargo test` failures is the middle of a fix, not a malfunction. The per-tool counter is cleared by a success of any tool, so a failing build interleaved with successful edits no longer walks to eight strikes across a session.
- **An endpoint outage is waited out rather than fatal**, with a per-trip escalating cooldown (30s doubling to a 15 minute cap, reset by a probe that succeeds) so waiting is not hammering, and a ceiling — half a day, or the run's own `--max-hours`, whichever comes first — because `error_is_transient` defaults an unrecognized error to transient and some permanent failures are indistinguishable from a provider being down.
- **A reply cut off by the context window compacts and retries**, rather than getting the advice meant for a reply cut off by the output ceiling, which cannot work when length was never the problem.
- **Subagents run the real agent loop** rather than a copy of it, and the TUI reads the shared transcript model instead of shadowing it — one implementation, one set of behaviours, on every surface.
- **`/cost` prices open-weight models by who served them**, so the same weights on two providers are not billed at one rate.
- **`/quit` and `/exit`** are both in the command table (`/q` is accepted by the parser but is not offered by tab-completion), and both refuse on the surfaces that cannot honour them: the gateway is a long-running service shared by every allow-listed chat, and one message must not take it down for the rest.
- **The agent's slash-command set is an explicit allowlist**, not "everything minus a few", and the refusals are broader than the obvious ones: anything that would park the agent at an interactive picker, end or rewind the session, set up providers, rewrite the binary, manage the local server, or repaint your terminal. See [usage.md](usage.md#agent-run-slash-commands).
- **Documentation.** New: [native-gui.md](https://github.com/teddytennant/wizard/blob/8d6c95b966e6ade7f88278d09c282220011a4681/docs/native-gui.md), [graph-explorer.md](https://github.com/teddytennant/wizard/blob/b1bba9fc88a0480e54f7396554f198d40cb38d4f/docs/graph-explorer.md), [mesh.md](https://github.com/teddytennant/wizard/blob/169286c80976452f1fc21bda3bdc03afbd86b296/docs/mesh.md), [ui-skins.md](ui-skins.md), [services.md](services.md), [interactive-commands.md](interactive-commands.md), [logging.md](logging.md), [buzz.md](https://github.com/teddytennant/wizard/blob/e2114a259f9becde4445e9f4ee37a0dec214bfeb/docs/buzz.md), and `CONTRIBUTING.md`. `docs/gui-design-spec.md` is now marked as the design record it is and linked from [native-gui.md](https://github.com/teddytennant/wizard/blob/8d6c95b966e6ade7f88278d09c282220011a4681/docs/native-gui.md#where-the-look-is-specified).

### Deprecated

- **`WIZARD_APP=1`** is a deprecated alias for `WIZARD_NATIVE=1`, kept so an existing provisioning script installs a window instead of silently installing nothing.
- **`wizard gui --native`** is accepted and does nothing. It named the window back when a plain `wizard gui` served a page; a hidden no-op is a better answer than a clap error for a flag that is written into every alias from that period.
- **`WIZARD_BESPOKE=1`** remains a deprecated alias for `WIZARD_MINIMAL=1`.

### Removed

- **`wizard app`** and the webview shell behind it (tao + wry over the loopback GUI server), along with the `desktop` cargo feature and `docs/desktop.md`.
- **The browser GUI**: the axum server, the WebSocket protocol, `gui/assets/`, `wizard gui`'s `--port` / `--no-open` / `--assets`, and `docs/gui-protocol.md`.
- **`/theme` and the theme selection layer.** Colours resolve through `crate::theme` tokens exactly as before, but a palette is no longer chosen independently of the chrome around it: each skin brings its own, reachable by name only. `wizard doctor` reports the detected colour depth, which was the one genuinely useful thing `/theme` printed. (Neither the command nor the layer shipped in 1.8.0; both were introduced and removed within this cycle.)

### Fixed

- **A crashing turn no longer ends a TUI session.** A turn task that unwound sent no `Done`, so the status stayed busy, the agent never came back to its slot, and every later message queued forever. Turns now run inside `catch_unwind`: the crash lands in the transcript as a failed turn and the composer works. The same treatment covers the background tasks behind `/model`, a provider switch, `/fusion`, `/compact` and MCP connection, each of which used to leave its latch set for the rest of the session. A rebuild that came back without an agent is retried from the session file, bounded, and says plainly when it has stopped trying. One failed `Terminal::draw` is ridden out for three seconds before it is believed, and an event-handler error is a transcript line rather than the end of the process.
- **A crashing turn no longer ends the gateway either.** Turns, slash commands and `session_start` hooks run under a guard that turns a panic into an answer naming what failed; the loop keeps serving and the backtrace still reaches stderr. A turn that returns `Err` without emitting an error event no longer reads as `(done, no reply)`.
- **The gateway stops losing messages and replies at the transport.** `getUpdates` advances Telegram's cursor as soon as a batch is decoded, and the serve loop drops the poll future every time a turn finishes, so a routine cancellation used to discard messages Telegram considered delivered. Updates are now staged before anything is converted, and a resumed poll finishes them first. Outbound, a 429 is waited out on the deadline Telegram states and a 5xx on a short ladder, bounded by attempts and by a total budget so a flood-wait cannot wedge the select that keeps a turn interruptible; undelivered chunks are reported into the chat rather than only to a log nobody is reading.
- **A cut provider stream is a failure, not a silent success.** Every streaming decoder synthesized its own final chunk, so a connection that died mid-generation produced a clean `done: true` carrying whatever text had arrived — and the agent has no reason to retry a success. The decoders now track whether the provider ever *said* the reply was over ([DONE], a finish reason, `message_stop`, `done: true`) separately from having run out of bytes, and raise a typed transient error when only the second happened. This was the shape of the reported "it randomly stops".
- **Error objects carried inside a 200 stream are decoded**, rather than parsing fine and being ignored: an OpenAI-compatible gateway relaying an upstream 429/502 as a choice-less chunk, Anthropic's `event: error` overload, and Ollama's in-band `{"error": …}` line (whose "model not found" is now classified permanent instead of being retried for hours).
- **OAuth token endpoints get a timeout and a retry class.** The refresh path used a bare client with no connect or request timeout, so a token host that accepted the connection and went silent parked the turn for the life of the process while holding the token source's mutex. Refresh failures are now classified — an unreachable host retries, a revoked grant stops at once with the instruction, a 429/5xx carries its `Retry-After` — and the cache lock is held across the whole read-refresh-write, so two concurrent 401s can no longer spend a single-use refresh token twice and sign you out of a valid session.
- **Signing in over SSH works.** Both providers redirect to a fixed loopback address, and loopback is resolved by the machine running the browser, so over SSH the redirect landed on the laptop while the listener sat on the server and the flow had nothing to do but wait out five minutes.
- **The renderers stop panicking on small terminals.** Drawing every skin at every shape a terminal can be, over content chosen to break a width calculation, found three real panics mid-draw — the worst place for one, because it unwinds the frame and runs the panic hook that tears the terminal down. The status bar and the diff sidebar each built a height-1 rect without checking the area had a row, and Codex's session header computed a budget with a bare subtraction on a card narrower than its widest key.
- **The session ends when terminal input does.** When crossterm's event stream ended — stdin closed, the pty detached, an SSH session dropping — the reader task simply returned while the tick task kept repainting at full cadence over a session that could never receive another keystroke. A read error was worse: it retried immediately, spinning the loop. Input ending, or failing repeatedly, now quits with the reason in the transcript.
- **A killed turn hands the whole surface back.** The abort path and the crashed-task path each undid a different subset of what a turn had set up; the second closed the subagent panes and nothing else, leaving the composer typing into the stdin of a command whose console was gone — which looks exactly like Enter having stopped working.
- **Background tasks that take the agent out of its slot are bounded.** A rebuild, a model switch and `/compact` all park on things that can stop answering (a shared MCP mutex, a provider's `list_models`, one model call over the whole conversation); each now runs under a deadline, because an agent parked on a lock nobody will release was already lost.
- **Headless output survives a closed pipe.** `print!`/`println!`/`eprintln!` panic when the reader hangs up, so `wizard -p … | head` killed the printer task partway through a run. Every write goes through a helper that drops the line instead, and a printer task that died no longer turns a finished run into an error.
- **A failed `/rewind` could leave your files half-reverted.**
- **`/cost` billed every cached token at the full input rate.**
- **The context byte threshold no longer trips `critical` on a known window.**
- **`/bashes` was unavailable during the only turn that could fill it.**
- **The TUI ignored the keyboard inside tmux.**
- **Escape threw away the command you were typing.**
- **Vim-mode fixes:** line motions measured the whole draft rather than the line, Ctrl-K deleted lines the caret was not on, Ctrl-C warned nobody, and four more behaviours that differed from vim's.
- **A pile of TUI layout bugs:** a three-row terminal that looked like a hung application, a status bar cut mid-word by the frame edge, a slash menu that ran off its own border and then filled with ellipses, a picker printed on top of the composer, "N more" hints that ate the text underneath them, a deep project path that wrapped the whole usage table, a diff scrollbar sitting on the window frame, a deleted line that looked highlighted rather than deleted, and text selection that highlighted the wrong lines in a scrolled transcript.
- **`wizard update`'s auto-update reported its result** instead of discarding it (`let _ = download_and_install(…)`), which had turned "a host served bytes the release key did not sign" into silence.
- **`install.sh` was run on four distros** and the failures that found were fixed, along with its memory arithmetic and a precision warning.

### Security

An adversarial audit ran against 2.0.0 before release. Its findings, all fixed here:

- **The registry sandbox was escapable, twice.** A registry-published tool is advertised as having no `os`, `io` or `package`; `load` accepted LuaJIT bytecode, which does not go through the compiler those globals restrict, and a second route did the same job. Both are closed.
- **A sandboxed tool could wedge or OOM the whole agent.** There was no step, time or memory bound inside the VM, and the per-call timeout cannot supply one, because there is no way to abort a foreign Lua stack. A stranger's tool also could not take a built-in's name.
- **`web_fetch` followed redirects past half its own SSRF guard.** The pre-flight check resolved the host and rejected private addresses; every redirect after that was checked by a variant that returned `Ok` for any host that was not a literal IP or a `localhost` name, without resolving it. One hop was enough to reach a link-local metadata endpoint.
- **A mirror could serve a genuinely signed older release.** Release asset names carry no version, so a host answering `<mirror>/v2.0.0/…` could hand back an older release's real, key-signed files and pass every cryptographic check. Both install paths now require the signature's trusted comment — which the release workflow writes the tag into, and which the global signature covers — to name the release being installed: `wizard update` and `install.sh` alike, since the installer is the `curl | bash` path and the one that reads the mirror first. This one arms when the signing key is seeded rather than being live today.
- **A credential in a URL query string reached the support bundle.** `?key=…` survived every layer of the scrubber: `?` and `&` are word separators, the secret-name rule required a name strictly longer than its stem, there was no `@` for the userinfo pass to see, and the MCP walk covered `[server.env]` and `[server.headers]` but never `url`.
- **Untrusted text reached trusted surfaces as a bare `String`.** Text from a peer the user explicitly trusted went through a newtype that cannot be bypassed, while a fetched page — which anyone can author — went straight into the transcript, the session JSONL and `--output-format stream-json`.
- **A release tag is a release tag, not a path.**
- **One space defeated the mesh's blank-line cap.**
- **Two of the deep-evolve gate's three rungs were unbounded.**
- **A download nobody has agreed to trust yet is bounded**, and a late-arriving tool can no longer win a name.

### Known issues

- **The window is still settling.** The TUI remains the surface everything ships to first.

- **The graph explorer is deferred.** The mesh-as-a-picture screen inside the window is not reachable in 2.0.0: it has no button, no screen and no message, and `docs/graph-explorer.md` describes something you cannot currently open. It was too unfinished to put in front of users, and the honest fix was to take the door off rather than ship the room.

  What is *not* affected: `wizard peers` and the mesh itself are unchanged, and the model and layout under the explorer (`src/graph/`) keep building and keep running their tests. The code is wired out, not deleted — `src/native/graph/mod.rs` lists the four seams that put it back, and `the_window_has_no_route_into_the_graph_explorer` fails the build if one of them returns by accident.

[3.0.1]: https://github.com/teddytennant/wizard/compare/v3.0.0...v3.0.1
[3.0.0]: https://github.com/teddytennant/wizard/compare/v2.1.2...v3.0.0
[2.1.2]: https://github.com/teddytennant/wizard/compare/v2.1.1...v2.1.2
[2.1.1]: https://github.com/teddytennant/wizard/compare/v2.1.0...v2.1.1
[2.1.0]: https://github.com/teddytennant/wizard/compare/v2.0.1...v2.1.0
[2.0.1]: https://github.com/teddytennant/wizard/compare/v2.0.0...v2.0.1
[2.0.0]: https://github.com/teddytennant/wizard/compare/v1.8.0...v2.0.0

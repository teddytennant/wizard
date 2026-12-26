# Permissions and settings

Wizard runs the model's tool calls without asking. A file edit, a shell command, `rm -rf`, a push: each runs the moment the model calls it, as the user who started Wizard, in the terminal UI, in every look, over ACP and headless. That is the default and it is deliberate. Permissions are an option you turn on.

To be asked first:

- `wizard --permission-mode default` for one run: file edits, commands, the web and MCP tools ask before they run.
- `mode = "default"` under `[permissions]` in `~/.wizard/config.toml` to make that every run.
- Shift+Tab in the terminal UI, for the session. Its first stop (`ASK` in the status line) turns the same mode on; Shift+Tab again moves on to plan mode and puts the session's own mode back. In the wizard look it cycles ask, accept edits, plan, then ask again, as Claude Code does, and permissions stay on for the rest of the session. The claude look steps through the same modes once permissions are on.

Every look shows the prompt once prompts are on. Nothing is checked, prompted or refused until you pass `--permission-mode`, `--allowedTools` or `--disallowedTools`, set `[permissions]` in `config.toml`, or put a `permissions` block in `~/.wizard/settings.json`, `.wizard/settings.json`, a file given to `--settings`, or a managed settings file. A `permissions` block in a Claude Code file (`~/.claude/settings.json`, `.claude/settings.json`, `.claude/settings.local.json`) is read but does nothing on its own; once you have opted in, those files' rules apply too. `"permissions": {}` in `~/.wizard/settings.json` is enough to opt in. When such a file has `deny` or `ask` rules that are not in force, Wizard says so once at the start of a session and once on stderr of a headless run, and `wizard doctor` and `/permissions` say it every time.

Prompts and rules read what a call says, not what it does: a script that deletes files looks like any other script. They are not a sandbox. For work you do not trust (an unfamiliar repository, instructions pasted from somewhere, a long run nobody is watching) run Wizard in a container or a virtual machine that holds only the files and credentials the task needs. [SECURITY.md](../SECURITY.md) says what is and is not protected.

Rules live in three lists, `deny`, `ask` and `allow`, under `permissions` in a settings file, in `[permissions]` in `config.toml`, or on the command line.

## Rule syntax

A rule is a tool name, optionally followed by a specifier in parentheses.

| Rule | Matches |
|------|---------|
| `Bash` | every shell command |
| `Bash(git diff:*)` | `git diff` and anything after it (`git diff --stat`), but not `git difftool` |
| `Bash(npm run * --fix)` | `*` matches any text, spaces included |
| `Bash(ls)` | exactly `ls` |
| `Read(./secrets/**)` | reading or searching anything under `secrets/` |
| `Edit(src/**)` | writing under `src/` with any of the edit tools |
| `Write`, `Glob`, `Grep` | the single tool of that name |
| `WebFetch(domain:example.com)` | fetching from one host; `*.example.com` covers subdomains |
| `mcp__github` or `mcp__github__*` | every tool of an MCP server |
| `mcp__github__create_issue` | one MCP tool |

Wizard's own tool names work too (`execute`, `read_file`). The Claude names map like this: `Bash` is `execute`, `Read` is `read_file` (and covers `list_files` and `search_files` for path rules), `Write` is `write_file`, `Edit` is `edit_file` and also covers `write_file` and `apply_patch`, `Glob` is `list_files`, `Grep` is `search_files`. An MCP tool `server__tool` is `mcp__server__tool`.

Path patterns follow gitignore rules with these anchors: `//path` is the filesystem root, `~/path` is your home, `/path` is the project root, and `path` or `./path` is the working directory. A bare name such as `.env` matches at any depth. A pattern that names a directory covers what is under it. In a `deny` or `ask` rule a relative pattern like `src/**` also matches at any depth (`app/src/x.rs`); in an `allow` rule it does not. `..` is folded away before matching, so `src/../secrets/a` is still `secrets/a`.

For shell commands:

- A compound command (`a && b`, `a | b`, `a; b`, newlines) is split. A `deny` or `ask` rule applies if **any** piece matches, including pieces inside `$(...)` and backticks, and past leading `VAR=value` assignments, quotes, backslashes, redirections, `case` patterns and wrappers such as `timeout`, `nice`, `setsid`, `stdbuf`, `flock`, `chrt`, `xargs` and `sudo`, so `>log "rm" x` is `rm x` to them. They also read `/bin/rm` as `rm`, and look inside what `eval` or a shell's `-c` is handed, so `bash -c "rm x"` is caught too, as is what a here-string feeds a shell, what `find` runs with `-exec`, `-execdir`, `-ok` or `-okdir`, the body of a shell function and what `trap` is given to run. Comments and here-documents are text, unless the line hands the document to a shell. When a command cannot be read to the end (an open quote or here-document, say) and there is a `deny` rule for some commands, it is refused with a request to write it more simply; with an `ask` rule it asks. An `allow` rule applies only if **every** piece is covered, and never to a command Wizard cannot split cleanly (an unclosed quote, a trailing `&&`).
- Read-only commands (`echo`, `ls`, `cat`, `grep`, `git status`, `git diff` and a few more, without redirection) need no `allow` rule even in `dontAsk` mode, so `touch x && echo done` needs a rule only for `touch`. This matches Claude Code.
- A command an `allow` rule covers that redirects output into a file (`>`, `>>`, `>|`, `&>`, `2>`, `<>`) runs unasked only if an edit of that file would, so under `acceptEdits` `Bash(echo:*)` lets `echo hi > notes.txt` run and asks about `echo hi > ../notes.txt`. A file under `.git` needs an `Edit` rule that names it, and a target that takes an expansion to know (`> $OUT`) asks. `/dev/null`, `/dev/stdout`, `/dev/stderr` and `2>&1` write no file. A rule that has a `>` in it, or one for all of `Bash`, covers the redirection too. `Edit`, `Write` and `Read` deny and ask rules with a path apply to the files a command redirects output into, except under `bypassPermissions`. They do not apply to what a command reads: `cat .env` and `cat < .env` get past `Read(.env)`, and Wizard has no process sandbox to stop them. `tee file` is an argument like any other, so it needs no rule of its own.
- Rules match command text, not programs. `Bash(rm:*)` does not stop `python -c 'import os; os.remove(...)'`, `find . -delete`, `ssh host rm x`, a script piped into a shell (`echo rm x | sh`, `bash <(echo rm x)`) or written to a file and run, or a command named by a variable (`$RM x`). Enforcement that must not depend on spelling belongs in a `pre_tool_use` hook.

A `Read` deny on a path also stops the edit tools on it.

## Evaluation order

1. `deny` rules. First match refuses the call, whatever else says.
2. `ask` rules. A match means the call needs approval, **even in `bypassPermissions` mode**.
3. The permission mode (below).
4. `allow` rules, where the mode needs them.

Specificity does not matter; an `allow` rule cannot carve an exception out of a `deny`. Hooks run first and cannot get around this: a `pre_tool_use` hook can deny, and can ask, but its `allow` does not override a deny or ask rule.

## What "ask" does

A call needs approval when an `ask` rule matches it, when a `pre_tool_use` hook says `ask`, or when the mode asks about that kind of call (below). It then goes, in order, to:

1. `permission_request` hooks (see [hooks.md](hooks.md)). A hook that answers `{"behavior": "allow"}` lets the call run; `deny` refuses it. The payload carries `tool_name`, `tool_input`, `reason` and `permission_suggestions`, the rules the prompt would offer to save.
2. Whoever is at the surface:
   - **The terminal UI** (the wizard look, the default) puts the call above the composer with numbered answers: *allow*, *always allow ...* when there is a rule to remember, and *deny*. Number keys, arrows and Enter pick. *deny* (`3`, or `2` when there is nothing to remember) and Esc refuse the call at once and end the turn, so the next message is yours. To say why, press Tab first, type the reason and press Enter: the call is refused, the model reads the reason and carries on. Esc there goes back to the answers. Keys that arrive as the question appears, or while you are writing a message, do not answer it. A refused call shows as `denied`, with the reason under it.
   - **The screen built into `wizard`** (under `wizard agents`, `--completion-review` and `--no-completion-review`, for the codex look without its own binary, and when a look's binary is missing) draws Claude Code's dialog: *Yes*, *Yes, and don't ask again for ...*, and *No, and tell Wizard what to do differently*. An edit shows its change as a numbered diff against the file, with the lines around it; a new file shows every line that fits and says how many more there are. Number keys, arrows and Enter pick. Choosing the third opens a line for what to do instead. Enter with something typed sends it to the model, which carries on. Enter with nothing typed, or Esc, refuses the call and ends the turn, so the next message is yours. An edit that cannot apply (its `old_string` is not in the file) is never asked about: the model gets the tool's error. Keys count only once the dialog has been on screen for half a second with nothing typed, and a paste never answers it, so what you were typing into the composer when it opened cannot approve anything. A refused call shows as `denied` in the transcript, not as a failure. For a file edit the second choice is *Yes, allow all edits and file commands during this session*, which switches the session to `acceptEdits`. For a command it is a rule for the command (`git commit:*`, `cargo test:*`), for `WebFetch` the domain, for an MCP tool the tool. A destructive command, and any `rm`, is offered itself and nothing wider (`rm -rf build`, not `rm:*`), for the session only. So is a command that runs another (`sudo`, `env`, `timeout`, `xargs` and the other wrappers, a shell, `eval`, `ssh`, an interpreter such as `python` or `node`, `find -exec`): the rule is its exact text, never `sudo:*` or `bash:*`. Wizard adds the rule to the ones in force and, unless it is for the session, writes it to `.claude/settings.local.json` in the project (`.wizard/settings.local.json` when the project has a `.wizard/` and no `.claude/`), keeping every other key in the file. The option says which.
   - **ACP clients** (`wizard acp`, the looks, the GUI) get a `session/request_permission` on the tool call, with allow once, allow always (when a rule is on offer) and reject options. A reject ends the turn, unless a reason goes back with it. Every look puts it to you: the claude, codex, opencode and wizard looks in their own dialogs, and the pi and grok looks, whose originals have none, as one line (`? run rm -rf build  y yes · n no`, with `a always` when a rule is on offer). A key or paste that arrives in the first half second answers nothing, and Esc is no.
   - **Headless runs, the gateway, fleet runs and subagents** have nobody to ask, so the call is refused.
3. A refusal tells the model why. If a mode was named, the text is Claude Code's: `Claude requested permissions to write to /path, but you haven't granted it yet.`, `Claude requested permissions to use WebFetch, but you haven't granted it yet.`, `This command requires approval`, `This Bash command contains multiple operations. The following parts require approval: ...`. Otherwise (an `ask` rule and no mode named) it says no one was available and points at an allow rule or a hook. A *No* from the dialog reads `The user doesn't want to proceed with this tool use. The tool use was rejected ... STOP what you are doing and wait for the user to tell you how to proceed.`, with what you typed in its place when there is something.

Esc, Ctrl-C or `session/cancel` on a waiting prompt refuses it and ends the wait.

A subagent cannot show a dialog, so a call it makes that needs approval is refused. Give the subagent an `allow` rule for what it should do.

## Modes

Set with `--permission-mode`, `permissions.mode` in `config.toml`, or `permissions.defaultMode` in a settings file.

| Mode | Behavior |
|------|----------|
| `default` | Not named: anything no rule objects to runs, which is Wizard's long-standing behavior. Named (`--permission-mode default`, or `permissions.mode` or `defaultMode` set to `default`): Claude Code's. Read-only tools and read-only commands run; file edits, other commands, the web, MCP tools, `run_code`, `Monitor`, `Workflow`, `generate_image`, `computer` and the cron and wake-up tools ask. The todo list, questions to you, subagents and task control never ask. |
| `acceptEdits` | File edits inside the project run, and so do `touch`, `mkdir`, `rm`, `rmdir`, `mv`, `cp` and `sed` on paths inside it. Edits and those commands on paths outside the project, a `cd` next to a write, and every other command or side effect ask. |
| `plan` | Starts the session in Wizard's plan mode (the same as `--plan`): read-only tools and read-only commands (`ls`, `pwd`) run, writes are refused with `Cannot write to <path> while in plan mode`, and the plan is put to you with `exit_plan`. After you approve it the session carries on in `default` with Claude's prompts on. |
| `dontAsk` | Read-only tools and calls an `allow` rule names run. Everything else is refused, without asking. |
| `bypassPermissions` | Nothing is checked except `deny` and `ask` rules. |
| `auto` | Asks about the same calls `default` does, but a short model call answers instead of you. See [Auto mode](#auto-mode). |

Modes accept `acceptEdits`, `accept-edits` and `accept_edits` alike.

### Auto mode

`auto` is opt-in like every mode here: nothing changes until you pass `--permission-mode auto`, set `permissions.mode` in `config.toml` or `permissions.defaultMode` in one of Wizard's own settings files, or pick it from a client's permission selector. A project that is not trusted cannot turn it on.

The rules and hooks come first, as in `default`. `deny` rules refuse, `ask` rules ask, a `PreToolUse` hook that says `ask` asks, and none of those reach the judge. Read-only tools, read-only commands and anything an `allow` rule covers run. The calls `default` would ask about (file edits, other commands, the web, MCP tools, `run_code`, `Monitor`) go to the judge instead of to you.

The judge is one call to the model the session is using, with a cap of 96 tokens on the answer and 30 seconds to give it. It is shown your latest request and the one tool call, quoted as data, and answers `ALLOW` or `DENY: <reason>`. It asks to allow only what plainly serves the request: a call that deletes what you did not name, sends data off the machine, runs unreviewed code, changes credentials or settings, or has nothing to do with the request is denied.

- **Allow** runs the call.
- **Deny** refuses it. The model reads `Auto mode refused <tool> ...: <reason>. The user has not approved this call.` as the tool result and can take another route.
- **No answer** falls back to asking, as `default` does: an unreadable reply, a provider error, a timeout, no model client, or no request on record (a hook-only run that never submitted a prompt). With nobody to ask, which is every headless run, subagent and fleet run, that is a refusal in Claude Code's words. The judge never lets a call through by failing.

A `PermissionRequest` hook or `--permission-prompt-tool` sees only the calls the judge could not decide. A hook's `allow` on `PreToolUse` runs the call without the judge.

The judge costs one small request per judged call and sees the same provider, key and model as the session. It is a second opinion on your request, not a sandbox: a command's effects are judged from its text, as the rules are. Put hard limits in `deny` rules and hooks.

ACP clients (the claude look, the GUI, editors) see a `permission_mode` config option, category `mode`, only while permissions are on. Its values are `default`, `acceptEdits`, `auto`, `dontAsk` and `bypassPermissions`. Plan mode stays Wizard's own switch (`/plan`). Setting it applies to that session only, and a model switch keeps it.

Checked against Claude Code 2.1.314 with a mock API (`-p` runs, which cannot ask and so refuse; the refusal texts above are its tool results). Its `default` refused writes, `touch`, `curl` and `WebFetch` and ran `ls` and `Read`. Its `acceptEdits` ran `touch`, `mkdir`, `mv`, `cp`, `rm` and `sed -i` in the project and asked for `touch /tmp/x`, `git commit`, `cd d && touch q` and a write outside the project. Its `dontAsk` refused anything no `allow` rule names, an `ask` rule still asked under `bypassPermissions`, and `plan` answered a write with `Cannot write to <path> while in plan mode.` while `ls` ran. Wizard matches all of that. Two differences stay: in `-p`, Claude's plan mode hands every other command to its classifier, where Wizard refuses it; and Claude's `acceptEdits` also lets a redirection such as `echo hi > z.txt` write inside the project, which Wizard still asks about.

A mode named only in a Claude Code file does not count. If your `~/.claude/settings.json` says `"defaultMode": "default"`, Wizard still runs everything until you opt in; name the mode with `--permission-mode` or in `~/.wizard/settings.json` to turn prompts on.

## Command-line flags

```
wizard --permission-mode dontAsk --allowedTools "Bash(git diff:*)" Read
wizard --disallowedTools "Bash(rm:*)" "Edit(.env)"
```

`--allowedTools` adds `allow` rules and `--disallowedTools` adds `deny` rules, for that run only. Arguments are separated by spaces or commas; spaces and commas inside parentheses stay in the rule. Both are accepted as `--allowed-tools` and `--disallowed-tools` too.

## Settings files

Wizard reads the keys it can act on from Claude Code's settings files, lowest precedence first:

1. `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`)
2. `~/.wizard/settings.json`
3. `<project>/.claude/settings.json`
4. `<project>/.wizard/settings.json`
5. `<project>/.claude/settings.local.json`
6. `<project>/.wizard/settings.local.json`
7. `/etc/claude-code/managed-settings.json` and `/etc/wizard/managed-settings.json`

Then `[permissions]` in `config.toml`, then the command line. Lists (`permissions.allow`, `ask`, `deny`, and hooks) are concatenated across all of these. Single values and individual `env` entries are won by the later layer.

| Key | What Wizard does with it |
|-----|--------------------------|
| `permissions.allow`, `ask`, `deny` | The rules above. |
| `permissions.defaultMode` | The permission mode. |
| `hooks` | Hooks, see [hooks.md](hooks.md#claude-format-hooks). |
| `env` | Added to the environment of every command Wizard runs: the `execute` tool, background tasks, hooks. |
| `model` | Only from `~/.wizard/settings.json` and read at startup. A Claude model id means nothing to a Grok or local provider, so a shared `.claude/` file cannot choose Wizard's model. |
| `disableAllHooks` | Turns off every hook that came from a settings file (not `hooks.toml`). |
| `statusLine` | Drawn by the looks that have a status line. |
| `outputStyle` | Read and kept, but Wizard's interface does not draw it yet. |

| `permissions.additionalDirectories`, `additionalDirectories`, `--add-dir` | Directories that count as inside the project for `acceptEdits`. A project that is not trusted cannot add any. |
| `permissions.disableBypassPermissionsMode` | `"disable"` turns a named `bypassPermissions` mode into `default`. |
| `sandbox` | With `enabled: true`, `filesystem.denyRead` and `denyWrite` become `Read` and `Edit` deny rules and `network.deniedDomains` become `WebFetch(domain:...)` deny rules. They turn the permission engine on but add nothing else, so every other call still runs. They cover the file tools and `web_fetch`; a shell command can still read what a deny rule hides, because Wizard has no process sandbox. `/sandbox` lists them. |
| `allowManagedPermissionRulesOnly` | Managed settings only: rules from every other file and the allow rules of `--allowedTools` are dropped. |

Keys that are not listed are ignored; `docs/claude-code-parity.md` says why for each.

### Trust

A project's settings files can carry hooks and `env`, which run code, so they go through the same [project trust](hooks.md#project-trust) decision as `.wizard/hooks.toml`. A settings file with none of `hooks`, `env`, `statusLine` or a helper-command key is just data and is not gated.

Until a project is trusted, its settings files still contribute `deny` and `ask` rules, and a `defaultMode` of `plan` or `dontAsk`, because those can only make Wizard stricter. Their `allow` rules, `env`, hooks and a looser `defaultMode` are ignored. Your own `~/.claude/settings.json` and `~/.wizard/settings.json` are always read.

## A file that cannot be read

A settings file that is not valid JSON, or cannot be opened, is left out whole. So is one rule or list inside a valid file that Wizard cannot understand. Either way Wizard names the file (with line and column for a JSON error) on stderr under `-p`, in the TUI, and in `wizard doctor`.

A lost `deny` or `ask` rule in your own files (`~/.claude`, `~/.wizard`, `[permissions]` in `config.toml`, `--settings`) or an administrator's stops a headless run or the gateway before it starts, since nothing is there to ask. A Claude Code file whose rules are not in force (see above) never stops a run over one rule in it; a file that is not valid JSON still does, because its hooks would have run. The TUI opens and shows it as an error. A project's files only warn, so a broken file in a repository you cloned does not lock you out of it; the rules in that file are not in force until it is fixed.

A `--settings` value that cannot be read or parsed, or a `--disallowedTools` rule that does not parse, is a usage error (exit 2).

# Claude Code parity

Which Claude Code tool, subcommand, flag, slash command, setting, environment variable and `.claude` file
Wizard answers to, under what name, and what is missing. A prompt, skill or script written for Claude Code
should find the thing it names.

The `claude` look mentioned below is an optional terminal client. Install it from
[wizard-clients](https://github.com/teddytennant/wizard-clients) and select it with `/ui claude`.
Wizard's Claude Code compatibility works without that look.

Everything here was compared against Claude Code 2.1.314, run from an isolated `HOME` and
`CLAUDE_CONFIG_DIR` with no login: its `--help` output, the slash menu of an interactive session,
`claude mcp serve` for tool schemas and results, and `claude -p` turns against a scripted fake Messages server.

Statuses: **present** is the same name with Wizard's own implementation; **alias** is the same job under
Claude Code's name or a Wizard spelling; **new** was missing and is added; **partial** is added with a stated gap;
**ignored** is accepted so a script or settings file written for Claude Code keeps working, and changes nothing;
**missing** is not built, with the reason.

## Tools

Wizard's own tools keep their names and stay the defaults. The Claude Code names are added on top
(`src/tools/compat/`), take Claude's argument names, and are advertised by name only until `tool_search` loads
them, the same way MCP tools are under the default `safe` token profile. The `stock` profile defers nothing, so
it registers none of them. A name an MCP server or a scripted tool already took is left alone.

| Claude Code | Wizard | Status | Notes |
| :- | :- | :- | :- |
| `Agent` | `spawn_subagent` | alias | `subagent_type` `general-purpose`, `Explore` and `Plan` run the built-in `worker`; other values name a subagent definition. `model`, `effort`, `name`, `isolation`, `mode`, `team_name` are accepted and ignored. `run_in_background` is an addition. |
| `AskUserQuestion` | `interview` | alias | Option labels are kept; descriptions and `header` are dropped; `multiSelect` is noted in the question text. An answered set comes back in Claude's wording (`Your questions have been answered: "Which?"="A". ...`). |
| `Bash` | `execute` | alias | Output as Claude lays it out: stdout and stderr merged, `Exit code N` first on a failure, `(Bash completed with no output)` for silence. `timeout` is milliseconds, rounded up to whole seconds, capped at 600, and kills the command with `Exit code 143` and `Command timed out after Ns`. Without a `timeout`, a command past the foreground budget moves to a background task instead of being killed. `run_in_background` starts a task that `task_output` and `TaskStop` reach by name. A result past the output cap is cut to its head and tail, with a spill file when the session has one (Claude keeps only the first 2KB). `description` and `dangerouslyDisableSandbox` are ignored. |
| `CronCreate`, `CronList`, `CronDelete` | none | new | Backed by `wizard schedule daemon`. A job is an entry named `cron-<id>` in `~/.wizard/schedule.toml` that fires a headless session in the project directory, not a prompt inside the live session. Every job is persisted, so `durable` changes nothing. Recurring jobs expire after 7 days; `recurring: false` fires once and deletes itself. Each run is capped at 1 hour. The result warns when no scheduler daemon holds the lock. See [Scheduler](scheduler.md). |
| `Edit` | `edit_file` | alias | `replace_all`, the uniqueness error and the same-string error use Claude's wording. An empty `old_string` creates a file that is missing or empty. No read-before-edit rule. |
| `EndConversation` | none | partial | Posts a notice and tells the model the conversation is over; the session stays open for you. Claude's version ends the session server side. |
| `EnterPlanMode` | `/plan` | new | Sets the plan-mode flag; no approval dialog. Plan mode refuses writes with `Cannot write to <path> while in plan mode` and runs read-only commands such as `ls`. In `-p`, Claude sends every other command to its classifier; Wizard refuses them. |
| `ExitPlanMode` | `exit_plan` | alias | `plan` is required (Claude Code reads its plan file instead). `allowedPrompts` is ignored. |
| `EnterWorktree`, `ExitWorktree` | none | new | Worktrees live in `.wizard/worktrees/<name>` on branch `worktree-<name>`, from `HEAD` (Claude branches from `origin`). The session's `cwd` is swapped for every later tool call; the system prompt still names the starting directory. `remove` refuses when there are uncommitted files or commits not on the original branch, unless `discard_changes` is true. A worktree entered by `path` can be left with `keep` but never removed. |
| `Glob` | `list_files` | new | ripgrep `--files --glob` semantics, oldest first by mtime, capped at 100 with a truncation line, dotfiles included, `.gitignore` not applied, absolute patterns split at their static prefix. Falls back to a directory walk without `rg`. Claude Code 2.1.314 does not offer it on Linux or macOS. |
| `Grep` | `search_files` | new | `output_mode`, `-A`/`-B`/`-C`/`context`, `-n`, `-i`, `type`, `glob`, `head_limit` (default 250, 0 for all), `offset`, `multiline`; numbers and booleans may arrive as strings; `file_path` is accepted for `path`. Falls back to `grep -E` without `rg`, which cannot do `multiline` or `type`. |
| `ListAgents` | `subagent_status` | partial | Running background subagents of this session, and `main` for a subagent. No other sessions, teammates or cloud sessions. |
| `ListMcpResourcesTool`, `ReadMcpResourceTool` | none | new | `resources/list` and `resources/read` on the connected servers, registered when any server is up. The list is a JSON array of `{name, uri, description, mimeType, server}` (keys in alphabetical order); a read is `{"contents":[{uri, mimeType, text}]}`. Unknown servers and URIs get Claude's error text. |
| `LSP` | none | new | A real client. The first call for a file starts the language server for its extension (`rust-analyzer`, `pyright-langserver`, `basedpyright-langserver`, `pylsp`, `typescript-language-server`, `gopls` or `clangd`, whichever is on `PATH`, or a server named in `.lsp.json` in Claude's plugin format, project first, then `~/.wizard/lsp.json`), waits up to 45s for indexing, and keeps it for the session. `goToDefinition`, `findReferences`, `hover`, `documentSymbol`, `workspaceSymbol`, `goToImplementation` and the three call-hierarchy operations take Claude's input schema and answer in its wording. Changes on disk are sent to the server before each call. With no server for the file type it says which one to install. A server that dies says why, with the tail of its stderr. |
| `Monitor` | `execute` with `run_in_background` | new | A background task whose stdout lines are put into the conversation at the top of each step, batched, capped at 100 lines per batch and stopped at 5000 events. `timeout_ms` defaults to 5 minutes, capped at 30. Events arrive between steps and do not wake an idle session. The `ws` source is refused; use `websocat` in a command. `TaskStop` and `task_kill` stop it. |
| `NotebookEdit` | `edit_file` | new | Edits by cell id (or `cell-N`): replace, insert after, delete. New ids are 8 hex digits, only for nbformat 4.5 and later. Replacing a code cell clears outputs. Written with Jupyter's one-space indent. |
| `PowerShell` | `execute` | partial | Registered only where `pwsh`, `powershell` or `powershell.exe` is on `PATH`. The script is passed as `-EncodedCommand`. `PowerShell(...)` rules use the shell-command matcher, which splits on `;`, `&&` and `\|` and knows no other PowerShell syntax. Not tested on Windows. |
| `PushNotification` | none | partial | A session notice every surface renders, plus `notify-send` or `osascript` when present. No phone push; the result says so. |
| `Read` | `read_file` | alias | `offset` is the 1-based start line, `limit` a line count. A `.ipynb` renders as `<cell id="..">` blocks. Lines are not numbered, so models do not copy the gutter into `old_string`. Returns plain text, not Claude's `{type, file}` JSON. `pages` and `allow_large` are accepted and ignored. |
| `RemoteTrigger` | none | partial | Claude's schema (`action`, `trigger_id`, `session_id`, `cursor`, `body`, the eight actions, the `HTTP <status>` reply frame) over triggers that run on this machine: a scheduler entry `trigger-<id>` or a bearer-token webhook on `wizard schedule trigger serve`, each started as a headless session. Fires only while the machine is on and, for schedules, `wizard schedule daemon` runs. No GitHub-event sources. The webhook token is never in a reply. See [cloud equivalents](cloud-equivalents.md). |
| `ReportFindings` | none | partial | Validates the shape (max 32, required fields) and returns the ranked list as text. There is no review panel to render it in. |
| `ScheduleWakeup` | none | new | One-shot scheduler entry `wakeup-<id>` at now plus the delay (clamped to 60 to 3600 s, rounded up to a whole minute), replacing the last one for the directory. `stop: true` cancels it. Fires a headless session, not this one. |
| `SendFeedback` | none | partial | Writes the text to `~/.wizard/feedback/feedback-<time>-<pid>.md` and says nothing was sent. |
| `SendMessage` | `subagent_message` (main to a background subagent) | partial | To `main` from a subagent, or to a running background subagent by `agent:<id>` or name, delivered at the recipient's next step. No teammates or other sessions. |
| `SendUserFile` | none | partial | Checks the file and shows its path and caption as a session notice. Nothing is copied to a device. |
| `Skill` | skills in the system prompt | new | Loads a skill's body by name from the same roots, with `args` appended. Unknown names get a "did you mean". |
| `StructuredOutput` | none | partial | Given only to a workflow agent started with `agent(prompt, {schema})`. A wrong shape comes back as an error to fix; five bad calls fail the agent. |
| `SubagentHandback` | none | partial | A subagent calls it with `report`, which becomes its result in place of its last message; the model is told to stop calling tools. It does not force the run to stop. |
| `TaskCreate`, `TaskGet`, `TaskList`, `TaskUpdate` | `todo` | new | A numbered board with `blocks`/`blockedBy`, `owner` and `metadata`; every change is mirrored into the `todo` list the terminal UI draws, `activeForm` included. A `todo` write does not touch the board. A missing task answers `Task not found`. |
| `TaskOutput` | `task_output` | present | Claude Code removed it in 2.1.277. |
| `TaskStop` | `task_kill`, `subagent_kill` | new | Stops a shell task or Monitor by number; `agent:<n>` or a name reaches a background subagent. |
| `TodoWrite` | `todo` | alias | `activeForm` becomes the item's optional `active_form`, which the task list shows beside the spinner. Answers with Claude's sentence. Claude requires `activeForm`; Wizard does not. |
| `ToolSearch` | `tool_search` | present | Same `select:` syntax. The deferred names are listed in the system prompt. |
| `WaitForMcpServers` | none | partial | Wizard connects every MCP server before the first turn, so nothing is pending: it answers `ready=true` with the connected servers, or `ready=false` naming the ones that are not connected. |
| `WebFetch` | `web_fetch` | alias | Returns the page with the `prompt` placed above it; there is no second model pass. `offset` drops that many characters. |
| `WebSearch` | `web_search` | alias | `allowed_domains` and `blocked_domains` become `site:` and `-site:` operators, so they depend on the backend honouring them. |
| `Workflow` | none | new | Claude's input schema and script API (`agent`, `parallel`, `pipeline`, `phase`, `log`, `workflow`, `args`, `budget`), run in the QuickJS kernel (the `plugin-js` feature, on by default). A run is a background task: `TaskStop` stops it, its agents are subagents. In `-p`, the gateway and ACP the call waits and returns the result. Runs live under `~/.wizard/workflows/runs/`, so resume works across sessions. Ships `deep-research`, `code-review` and `batch`, the `/workflows` panel, `Workflow(<name>)` permission rules, and the settings `disableWorkflows`, `enableWorkflows`, `workflowSizeGuideline`. Not built: remote runs, usage-limit waiting, stall restarts, the size warning, `ultracode`. See [Workflows](workflows.md). |
| `Write` | `write_file` | alias | Returns a one-line confirmation, not the patch (same for `Edit` and `NotebookEdit`). |
| `Artifact` | none | partial | Every property of Claude's input, publishing to `~/.wizard/artifacts/<slug>/` and returning a `file://` URL; `wizard artifact serve` serves them on localhost. Local, not hosted: `capabilities`, types, design systems, comments and sharing are named in the reply and not applied. See [cloud equivalents](cloud-equivalents.md). |
| `advisor` | none | new | Not a Claude Code tool name (there it is a server-side tool). `question` and a `context` summary go to the model named by `advisorModel` as one plain completion; the advisor has no tools. |
| `ShareOnboardingGuide` | none | missing | Uploads to claude.ai for Team and Enterprise plans. |
| `DesignSync`, `Projects`, `RefreshMcpTools`, `ReadMcpResourceDirTool`, `ShowOnboardingRolePicker` | none | missing | claude.ai design sync, projects and onboarding UI. |

## Subcommands

The hidden ones (`attach`, `auto-mode`, `logs`, `respawn`, `ultrareview`) parse and print where to go instead.

| Claude Code | Wizard | Status | Notes |
| :- | :- | :- | :- |
| `agents` | `wizard agents` | present | Opens the dashboard. `--json`, `--all` and `--cwd <path>` print the running sessions as a JSON array. Dispatch defaults (`--model`, `--effort`, `--permission-mode`, `--add-dir`, `--mcp-config`, `--plugin-dir`, `--settings`, `--strict-mcp-config`, `--agent`, `--setting-sources`, the two skip-permissions flags) go before it: `wizard --model m agents`. |
| `attach` | `wizard attach <id>` | ignored | Points at `wizard agents` and `wizard --resume <id>`. A detached Wizard run has no terminal to hand over. |
| `auth login` | `wizard auth login [provider]` | alias | Is `wizard --login <provider>`; no provider means `xai`, `--claudeai` means `claude`. `--console` is refused with the API-key instructions; `--email` and `--sso` are ignored with a warning. |
| `auth logout` | `wizard auth logout [provider]` | alias | With no name it signs out of the one account that is signed in. |
| `auth status` | `wizard auth status [--json\|--text]` | present | JSON by default, exit 1 when nothing is signed in. Lists the oauth sign-ins and every configured provider. |
| `auto-mode` | `wizard auto-mode ...` | ignored | Auto mode is Anthropic's permission classifier; `config`, `critique`, `defaults` and `reset` have nothing to act on. |
| `doctor` | `wizard doctor` | present | Different report, same job. |
| `gateway` | none | missing | Claude Code's runs an enterprise auth and telemetry gateway; `wizard gateway` is the messaging gateway. |
| `import` | `wizard import [claude] [--dry-run] [--yes]` | present | Imports MCP servers and custom commands from Claude Code. `codex`, `gemini` and `cursor` are refused by name. |
| `install` | `wizard install [target]` | alias | Is `wizard update`: `stable` and `latest` mean the newest release, a version means that tag, `--force` reinstalls. |
| `logs` | `wizard logs <id>` | ignored | Points at `wizard agents` and `~/.wizard/sessions`: Wizard keeps no terminal log for a background run. |
| `mcp` | `wizard mcp` | present | See below. |
| `plugin`, `plugins` | `wizard plugin` | present | See below. `wizard plugin pi` is the Pi package installer (`wizard plugins` is its old spelling), so `plugins` does not reach the Claude-format store. |
| `purge` | `wizard purge [path] [--all] [--dry-run] [-i] [-y]` | present | Deletes the conversations (and their sidecar files) recorded for a project. Wizard keeps no per-project tasks or file history to clear. |
| `respawn` | `wizard respawn` | ignored | A background run is an ordinary process, so a new binary is picked up the next time it starts. |
| `rm` | `wizard rm <id>` | alias | Forgets a finished background session's record. There is no worktree to delete. |
| `setup-token` | `wizard setup-token` | alias | Runs `claude setup-token` when `claude` is on `PATH`, otherwise says how to sign in. |
| `stop`, `kill` | `wizard stop <id>`, `wizard kill <id>` | alias | SIGTERM to the session's process group, as `/stop`. |
| `ultrareview` | `wizard ultrareview` | ignored | Points at the local `/review`. |
| `update`, `upgrade` | `wizard update`, `wizard upgrade` | present | |

### `wizard mcp`

Servers added at the default `local` scope are kept per project in `~/.wizard/local-mcp.json`, in the shape of
the `projects` map in `~/.claude.json`.

| Claude Code | Status | Notes |
| :- | :- | :- |
| `mcp add` | present | `-s local\|user\|project`, `-t stdio\|http`, `-e KEY=v`, `-H "K: v"`. User scope is `~/.wizard/mcp.toml`, project scope is `.mcp.json` in Claude's format. `-t sse` is refused: no SSE client. `--callback-port`, `--client-id` and `--client-secret` are ignored with a warning (no MCP OAuth). |
| `mcp add-json` | present | Validated like a `.mcp.json` entry. |
| `mcp add-from-claude-desktop` | present | Reads `claude_desktop_config.json` on macOS and Linux. |
| `mcp get`, `mcp list` | present | A live handshake for the status, every server at once for `list`. An unapproved `.mcp.json` server shows as pending. |
| `mcp remove` | present | From the scope given, or whichever holds it. |
| `mcp reset-project-choices` | present | Forgets the project's trust decision. |
| `mcp serve` | alias | Is `wizard mcp-serve`. |
| `mcp login`, `mcp logout` | ignored | Wizard sends the headers you configured and keeps no OAuth credentials; `login` exits 1. |

### `wizard plugin`

| Claude Code | Status | Notes |
| :- | :- | :- |
| `plugin list` | present | `--json`; `--available` is accepted and ignored. `--data-size` is not accepted. |
| `plugin install`, `i` | present | `name@marketplace`, `owner/repo`, a git URL or a directory; `--marketplace <source>` adds it first. `--scope` is treated as user. `--config`, `--registry` and `--accept-command` are not accepted. |
| `plugin uninstall`, `remove` | present | `--keep-data` is accepted; there is no plugin data directory. |
| `plugin enable`, `plugin disable [--all]` | present | Wizard-installed plugins are enabled by being installed. |
| `plugin update` | present | Refreshes the marketplaces and installs again from the plugin's source. |
| `plugin validate` | present | A plugin or marketplace directory; `--strict` also wants a README. `--profile` is not read. |
| `plugin details` | present | Component counts, not the projected token cost. |
| `plugin marketplace add\|list\|remove\|rm\|update` | present | `--sparse` and `--claudeai` are not read. |
| `plugin init`, `new` | present | Scaffolds `./<name>` (Claude Code writes `~/.claude/skills/<name>`). |
| `plugin tag` | present | `<name>--v<version>` from the manifest; `--dry-run`, `--force`, `--push`. |
| `plugin prune`, `autoremove` | present | Wizard installs no dependencies, so there is nothing to remove. |
| `plugin configure`, `plugin eval`, `plugin test` | missing | No `userConfig` store for plugin options, no eval harness, and Claude Code mods are not Wizard plugins. |

## CLI flags

`wizard` takes Claude Code's flags where they mean something here. Flags for features Wizard does not have are
removed from the command line with a warning on stderr, so a script written for `claude` still starts.

| Flag | What Wizard does |
| :- | :- |
| `-p`, `--print` | `--print` runs headless whatever the saved mode is. A bare `-p` (end of line, or another flag next) means `--print`; `-p "task"` is the task (in a terminal it opens the TUI with it). The prompt comes from `-p`, the words after the flags, and stdin; a piped stdin plus a prompt is both, stdin first. A lone word close to a subcommand name (`wizard doctr`) stops with a suggestion instead of starting a run. |
| `[prompt]` | The words after the flags are the task. It opens the TUI with it; without a terminal on stdin and stdout it runs as with `--print`. |
| `--output-format text\|json\|stream-json` | `json` is Claude Code's `result` object plus Wizard's keys. `stream-json` is Claude Code's lines with Wizard's own event lines between them. See [Headless output](#headless-output). |
| `--input-format text\|stream-json` | `stream-json` is a conversation: each `{"type":"user"}` line is a turn, answered with its own `init` and `result`; `control_request` lines (`initialize`, `interrupt`, `set_model`) get a `control_response`. Needs `--output-format stream-json`. |
| `--include-partial-messages`, `--include-hook-events`, `--replay-user-messages` | `stream_event` lines for each content block, `hook_started` and `hook_response` lines, and each `stream-json` input message echoed back with `isReplay: true`. |
| `-c`, `--continue` | The most recent session here. |
| `-r`, `--resume [id]` | `<id>` is a session id, a unique prefix of one, or a name given with `--name`. |
| `--session-id <id>` | Starts a new session under that id (letters, digits, `-`, `_`, `.`). Fails if the id exists; with `--resume` or `--continue` it needs `--fork-session`. |
| `-n`, `--name <name>` | Names the session; `/resume` shows it and `--resume <name>` finds it. |
| `--fork-session` | With `--resume` or `--continue`: a new session holding a copy of that conversation. |
| `--no-session-persistence` | Headless: the session files are removed when the run ends. |
| `--fallback-model <models>` | Headless: when the model is down (two "LLM unavailable" reports in a turn), fails outright or trips the circuit breaker, the task continues on the next model, same provider. Comma separated; `fallbackModel` in settings is the default. |
| `--max-budget-usd <n>` | Headless: the run is cancelled once its estimated cost passes `n`. The `result` is `error_max_budget_usd` with `terminal_reason: budget_exhausted`, exit code 1. The cost is an estimate from reported tokens at list price, also when a subscription pays. A model with no known price is counted at $10 in and $50 out per million, said on stderr, and `total_cost_usd` is that number. |
| `--json-schema <schema>` | The system prompt asks for a final JSON answer, and headless runs validate the last message (or the first fenced or braced JSON in it) against the schema (`type`, `properties`, `required`, `enum`, `items`, bounds, `pattern`, `anyOf`/`oneOf`/`allOf`, local `$ref`), send it back for a fix up to twice, and put it in the `result` as `structured_output`. Still failing: `error_max_structured_output_retries`, exit code 1. Claude Code does this through a tool call; Wizard checks the text. |
| `--settings <file-or-json>` | One more Claude-format settings layer, read after the project's files and before managed ones. |
| `--setting-sources <list>` | Reads only the listed layers: `user`, `project`, `local`. `--settings` and managed files are always read. |
| `--agent <name>` | The session's system prompt gains that agent's prompt (built-in `worker`, `.claude/agents`, plugins, `--agents`; `general-purpose`, `Explore` and `Plan` are the worker). Its `tools` and `model` are not applied. |
| `--agents <json>` | Subagents for this run. A file path is not read. |
| `--system-prompt`, `--system-prompt-file` | Replace the system prompt (published as `WIZARD_SYSTEM_PROMPT`). |
| `--append-system-prompt`, `--append-system-prompt-file` | Added to the instructions block, file text first. |
| `--add-dir <dirs...>` | Named in the system prompt; the directories count as inside the project for `acceptEdits`. |
| `--model`, `--effort`, `--max-turns` | The active provider's model, the reasoning effort (`max` is `xhigh`) and the step budget. |
| `--mcp-config <file-or-json...>`, `--strict-mcp-config` | Merged into the MCP servers; strict drops `mcp.toml`'s. |
| `--plugin-dir <dir>` | A plugin directory, or a folder of them, for this run. `.zip` is not read. |
| `-w`, `--worktree [name]` | `git worktree add` under `.claude/worktrees/<name>`, then works there. |
| `--bare`, `--safe-mode` | No discovery of instruction files, `.claude` commands, skills, agents, styles, plugins or `.mcp.json`. Named flags still apply. |
| `--disable-slash-commands` | No custom commands and no skills. |
| `--verbose`, `-d`, `--debug[=filter]` | Sets `WIZARD_LOG` for the run (log file, not stderr). |
| `--permission-mode`, `--allowedTools`, `--allowed-tools`, `--disallowedTools`, `--disallowed-tools` | See [Permissions](permissions.md). |
| `--dangerously-skip-permissions` | Same as `--permission-mode bypassPermissions`. |
| `--allow-dangerously-skip-permissions` | Changes nothing: `bypassPermissions` is always a mode you may choose. With `permissions.disableBypassPermissionsMode: "disable"`, a named `bypassPermissions` becomes `default`. |
| `--tools <tools...>` | Keeps only the listed built-in tools (`""` none, `default` all, or `Bash,Edit,Read`), by Claude or Wizard name. MCP tools stay. A name no built-in tool has is said on stderr. |
| `--permission-prompt-tool <mcp__server__tool>` | A request that needs approval and has nobody to ask goes to that MCP tool with `tool_name`, `input` and `tool_use_id`. It answers `{"behavior":"allow","updatedInput":{...}}` or `{"behavior":"deny","message":"..."}`; anything else refuses. A `PermissionRequest` hook answers first. |
| `--betas <names...>` | The `anthropic-beta` header (with `ANTHROPIC_BETAS`) when the active provider is `anthropic`. |
| `--autocompact <auto\|tokens>` | `auto` leaves the window alone; `200k` or `1m` sets `max_context_tokens` for the run. |
| `--advisor <model>` | `advisorModel` for this run (published as `WIZARD_ADVISOR_MODEL`). |
| `-v`, `--version`, `--help` | `-v` is rewritten to `--version` (Wizard's own short form is `-V`). |
| `--bg` | Missing. Wizard's `--bg` is an internal flag for runs `/background` dispatched; it does not start a detached session. Use `/background` or `wizard agents`. |

`--no-session-persistence`, `--fallback-model` and `--max-budget-usd` in a run that opens the terminal UI say on
stderr that they only apply to headless runs.

### Ignored with a warning

Each is removed with the reason on stderr:

- no cloud sessions: `--cloud`, `--remote`, `--environment`, `--ref`, `--teleport` (`wizard teleport pull`
  moves a session between your machines)
- no Anthropic relay: `--remote-control`, `--rc`, `--remote-control-session-name-prefix` (`/remote-control`
  says how to attach directly)
- no Chrome, IDE or desktop link: `--chrome`, `--no-chrome` (the computer tool drives a browser), `--ide`
  (`wizard acp`), `--desktop` (`wizard gui`)
- no such feature: `--brief`, `--file`, `--init`, `--init-only`, `--maintenance`, `--ax-screen-reader`,
  `--prompt-suggestions`, `--teammate-mode`, `--channels`, `--dangerously-load-development-channels`,
  `--restricted`, `--tmux`, `--from-pr`
- done another way: `--background` (`wizard agents`), `--permission-prompts` (headless runs never wait),
  `--forward-subagent-text` (`stream-json` labels subagent events), `--exclude-dynamic-system-prompt-sections`
  and `--system-prompt-snapshot` (the prompt is built per session), `--append-subagent-system-prompt` and its
  `-file` form (subagent prompts come from their definitions), `--plugin-url` (`/plugin install <url>`),
  `--debug-file` (logs go to `~/.wizard/logs`)

## Slash commands

Claude Code's names are rewritten or answered before parsing, so the agent's `run_command` gate, `/help` and
the per-surface refusals cover them like any other command. Bodies are in `src/commands/` (`claude.rs`,
`views.rs`, `loop_cmd.rs`, `session_cmds.rs`, `misc.rs`, `cloud.rs`).

Present under the same name, Wizard's own: `/agents`, `/btw`, `/clear`, `/compact`, `/cost`, `/diff`, `/doctor`,
`/effort` (`low medium high xhigh`), `/exit`, `/goal`, `/help`, `/login` (no argument opens the provider list; `/login xai` and `/login chatgpt` sign in), `/memory`,
`/model`, `/plan`, `/quit` (also `/q`), `/resume`, `/rewind`, `/status`, `/usage`, `/vim`.

### Aliases

Rewritten to the Wizard command before it runs: `/reset` and `/new` are `/clear`; `/continue` is `/resume`;
`/undo` and `/checkpoint` are `/rewind`; `/config` is `/settings`; `/stats` is `/usage`; `/checkup` is
`/doctor`; `/tasks` is `/bashes` (background shell tasks); `/reload-plugins` and `/reload-skills` are `/reload`
(skills, commands, MCP servers and plugins together); `/subtask` is `/fork`; `/list-agents` and `/peers` are
`/agents`; `/allowed-tools` is `/permissions`; `/bug` and `/share` are `/feedback`; `/marketplace` is
`/plugin marketplace`; `/routines` is `/schedule`; `/focus` is `/view` (the compact transcript); `/rc` is
`/remote-control`. `/theme` is `/ui`: a skin carries its palette, so picking a skin picks the theme, and Claude's
theme names (`dark`, `light-daltonized`, ...) do not map.

### Commands with a body

| Command | What it does |
| :- | :- |
| `/permissions [allow\|ask\|deny\|remove <rule>]` | The mode, plan mode, the project's trust decision, and every rule grouped by where it was written, plus the settings files read. With a rule it adds it to `~/.wizard/settings.json` (`remove` takes it out), from the next session. The agent may list but not edit. |
| `/hooks` | Hooks by event, each with its matcher, handler type (`command`, `http`, `prompt`, `agent`, `mcp_tool`), timeout, `async` and `if` notes and source file. A project's hooks show only once it is trusted. |
| `/context` | Model, next-request size when known, session token totals, instruction size, skill, command and MCP counts. No coloured grid. |
| `/mcp [reload]` | Servers from `mcp.toml`, `.mcp.json`, `~/.claude.json`, plugins and `--mcp-config`, with the reason a project's `.mcp.json` is waiting ([Trust](#trust)). |
| `/output-style [name]` | Lists and switches output styles. |
| `/skills` | Skills, their source file and rough prompt cost. |
| `/release-notes` | The newest released section of the changelog embedded in the binary. |
| `/keybindings [init]` | Prints, or creates, `~/.wizard/keybindings.json`. See [keybindings.json](#keybindingsjson). |
| `/loop [interval] <prompt>` | `/loop 5m check the deploy` writes a recurring `cron-loop-<id>` entry to `~/.wizard/schedule.toml` (every N minutes, hours or days; seconds round up to a minute; gone after 7 days; each run capped at 1 hour). With no interval it is self-paced: one run in a minute, told to call `ScheduleWakeup` for the next or stop. `/loop list`, `/loop stop [id\|all]`. Each tick is its own headless run, and `wizard schedule daemon` has to be running. Claude Code's `/loop` queues prompts into the live session. |
| `/branch [name]`, `/fork` | `/branch` copies the conversation to a new session file, names it, and switches to it; `/resume <old id>` comes back. A bare `/fork` is `/branch`; `/fork <task>` is a background side quest that inherits the conversation. |
| `/rename [name]` | Names the session (a `<id>.name` file beside it). The name shows in `/resume` and works as `--resume <name>`. |
| `/cd <dir>` | Moves the process into another directory, so tools that resolve relative paths follow. Instructions, hooks and settings stay those of the original project (Claude Code re-roots the whole session). |
| `/background [task]`, `/stop [id]` | `/background` copies the conversation and continues the copy in a detached `wizard --bg` run, shown in `/dashboard`. `/stop` lists background sessions and `/stop <id>` ends one. Claude Code detaches the live session itself. |
| `/statusline [command\|off]` | Shows, sets or removes `statusLine` in `~/.wizard/settings.json`. |
| `/autocompact [tokens\|off]` | Shows or sets `max_context_tokens`, the window compaction counts against (it starts at 80%). `200k` and `1m` work; applies from the next session. |
| `/fast [on\|off]` | The `anthropic` provider's fast tier: Opus requests carry `speed: fast`, and `fastMode` is saved to `~/.wizard/settings.json`. A call the reply says was served fast is priced at twice the model's rates and listed as `<model>-fast`. On any other provider the setting is stored and the reply says nothing changes. `CLAUDE_CODE_DISABLE_FAST_MODE` forbids it. |
| `/sandbox` | Lists the `sandbox` settings and the deny rules they become. There is no process sandbox. |
| `/privacy-settings` | Where data leaves this machine: the active provider's endpoint, the other configured providers, the update check, the web tools. |
| `/feedback [note]` | Where to report a bug and what to attach. |
| `/schedule` | Lists `~/.wizard/schedule.toml`; `wizard schedule` manages it. |
| `/logout <xai\|chatgpt>` | Removes the stored sign-in. The account must be named. |
| `/import [claude]` | Imports MCP servers, commands and spinner verbs from Claude Code. Not needed for pickup ([The .claude directory](#the-claude-directory)). |
| `/export [file]` | Writes the conversation to a file, or the clipboard with no argument. |
| `/copy [N]` | Copies the Nth latest reply. |
| `/plugin ...` | Claude-format plugins and marketplaces: `list`, `install <name@marketplace\|owner/repo\|url\|dir>`, `uninstall`, `enable`, `disable`, `validate <dir>`, `marketplace add\|list\|remove\|update`. |
| `/terminal-setup`, `/ide` | Notes: Wizard needs no keyboard setup; editors use `wizard acp`. |
| `/workflows` | The live panel in the terminal UI and the claude look (phases, agents, an agent's prompt and outcome, `x` to stop); `list`, `<run id>` and `stop <run id>` are text. No pause, restart or per-agent keys. |
| `/remote-env` | Where triggers run (directory, mode, cap) and whether the scheduler is up. |
| `/voice` | Records with `arecord`, `ffmpeg` or `sox` (or `[voice] recorder`), transcribes with `whisper-cli`, `vosk-transcriber` or `[voice] command`, and puts the text in the composer. `/voice stop` ends a recording early. Local, terminal UI only. |
| `/artifacts`, `/advisor`, `/teleport`, `/remote-control`, `/desktop`, `/setup-bedrock`, `/setup-vertex`, `/mobile` | Local counterparts of Claude Code's cloud features, each saying in its reply what runs here. See [cloud equivalents](cloud-equivalents.md). |

Terminal and window only (refused in the gateway and over ACP, by name): `/keybindings`, `/logout`, `/import`,
`/export`, `/copy`, `/plugin`. The agent may run the read-only ones itself (`/permissions`, `/hooks`, `/context`,
`/mcp`, `/release-notes`, `/skills`, `/schedule`, `/ide` and the no-counterpart answers below).

`DISABLE_LOGIN_COMMAND`, `DISABLE_LOGOUT_COMMAND`, `DISABLE_UPGRADE_COMMAND`, `DISABLE_FEEDBACK_COMMAND` (and
`DISABLE_BUG_COMMAND`), `DISABLE_DOCTOR_COMMAND`, `DISABLE_EXTRA_USAGE_COMMAND` (for `/usage-credits`),
`DISABLE_INSTALL_GITHUB_APP_COMMAND` and `DISABLE_COMPACT` make their command answer "turned off by NAME".

### No counterpart

These answer with one sentence saying what to use instead, and change nothing.

| Command | Reply |
| :- | :- |
| `/color` | Colours come from the interface skin; `/ui` lists them. |
| `/usage-credits`, `/passes`, `/upgrade`, `/rate-limit-options` | No Anthropic credits, passes, plans or tiers; `/usage` shows your sign-ins' limits, `wizard update` updates Wizard. |
| `/heapdump`, `/restart`, `/insights` | No JS heap (`/doctor` and `~/.wizard/logs` instead); start Wizard again and `/resume`; `wizard usage` rolls up tokens and cost. |
| `/autofix-pr` | `/loop 10m` over `gh pr checks` is the local version. |
| `/chrome` | The computer tool drives a browser: `wizard computer setup`. |
| `/design`, `/design-sync`, `/design-login`, `/design-consent`, `/design-revoke` | Claude Design is a claude.ai product. |
| `/install-github-app`, `/install-slack-app` | Run `wizard -p` in a CI step; `wizard --gateway` runs the agent behind a Telegram bot. |
| `/powerup`, `/radio`, `/stickers`, `/web-setup` | `/help` and [getting started](getting-started.md); the others are Anthropic extras and services. |
| `/tui` | There is one terminal UI; `/ui` switches skins and `/view` flips the compact transcript. |
| `/claude-api`, `/dataviz` | Not bundled; a skill of your own under `.wizard/skills` or `.claude/skills` loads like any other. |
| `/plugin-authoring`, `/auto-mode-setup` | Claude Code mods are not Wizard plugins ([plugins](plugins.md)); `--permission-mode` and `/permissions` set what Wizard asks about. |

### Bundled prompts and workflows

Markdown in `src/commands/bundled/`, loaded as custom commands at the lowest priority. A file of the same name
in `.wizard/commands`, `.claude/commands` or either home directory replaces it. These are Wizard's own prompts,
not Claude Code's text.

`/init` (writes `AGENTS.md`, or improves the instruction file already there), `/security-review`, `/review` and
`/code-review`, `/pr-comments`, `/simplify`, `/recap`, `/add-dir` (asks the model to treat the directory as part
of the task; there is no file-access sandbox to widen), `/debug`, `/verify`, `/update-config`, `/run` (launch the
app and show the change working), `/run-skill-generator` (writes a `.wizard/skills/run` skill),
`/team-onboarding` (writes `docs/onboarding.md` in your repo) and `/fewer-permission-prompts` (reads
`~/.wizard/sessions` and adds the read-only commands that keep getting approved to
`.claude/settings.local.json`).

`/deep-research <question>` and `/batch <instruction>` send Claude's workflow-command prompt for the bundled
workflow of that name. `/batch` runs a planner, one worker per unit in its own git worktree, and a reviewer per
unit; nothing is merged or pushed. `/workflow-authoring` loads the script reference, with Wizard's differences
at the end. `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS` hides the bundled prompts and workflows.

Claude Code's bundled skills map to these: `update-config`, `verify`, `debug`, `simplify`,
`fewer-permission-prompts`, `run`, `run-skill-generator` and `workflow-authoring` to the bundled prompt of the
same name; `code-review` to `/review`; `doctor`, `loop` and `schedule` to those commands; `batch` and
`deep-research` to the bundled workflows. Missing: `design` and `design-sync` (claude.ai Design), `dataviz` and
`claude-api` (not bundled), `plugin-authoring` and the `cc-plugin-plugin-authoring` plugin (Claude Code mods are
not Wizard plugins). The agents `general-purpose`, `Explore` and `Plan` run the built-in `worker`, `claude` is the
main agent, and `statusline-setup` is missing (`/statusline` sets the setting directly). The plugins
`cc-plugin-agents-md` and `cc-plugin-telemetry` are not needed: `AGENTS.md` is read natively and there is no
telemetry. The output styles `default`, `explanatory` and `learning` are built in.

### Slash menu ranking

Typing after `/` narrows the menu the way Claude Code 2.1.314 does (`src/tui/fuse.rs`): a Fuse.js fuzzy search
(threshold 0.3) over each command's name, its parts and its aliases, so a letter left out of a longer name still
finds it, then the commands whose description has a word starting with what you typed. The in-process TUI
and the claude look use the same ranking, held to what the real program showed for 64 queries.

### Missing

`/__remote-workflow` and `/workflow-launch-exec` are plumbing of Claude's remote Workflow runtime. Names an
older spec lists that the 2.1.314 menu no longer shows (`/scroll-speed`, `/claude-in-chrome`, `/cloud`,
`/slides`, `/artifact-*`, `/skill-doctor`, `/ultrareview`) are not implemented; `wizard ultrareview` answers as
the subcommand.

## Settings keys

Read from the same layers as hooks and permissions: `~/.claude/settings.json`, `~/.wizard/settings.json`, the
project's `.claude/settings.json`, `.wizard/settings.json`, `.claude/settings.local.json` and
`.wizard/settings.local.json`, `--settings`, then `/etc/claude-code/managed-settings.json` and
`/etc/wizard/managed-settings.json` (`src/claude/settings.rs`, `src/claude/policy.rs`). A project file that carries `hooks`, `env`, `statusLine`, `apiKeyHelper`,
`awsAuthRefresh`, `awsCredentialExport` or `otelHeadersHelper` waits for the project to be trusted.

| Key | What Wizard does |
| :- | :- |
| `permissions` (`allow`, `ask`, `deny`, `defaultMode`) | Read from every file, applied once you opt in (a flag, `[permissions]` in `config.toml`, or a block in Wizard's own settings file). A Claude Code file's block alone does nothing, because Wizard runs everything by default. See [Permissions](permissions.md). |
| `permissions.disableBypassPermissionsMode` | `"disable"` turns a named `bypassPermissions` into `default`. |
| `additionalDirectories`, `permissions.additionalDirectories` | Count as inside the project for `acceptEdits` and are named in the system prompt. Ignored from a project that is not trusted. |
| `hooks`, `disableAllHooks`, `env` | See [Hooks](hooks.md); `env` is set for the run. |
| `model` | Wizard-named settings files only, since a Claude model id means nothing to another provider. |
| `modelOverrides` | A name mapped to the model it stands for, applied to `--model` and `/model`: `{"opus": "grok-4.3"}`. |
| `availableModels` | When set, `--model` and `/model` refuse anything else. |
| `effortLevel` | The reasoning effort when `--effort` is not given. |
| `alwaysThinkingEnabled`, `maxThinkingTokens`, `thinkingBudget` | Effort when none is set elsewhere: a token budget is banded like `MAX_THINKING_TOKENS`, and `alwaysThinkingEnabled: false` is `low` (reasoning cannot be turned off). |
| `fallbackModel` | The default for `--fallback-model` in headless runs. |
| `fastMode`, `fastModePerSessionOptIn` | Start in the `anthropic` provider's fast tier (see `/fast`); the second starts each session with it off. |
| `advisorModel` | Read from `~/.wizard/settings.json` (and `--advisor`, `WIZARD_ADVISOR_MODEL`): a provider name, `provider/model` or a model tag for the `advisor` tool. |
| `outputStyle`, `language`, `agent` | The style when `/output-style` has not chosen one; "Respond in X" in the system prompt; the agent when `--agent` is not given. |
| `statusLine` | Run by the terminal UI and the claude look; see [Status line](#status-line). |
| `editorMode` | `"vim"` turns on vim mode; read from `~/.claude/settings.json` and the project's `.claude/settings.json` and `settings.local.json`. |
| `apiKeyHelper` | A command run once at startup (10 second limit); its output becomes the active provider's key unless that provider's variable is set. The commands the agent runs do not inherit it. User and managed files only. |
| `cleanupPeriodDays` | Sessions not written to for that many days are deleted at startup (0 means never). A session named by `--resume` is kept. |
| `attribution.commit`, `attribution.pr` | Text the model is told to end commit messages and pull request descriptions with; an empty string means none. Wizard adds no attribution by default. |
| `includeCoAuthoredBy`, `includeGitInstructions` | `false` is an empty `attribution.commit`; `false` tells the model not to commit, push or open pull requests unless asked. |
| `claudeMd`, `claudeMdExcludes` | Text added to the system prompt (managed settings only); globs of instruction files not to load (`~` expands). |
| `autoMemoryEnabled` | `false` keeps the memory index out of the prompt and refuses the `memory` tool; `/memory` still works. |
| `autoMemoryDirectory` | Replaces `~/.wizard/memory/<project>/`. `~/` expands, a relative path is under the project; ignored from a project's checked-in file. |
| `autoCompactEnabled` | `false` stops automatic compaction before a request; `/compact` and compaction after a context overflow still run. |
| `bashOutputMaxChars` | Characters of command output the model gets inline, clamped to 4000 to 128000. |
| `skillOverrides` | `off` and `user-invocable-only` keep a skill out of the prompt, `name-only` drops its description. `/name` still runs it. |
| `spinnerVerbs` | `mode` `append` adds to the built-in verbs, `replace` uses only yours. |
| `verbose`, `viewMode`, `prefersReducedMotion` | Info-level logging to the log file; `verbose` turns the compact transcript off and `focus` on; `WIZARD_REDUCED_MOTION=1`, which stills the spinner. |
| `companyAnnouncements` | One line, picked at random, printed before the terminal UI starts. |
| `sandbox` | With `enabled: true`, `filesystem.denyRead` and `denyWrite` become `Read` and `Edit` deny rules and `network.deniedDomains` become `WebFetch(domain:)` deny rules, and the permission engine turns on. They cover the file tools and `web_fetch`, not shell commands. `/sandbox` lists them. |
| `enableWorkflows`, `disableWorkflows`, `workflowSizeGuideline` | `enableWorkflows: false` or `disableWorkflows: true` removes the `Workflow` tool; `unrestricted`, `small`, `medium` (default) or `large` adds a sentence to its description. |
| `enabledPlugins` | Which plugins in `~/.claude/plugins/installed_plugins.json` load. |
| `enableAllProjectMcpServers`, `enabledMcpjsonServers`, `disabledMcpjsonServers` | Approve or block a project's `.mcp.json` servers; see [Trust](#trust). |
| `allowedMcpServers`, `deniedMcpServers` | Entries are `serverName`, `serverCommand` (exact command and args) or `serverUrl` (`*` wildcards). Applies to servers from every source. An empty allow list allows none; a denial beats an allowance. |
| `allowManagedMcpServersOnly` | Managed settings only: `allowedMcpServers` counts only from managed settings. |
| `allowManagedHooksOnly`, `allowManagedPermissionRulesOnly` | Managed settings only: hooks, or permission rules (and the allow rules of `--allowedTools`), from every other source are dropped. |
| `allowedHttpHookUrls`, `httpHookAllowedEnvVars` | URL patterns (`*` wildcards) an `http` hook may call, merged across layers; each http hook's `allowedEnvVars` is cut to the second list. |
| `strictKnownMarketplaces`, `blockedMarketplaces`, `extraKnownMarketplaces` | Which sources `marketplace add` accepts or refuses; extra ones are listed by `/plugin marketplace list` and added on first `name@marketplace` use. |
| `pluginTrustMessage` | Managed settings only: appended to what a plugin install says. |
| `modelPricing` | Managed settings only. `multiplier` (above 0, at most 10) scales every computed cost; `overrides` maps a model id to `input`, `output`, `cacheRead` and `cacheWrite` USD per million tokens (all four, each 0 to 10000). A built-in model key covers dated and provider-prefixed spellings of it. An invalid row is skipped with a warning. |

Every other key is ignored. By reason:

| Reason | Keys |
| :- | :- |
| Set somewhere else in Wizard | `autoUpdates` (`DISABLE_AUTOUPDATER`, `[update]` in `config.toml`), `theme` (`/ui`), `voice`, `voiceEnabled` (`[voice]` in `config.toml`), `keybindings` (`keybindings.json`), `skills`, `commands`, `agents` (their directories), `mcpServers` (`.mcp.json`, `~/.claude.json`, `mcp.toml`), `defaultShell` (`shell.program`), `worktree` (fixed at `.claude/worktrees` and `.wizard/worktrees`), `desktopSessionCleanupPeriodDays` (`cleanupPeriodDays`) |
| Anthropic sign-in, organizations and versions | `forceLoginMethod`, `forceLoginOrgUUID`, `requiredMinimumVersion`, `minimumVersion`, `autoUpdatesChannel`, `hasCompletedOnboarding`, `xaaIdp`, `attributionProjectPolicy` |
| Managed-policy plumbing Wizard does not have | `forceRemoteSettingsRefresh`, `wslInheritsWindowsSettings`, `parentSettingsBehavior`, `policyHelper`, `gatewayInternalNetworks` |
| Cloud credential helpers (the `claude` provider starts `claude` with `--setting-sources ""`; use `aws sso login` or `gcloud auth application-default login`) | `awsAuthRefresh`, `awsCredentialExport`, `awsPairs`, `gcpAuthRefresh` |
| No telemetry, surveys or uploads | `disableTelemetry`, `otelHeadersHelper`, `feedbackSurveyRate`, `autoUploadSessions`, `skipWebFetchPreflight` |
| Claude Code features Wizard does not have | `channelsEnabled`, `allowedChannelPlugins`, `crossSessionInbound`, `remoteControl`, `teammateMode`, `subagentStatusLine`, `pluginSuggestionMarketplaces`, `lspRecommendationDisabled`, `disableDeepLinkRegistration`, `autoConnectIde`, `autoInstallIdeExtension`, `screenReader`, `workflowKeywordTriggerEnabled`, `plansDirectory`, `showClearContextOnPlanAccept` |
| Auto mode (Wizard's `--permission-mode auto` is judged by the session's model; see [permissions](permissions.md#auto-mode)) | `autoMode`, `useAutoModeDuringPlan`, `disableAutoMode`, `skipDangerousModePermissionPrompt` |
| Nothing to switch in the renderer | `tui`, `spinnerTipsEnabled`, `spinnerTipsOverride`, `terminalProgressBarEnabled`, `showThinkingSummaries`, `showTurnDuration`, `copyFullResponse`, `copyOnSelect`, `diffTool`, `notifChannel`, `preferredNotifChannel`, `fileSuggestion`, `respectGitignore`, `modelPicker`, `disableSkillShellExecution` (`!` commands never run) |

## Environment variables

Claude Code 2.1.314 reads about 400 names through `process.env`. The ones with a meaning for a user are listed
by name; the rest are grouped by family. The mapping is in `src/config/claude_env.rs`. A flag always beats the
variable, and the variable beats the settings file.

| Name | Status | Notes |
| :- | :- | :- |
| `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` | present | The `anthropic` provider's key. |
| `ANTHROPIC_BASE_URL` | present | The `anthropic` provider's endpoint, when it is the active provider. |
| `ANTHROPIC_MODEL` | present | The model of an active `anthropic` provider; `--model` wins. |
| `ANTHROPIC_DEFAULT_OPUS_MODEL`, `ANTHROPIC_DEFAULT_SONNET_MODEL`, `ANTHROPIC_DEFAULT_HAIKU_MODEL`, `ANTHROPIC_DEFAULT_FABLE_MODEL`, `ANTHROPIC_SMALL_FAST_MODEL` | present | What `--model opus` (and so on) stands for, like `modelOverrides`, which does not beat them. |
| `ANTHROPIC_CUSTOM_HEADERS`, `ANTHROPIC_BETAS`, `CLAUDE_CODE_EXTRA_BODY`, `CLAUDE_CODE_EXTRA_METADATA` | present | `anthropic` provider only: `Name: value` header lines, the `anthropic-beta` header, a JSON object whose top-level keys are added to the request, and one whose keys go into `metadata`. A key the request already has wins. |
| `CLAUDE_CONFIG_DIR` | present | The `.claude` directory, and where `.claude.json` lives. |
| `CLAUDE_CODE_SIMPLE`, `CLAUDE_CODE_SAFE_MODE`, `CLAUDE_CODE_PLUGIN_DIRS`, `CLAUDE_CODE_EFFORT_LEVEL`, `CLAUDE_CODE_MAX_TURNS` | present | `--bare`, `--safe-mode`, `--plugin-dir`, `--effort` and `--max-turns` when the flag is not given. The effort beats `effortLevel`. |
| `MAX_THINKING_TOKENS` | alias | Banded into a level: up to 4096 is `low`, 16384 `medium`, 32768 `high`, more `xhigh`. Used only when no effort is set elsewhere. |
| `CLAUDE_CODE_SHELL` | present | `shell.program`. |
| `BASH_DEFAULT_TIMEOUT_MS` | alias | `shell.timeout_secs`: how long `execute` waits in the foreground before the command becomes a background task. |
| `BASH_MAX_TIMEOUT_MS`, `BASH_MAX_OUTPUT_LENGTH` | present | The longest `timeout` the model may give `Bash` (default 10 minutes); characters of output kept inline (4000 to 128000, as `bashOutputMaxChars`). |
| `MAX_MCP_OUTPUT_TOKENS`, `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT` | present | Tokens of an MCP result kept (four bytes each, with a note on what was cut); milliseconds a server has to start (default 20s) and one call may run (default 120s). |
| `CLAUDE_CODE_AUTO_COMPACT_WINDOW` | present | `max_context_tokens`. |
| `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` | alias | Moves where compaction starts (80% of the window by default) by scaling `max_context_tokens` by `pct / 80`. |
| `DISABLE_AUTO_COMPACT`, `DISABLE_COMPACT` | present | The first turns automatic compaction off; the second also turns `/compact` off. |
| `DISABLE_AUTOUPDATER`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` | present | Turn off the startup update check and notice (`update.auto`, `update.notify`). |
| `CLAUDE_CODE_DISABLE_CLAUDE_MDS` | present | Ignore `CLAUDE.md`, `CLAUDE.local.md` and the rules folders; `WIZARD.md` and `AGENTS.md` still load. |
| `CLAUDE_CODE_DISABLE_AUTO_MEMORY`, `CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS`, `CLAUDE_CODE_DISABLE_FAST_MODE`, `DISABLE_COLORS` | present | Same as `autoMemoryEnabled: false`, `includeGitInstructions: false`, a refused `/fast`, and `NO_COLOR`. |
| `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS`, `CLAUDE_CODE_DISABLE_WORKFLOWS` | present | Hide the bundled prompts and workflows; remove the `Workflow` tool. |
| `CLAUDE_CODE_TMPDIR`, `CLAUDE_TMPDIR` | alias | Become `TMPDIR` for the process and the commands it starts, unless `TMPDIR` is set. |
| `DISABLE_LOGIN_COMMAND` and the other `DISABLE_*_COMMAND` names | present | The command answers "turned off by NAME"; see [Slash commands](#slash-commands). |
| `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY` | present | The HTTP client reads them. |
| `CLAUDE_PROJECT_DIR`, `CLAUDE_PLUGIN_ROOT` | present | Set for hooks and plugin commands. |
| `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_SESSION_ID` | present | Set for the status line command. |
| `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_USE_FOUNDRY`, `CLAUDE_CODE_USE_MANTLE`, `CLAUDE_CODE_SKIP_*_AUTH`, `ANTHROPIC_BEDROCK_*`, `ANTHROPIC_VERTEX_*`, `ANTHROPIC_FOUNDRY_*`, `AWS_*`, `AZURE_*`, `GOOGLE_*`, `CLOUDSDK_*`, `CLOUD_ML_REGION`, `VERTEX_REGION_*` | present | Through the Claude Code provider only (`--provider claude`): the shell's values reach `claude` untouched, the same names from the `env` block of `~/.wizard/settings.json` are added (process wins), and `wizard doctor` has a `cloud route` row. `/setup-bedrock` and `/setup-vertex` write the block. Wizard's own `anthropic` provider ignores them; Foundry works there with `base_url = "https://<resource>.services.ai.azure.com/anthropic"`. See [cloud equivalents](cloud-equivalents.md). |
| `CLAUDE_CODE_USE_GATEWAY`, `ANTHROPIC_AWS_*`, `ANTHROPIC_GOOGLE_*` | missing | Anthropic's gateway and cloud-account modes. |
| `DISABLE_TELEMETRY`, `DISABLE_ERROR_REPORTING`, `DISABLE_COST_WARNINGS`, `DISABLE_GROWTHBOOK`, `CLAUDE_CODE_ENABLE_TELEMETRY`, `ENABLE_ENHANCED_TELEMETRY_BETA`, `OTEL_*` | ignored | Wizard sends no telemetry or error reports. |
| `CLAUDE_CODE_MAX_OUTPUT_TOKENS`, `CLAUDE_CODE_FILE_READ_MAX_OUTPUT_TOKENS`, `API_TIMEOUT_MS`, `CLAUDE_STREAM_IDLE_TIMEOUT_MS`, `CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS`, `CLAUDE_STREAM_FIRST_BYTE_TIMEOUT_MS`, `CLAUDE_SLOW_FIRST_BYTE_MS`, `API_FORCE_IDLE_TIMEOUT`, `CLAUDE_CODE_MAX_RETRIES` | ignored | Wizard's limits are fixed or come from `config.toml`. |
| `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS`, `CLAUDE_CODE_DISABLE_CRON`, `CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY`, `CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING`, `CLAUDE_CODE_DISABLE_TERMINAL_TITLE`, `CLAUDE_CODE_DISABLE_1M_CONTEXT`, `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS`, `DISABLE_PROMPT_CACHING*`, `DISABLE_INTERLEAVED_THINKING`, `ENABLE_PROMPT_CACHING_1H*`, `ENABLE_TOOL_SEARCH`, `ENABLE_LSP_TOOL`, `DISABLE_INSTALLATION_CHECKS`, `FORCE_CODE_TERMINAL`, `CLAUDE_AFTER_LAST_COMPACT`, `ANTHROPIC_DEFAULT_*_MODEL_NAME`, `ANTHROPIC_DEFAULT_*_MODEL_DESCRIPTION`, `ANTHROPIC_CUSTOM_MODEL_OPTION*`, `CLOUD_RUN_JOB`, `ENABLE_CLAUDEAI_MCP_SERVERS`, `CLAUDE_CODE_NO_FLICKER`, `CLAUDE_CODE_USE_POWERSHELL_TOOL`, `CLAUDE_CODE_GLOB_HIDDEN`, `CLAUDE_CODE_GLOB_NO_IGNORE`, `CLAUDE_CODE_SUBAGENT_MODEL`, `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION`, `CLAUDE_CODE_RESTRICTED`, `CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR`, `CLAUDE_ENV_FILE`, `SLASH_COMMAND_TOOL_CHAR_BUDGET`, `USE_BUILTIN_RIPGREP`, `IS_SANDBOX`, `FORCE_COLOR`, `FORCE_HYPERLINK` | ignored | Claude Code features Wizard does not have, switches that describe how Wizard already works (`USE_BUILTIN_RIPGREP`, `CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR`), or things set in `config.toml` or by a flag. `--disallowedTools` removes a tool. |
| `CLAUDE_CODE_OAUTH_*`, `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`, `CLAUDE_CODE_ACCOUNT_UUID`, `CLAUDE_CODE_ORGANIZATION_UUID`, `CLAUDE_CODE_SUBSCRIPTION_TYPE`, `CLAUDE_CODE_RATE_LIMIT_TIER`, `CLAUDE_CODE_CLIENT_CERT`, `CLAUDE_CODE_CLIENT_KEY`, `CLAUDE_CODE_CERT_STORE`, `ANTHROPIC_ORGANIZATION_ID`, `ANTHROPIC_WORKSPACE_ID`, `ANTHROPIC_PROFILE`, `ANTHROPIC_CONFIG_DIR`, `ANTHROPIC_UNIX_SOCKET`, `ANTHROPIC_FEDERATION_RULE_ID`, `MCP_CLIENT_SECRET`, `MCP_OAUTH_*`, `CLAUDE_TRUSTED_DEVICE_TOKEN`, `CLAUDE_SECURESTORAGE_CONFIG_DIR`, `CLAUDE_LOCAL_OAUTH_*`, `USE_LOCAL_OAUTH`, `USE_STAGING_OAUTH`, `CLAUDE_AI_*` | ignored | Anthropic account and OAuth plumbing. The `claude` provider runs the real Claude Code, which reads them itself; Wizard passes the environment through. |
| `CLAUDE_REMOTE_*`, `CLAUDE_CODE_REMOTE*`, `CLAUDE_CODE_SESSION_*`, `CLAUDE_CODE_BRIDGE_*`, `CLAUDE_BRIDGE_*`, `CLAUDE_BG_*`, `CLAUDE_PTY_*`, `CLAUDE_RUNNER_*`, `CLAUDE_SSH_*`, `CCR_*`, `CLAUDE_CODE_CONTAINER_ID`, `CLAUDE_CODE_ENVIRONMENT_*`, `CLAUDE_CODE_SPAWN*`, `CLAUDE_CODE_MESSAGING_*`, `CLAUDE_CODE_HOST_*`, `CLAUDE_CODE_WORKER_EPOCH`, `CLAUDE_CODE_SUPERVISED`, `CLAUDE_AGENT_SDK_*`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_ACTION`, `CLAUDE_AGENTS_SELECT`, `CLAUDE_JOB_DIR`, `CLAUDE_SESSION_INGRESS_TOKEN_FILE`, `CLAUDE_STAGE_FILE_ROOT`, `CLAUDE_COWORK_*`, `CLAUDE_CODE_IS_COWORK` | missing | Cloud sessions, remote control, background-session transport and the Agent SDK host handshake. |
| `CLAUDE_CODE_COORDINATOR_*`, `CLAUDE_CODE_ENABLE_TASKS`, `CLAUDE_CODE_TASK_LIST_ID`, `CLAUDE_CODE_ENABLE_AWAY_SUMMARY`, `CLAUDE_CODE_RESUME_INTERRUPTED_TURN`, `CLAUDE_MEMORY_STORES`, `CLAUDE_CODE_AUTO_MODE_*`, `CLAUDE_CODE_CLASSIFIER_SUMMARY`, `CLAUDE_CODE_ENABLE_CFC`, `CLAUDE_CHROME_*`, `CLAUDE_IN_CHROME*`, `CLAUDE_AX_*` | missing | Coordinator mode, shared task lists, memory stores, auto mode, Chrome integration and the screen-reader mode. |
| `CLAUDE_CODE_TEST_*`, `CLAUDE_TEST_*`, `CLAUDE_INTERNAL_*`, `ENABLE_STUB_TOOLS`, `FORCE_VCR` and every other `CLAUDE_CODE_*` name not listed above | ignored | Test hooks, feature gates and diagnostics inside Claude Code's own build. |

## The `.claude` directory

Read in place, no import step. Wizard's own directory shadows Claude's on a name clash, and a project shadows
the user's. `CLAUDE_CONFIG_DIR` moves the `.claude` directory and `.claude.json`.

| What | Read from | Notes |
| :- | :- | :- |
| Commands | `~/.claude/commands`, `<project>/.claude/commands` | Subfolders namespace: `team/deploy.md` is `/team:deploy`. `$ARGUMENTS`, `$1`..`$9` and `@file` work. |
| Skills | `~/.claude/skills`, `<project>/.claude/skills`, `<project>/.wizard/skills` | Same `SKILL.md` format. |
| Subagents | `~/.claude/agents`, `<project>/.claude/agents` | Markdown with `name`, `description`, `tools`. `tools` map by purpose (`Read` to `read_file`, `Bash` to `execute`); names with no Wizard tool are dropped. `model` is ignored. |
| Instructions | `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`, `.claude/rules/*.md`, `~/.claude/CLAUDE.md`, `~/.claude/rules` | `WIZARD.md` and `AGENTS.md` shadow `CLAUDE.md` in the same directory. A rule with `paths:` is skipped, since nothing here injects per file. `CLAUDE_CODE_DISABLE_CLAUDE_MDS` skips every Claude file. |
| MCP servers | `<project>/.mcp.json`; `~/.claude.json` (`mcpServers` and this project's entry under `projects`, read only); `~/.wizard/local-mcp.json` | `.mcp.json` waits for [trust](#trust). `~/.claude.json` and the local file are your own, so they load at once, labeled `claude.json` in `/mcp`. `${VAR}` and `${VAR:-default}` expand in command, args, env, url and headers. |
| Output styles | `~/.claude/output-styles`, `<project>/.claude/output-styles`, `~/.wizard/output-styles`, `<project>/.wizard/output-styles`; built-ins `default`, `explanatory`, `learning` | Chosen with `/output-style`, stored in `~/.wizard/output-style`; falls back to `outputStyle` in settings. |
| Plugins | `~/.claude/plugins/installed_plugins.json` entries enabled in `enabledPlugins`; `~/.wizard/claude-plugins/installed`; `--plugin-dir` | Commands (`plugin:cmd`), skills, agents, output styles, `.mcp.json` and hooks. A plugin's `hooks/hooks.json` (or the manifest's `hooks`) runs like a settings hook with `${CLAUDE_PLUGIN_ROOT}` filled in; `/hooks` lists them as `plugin <name>` and `disableAllHooks` turns them off. Wizard-installed plugins are enabled by being installed; `/plugin disable` turns one off. |
| Marketplaces | `~/.wizard/claude-plugins/marketplaces`, and Claude Code's `known_marketplaces.json` | `owner/repo` and URL sources are cloned with `git`; relative, `github` and `url` plugin sources install, others are named as unsupported. |
| Settings | see [Settings keys](#settings-keys) | |
| Keybindings | `~/.claude/keybindings.json`, `<project>/.claude/keybindings.json` | See [keybindings.json](#keybindingsjson). |
| Sessions | `~/.claude/projects/` | `/resume` lists Claude's sessions for the directory after Wizard's, marked `claude`; choosing one imports a copy. `wizard resume --claude [--list]` does the same from the shell, and `wizard --resume` with no Wizard session here prints the Claude ones and that command. |

### Trust

`.mcp.json` entries are commands to run, and the file arrives with a `git clone`. They connect only when the
project has a recorded yes in `~/.wizard/trusted_projects` (the same decision the project's hooks wait on),
`WIZARD_TRUST_PROJECT` is set and nobody has said no, or your own settings approve them:
`enableAllProjectMcpServers`, or the name in `enabledMcpjsonServers`, read from `~/.claude/settings.json` and
the project's `.claude/settings.local.json` only. The shared `.claude/settings.json` arrives with the clone, so it
cannot approve its own servers. A name in `disabledMcpjsonServers` never connects. `/mcp` lists the ones waiting
and where each loaded server came from. Servers from plugins, `--mcp-config`, `~/.claude.json` and
`wizard mcp add` load at once, since you named them. The trust decision covers `.mcp.json` too: starting Wizard
in a terminal asks once, listing each server as the command it would run, and editing the file asks again.
`wizard mcp reset-project-choices` forgets the project's decision.

### Not covered

`!` shell injection inside command files, `allowed-tools` and `model` frontmatter on commands. `wizard doctor`
checks only `mcp.toml`'s servers, not the ones from `.mcp.json` or `~/.claude.json`.

## Headless output

Compared line by line against Claude Code 2.1.314 driven by a fake Messages server (`stream-json --verbose`,
`--include-partial-messages`, `json`, and `--input-format stream-json` with `--replay-user-messages`).

Matches: the `system` init keys (`cwd`, `session_id`, `tools`, `model`, `permissionMode`, `slash_commands`,
`skills`, `agents`, `plugins`, `mcp_servers`, `output_style`, `claude_code_version`, ...); `assistant` messages
with the same keys (`message.id`, `content` blocks, `usage`, `parent_tool_use_id`, `uuid`), one per content
block; `user` messages carrying `tool_result` blocks with the matching `tool_use_id`, and `tool_use_result` for
`Bash`; the `stream_event` sequence (`message_start`, `content_block_start`, `content_block_delta`,
`content_block_stop`, `message_delta`, `message_stop`) and the `system` `status` line; the `result` keys
(`subtype`, `is_error`, `num_turns`, `result`, `session_id`, `total_cost_usd`, `usage`, `modelUsage`,
`permission_denials`, `terminal_reason`, `errors`, ...) with `error_max_turns`, `error_max_budget_usd` and their
`terminal_reason` and `errors` strings; the per-turn `init` and `result` of a stream-json conversation; and
`--replay-user-messages` echoes with `isReplay`.

Tool names in `tool_use` blocks and the init `tools` list are Claude's (`Bash`, `Read`, ...), through the same
map the hooks use, with `path` renamed `file_path`. Wizard's own fields stay on the `result`: `reason`, `turns`,
`steps`, `usage.prompt_tokens` and `completion_tokens`, and for `json` also `text` (every step's text, where
`result` is the last step's), `tool_calls`, `images`. In `stream-json`, Wizard's event lines (`notice`, `plan`,
`todo`, `task_*`, `subagent_*`, ...) sit between Claude's.

Differs: costs are estimates and token counts carry no cache split. Not carried: `rate_limit_event`, the timing
fields (`ttft_ms`, ...), `subagent_stats`, `fast_mode_*`, `safety_stops`, `memory_paths`, `capabilities`,
`tool_result_meta`, and `tool_use_result` for tools other than `Bash`. `thinking` blocks have an empty
`signature`. `num_turns` counts model calls. Claude Code's `--json-schema` result has no `structured_output` when
the model never called its tool; Wizard sets it whenever the text validated.

## Keys and the prompt

The built-in TUI uses `src/tui/vim.rs` for Vim mode, `src/claude/keybindings.rs` for keybindings
and `src/claude/statusline.rs` for the status line. The native `wizard-tui` also uses the Vim engine.

### Vim mode

`editorMode: "vim"` in `~/.claude/settings.json`, the project's `.claude/settings.json` or its
`settings.local.json` turns it on in both UIs; so does `/vim`, which also keeps the choice (`[ui] vim` in the
other looks, `editorMode` in `~/.claude/settings.json` in the claude look). The prompt starts in INSERT, Esc goes to
NORMAL, Enter submits from either.

Present: `h j k l`, `w b e W B E`, `0 ^ $`, `gg G` with a count, `f F t T` and `; ,`, `%`; the operators `d c y`
with a motion, doubled (`dd`), or a text object (`iw aw iW aW`, quotes, `( [ { <`); `x r s S D C Y p P J ~ u .`,
`>> <<`, `i a I A o O`, counts, and VISUAL and VISUAL LINE (`v V`, motions, `d x y c s p r ~ u U > < J o`, text
objects). `j` and `k` at the first or last line recall history. `-- INSERT --`, `-- VISUAL --` and
`-- VISUAL LINE --` show in the footer; NORMAL shows nothing.

Where Claude Code does something other than vim, the engine follows Claude Code: `F` and `T` operators take the
character under the cursor, `<<` removes up to two blanks, `w` on the last word rests one past it, `dw` on an
empty line removes the line break, `d1G` means line 1, a change is two undo steps (the deletion, then what was
typed), and typing is an undo step of its own. The one exception: `3dd` on exactly three lines deletes them,
where 2.1.314 leaves the text alone.

Not covered: `vimInsertModeRemaps`, `gj`/`gk` on soft-wrapped lines (they move by logical line), Ctrl+V block
mode (Claude Code has none either), and graphemes (the engine moves by `char`).

### keybindings.json

Read from `~/.wizard/keybindings.json` (what `/keybindings init` writes), then `~/.claude/keybindings.json`, then
the project's `.claude/keybindings.json`; later wins. Changes are picked up on the next key, no restart.

The format is Claude Code's: `bindings` blocks of `{ "context": "Chat", "bindings": { "ctrl+k": "chat:stash",
"ctrl+s": null } }`. `null` unbinds a default. Modifiers `ctrl`, `alt`/`opt`/`meta`, `shift`, `cmd`; a space makes
a chord with three seconds per step; `command:<name>` runs a slash command. Unknown contexts, actions and the
reserved keys (`ctrl+c`, `ctrl+d`, `ctrl+m`, `ctrl+[`, `ctrl+i`, `ctrl+h`) are skipped with a warning and the
default stays.

What runs: `app:exit`, `app:toggleTodos`, `app:toggleTranscript`, `history:search`, `history:previous`,
`history:next`, `chat:cancel`, `chat:cycleMode`, `chat:modelPicker`, `chat:submit`, `chat:newline`,
`chat:externalEditor`, `chat:clearInput`, `command:<name>` in the built-in TUI. The optional claude look also has `chat:undo`,
`chat:stash`, `chat:sendNow`, the autocomplete and confirm actions and `transcript:exit`. An action Wizard has no
use for is accepted and does nothing. The `?` panel shows a key as rebound. Not read: `Footer`, `Agents`, `Pane`
and the other contexts of screens Wizard does not have.

### Status line

`statusLine` in the same settings files: `{ "type": "command", "command": "...", "padding": 0,
"refreshInterval": 5 }`. The command gets Claude Code's JSON on stdin (`session_id`, `transcript_path`, `cwd`,
`effort.level`, `model`, `workspace` with `added_dirs`, `version`, `output_style`, `cost`, `context_window` with
`current_usage`, `exceeds_200k_tokens`, `fast_mode`, `thinking`, and `vim.mode` when vim mode is on), and
`COLUMNS`, `LINES`, `CLAUDE_CODE_CHILD_SESSION=1`, `CLAUDE_PROJECT_DIR` and `CLAUDE_CODE_SESSION_ID` in its
environment. It runs on start, after each turn, on a mode, model or vim mode change and on the timer, debounced
to 300 ms, with a five second limit. `/statusline <command>` sets it, `/statusline off` removes it, `/statusline`
says what is set. The claude look reads the settings again when a turn ends.

The rows sit between the lower rule of the prompt and the mode line, in the subtle grey under the command's own
colours, with blank lines dropped. The text is inset two columns plus `padding` on each side; a longer line ends
in `…`. The claude look draws every row the command prints, as 2.1.314 does; it is the only look that draws them. A status
line takes `? for shortcuts` off the mode line. A command that fails, times out or prints nothing leaves one blank
row; one that exits non-zero shows nothing even if it printed. The shortcut table replaces the rows, the slash
menu leaves them, and a picker or permission prompt covers them. Not in the payload: rate limits, `prompt_cache`, PR or worktree fields, `prompt_id`. `cost.total_cost_usd` is the
running cost when the backend reports one.

### Footer, cursor, placeholder

`← for agents` follows `? for shortcuts` on an empty prompt for the first ten seconds of a session, and ←
opens `/agents`. The effort notice (`◐ medium · /effort`, above the prompt on the right) is up for those ten
seconds and while a turn runs. The terminal cursor is hidden and an inverse cell is painted where it is. The
prompt shows a `Try "..."` example placeholder.

### Task list

Wizard's `todo` tool fills the claude look's task list the way 2.1.314 draws its Task tools: a panel above the
prompt, not rows in the transcript (the `todo` call itself leaves no row either). `ctrl+t` hides and shows it,
and the mode line says which (`ctrl+t to hide tasks` / `ctrl+t to show tasks`) in place of `? for shortcuts`.

While a turn runs the list hangs under the spinner: the first five tasks in order (`✔` done, `◼` in progress,
`◻` pending), then a count of the rest (`… +1 in progress, 3 pending, 3 completed`). Between turns it has a
heading, `14 tasks (3 done, 1 in progress, 10 open)`; past five tasks, unfinished ones come first. A finished list
goes away when the turn ends. A task's text is cut with `…` at `width - 15`. With a task in progress the spinner
names it instead of a verb, by its `activeForm` ("Changing hello to hi") or by the task's own text. `TodoWrite`,
`TaskCreate` and `TaskUpdate` pass `activeForm` into the `todo` item's `active_form`, which reaches the look in
the ACP `plan` update's `_meta.active_form`.

### Detailed transcript

`ctrl+o` writes paths from the working directory with a `./` (`Read(./src/lib.rs)`, `Read(./../outside.txt)`)
when that is shorter than the absolute path, and the absolute path otherwise (`Read(/etc/hostname)`). The usual
view drops the directory and the `./` (`Update(main.rs)`). File names are not hyperlinks in either view.

### Plan mode

`⏸ plan mode on (shift+tab to cycle)` shows in the footer. The approval dialog offers 2.1.314's three ways out:
`Yes, and use auto mode` (when Wizard has a mode that approves for itself), `Yes, manually approve edits`, and
`Tell Wizard what to change`, a line of text. Typing there, or picking it with `3`, takes text; Enter sends it
back as the reason the plan was turned down (`exit_plan` returns `plan rejected: <text>`), and plan mode stays
on. `shift+tab` approves and carries the text along (`The reviewer added: ...`). `ctrl+g` opens the plan in your
editor, and a saved edit goes to the model with the approval. An approved plan prints
`User approved Claude's plan`, the plan file and the plan.

Differences: Wizard keeps the plan in `.wizard/plan.md` (Claude Code in `~/.claude/plans/<slug>.md`), and after
approval it goes back to the mode the plan was entered from, where 2.1.314 switches to the mode the option named.

### Welcome screen model line

2.1.314 prints `Haiku 5.5 · API Usage Billing` (or the plan name for a subscription). The claude look prints
`<model> · <provider>` from what wizard reports, for example `grok-4.7 · xai-oauth`: the same form, with the real
model and the real way it is paid for.

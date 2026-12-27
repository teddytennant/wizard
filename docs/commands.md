# Commands

Everything you type as `/name`: Wizard's built-in commands, the Claude Code names it answers to,
your own commands written as markdown files, and the `@path` tokens that put a file into the
prompt.

Type `/` in the TUI and a menu lists the commands with their arguments. It narrows as you type and
ranks like Claude Code's: a fuzzy match on the name first, then commands whose description has a
word starting with what you typed ([claude-code-parity.md](claude-code-parity.md#slash-menu-ranking)).
In the TUI, `/help` (or `?` on an empty prompt) opens the keys in a panel over the conversation;
other surfaces print the command list. A `/word` that is not a command, not one of yours, not a skill and
not a path such as `/tmp` gets `Unknown slash command: word` instead of a model turn.

## Built-in commands

The Agent column says whether the agent may run the command itself through its `run_command`
tool ([below](#what-the-agent-may-run)).

### Conversation and session

| Command | What it does | Agent |
|---------|--------------|-------|
| `/clear` | Clear the conversation. The session file rotates; the old one stays in `~/.wizard/sessions/` | no |
| `/compact` | Summarize older history into a progress note now, instead of waiting for the threshold ([usage.md](usage.md#compaction)) | yes |
| `/rewind [turn [code\|conversation\|both\|summary]]` | Go back to before a turn: the code, the conversation, both (the default) or a summary from there; no argument opens the turn picker ([checkpoints.md](checkpoints.md)) | no |
| `/resume [id]` | Reopen a past session; no argument opens the session picker | no |
| `/resume-claude` | Names `wizard resume --claude`, which continues a conversation from Claude Code's history ([usage.md](usage.md#from-claude-code)) | no |
| `/btw <question>` | Ask a side question against the conversation without adding it to history. Works while a turn runs | no |
| `/fork <task>` | Start a background side quest that inherits the whole conversation; its report comes back when it finishes. With no task it is `/branch` | no |
| `/agents` | Browse the subagent roster; Enter pre-fills a delegation request | no |
| `/goal [text\|clear\|resume]` | Show or set the standing goal and keep working toward it ([below](#goal)) | setting only |

### Model, effort and modes

| Command | What it does | Agent |
|---------|--------------|-------|
| `/model [tag]` | Show the model, or switch to `tag`; no argument opens the picker | with a tag |
| `/effort [low\|medium\|high\|xhigh\|default]` | Reasoning effort for models that take one (xAI Grok 4.x, OpenAI o-series and gpt-5). No argument opens the picker; `default` (or `off`) goes back to the provider's default | with a level |
| `/mode [genie\|sovereign\|chat]` | Show or switch the mode. `/genie`, `/sovereign` and `/chat` are shortcuts ([modes.md](modes.md)) | with a mode |
| `/plan` | Toggle plan mode: read-only until a plan is approved. Shift+Tab cycles genie, ask, plan, omakase | yes |
| `/omakase` | Toggle omakase: plan mode where the agent decides and approves its own plan ([modes.md](modes.md)) | yes |
| `/fusion [config]` | Toggle model fusion, or configure the panel ([fusion.md](fusion.md)) | bare toggle |
| `/ultra [config]` | Toggle mixture of agents, or configure the roster ([ultra.md](ultra.md)) | bare toggle |
| `/provider` | Add, remove or switch providers; no argument opens the menu. `/providers` works too | no |
| `/login [provider] [key] [model]` | Add a provider, same as `/provider add`. Bare `/login` opens the add list | no |
| `/login xai [force]` | xAI OAuth sign-in. A live session is kept unless you pass `force`. Claude and Cursor sign in from the shell with `wizard auth login <provider>` | no |
| `/login chatgpt [force]` | ChatGPT sign-in, the same way: the browser opens (the URL is printed too), then the provider is added and switched to. Esc stops the wait. An editor other than Wizard's own terminal is told to run `wizard --login chatgpt` | no |
| `/server [status\|start\|stop]` | Manage a model server running on this machine | no |

A provider, model or effort you pick becomes your default: it is written to
`~/.wizard/config.toml`, and every later session starts on it, in every look
and `wizard -p`. Sessions already open keep theirs. A model you pick is pinned
(`model_pinned = true`), so an xAI provider stops following the newest Grok. A full look's
`--model` and `--effort` flags are for one run and are not saved. Over ACP and the gateway a pick
is for that session only ([acp.md](acp.md)).

### Screen

| Command | What it does | Agent |
|---------|--------------|-------|
| `/ui [name]` | List looks or switch to an installed one. `/ui wizard` returns to the native TUI ([optional looks](ui-skins.md)) | no |
| `/view [compact\|full]` | Keep a turn's latest commands and edits and fold its other tool calls into one line, or show them all; no argument flips it ([usage.md](usage.md#compact-view)) | no |
| `/diff` | Toggle the git diff sidebar | yes |
| `/todos` | Toggle the todo list above the composer | yes |
| `/dashboard` | Names `wizard agents`, which shows every running session ([usage.md](usage.md#wizard-agents)) | yes |
| `/vim` | Toggle vim-style editing of the composer | yes |
| `/settings` | Says which command changes which setting; `wizard setup` in a shell asks about all of them | yes |

### Reports

| Command | What it does | Agent |
|---------|--------------|-------|
| `/status` | Model, provider, mode, effort, session id, usage, todo progress, background tasks | yes |
| `/cost` | Session tokens, priced when the provider has rates set ([usage.md](usage.md#token-usage-and-cost)) | yes |
| `/usage` | Plan limits of every signed-in subscription, plus the session's tokens on an API-key provider ([usage.md](usage.md#subscription-limits)) | yes |
| `/bashes` | Background tasks started by `execute` with `run_in_background` ([tasks.md](tasks.md)) | yes |
| `/memory [read\|forget <name>]` | List saved project memories, show one, or forget one ([memory.md](memory.md)) | yes |
| `/turing [compile\|question\|answer\|veto\|endorse]` | The log of your judgments the agent learns preferences from | yes |
| `/computer` | Whether computer use is set up, and how ([computer-use.md](computer-use.md)) | yes |
| `/doctor` | The same checks as `wizard doctor` ([doctor.md](doctor.md)) | yes |
| `/help` | The commands this surface runs, and the ones it does not | yes |

### Extending Wizard

| Command | What it does | Agent |
|---------|--------------|-------|
| `/reload` | Reload skills, scripted tools, MCP servers and command files without a restart | yes |
| `/evolve [--deep] <desc>` | Add a skill, MCP server, scripted tool or subagent; `--deep` rebuilds the binary ([evolve.md](evolve.md)) | no |
| `/plugins [search\|list\|install <spec>\|remove <name>]` | Install Pi packages for Wizard, Pi, or both ([pi-plugins.md](pi-plugins.md)) | no |
| `/publish [branch]` | Fork Wizard to your GitHub and get a one-line installer ([market.md](market.md)) | no |

### Leaving

`/quit` exits. `/exit` and `/q` do the same; the menu offers `/quit` and `/exit`.

### `/goal`

`/goal <text>` saves a standing goal to `.wizard/mission.toml` and starts working on it. Each time
the agent stops, a critic that never saw the work examines the project (it can run the build and
tests but cannot write) and returns ACHIEVED or NOT ACHIEVED. NOT ACHIEVED sends what has to
change back and the loop goes on. A turn cut off by its step budget continues without a critic,
since nothing is finished to judge. The status line reads `◎ /goal active (3d · round 4)`, or
`critic reviewing` while one is out.

- `/goal` alone shows the goal.
- `/goal clear` stops the loop and deletes the goal. A running turn finishes unless you press Ctrl-C.
- Ctrl-C on a goal turn stops the loop and keeps the goal. `/goal resume` picks it up with its
  clock and round, as it does after a restart; a restart never resumes a loop by itself.
- The loop also stops after three turns in a row that did no work, or three critics that could not run.

The agent may set a goal but cannot clear, resume or replace one while its loop runs. The critic
loop runs in the TUI; over ACP and the gateway the goal is only saved or cleared. The same file
drives sovereign and continuous runs ([modes.md](modes.md)).

## Claude Code names

Wizard answers to Claude Code's command names, so the habits carry over. The ones that name an
Anthropic feature with nothing behind it here (`/stickers`, `/upgrade`, `/chrome`, ...) say what to
use instead when typed, and are left out of the `/` menu and `/help`.
[claude-code-parity.md](claude-code-parity.md#slash-commands) has every Claude Code command with
its status.

These are other names for a Wizard command:

| Typed | Runs |
|-------|------|
| `/reset`, `/new` | `/clear` |
| `/continue` | `/resume` |
| `/undo`, `/checkpoint` | `/rewind` |
| `/config`, `/setup` | `/settings` |
| `/stats` | `/usage` |
| `/checkup` | `/doctor` |
| `/tasks` | `/bashes` |
| `/reload-plugins`, `/reload-skills` | `/reload` |
| `/subtask` | `/fork` |
| `/list-agents`, `/peers` | `/agents` |
| `/allowed-tools` | `/permissions` |
| `/bug`, `/share` | `/feedback` |
| `/marketplace` | `/plugin marketplace` |
| `/routines` | `/schedule` |
| `/theme` | `/ui` |
| `/focus` | `/view` |
| `/rc` | `/remote-control` |

These run a command of their own. "TUI" means the gateway and ACP refuse it; the rest run on every
surface.

| Command | What it does | Agent |
|---------|--------------|-------|
| `/permissions` | The permission posture: mode, plan mode, project trust, and the rules by where they were written ([permissions.md](permissions.md)) | bare form |
| `/hooks` | The configured hooks by event, with matcher, handler and source ([hooks.md](hooks.md)) | yes |
| `/context` | What the next request carries: model, tokens, instructions, skills | yes |
| `/mcp [reload]` | MCP servers from `mcp.toml`, `.mcp.json` and plugins ([mcp.md](mcp.md)) | yes |
| `/output-style [name]` | List or switch the output style | no |
| `/release-notes` | The newest release notes | yes |
| `/skills` | Skills and what each costs in the prompt | yes |
| `/feedback [note]` | Where to report a bug | no |
| `/schedule` | Scheduled runs ([scheduler.md](scheduler.md)) | yes |
| `/loop [interval] <prompt>` | Run a prompt again and again on the scheduler; `list`, `stop <id>`. TUI | no |
| `/branch [name]` | Copy the conversation to a new session and switch to it. TUI | no |
| `/rename [name]` | Name this session. TUI | no |
| `/cd <dir>` | Move the tools into another directory. TUI | no |
| `/background [task]` | Continue this conversation in a detached session. TUI | no |
| `/stop [id]` | List or stop background sessions. TUI | no |
| `/statusline [command\|off]` | Show or set the `statusLine` setting. TUI | no |
| `/autocompact [tokens\|off]` | Show or set the context size compaction aims under. TUI | no |
| `/fast [on\|off]` | The Anthropic provider's fast speed tier | yes |
| `/advisor [model\|off]` | Set the model the agent can ask for a second opinion | no |
| `/voice [seconds\|stop\|status]` | Dictate into the composer with a local recorder and speech-to-text. TUI | no |
| `/privacy-settings` | Where data leaves this machine | yes |
| `/sandbox` | The sandbox settings and what they deny | yes |
| `/setup-bedrock [region\|off]`, `/setup-vertex [project\|off]` | Route the Claude Code provider through AWS Bedrock or Google Vertex | no |
| `/teleport [pack\|user@host\|file]` | Continue a session from another of your machines ([cloud-equivalents.md](cloud-equivalents.md)) | no |
| `/artifacts [open\|delete\|pin <slug>\|serve]` | The local pages the Artifact tool wrote ([cloud-equivalents.md](cloud-equivalents.md)) | yes |
| `/remote-control [on\|off]` | How to attach to this machine, and an HTTP trigger token. TUI | no |
| `/remote-env` | Where triggers run on this machine | yes |
| `/desktop [open]` | Check for the [optional desktop app](https://github.com/teddytennant/wizard-clients); `open` launches it | no |
| `/mobile` | How to connect the [Android app](https://github.com/teddytennant/wizard-clients) over SSH | yes |
| `/ide` | How to use Wizard from an editor | yes |
| `/terminal-setup` | Terminal and keyboard notes | no |
| `/workflows [stop] [run id]` | List workflow runs, show one, stop one ([workflows.md](workflows.md)) | no |
| `/keybindings [init]` | Show or create the keybindings file. TUI | no |
| `/logout <xai\|chatgpt>` | Sign out of a provider account. TUI | no |
| `/import [claude]` | Import MCP servers, commands and spinner verbs from Claude Code. TUI | no |
| `/export [file]` | Write the conversation to a file, or the clipboard. TUI | no |
| `/copy [N]` | Copy the Nth latest reply to the clipboard. TUI | no |
| `/plugin [list\|install\|uninstall\|enable\|disable\|validate\|marketplace ...]` | Manage Claude-format plugins and marketplaces. TUI ([plugins.md](plugins.md)) | no |

These answer with one line saying the feature is not available here: `/color`, `/usage-credits`,
`/passes`, `/upgrade`, `/rate-limit-options`, `/heapdump`, `/insights`, `/restart`, `/autofix-pr`,
`/chrome`, `/design`, `/design-sync`, `/design-login`, `/design-consent`, `/design-revoke`,
`/install-github-app`, `/install-slack-app`, `/powerup`, `/radio`, `/stickers`, `/tui`,
`/web-setup`, `/claude-api`, `/dataviz`, `/plugin-authoring`, `/auto-mode-setup`.

Claude Code's `DISABLE_<NAME>_COMMAND` variables turn the same commands off here:
`DISABLE_LOGIN_COMMAND`, `DISABLE_LOGOUT_COMMAND`, `DISABLE_UPGRADE_COMMAND`,
`DISABLE_FEEDBACK_COMMAND` (or `DISABLE_BUG_COMMAND`), `DISABLE_DOCTOR_COMMAND`,
`DISABLE_EXTRA_USAGE_COMMAND` (`/usage-credits`), `DISABLE_INSTALL_GITHUB_APP_COMMAND`, and
`DISABLE_COMPACT` for `/compact`.

## Where commands run

The TUI runs every command above. Over ACP (editors, Wizard GUI, the Android app) and the Telegram
gateway, a command that needs a screen or a picker is refused, and `/help` there lists what runs
and names the rest. Headless `wizard -p` does not run built-ins: a `/word` there goes to the model
unless it names one of your commands.

The full looks (`/ui opencode` and the rest) have Wizard's commands plus a few of their own; see
[ui-skins.md](ui-skins.md#slash-commands-in-the-full-looks).

## What the agent may run

The agent runs commands with its `run_command` tool, passing the line as you would type it
(`/effort high`, `/model claude-sonnet-5-6`, `/reload`). A command it queues runs when the current
turn ends, so a model, mode or effort change applies from the next turn on. For context pressure
the agent has the `compact` tool, which works mid-turn on every surface; a queued `/compact` waits
for the turn to end ([usage.md](usage.md#agent-managed-context)).

The Agent columns above are the whole list; everything else is refused, and the refusal is the
tool's result, so the model reads why. In short, the agent cannot:

- stop at a picker: `/model`, `/mode` and `/effort` need their argument, and `/fusion config`,
  `/ultra config` and `/agents` are refused;
- end, clear, rewind or switch the session: `/quit`, `/clear`, `/rewind`, `/resume`, `/resume-claude`;
- set up or change the tool: `/provider`, `/login`, `/publish`, `/evolve`, `/server`, `/plugins`;
- change your screen: `/ui`, `/view`;
- open your side threads: `/btw`, `/fork` (it has `spawn_subagent` for its own background work);
- clear or resume a goal, or set a new one while a goal loop runs;
- run a plugin's command, or `/permissions` with arguments.

Only the TUI applies commands the agent queues. Headless runs, the gateway, ACP and subagents
(including `/ultra` candidates) refuse the tool.

## Custom commands

A custom command is a markdown file whose body is a prompt. Wizard loads them from, lowest
priority first:

1. the prompt commands built into the binary: `/init`, `/review` (also `/code-review`),
   `/security-review`, `/pr-comments`, `/simplify`, `/recap`, `/add-dir`, `/debug`, `/verify`,
   `/update-config`, `/run`, `/run-skill-generator`, `/team-onboarding`,
   `/fewer-permission-prompts`, `/workflow-authoring`, and the workflow commands `/deep-research`
   and `/batch`
2. enabled Claude-format plugins, as `/plugin:name`
3. `~/.claude/commands/`, then `~/.wizard/commands/`
4. `<project>/.claude/commands/`, then `<project>/.wizard/commands/`

A later source replaces a command of the same name from an earlier one, so a project command beats
a global one, and a `.wizard` file beats a `.claude` file at the same level. A project set up for
Claude Code works with no import. Built-in commands win a name clash with any of these.
`CLAUDE_CODE_DISABLE_BUNDLED_SKILLS` turns off the ones in the binary, and
`--disable-slash-commands` turns off all of them.

The file name is the command: `review.md` is `/review`, and `team/deploy.md` is `/team:deploy`.
Frontmatter can give a `description` for the menu:

```markdown
---
description: review a file against the project conventions
---
Review $1 carefully. Check it against the conventions in @WIZARD.md.
Focus on: $ARGUMENTS
```

| Placeholder | Expands to |
|-------------|------------|
| `$ARGUMENTS` | everything typed after the command name |
| `$1` to `$9` | the whitespace-separated arguments; a missing one is empty |

Expansion is one pass, so `$` text inside the arguments is never expanded again. A template with no
placeholder still gets what you typed, appended as `ARGUMENTS: ...`. With `syntax: pi` in the
frontmatter the body uses Pi's template syntax instead (`$@`, `${1:-default}`, `${@:2}`).

`/review src/app.rs` in the TUI, `wizard -p "/review src/app.rs"` headless and the same line over
ACP all expand the same way. The transcript shows what you typed; the model gets the expanded
text. `/reload` picks up new and edited files.

## @file references

A token `@path` that names an existing file is replaced by a fenced block with the file's contents:

```
explain @src/main.rs and how it relates to @docs/architecture.md
```

- Paths are relative to the project root; absolute paths and `~/` work too.
- Each file is cut at 50 KB, with a note saying so.
- An image (`.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`) becomes an `[image: name]` placeholder and is
  attached for models that take images. A pasted image path or `data:image/...;base64,...` URL
  works the same way.
- A token that is not a file stays as written, so `user@host` and decorators pass through. `@@path`
  is never expanded.
- In the TUI, Tab after `@` completes the path from its directory.

Pasting an image from the clipboard attaches it directly, shown in the composer as `[Image #1]`.
If the terminal does not pass the paste through, Ctrl-V reads the clipboard with `wl-paste` or
`xclip` on Linux and `pngpaste` or AppleScript on macOS.

The expansion happens before the prompt reaches the agent, so the file contents are part of the
conversation and of the session file.

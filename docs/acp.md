# ACP (editor embedding)

Wizard speaks the [Agent Client Protocol](https://agentclientprotocol.com/),
so ACP editors (**Zed**, **Neovim** (CodeCompanion / avante), **Emacs**) can
drive it as their coding agent. The native `wizard-tui` and the
[optional clients](https://github.com/teddytennant/wizard-clients) use the same protocol.

```bash
wizard acp
```

Runs an ACP agent over stdin/stdout. It loads your `~/.wizard` config (so it
uses whatever provider and model you've set) but never onboards or opens a TUI:
stdin and stdout carry the JSON-RPC protocol. You normally don't run it by hand;
you point an editor at the command.

## Wiring it into an editor

The command an editor needs is `wizard acp`. In **Zed** (`settings.json`):

```json
{
  "agent_servers": {
    "Wizard": {
      "type": "custom",
      "command": "wizard",
      "args": ["acp"]
    }
  }
}
```

Then pick **Wizard** from the Agent Panel's new-thread menu. Past Wizard
conversations for the open project show up in the panel's thread history,
including ones started in the TUI or another client, and reopening one
continues it with its full context.

Neovim and Emacs ACP clients take the same command in their own config. Point
the editor at a project directory; each conversation you open becomes a Wizard
session rooted at that directory (`session/new` carries the cwd, and every tool
resolves paths against it).

## What you get

Per turn, Wizard streams back as it works:

- **Assistant text** and **reasoning** (`agent_message_chunk` /
  `agent_thought_chunk`) as they stream.
- **Tool calls** (`tool_call` / `tool_call_update`): every tool shows up in the
  editor's tool view with a title and a running → completed/failed status. Five
  kinds are mapped by name: read (`read_file`, `list_files`, `git_status`,
  `git_diff`), edit (`write_file`, `edit_file`, `apply_patch`), search (`search_files`,
  `web_search`, `x_search`), execute (`execute`), fetch (`web_fetch`).
  Everything else (`memory`, `todo`, `generate_image`, every MCP tool) is
  reported as `other`, which is in practice the most common kind.
  While an `execute` call runs, a `tool_call_update` with no status carries the
  last few KiB it has printed, a few times a second. Each replaces the one before,
  and the final update carries the result.
- A **stop reason** when the turn ends: exactly `end_turn`, `cancelled`, or
  `max_turn_requests`. A run that hit `--max-hours` or a circuit breaker also
  reports `end_turn`, since ACP has no reason for either.

Cancelling in the editor (`session/cancel`) interrupts the turn cooperatively at
the next stream or tool boundary. Wizard does its own file and shell I/O, and
asks the editor for permission only when [permission prompts](permissions.md) are on.

## Choosing the model, effort, and mode

Every session advertises five config options in its `session/new` and
`session/load` answers, and a client changes them with
`session/set_config_option`:

- **`model`** (category `model`): every provider in `~/.wizard/config.toml`
  with the models it can run, as `<provider>/<model>` ids:
  `xai-oauth/grok-4.6`, `chatgpt/gpt-5.6-sol`,
  `openrouter/anthropic/claude-sonnet-5`. A provider's configured model is
  always offered; the rest come from the provider's own model list, fetched in
  the background and cached in `~/.wizard/cache/acp-models.json` (refreshed
  after 12 hours, or when a provider is added or pointed somewhere else). Image,
  video, speech, and embedding models are left out. With no providers
  configured, the one choice is `local/<model>`.
- **`thought_level`** (category `thought_level`): `default`, `low`, `medium`,
  `high`, `xhigh`, the same levels as `/effort`, sent to models that take a
  reasoning effort and ignored by the rest.
- **`wizard_mode`**: `genie`, `sovereign` or `chat`, as `/mode`. `chat` is
  plain conversation with web search and nothing else (see
  [modes.md](modes.md#chat-mode)); it is what a chat app wants.
- **`search_backend`**: which backend `web_search` uses: `auto` (Grok when
  signed in with xAI, else DuckDuckGo; the description says which it is right
  now), `grok`, or `duckduckgo`. A keyed backend from `[web] search_backend`
  (Brave, Tavily, Exa, Serper) is listed too when it is the configured one.
  See [web.md](web.md).

A choice applies to that session only and is not written to your config, so
switching models in one editor thread does not change the TUI's model or any
other session. A client can ask for the user's own pick to be the default as
well: with `"_meta": {"wizard": {"saveDefault": true}}` in
`session/set_config_option`, a model (with its provider) or an effort is saved
to `config.toml`, and later sessions start on it. In `session/prompt` the same
`_meta` saves what `/provider use`, `/provider add`, `/model` or `/effort`
picks. The native `wizard-tui` sends it for picks, not for `--model` or for setting a
session's model again. When the save fails the choice still applies, and
`_meta.wizard.saveError` in the answer (for a command, its text) says why.
Effort, mode and search backend apply in place; a model switch
rebuilds the session's agent over its saved history, so the conversation
continues on the new model. The answer carries the options' new state. Options can be set
between turns, not while one is running. A session reopened with
`session/load` starts from your config's defaults again, and the client sets
its choices anew.

A client that opens a session only to read these options (to fill a model
picker) leaves nothing behind: sessions that were never prompted are removed
when the server exits, whether stdin closes or it is stopped with SIGTERM.

## Slash commands

After `session/new` and `session/load`, Wizard sends an
`available_commands_update` listing the slash commands it runs over ACP, each
with a short description and, where the command takes one, an input hint. A
prompt whose first word is one of them runs through the same command code the
TUI uses instead of going to the model, and its answer comes back as
`agent_message_chunk`s followed by `end_turn`. It applies to that session only,
unless the prompt asks for it to be saved (see above).
When it changes the model, effort, or mode, a `config_option_update` follows so
the client's pickers match.

Advertised:

| Command | Over ACP |
|---|---|
| `/model <provider>/<model>` | switch this session's model (a bare tag stays on the current provider). Bare `/model` points at the model menu |
| `/mode <genie\|sovereign\|chat>`, `/genie`, `/sovereign`, `/chat` | switch mode |
| `/effort <low\|medium\|high\|xhigh\|default>` | set reasoning effort |
| `/plan`, `/omakase` | toggle plan mode (the editor is asked to approve a finished plan) |
| `/rewind [turn [what]]` | list rewindable turns, or go back to before one: `code`, `conversation`, `both` or `summary` |
| `/compact` | summarize older history now |
| `/btw <question>` | side question that stays out of history |
| `/fork <task>` | background side quest; its report lands on the next turn |
| `/agents` | list the subagents |
| `/evolve [--deep] <desc>`, `/publish [branch]` | as in the TUI |
| `/provider`, `/provider add <name> [key]`, `/provider use <name>`, `/provider remove <name>` | list providers with their state, add one (checked with one request first), switch this session, remove one and its stored key |
| `/fusion`, `/ultra` | toggle, per session. A model switch leaves fusion |
| `/server [status\|start\|stop]` | local model server |
| `/diff` | the working tree's git diff, as text |
| `/todos` | the todo list, as text |
| `/cost`, `/usage`, `/status`, `/bashes`, `/doctor`, `/computer` | reports |
| `/memory [read\|forget <name>]`, `/turing`, `/goal [text\|clear\|resume]` | as in the TUI, except that no critic loop runs here: the goal is saved or cleared, and the next message starts the work |
| `/reload` | skills and scripted tools (MCP servers stay connected) |
| `/help` | this list |

A session starts even when its provider does not answer, so `/provider` can be
typed to leave it. A prompt on a provider with no key, no sign-in, or a local
server that is not running is answered at once with what is wrong and the
provider list, without a request to the model.

Not run over ACP, and answered with what to use instead if typed: `/clear`
(start a new thread; the client owns the session id), `/resume` (the client's
thread history), `/resume-claude`, `/settings`, `/dashboard`, `/vim`, `/view`,
`/quit`, `/exit`. `/login <provider>` names the `wizard --login` command to run
in a shell, unless the client says it can wait for a browser sign-in
(`"_meta": {"wizard": {"signIn": true}}` in `initialize`). Then `/login` is
advertised, Wizard sends `_wizard/sign_in`, and the client answers with
`authenticate`. Plugin commands are advertised unless the
plugin restricts them to other surfaces.

Custom commands from `~/.wizard/commands/` and the project's `.wizard/commands/`
are expanded before the prompt goes to the model, and so are `@file`
references, as in the terminal and `wizard -p`. Custom commands and skills are
advertised with `_meta.custom: true` (skills also `_meta.skill: true`), since a
prompt naming one is a model turn rather than a command answered here.

Any other `/word`, and paths like `/etc/hosts`, go to the model as typed. A
client can ask for the other behavior: with `"_meta": {"wizard":
{"unknownCommands": true}}` in `initialize`, a `/word` that is not a command,
custom command, skill or path gets `Unknown slash command: <word>` as the
answer, with no model call. The terminal UI and the full looks always answer
that way.

## Subagents and messages during a turn

Two extensions, both off unless the client uses them. Other clients see
nothing new.

With `"_meta": {"wizard": {"subagents": true}}` in `initialize`, the server
sends a `_wizard/subagents` notification whenever a subagent run starts,
changes what it is doing, or ends, including background runs after their turn
is over. Each one carries every row of the session, so a client keeps only the
newest:

```json
{"sessionId": "…", "subagents": [
  {"run": 7, "name": "worker", "task": "find the slow test", "background": true,
   "activity": "execute: cargo test", "started": 1796000000, "ended": null, "failed": null}]}
```

`started` and `ended` are Unix seconds. `failed` says why a run that ended did
not finish its task. A finished row is sent for a while longer, then dropped.

A `_wizard/steer` notification, `{"sessionId": "…", "text": "…"}`, hands the
running turn a message from the user. The agent reads it at the top of its
next step, after the tool calls of the current one and without stopping a
subagent, and the server sends the text back as a `user_message_chunk` at that
point. If the turn ends first, the message runs as one more turn inside the
same `session/prompt`. A steer sent while no turn runs, or after a cancel, is
dropped, so a client that got no `user_message_chunk` for it sends it again as
a prompt.

A `_wizard/background` notification, `{"sessionId": "…"}`, is the user's Ctrl+B: every
foreground `execute` and subagent the turn is waiting on becomes a background task (see
[tasks](tasks.md#ctrlb)) and the turn goes on. With nothing running there is nothing to move.
If a steered message is waiting, the calls of the step that have not started are not run
either, so send the steer first to have it read now.

Each advertised command carries `_meta.duringTurn`: what a `/command` prompt sent while a turn runs
does. `now` runs at once on what the turn leaves in the open (usage, status, `/btw`, `/diff`) and is
answered with the turn still going; `at_end` is answered with a line saying it runs when the turn
ends, and runs then, before that turn's `session/prompt` is answered; `wait` is refused with
"a turn is running", for the client to queue. What a command said during a turn comes as an
`agent_message_chunk` with `_meta.wizard.command` true, so it is not taken for the turn's text.
A command sent between turns answers with one chunk marked `_meta.wizard.answer`, so that the
answers to several commands sent in a row can be kept apart.

While `session/new`, `session/load` or a change of model waits for a local model to be downloaded
or started, the server sends `_wizard/loading` notifications, `{"text": "…", "start": true}`, before
the request is answered. `start` marks a new step, not a byte count, and an empty `text` ends the
wait. A `_wizard/stop_loading` notification gives up: a session opens all the same, a change of
model fails and the old one stays, and what was downloaded is kept.

Wizard's own lines in the message stream (`[wizard] text`) carry `_meta.wizard.level`: `info` for a
notice, `error` for an error. A client that ignores it shows every one as a warning, as before.

A `session/prompt` no longer waits for background subagents: it is answered
when the main agent's turn ends.

## Questions and `!` commands

With `"_meta": {"wizard": {"questions": true}}` in `initialize`, the
`interview` tool's questions and a pi extension's dialogs reach the client as a
`session/request_permission` on a call titled `interview`, its `rawInput`
`{"questions": [{"question", "options"}]}`. Select `answer` with
`"_meta": {"answers": [...]}`, one string per question, or `skip`. Any other
client has them declined, so the model goes on without them.

The same opt-in sends a pi extension's `sendUserMessage` as a `_wizard/message`
notification, `{"sessionId": "…", "text": "…"}`. The client takes it as a message the
user typed: it starts a turn, or waits behind the running one. A client that did
not opt in never gets it.

A prompt with `"_meta": {"wizard": {"shell": true}}` is a command the user
typed after `!`: Wizard runs it as the user's own `execute` call, under the
same permission rules and hooks as the model's, sends it as a tool call, and
keeps it and its output in the conversation for the next turn. No model call.

## Protocol and scope

`agent-client-protocol` 2.0. Implemented: `initialize`, `authenticate` (see
below), `session/new`, `session/list`, `session/load`,
`session/set_config_option`, `session/prompt`, `session/cancel`, and the
`available_commands_update` and `config_option_update` notifications. Everything
else the crate declares (`session/set_mode`, `session/set_model` (the model is
a config option instead), session forking, resuming, and deleting) answers
"method not found".

An editor on a machine where someone already ran `wizard --login` or the
first-run screen never needs `authenticate`. A client with no terminal, such
as an app running `wizard acp` on a phone, signs in through it instead.
`initialize` lists the methods this build can use:

| `methodId` | What it does |
|---|---|
| `xai-oauth` | Binds xAI's callback on `127.0.0.1:56121`, sends the sign-in URL as a `_wizard/auth_url` notification (`{"methodId", "url"}`) and to `$BROWSER`, and answers once the browser comes back, within five minutes. An xAI session already on disk is reused unless `_meta.force` is `true`. |
| `chatgpt-oauth` | The same for ChatGPT, on `localhost:1455`. |
| `api-key` | `_meta.provider` names a provider from the first-run key list (`xai`, `claude`, `openai`, `openrouter`, `gemini`, `deepseek`, ...) and `_meta.apiKey` its key; `_meta.model` and `_meta.baseUrl` are optional. The key goes to `~/.wizard/credentials.toml`. |

Each one makes its provider the active one in `config.toml`, so the next
`session/new` uses it. A second `authenticate` cancels an OAuth wait still in
flight, which frees the callback port for it.

`session/list` pages through `~/.wizard/sessions`, last written first, filtered to
the client's working directory when it names one; each entry's title is the
session's first prompt. Sessions nothing was said in are left out.

A session's id is its file under `~/.wizard/sessions`, so `session/load` works
across restarts of `wizard acp`: it rebuilds the agent over the saved history
(the same replay `--resume` does), streams the transcript back as
`session/update`s (user and assistant text, reasoning, and each tool call with
its result, each marked `_meta.isReplay`) and then answers. `initialize`
advertises this as `loadSession`.

The protocol version is echoed back rather than asserted, so a V1 client
negotiates V1. Because the crate's connection futures are `!Send`, the server
runs on a single-threaded `LocalSet`; the agent's own turns still use the
multi-thread runtime underneath.

Text prompts only for now (a prompt's non-text blocks are dropped). Not
surfaced over ACP: image results, todos (except on request, with `/todos`),
background tasks and subagent runs,
token-usage updates, and client-delegated file/terminal operations: Wizard
performs its own I/O rather than routing it through the editor. These are additive
and can come later without changing the wiring above.

## Other ACP clients

Any client that speaks ACP over stdio can drive `wizard acp`.

### Buzz

[Buzz](https://github.com/block/buzz) is a Nostr-relay workspace where people and agents share rooms. Its `buzz-acp` bridge (or Buzz Desktop) spawns `wizard acp` when the agent is @mentioned, and the agent posts back by running Buzz's `buzz` CLI, which has to be on `PATH`. Give the agent its own keypair, registered as a relay member; Buzz's README covers minting one.

Headless, with `buzz-acp`:

```bash
export BUZZ_PRIVATE_KEY="nsec1..."            # the agent's secret
export BUZZ_RELAY_URL="ws://localhost:3000"
export BUZZ_ACP_AGENT_COMMAND="wizard"
export BUZZ_ACP_AGENT_ARGS="acp"
buzz-acp --respond-to anyone
```

In Buzz Desktop, add Wizard as a custom harness that runs `wizard acp`.

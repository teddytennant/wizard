# Usage

Day-to-day reference: the TUI's slash commands, the `wizard agents`
dashboard, the subagent rail, and the core mechanics (token usage, todos,
project instructions) that work identically in every mode (genie TUI,
sovereign headless, perpetual, gateway).

## Slash commands

Everything typed as `/command` in the TUI. Tab-completion lists these with
inline hints. The list narrows as you type and ranks like Claude Code's: a
fuzzy match on the name (a letter left out of a longer name still finds it),
then commands whose description has a word starting with what you typed. See
[claude-code-parity.md](claude-code-parity.md#slash-menu-ranking).

| Command | What it does |
|---------|--------------|
| `/help` | List the available commands |
| `/clear` | Clear the conversation |
| `/model [tag]` | Show the current model, or switch to `tag` |
| `/mode [genie\|sovereign]` | Show or switch personality mode (`/genie` and `/sovereign` are shortcuts) |
| `/effort [low\|medium\|high\|default]` | Set reasoning effort for models that support it (xAI Grok 4.x, OpenAI o-series/gpt-5); no argument opens the picker, `default` clears to the provider default |
| `/plan` | Toggle plan mode. Shift+Tab cycles genie → plan → omakase |
| `/omakase` | Toggle omakase: chef's-choice plan mode, the agent decides and auto-approves its own plan ([modes.md](modes.md)) |
| `/evolve [--deep] <desc>` | Self-extend: add a skill, MCP server, scripted tool, or subagent; `--deep` rebuilds the binary ([evolve.md](evolve.md)) |
| `/reload` | Reload skills, scripted tools, and MCP servers without a restart |
| `/rewind [turn]` | Restore file checkpoints and truncate history; no argument opens the turn picker ([checkpoints.md](checkpoints.md)) |
| `/resume [id]` | Reopen a past session and continue it; no argument opens the session picker |
| `/resume-claude [id]` | Continue a conversation from Claude Code's own history; no argument opens the picker. Imports a copy — `~/.claude` is only ever read |
| `/compact` | Summarize older history into a progress note now, instead of waiting for the automatic threshold |
| `/btw <question>` | Ask a quick side question against the current conversation without adding the exchange to history or the session file (token-cheap asides mid-task; works while a turn is running) |
| `/fork <task>` | Spawn a background side quest that inherits the full conversation context (history, tools, system prompt). Runs in parallel without interrupting the main session; its report is injected into history when finished (works while a turn is running) |
| `/agents` | Browse the subagent roster; Enter pre-fills a delegation request |
| `/dashboard` | Toggle the machine-wide session manager, same view as `wizard agents` (below) |
| `/bashes` | List background tasks (`execute` with `run_in_background`), running and finished ([tasks.md](tasks.md)) |
| `/goal [text\|clear\|resume]` | Show or set the standing mission goal, then keep working toward it. Every time the agent stops, a harsh critic that never saw the work, can run the build and tests but cannot write, examines the project and returns ACHIEVED or NOT ACHIEVED. NOT ACHIEVED sends what needs to change back and the loop continues; a turn cut off by its step budget continues without a critic, because it has nothing finished to judge. The status line reads `◎ /goal active (3d · round 4)`, or `critic reviewing` while one is out. `/goal clear` stops the loop and deletes the goal; a turn already running finishes unless you Ctrl-C it. Ctrl-C on a goal turn stops the loop and keeps the goal, and `/goal resume` picks it up with its clock and round intact, as it does after a restart, which never restarts a loop by itself. The loop also stops after three turns in a row that did no work, or three critics that could not run. The agent cannot clear, resume or replace a running goal. Persists to `.wizard/mission.toml`; also drives sovereign/continuous mode. The critic loop runs in the terminal UI; other surfaces save and clear the goal |
| `/diff` | Toggle the git diff sidebar |
| `/todos` | Toggle the todo list above the input |
| `/cost` | Session token usage, with cost estimates when per-provider rates are configured |
| `/usage` | Plan limits for every signed-in subscription, whichever provider is active: xAI's weekly percent with its reset and the build/chat/voice split, ChatGPT's 5-hour and weekly windows with their resets, and, once added as providers, Claude's two windows and Cursor's billing cycle. On an API-key provider the session's token rollup follows. See [Subscription limits](#subscription-limits) |
| `/memory [read\|forget <name>]` | List the saved project memories, show one, or forget one ([memory.md](memory.md)) |
| `/status` | Session status: model, provider, mode, effort, session id, usage, todo progress, background tasks, plan/omakase, ultra (GUI also prints current context tokens) |
| `/doctor` | Environment diagnostics, same checks as `wizard doctor` ([doctor.md](doctor.md)) |
| `/provider …` | Add, remove, or switch LLM providers; no arguments opens the interactive menu |
| `/fusion [config]` | Toggle model fusion, or configure the panel ([fusion.md](fusion.md)) |
| `/ultra [config]` | Toggle mixture of agents, or configure the roster ([ultra.md](ultra.md)) |
| `/server [status\|start\|stop]` | Manage the local llama-server |
| `/login <provider> [force]` | OAuth sign-in; the TUI command accepts `xai` only. A live session is left alone unless you pass `force`. ChatGPT OAuth is `wizard --login chatgpt` from the shell, or the GUI Settings flow |
| `/publish [branch]` | Fork Wizard to your GitHub and get a one-line installer ([market.md](market.md)) |
| `/settings` | Open the in-app settings menu |
| `/setup` | The same menu under the name the first-run card prints (`/setup changes it`) |
| `/ui [name]` | List the looks, or switch to one: `wizard`, `codex`, `grok`, `opencode`, `pi`, `jcode`, `claude`, `rune` ([The interface](#the-interface)) |
| `/view [compact\|full]` | Show the conversation only, or everything; no argument flips it ([Compact view](#compact-view)) |
| `/vim` | Toggle modal (vim-style) editing of the input composer |
| `/quit` | Exit Wizard |
| `/exit` | The same thing, under the other name people type. `/q` is accepted too, though only `/quit` and `/exit` are offered by tab-completion |

Your own commands (markdown files that expand into prompts) sit alongside
these; see [commands.md](commands.md), which also covers `@path` file
references.

### Defaults

The provider, model or effort you pick is also your default: it is saved to
`~/.wizard/config.toml`, and every session after that starts on it, in the
house UI, the full looks and `wizard -p`. Sessions that are already open keep
theirs. A model you pick is pinned (`model_pinned = true`), so an xAI provider
stops following the newest Grok. A full look's `--model` and
`--effort` flags are for one run and are not saved. In Wizard GUI, editors and the messaging gateway a
pick is for its own session ([acp.md](acp.md)).

### Agent-run slash commands

The agent can run these same commands itself with the native `run_command`
tool, it passes a command line exactly as you would type it (e.g.
`/effort high`, `/model claude-sonnet-5`, `/reload`). So the agent can raise
its own reasoning effort for a hard task, switch models, or reload skills
without you stepping in. For context pressure, prefer the native **`compact`
tool** over `run_command` → `/compact`: `compact` runs mid-turn on every
surface (including headless and the gateway), while a queued `/compact` only
runs after the current turn finishes and only on interactive surfaces. See
[Agent-managed context](#agent-managed-context).

Because a turn already in flight can't be reconfigured, a queued command runs
the moment that turn finishes, effort, model, and mode changes therefore take
effect on the **next** turn.

The agent's set is an **allowlist**, not "everything minus a few": it may run
`/model <tag>`, `/mode <mode>`, `/effort <level>`, `/goal`, `/diff`, `/todos`,
`/dashboard`, `/cost`, `/usage`, `/memory`, `/doctor`, `/status`, `/bashes`, `/compact`,
`/reload`, `/plan`, `/omakase`, `/settings`, `/vim`, `/help`, and `/fusion` and
`/ultra` as bare toggles. Everything else is refused with a note the agent
sees, and the refusals are broader than the obvious ones: anything that would
park the agent at an interactive picker (`/model`, `/mode` or `/effort` with no
argument, `/fusion config`, `/ultra config`, `/agents`), that ends or rewinds
the session (`/quit`, `/clear`, `/rewind`, `/resume`), that sets up providers
or rewrites the binary (`/provider`, `/login`, `/publish`, `/evolve`), that
manages the local server (`/server`, all subcommands including `status`), that
repaints your terminal (`/ui`, `/view`), or that peels off another thread the agent
has native tools for (`/btw`, `/fork` — `spawn_subagent` is the agent's route).

Only the interactive surfaces (TUI and GUI) apply these commands; the tool is
refused outright in headless `-p` runs, the gateway, ACP, and subagents
(including `/ultra` lenses), nothing is silently dropped. The GUI narrows the
set further, since `/vim`, `/ui`, `/view`, `/quit` and `/exit` are terminal-only
there.

### Queued user messages

While a turn is running you can keep typing and press **Enter**. The message
lands in the transcript immediately, is announced with a "queued (will send
after this turn)" notice, and runs automatically once the current turn finishes
(after any slash commands the agent itself queued via `run_command`). Multiple
messages stack FIFO; the status bar shows `queued N` while any are waiting.
The queue is capped (32); overflow keeps the composer text so nothing is lost.
`/clear` and Ctrl-C interrupt both drop the queue, a cleared or interrupted
conversation shouldn't auto-fire prompts that no longer apply.

### `/fork` vs `/btw` vs `spawn_subagent`

Three ways to peel work off the main thread, each with a different contract:

| | Context | Tools | Lands in history? | Who starts it |
|---|---|---|---|---|
| `/btw <question>` | Full conversation (snapshot) | None (one-shot answer) | No (token-cheap aside) | You, mid-turn OK |
| `/fork <task>` | Full conversation (snapshot) | Parent's tools minus five: `spawn_subagent`, `run_command`, `exit_plan`, `interview`, `compact` | Yes, report injected when the fork finishes | You, mid-turn OK |
| `spawn_subagent` | Only the `task` string you write | Chosen subagent's scope | Yes, same background drain as `/fork` | The agent |

`/fork` is the "true parallel agent" path: you stay in the main thread, the
fork inherits everything it needs with zero re-explanation, and its findings
come back as a system note the main model sees on its next turn (or on the
idle drain if you're between turns). Watch it on the subagent rail below the
composer (↓ focuses it); kill it from there the same way as any other
background subagent.

## The interface

The TUI can wear another coding agent's chrome. `/ui` lists the looks and
`/ui <name>` switches:

| Interface | Look |
|-----------|------|
| `wizard` (default) | The house look: one rule over the composer, `❯` for you and `·` for the agent, and a status line that reads `model · branch · context · cost`. [design.md](design.md) is the standard it is held to |
| `codex` | OpenAI Codex's: a `>_` banner, `›` for you and `•` for the agent, `Ran <cmd>` headers with a `└` output arm, no composer frame at all, and `Working (step 3 • 12s • esc to interrupt)` |
| `grok` | Grok Build's: a `┃` bar down the left of every block, colored by whose block it is, a boxed composer, and `Thinking… step 3 · 12s` |
| `opencode` | OpenCode's layout, as its own UI (`wizard-ui-opencode`) |
| `pi` | Pi's layout, as its own UI (`wizard-ui-pi`) |
| `jcode` | jcode's layout, as its own UI (`wizard-ui-jcode`): numbered prompts, a header that scrolls away with the transcript, the composer right under the last line until the screen fills |
| `claude` | Claude Code's layout, as its own UI (`wizard-ui-claude`): the three-line header, the prompt box held at the bottom with the mode line under it, folded tool rows and coloured diffs |
| `rune` | Wizard's own full-screen UI (`wizard-ui-rune`): the conversation fills the screen, the composer and what is still running are pinned to the bottom, the wheel and PgUp/PgDn scroll. `--inline` draws it in the terminal's scrollback instead. See [rune](#rune) |

**Full looks.** `opencode`, `pi`, `jcode`, `claude` and `rune` are separate programs installed
next to `wizard`, and so are `codex` and `grok` when `wizard-ui-codex` or
`wizard-ui-grok` is there; without one, those two are drawn in the TUI as
above. The installer puts all seven next to `wizard` from the release tarball.
A source install, or a release from before that, builds them when `cargo` is
available. Switching to a full look quits the TUI and starts it. Inside the
look, `/ui wizard` saves the choice, and quitting the look brings the TUI back.
`wizard agents`, `-p`, `--resume`, `--plan` and `--mode` always open the TUI.
The `codex` full look runs full screen, as current Codex does: the chat takes
the terminal's alternate screen and scrolls its own transcript (mouse wheel,
PgUp/PgDn, Esc to return to the bottom). For the inline mode, which leaves the
conversation in your terminal's scrollback, start it with `--no-alt-screen` or
put `alternate_screen = "never"` in `~/.config/codexw/config.toml`.
The full looks all have the same slash commands, Wizard's own; a few add
display ones such as opencode's `/theme` ([ui-skins.md](ui-skins.md#slash-commands-in-the-full-looks)
has the list).

**A skin is a look, and only a look.** The commands stay Wizard's (`/model`,
`/fusion`, `/ultra`, `/publish`), onboarding is Wizard's, the provider
and the keys are yours, and the status line still reports Wizard's own state —
mode, the `ULTRA ×N` multiplier, background subagents, the context meter —
under both. Wearing Codex's chrome does not give you Codex. The home
screen says whose look it is for that reason.

`/ui` **persists**: it writes `[ui] skin` to `~/.wizard/config.toml`, so the
choice survives a restart. The first run asks which look to start in, and
the interface row under `/setup` cycles the three the TUI can draw.
Resolution order at startup is **`[ui] skin` in `config.toml`, then
`WIZARD_SKIN`, then `wizard`**; a blank value at either level counts as unset.

A skin also brings its **palette** — `codex` wants cyan, `grok` wants violet
on gray — and switching always brings it along. There was once a separate
`[ui] theme` key, above a `WIZARD_THEME` variable, so a palette could be set
independently of the chrome around it; in practice its main effect was that
`/ui codex` drew Codex's frame in the previous skin's colors for exactly the
people who had bothered to set one. Chrome and palette now travel together.

Two house rules survive every skin, because they are what keeps the TUI
legible when the terminal is not: **no background colors** (everything paints
on the terminal's own background, so Grok Build's tinted blocks become the bar
alone) and **no meaning carried by hue only** (glyphs and brightness say it
first, so the skins still read under `NO_COLOR` and on a 16-color terminal).

Implementation notes and the full attribution live in
[ui-skins.md](ui-skins.md).

### Compact view

Compact view is the default. It shows your messages and the model's
prose, and folds each turn's commands, edits, reads and other tool calls into
one line: `▸ ran 3 commands · edited 2 files`. Click that line, or Tab to it
and press Enter, to open the cards (diffs included). Ctrl-T opens or closes
every turn. `/view full` (or Ctrl-O) shows every card; `/view compact` or
Ctrl-O again returns. The choice is saved in `[ui] compact`. Set `compact = false`
to start verbose. A missing key means compact.

Selecting text is a drag, and the drag is copied when you release. A click
without a drag opens a `▸` line or a tool card, so it is not a selection.
The terminal's own mouse selection is off while Wizard has the mouse; Ctrl-Y
copies the last reply without one.

It changes the screen only. The model still sees every tool result, and
`/compact` is the unrelated command that summarises its context. A subagent's
pane stays full.

### Where the looks come from

Both borrowed looks come from Apache-2.0 sources —
[openai/codex](https://github.com/openai/codex) (`codex-rs/tui`) and
[xai-org/grok-build](https://github.com/xai-org/grok-build)
(`crates/codegen/xai-grok-pager*`) — and the algorithms ported from them are
credited at each site. [ui-skins.md](ui-skins.md) has the file-by-file table,
and `NOTICE` carries the licence attribution. Trademarks belong to their
owners. A skin reproduces the chrome and nothing else: the name on the screen,
the commands, the model and every fact reported on it are Wizard's.


### rune

`/ui rune` (or `wizard-ui-rune` on its own) draws on the whole screen: the conversation fills it
from the top, and the composer and a line of model, mode and branch are pinned to the bottom. The wheel and PgUp/PgDn scroll the conversation; End, with an
empty composer, goes back to the bottom. Drag
across the conversation to select and copy it: wrapped lines are copied as they were written, and
a drag held at the top or bottom edge keeps scrolling. Double-click copies a word, triple-click a
line, and a click in the composer moves the cursor. Esc with text selected only drops the
selection. Shift-drag is still the terminal's own selection.

A running command is shown whole, and says so when it is taller than the screen. Once they have
worked, reads, searches, plain commands and other calls share one dim row (`read 3 files, ran git
status`). Edits, checks, subagents and anything that failed keep rows of their own, and
`ctrl+o` has the output of every call.

Wizard sends what an edit was asked to do, not what was in the file, so rune works out the rest
and shows it only when it can check it. What a file held comes from the copy wizard makes before
it edits it, or from what rune saw the last edit leave; after a command, a subagent or anything
else that could have changed files, that is not used. What an edit replaced has to match the
number of places and the line wizard reports. When something is not certain the row says so in
place of its `+` and `−` (`old text not known`, `6 places`), and the total at the end of the turn
leaves them out. What rune knew of an edit it also shows when the session is resumed: the file's
text before and after is kept in `~/.local/state/rune/edits`, which only you can read (edits up to
256 KB, 2 MB a session, the last 20 sessions; delete it whenever you like). It is used only for a
call with the same turn, input and result, and a rewind in rune deletes that session's. Any other
edit in a resumed session is placed in the file as it is now, where it fits in only one way, and
what an overwrite replaced is not known. An approval shows
the change against the file as it is. Changed lines are on a red or green tint, with the words
that changed on a stronger one, mixed from your terminal's own background, red and green. Where
the terminal does not say what those are, the lines are red and green and the words underlined.

A question is pinned above the composer, so scrolling never hides it. Keys answer it only once
all of it has been on screen for a moment. One that comes while you are typing waits: the keys are
the message's until you pause for a second (or press Esc), then the message is put aside and comes
back as it was once you have answered. Typing on brings it back at once. It is never sent as an
answer or a reason. The time you take is not counted in the turn's clock or its summary. While a plan is scrolled out of view, the first key
goes back to it and answers nothing.

When wizard asks several questions, `←` and `→` move between them, what you type is added to what
you ticked, and your answers are listed to look over before Enter sends them. Wizard's own
`interview` questions do not reach rune yet: wizard tells the model you dismissed them. Rune then
shows each question and says that it was not shown to you.

`/resume` and `/clear` change the conversation on screen once wizard says it has switched.

`/vim` turns on vim keys in the composer, with the same commands as [Wizard's own](getting-started.md#vim-mode-ui),
and keeps the choice in `[ui] vim`. `editorMode: "vim"` in Claude's settings turns it on too. The footer
says the mode. The cursor is a bar in INSERT and a block in NORMAL. Esc leaves INSERT, and from NORMAL does what
it does without vim, so stopping a turn from INSERT takes two. `/` in NORMAL searches what you sent. A long
paste's marker counts as one character. The keys that answer a question stay as they are, and the
reason you type for an answer is plain typing.

`--inline` (or `RUNEW_INLINE=1`) draws it the other way: never the alternate screen or the mouse,
each finished thing written once into the terminal's own scrollback, so the terminal's search,
selection, reflow and jump-to-prompt work on it and it stays after you quit.

While a turn runs, a status row under the conversation has a moon (`◐◓◑◒`), a word rolled for the
turn, the clock and an estimate of the tokens so far (`~1.2k tokens`). It is the one thing that
moves, and the moon moves by what the model does: it turns quickly while it writes and slower
while a tool runs, and rocks while it thinks. It rests at its ends, its light rises and falls as
it goes, and a soft light runs along the word, in shades between a gray and your
terminal's text color, or in two where it does not say what its colors are. `thinking` goes on through the gaps in a thought
and ends as `thought for 22s`. Wizard sends nothing while the model writes a tool call, so when
nothing has come for a few seconds (ten in a thought) the row says `waiting for the model`, and
the moon slows and fades the longer it lasts. The call's size is counted when it arrives. A
thought, a wait or a call has a clock of its own only when that says something the turn's does
not. Scrolled back, the row is pinned above the composer and says what is going on out of sight.

When the turn ends, the moon lands on one glyph, on the same row: `✦ Scried for 12s`. A turn that
went well lands at its brightest and settles. `✦` is a
turn that finished, `✕` one that left a check failing or failed itself, `◼` one you stopped. What
went wrong comes first (`✕ 1 check failing after 12s`), with no word. After the clock come only
what the rows above do not add up to: `1 red → green`, the total of several edits, the cost. The
word goes before any of that is cut. A turn that changed the code and left every check it ran
passing gets a bright band run along the line. A check that failed reads `1 red → green` only once
the same check passes in the same directory with no edit since. A narrower run never clears it,
and when the status could belong to something else (`cargo test; echo done`) rune claims nothing.
A call you stopped or refused says `stopped` or `denied` on its row and counts for nothing. The word is decoration: what a wizard might be up to, never a
coding step or a result. It does not come back for dozens of turns
(`~/.local/state/rune/feel.json` keeps the last ones). `WIZARD_REDUCED_MOTION=1` shows every frame at rest.

What it asks of the terminal, where the terminal is known to read it:

| | |
|-|-|
| OSC 133 | inline: each of your messages is a prompt mark, so Ghostty's `jump_to_prompt` moves between turns |
| OSC 9;4 | progress on the tab: busy, the todo list's percent, paused on a question, red on an error (Ghostty, Rex, Windows Terminal) |
| OSC 7501 | working, blocked and done on the Rex tab |
| OSC 8 | file paths and the working directory are links |
| OSC 10, 11, 4 | asks for the colors of text, background, red and green, for the tints and shades; asked again when the window gets focus, and when the terminal says its theme changed (mode 2031). A Rex pane with no app attached does not say what its text and background are |
| mode 2027 | turns on cluster widths, then measures some emoji to lay out text the way this terminal draws it |
| OSC 777 | a desktop notification when a turn ends or a question waits and the window is not focused |
| OSC 52 | copies what you select, and `ctrl+y` copies the last reply |
| Rex | `ctrl+o` opens the whole session in a split beside the pane, and again closes it. It is live, laid out to the width of the split, has the keys of the transcript view, and ends with rune. It is fed over a private socket; none of the session is written to disk for it |

Keys: `?` on an empty composer lists them. Enter sends, or queues while a turn runs; Enter on an
empty composer sends the next queued message at once, and `↑` takes it back to edit. Esc stops
the turn, and the queue goes next; ctrl+c stops it and sends nothing after, putting what was
queued back in the composer. Esc Esc picks an earlier message and goes back to before
it: wizard puts the conversation and the files back together, undoing the edits of that message
and every one after it and deleting files they created. The panel names each of those files
first, and there is no undo. Files changed by a shell command are not put back. It refuses when
it cannot tell which of wizard's turns the message is, and the message comes back to the composer. A
long paste stands in the composer as one marker (`[pasted #1 · 60 lines]`), which goes out as the
text and is deleted as one; pasting the same again right after it puts the text in its place. `@` finds files and folders: all that git tracks or
would (in any other directory, up to half a million), by any part of the path. A folder opens
when it is picked, and `../`, `~/` and `/` browse outside the project. It says `no file matches`
only once everything was searched. Wizard reads an `@` path up to its first space, so one with a
space goes into the message in quotes, without the `@`. A
pasted or dropped image path becomes `[image #1 · shot.png]` and is sent as `@path`, which wizard
attaches. `ctrl+v` attaches the image on the clipboard of the machine rune runs on (with
`wl-paste`, `xclip` or `pngpaste`); over SSH that is not your own clipboard. `!cmd` runs a
command, shows its output as it comes (the first megabyte is kept, and the rest counted), and hands it to the model with your next message. Esc or
ctrl+c stops whatever started last, that command or the turn; a stopped command comes back to the
composer, and one still running ends when rune does. `ctrl+r` searches what you
have sent, `alt+p` switches model, `/provider` opens wizard's providers as a list to switch between, and `/model`, `/effort` and `/mode` open lists.
A provider, model or effort you pick is your default for new sessions too (see [Defaults](#defaults)). Picked during a turn, the new value is made when it
ends, before your next message, and the footer shows `grok-4.7 → grok-4.6 after this turn` until
wizard says that it is so. `/help` and `/status` open over the conversation at once. `shift+tab`
toggles plan mode (wizard cannot change it while a turn runs: the footer says
`plan after this turn` until then, and `plan` once wizard says it is on), `ctrl+g` writes the draft in
`$EDITOR`.

`ctrl+o` outside Rex opens the transcript view over the screen: the whole session with every call's output,
subagent steps and what is known of its diff uncut, the thinking, and dividers where a rewind cut the conversation.
It stays live, with
running calls and subagents and what they have printed so far,
says on its last row when wizard is waiting for an answer, scrolls with `j k space b g G` (or
the wheel), searches with `/`, `n` and `N`, and `q` puts the terminal back as it was.

## Copying text out

Two ways to copy, one machinery behind both:

- **Drag** across the transcript. The covered text is copied when you release.
  Double-click copies the word under the cursor; triple-click copies the line
  (gutter stripped). Wizard captures the mouse so the wheel scrolls, which
  pre-empts your terminal's own click-drag selection, so this is the
  replacement for it. Holding **Shift** while you drag falls back to the
  terminal's selection.
- **Ctrl-Y** copies the last reply, whole. This is the one to use for an
  answer: a drag only copies what is on screen, so anything scrolled off the
  top is not in it, and there is nothing to drag with over a serial console or
  a terminal that eats mouse events.

Every copy is attempted on **every route the terminal stack offers**, because
which one you will actually paste from is not knowable from inside Wizard:

| Route | What it sets | When |
|---|---|---|
| Native tool | The clipboard of the machine Wizard runs on, via `wl-copy` / `xclip` / `xsel` / `pbcopy` / `clip.exe` | Always locally. Over SSH only when there is a display; first in a local session, last in a remote one |
| tmux paste buffer | What `prefix ]` pastes, via `tmux load-buffer -w` | Inside tmux |
| OSC 52 | The clipboard of the terminal you are *sitting at*, wrapped in tmux's or screen's passthrough when one is in the way | Always, up to 74994 bytes of text. Written to stdout, to `/dev/tty`, and as a bare sequence to the mux client tty (`tmux display-message -p '#{client_tty}'`, or Zellij's client) so it still reaches the laptop when passthrough is off |

They are not fallbacks for each other. Over SSH the native tool is the wrong
one: `xclip` on the server sets the server's clipboard, which nobody can see,
and exits successfully doing it. OSC 52 is the only route that can reach your
own machine. Inside tmux, the paste buffer is the route that is certain to
work.

A drag copies the cells on screen. Shared leading spaces across the selected
rows (the transcript gutter, the `· ` / `❯ ` marker, the grok rail) are
stripped so the paste is the text, not the chrome. Relative indent inside the
selection is kept.

**Inside tmux**, `tmux load-buffer -w` fills the paste buffer (what `prefix ]`
pastes) and asks tmux to push OSC 52 to the client. A bare OSC 52 written to
the *pane* does not get through: tmux's default `set-clipboard external`
ignores it, and the DCS passthrough Wizard also sends has been gated behind
`set -g allow-passthrough on` since tmux 3.3a. Wizard therefore also writes
the *bare* escape to `#{client_tty}` (the tmux client's terminal, which over
SSH is the current sshd pty). That bypasses both knobs, so the laptop
clipboard still fills when passthrough is off. `$SSH_TTY` is not used inside
tmux: it is the login that started the session and goes stale across
detach/reattach.

**Inside Zellij**, there is no DCS wrapper and no paste-buffer command
equivalent to `tmux load-buffer -w`. Zellij intercepts a bare OSC 52 from the
pane and forwards the copy. Wizard also writes the same bare escape to the
Zellij client's tty (discovered on Linux from `/proc`), which is the route
that reaches the laptop when the interceptor is off. Nested tmux inside
Zellij still uses tmux's wrapper: that pane's `$TMUX` is set.

**Over 74994 bytes** the escape is skipped rather than sent, because terminals
drop an oversized OSC 52 in silence and a copy that reports success and pastes
nothing is the worst outcome available. Wizard says so on screen and the other
routes still run, so in tmux the text is in the paste buffer even when the
outer terminal got nothing.

## Color

The TUI paints from a table of **semantic tokens** (`accent`, `muted`, `error`,
`tool.running`, `diff.add`, …). Nothing in the renderer names a color; a
palette file says what each token looks like, so a skin changing the colors is
data, not code.

One palette ships per skin, and there is nothing to choose between them
independently — picking the skin picks the palette:

| Palette | Skin | Look |
|---------|------|------|
| `wizard` | `wizard` (default) | One indigo accent, status hues, no background colors. Body text and every background token are `reset`, so the terminal's own background shows through |
| `minimal` | `opencode`, `pi`, `jcode`, `claude`, and the fallback when a palette name does not load | Monochrome. Every value is an ANSI-16 name, so it renders the same over SSH and on a serial console |
| `codex` | `codex` | Near-monochrome with one cyan, all ANSI-16 names, plain borders |
| `grok` | `grok` | Violet and steel on neutral gray |

A palette that does not load leaves you on `minimal` with a one-line warning
rather than costing you the TUI.

Color *depth* is still yours to set, and is a separate question from which
palette is in force: see `NO_COLOR` and `WIZARD_COLOR` below.

In a palette file a token value is a color name, an `#rrggbb` string, or a
palette index 0-255. An **unknown token key is an error**, not a silent skip.
`assets/themes/minimal.toml` in the repo is the complete list of keys.

### Color depth

Themes are authored at full depth and degraded on load to what the terminal can
actually render, so a 16-color terminal never receives an escape sequence it
would print as garbage. Detection, highest priority first:

| Signal | Result |
|--------|--------|
| `NO_COLOR` set and non-empty | mono |
| `WIZARD_COLOR` | Forced: `mono` (also `none`, `off`, `0`), `16` (`ansi`, `ansi16`, `basic`, `on`, `1`), `256` (`ansi256`, `8bit`), `truecolor` (`24bit`, `16m`, `rgb`). `auto` or anything unrecognised means "keep detecting". Parsing trims surrounding space and ignores case |
| `TERM=dumb` | mono |
| `COLORTERM` contains `truecolor` / `24bit` | truecolor |
| `TERM` contains `256color` / `direct` | 256 colors |
| anything else, including no `TERM` at all | 16 colors |

The numeric spellings follow the neighbouring conventions rather than inverting
them: `WIZARD_COLOR=0` is off and `WIZARD_COLOR=1` is on (16 colors), the same
way `CLICOLOR` and `FORCE_COLOR` read those values. To capture TUI output
without escape sequences use `WIZARD_COLOR=mono` (or `0`, or `off`).

`NO_COLOR` is on top and **nothing overrides it**, `WIZARD_COLOR` included.
It is a cross-tool contract: you set it once, in a profile, to mean "no program
on this machine paints my terminal", and a program that lets its own variable
win over it is the one program that ignores the setting. So `WIZARD_COLOR=1`
alongside `NO_COLOR=1` is mono, not 16 colors. The escape hatch for a
`NO_COLOR` shell is to unset it for the one command, which the same convention
already provides, since an empty value counts as unset:

```bash
NO_COLOR= WIZARD_COLOR=truecolor wizard
```

`WIZARD_COLOR` is the escape hatch for the other problem, a terminal that lies
about itself in either direction, and it outranks everything below it: a
recognised value ends the decision there, before `TERM` and `COLORTERM` are
looked at. A value the table does not list (including `auto`) is not a forced
depth at all, so the sniffing below it gets its turn.

At 256 colors a truecolor value snaps to the nearest cube entry; at 16 it snaps
to the nearest ANSI color; at mono every token becomes the terminal's default
foreground. That last one is survivable because the UI never encodes meaning in
color alone: state also reads through bold, glyphs (`✓` / `✗`), and layout. The
"16 colors" fallback is the conservative guess for an unknown terminal, not a
degraded mode you should have to opt out of. `wizard doctor` reports the depth
it picked, which is worth checking first when the colors look wrong.

## Resuming a Claude Code conversation

`wizard resume` reopens the most recent Wizard session recorded against this
project, the subcommand spelling of `wizard --resume`. With `--claude` it takes
the conversation from Claude Code instead:

```bash
wizard resume --claude                 # list what Claude Code has here, pick one, continue it
wizard resume --claude --list          # just the listing, converts nothing
wizard resume --claude --session 0f2a  # take that session id (a unique prefix is enough)
wizard resume --claude --leaf <uuid>   # take a branch other than the one it left off on
```

Picking a session converts its history into a new Wizard session under
`~/.wizard/sessions/` and continues it in the TUI. Tool calls keep their real
provider ids, so the results stay bound to the calls they answer.

**`~/.claude` is read and never written.** It is another program's live state,
and a half-written line there would cost a conversation that cannot be got
back, so the reader is structurally read-only: a test scans its own source and
fails the build if a write API ever appears in it. The only file the import
creates is the Wizard session it is producing.

### It is a DAG, not a list

One Claude Code session is one `.jsonl` file, but reading that file top to
bottom does not give you the conversation. Every message line carries a `uuid`
and a `parentUuid`, and editing a prompt or rewinding does not rewrite the
file: it appends a *second* child under the same parent. A flat read therefore
interleaves branches that were never in the same conversation at all.

The conversation is the parent chain walked back from a chosen leaf. By default
that leaf is the tip Claude Code itself would resume from (`last-prompt`),
which is why `--list` reports how many times a session forked: on a branched
session the message count is smaller than the file, because the other branches
are not being offered. `--leaf <uuid>` takes one of them on purpose.

A chain can also stop before the root, which is normal after a `/clear` or a
compaction, and the import says so rather than pretending it has everything.

### What does not survive

- **Reasoning.** A thinking block carries a provider signature that is only
  accepted when it comes back untouched, and it was issued for another client's
  request on another account. Replaying it would fail the first turn of the
  resumed session with an error about a block you never knew was there.
- **Images inside tool results.** Wizard's tool-result block carries text. An
  image attached to a prompt does survive; one returned by a tool does not.
- **Turn boundaries.** Imported history has no checkpoint markers, so `/rewind`
  cannot cut into it. Everything after the import is normal.

A failing tool result keeps its "error:" prefix in the text, because Wizard's
result block has no separate flag to carry it and a failure that reads as a
success is how a resumed model concludes that a broken command worked.

### From the TUI

`/resume-claude` is the TUI's picker: the one `/resume` opens, over
the conversations Claude Code recorded for the working directory, with the same
keys and the same import behind Enter. It is a separate command rather than a
row in `/resume` because opening one is a different act — a `/resume` row
reopens a file Wizard owns, and this one copies a conversation out of another
program.

`wizard resume --claude` remains the shell spelling, and is still what a script
wants: `--list` prints the ids, `--session <id>` skips the picker, and `--leaf
<uuid>` picks which fork of a branched session to walk back from.

## `wizard agents` and background subagents

`wizard agents` opens the agent dashboard from the shell, the same view as
`/dashboard` inside a session. Every running Wizard session heartbeats a
record to `~/.wizard/running/`, so the dashboard lists every live session on
the machine, grouped under four headers: **Needs input**, **Working**, **Idle**
and **Completed**. A failed session is a fifth state but has no header of its
own — it sorts under **Completed** — so read the row, not the group, to tell a
clean finish from a crash. From it you can:

- **Dispatch** a new background session: type a prompt into the input at the
  bottom and it spawns a detached headless sovereign run (`wizard --bg`) that
  registers in the same dashboard and survives your session exiting.
- **Peek** at the selected session's recent transcript.
- **Stop** the selected background session (Ctrl-X).

Within a session, the agent delegates long-horizon work to subagents via
`spawn_subagent`. Its `background` parameter defaults to `false` — the tool
description is what pushes the model toward `background: true`, not the schema
— so whether a given run detaches is the model's call rather than a guarantee.
When it does detach, the turn returns immediately, you keep chatting, and the
subagent's report lands in context when it finishes. The status bar shows a
`⏵ N bg subagent(s)` marker while detached subagents run, and a
`⏵ N bg task(s)` marker while background `execute` tasks run (`/bashes` lists
those).

## The subagent rail

Every subagent run, foreground or background, gets a row on the rail, which
sits between the composer and the status bar. It costs no screen space until
something has been delegated.

```text
 ❯ ◉ researcher   web_fetch                            0:12
   ● reviewer     auditing the diff                    0:04 +3
   ✔ tester       all 214 tests pass                   1:31
```

A row is a status dot (pulsing while running, `✔` done, `✗` failed), the
subagent's name, what it is doing right now (the tool in flight by name, else
its latest message), the elapsed clock, and `+N`: how much it has done since
you last looked at it. Five rows show at most, then a `+N more` marker.

Enter opens the selected run: that subagent's own conversation replaces the
main chat, its messages and its collapsible tool cards, drawn by the same
renderer, under a header naming the run.

```text
 ▌ researcher · running · 0:42 · 6 steps
   find the latest Tokio release notes  esc back · ↑↓ next agent
```

↑/↓ keep walking the runs once you are inside one, each takes over the screen
in turn, wrapping around, so browsing does not end when you open something.
Esc is only for leaving.

A foreground run is marked `· foreground` there: the parent turn is blocked
until it reports. The composer stays live while a pane is open, so you can
keep talking to the main agent while you watch one work.

| Key | What it does |
|-----|--------------|
| ↓ (in the composer) | Focus the rail, on the first running run (the last run if none is running) |
| ↑ / ↓ (on the rail) | Move between runs; ↑ off the top row returns focus to the composer |
| Enter | Open the selected run |
| Esc (in a pane) | Back to the main chat, focus in the composer |
| ↑ / ↓ (in a pane) | Open the previous / next run, wrapping around; with only one run, scroll it |
| Shift+↑ / Shift+↓ (in a pane) | Scroll the pane |
| PageUp / PageDown (in a pane) | Scroll the pane by ten lines |
| Ctrl-X | Kill the selected run (background runs only) |
| Any other key | Focus returns to the composer and the key is typed there |

A finished run rests on the rail for a few seconds and then retires, so the rail
stays a picture of live work rather than a log of every subagent the session
ever ran. Nothing is lost: a run's report is the output of the `spawn_subagent`
card in the main chat, which a background run writes back to when it lands. A
run you are watching never retires under you, its clock starts when you leave.

↓ only enters the rail when you are not part-way through input history, where
it keeps walking history. Any key the rail does not use returns focus to the
composer *and* is typed there, so a keystroke is never lost. Ctrl-X refuses a
foreground run, since the parent turn is blocked on it; Ctrl-C interrupts that
turn instead.

A subagent's own steps stay in its pane, so the main transcript holds only the
parent's `spawn_subagent` card and, for a detached run, the notice when it
reports back. Headless (`-p`) has no rail: there, subagent tool calls print
inline as `<name> ▸ <tool>` ([headless.md](headless.md)).

## Token usage and cost

Wizard accumulates the prompt/completion token counts every provider reports
on its final stream chunk.

- **TUI**: the status bar shows how many tokens the **next** model call will
  load into context (`12.3k tok`), the last reported prompt size, falling
  back to a char/4 estimate of the remaining history after `/clear` or
  `/compact`. It is *not* a session-lifetime sum (those double-count multi-step
  history and stay inflated after a clear). `/cost` still prints the full
  session prompt/completion breakdown.
- **Headless**: the final summary line, on stderr, includes the run's totals:
  `[run finished: Completed — 1234 prompt + 567 completion tokens]` (a run that
  reported no tokens at all prints just `[run finished: Completed]`). stdout
  holds only the answer ([headless.md](headless.md)).
- **Log**: every turn appends one JSON line to `~/.wizard/usage.jsonl`:

  ```json
  {"ts":1760000000,"project":"/home/u/proj","model":"claude-fable-5","provider":"claude","prompt_tokens":100000,"completion_tokens":1000,"cache_read_tokens":90000,"cache_write_tokens":0,"reasoning_tokens":700,"cost_usd":0.1263,"price_source":"table","mode":"genie"}
  ```

  `cache_read_tokens` and `cache_write_tokens` are **subsets** of
  `prompt_tokens`, never additions to it. Providers disagree about this on
  the wire — Anthropic reports its cache counts *outside* `input_tokens`,
  OpenAI reports them *inside* `prompt_tokens` — and each adapter reconciles
  to the subset form before the numbers reach the log.

  `reasoning_tokens` is a subset of `completion_tokens` the same way, and the
  providers disagree here too. OpenAI counts reasoning inside
  `completion_tokens`; xAI counts it beside, and its own `total_tokens` is how
  you can tell (a Grok reply with 212 prompt, 1 completion and 20 reasoning
  tokens reports a total of 233). Each adapter checks that arithmetic, and a
  reasoning count larger than the completion count settles it too, since a
  subset cannot be. `completion_tokens` in the log is then always every token
  the reply was billed for. Anthropic publishes no reasoning counter at all,
  because thinking is already inside `output_tokens`, so its records carry
  `0`.

  **Records written before Wizard read the field are undercounts.** They have
  no `reasoning_tokens` and read as `0`, which is right for a local model and
  wrong for anything that reasoned on a provider that reported the count
  separately; on xAI that is most of what the turn generated, and nothing can
  recover the number after the fact. Old lines still parse, and rows whose
  reasoning is 0 are simply reported as 0.

- **Rollup**: `wizard usage` prints per-project and per-provider totals from
  that log (turns, prompt/completion/cached tokens, and cost); `--since 7d`
  limits the window. A `reasoning` column appears when some row has one, and
  is left out entirely when none does, so a local-model report stays the width
  it was. A cost followed by `*` was priced at the unknown-model
  fallback rather than a real rate — see below. The `cached` column is
  `cache_read_tokens` only: cache *writes* are billed and are in the cost
  figure, but no column shows them, so a cache-heavy turn's `cached` reads
  lower than the number of prompt tokens that got a non-standard rate.

### Subscription limits

`/usage` and `wizard usage --subscriptions` ask each signed-in account for its
plan limits. They read the sign-in files, never the ledger above.

```
xAI (SuperGrok Heavy, active)
  weekly: 20% used, resets 2026-10-01 21:06 UTC
  build 12%, chat 7%, voice 1%
ChatGPT (Plus)
  5h: 12.5% used, resets 2026-09-27 23:10 UTC
  weekly: 41% used, resets 2026-10-03 00:00 UTC
Claude (Max)
  5h: 37% used, resets 2026-11-03 19:00 UTC
  weekly: 100% used, resets 2026-11-05 16:00 UTC
  Claude Code 94%, Chats 6%, Cowork 0%, Other 0%
Cursor (Ultra)
  monthly: 6.2% used, resets 2026-11-11 18:52 UTC
  auto 5.9%, API 15.2%
```

- **xAI** comes from the Grok CLI proxy (`cli-chat-proxy.grok.com`), which
  answers the OAuth session only. An xAI API key does not unlock it.
- **ChatGPT** comes from `chatgpt.com/backend-api/wham/usage`, the endpoint the
  Codex CLI's `/status` reads, so it shows before the first reply. Every reply
  also carries the windows in `x-codex-primary-*` and `x-codex-secondary-*`
  headers; Wizard keeps the latest and uses it when the endpoint does not
  answer, marked "as of the last reply". The usage call never refreshes the
  sign-in, since a second process spending the refresh token would sign the
  running one out. A token about to expire skips the call.
- **Claude** and **Cursor** are reported only once you have added them with
  `/provider`. Their sign-ins belong to `claude` and `cursor-agent`, which you
  may have on the machine for reasons that have nothing to do with Wizard.
- **Claude** comes from `claude` itself. Wizard starts it and asks for the data
  behind its own `/usage`: the 5-hour and weekly windows, a third for Opus on
  plans that meter one, and the week split across Claude Code, chats and the
  rest. No message is sent, so it costs no tokens, and Wizard never reads the
  sign-in. It works the same when macOS keeps the sign-in in the Keychain. An
  older Claude Code that cannot answer says to run `claude update`.
- **Cursor** comes from `cursor.com/api/usage-summary` with the session in
  `~/.config/cursor/auth.json`: the billing cycle's included usage, and the
  auto and API meters behind the two sentences the dashboard prints. The
  percents are Cursor's own, not a ratio of the dollar figures beside them. A
  plan with no metered limit, and on-demand usage being on, each say so.
- The Cursor read never refreshes the sign-in it borrows. An expired token is
  a note instead.
- A subscription that is signed in but has no reading says so rather than
  showing 0%: `no request yet this session; limits show after the first reply`.

`wizard usage --subscriptions --json` prints the same thing for programs. Wizard
GUI runs it for the Usage section on Settings → Wizard:

```json
{"version":1,"subscriptions":[{"id":"xai","name":"xAI","plan":"SuperGrok Heavy","windows":[{"label":"weekly","usedPercent":20.0,"windowMinutes":10080,"resetsAt":"2026-10-01T21:06:39Z"}],"products":[{"label":"build","usedPercent":12.0}],"source":"account"}]}
```

`windows` is always present, short window first; `plan`, `products`, `source`
(`account` or `lastReply`) and `note` are left out when there is nothing to
say. Tokens and account ids never appear.

`/cost` inside a session is a different, simpler path: it multiplies the
session's prompt and completion totals by the `usd_per_mtok_in` /
`usd_per_mtok_out` you configured on the active provider, and prints how to set
them when you have not. It does not consult the price table below, so it says
nothing at all on a provider with no configured rates. The log and
`wizard usage` are where the priced numbers live. When the session generated
reasoning tokens, `/cost` names them: `2100 completion tokens (2000 of them
reasoning)`. The second number is what a turn that looks cheap was actually
spent on.

### Reasoning effort

Reasoning tokens are billed at the output rate and they are most of the wall
clock, so the cheapest way to move both numbers is to ask for less of it. Set
`reasoning_effort = "low"` (or `"medium"` / `"high"`) at the top level of
`~/.wizard/config.toml`, or `/effort low` mid-session, which writes the same
key back. Unset means the provider's own default, which on Grok 4.x is the
highest setting. The parameter is sent only to models that accept one (xAI
Grok 4.x, OpenAI o-series and gpt-5, and Anthropic's thinking models, which
take it as `effort` instead) and is dropped for everything else rather than
risking a 400. `/status` prints the current level.

### Where the cost figure comes from

Cost is settled once, when the turn's record is written, because that is the
only moment that holds the counts, the model that produced them and the
provider's configured rates together. `price_source` on each record says
which rate was used, in this order of precedence:

| `price_source` | Meaning |
|----------------|---------|
| `billed` | The provider said what it charged (xAI's `cost_in_usd_ticks`, or `cost`), and every call in the turn did. No rate is involved |
| `config` | `usd_per_mtok_in` / `usd_per_mtok_out` from your provider config. You typed these, so they win over every estimate below |
| `local` | A self-hosted backend (llama.cpp, Ollama). Tokens cost electricity, so `$0.0000` is the honest figure |
| `table` | Wizard's built-in list-price table matched the model id |
| `fallback` | A metered model the table does not know. Priced at the most expensive rate Wizard knows and flagged `*`, because an unknown model rendered as free would be the most misleading thing this column could say |

Cached tokens are priced at the vendor's published cached-input rate, which
is nowhere near uniform: Anthropic and OpenAI discount a cache read to 0.1x
input, xAI to 0.15x–0.25x depending on the model, and DeepSeek's disk cache to
about 0.008x. Where a vendor publishes no cached rate — or says caching is not
supported on that model at all, as Groq does for `llama-3.3-70b-versatile` — a
cache read is priced as fresh input rather than at a guessed discount, since
under-billing is the invisible error. Anthropic is also the only vendor here
that charges a *premium* (1.25x) to seed its cache; everywhere else the cache
fills automatically and a "write" token costs what an ordinary input token
costs. Billing a cached turn at the full input rate over-states it tenfold on
Anthropic and OpenAI and by more than a hundredfold on DeepSeek, which would
make prompt caching look worthless.

The table covers every model Wizard's own pickers offer from Anthropic,
OpenAI, xAI, Google Gemini, DeepSeek and Moonshot, and most of what the
Mistral and Groq presets offer: `devstral-2512` and `qwen/qwen3.6-27b` are the
two picker entries with no first-party rate published under that name, so they
fall back like anything else. On top of that, `gpt-oss-120b` is priced on each
of the four hosts that publish a rate for it (Groq, Together, Fireworks,
Cerebras — see below). Everything else, including OpenRouter's default
`openrouter/auto`, Cloudflare Workers AI, Z.AI and MiniMax, falls to
`fallback` on purpose: no per-token rate for them was found on a first-party
page, and a guessed rate flagged `table` would read as fact. Set the rates
yourself to override any of it:

  ```toml
  [[providers]]
  name = "claude"
  kind = "anthropic"
  # ...
  usd_per_mtok_in = 3.0
  usd_per_mtok_out = 15.0
  ```

**Open-weight models are priced per host.** A model id does not name a
seller: `gpt-oss-120b` is $0.15/$0.60 per million tokens on Groq, Together
and Fireworks and $0.35/$0.75 on Cerebras, and the three that agree on the
headline rate still disagree on cached input (Fireworks $0.015, Groq $0.075,
Together no published discount at all). So those ids are keyed by the API
host of the provider that served the turn, taken from its `base_url` — the
host is used because that is who invoiced the tokens, whereas the provider's
`name` is a label you can type. A host with no published rate for such a
model gets `fallback`, not the nearest host's number: a price that belongs to
someone else, flagged `table`, is the one error nothing downstream can spot.
Model ids that exactly one vendor sells (`claude-opus-5`, `grok-4.6`, …)
carry no host at all and price the same wherever you buy them.

One known limit remains: the lookup has no **per-request** prompt size, so
the xAI and Google models that bill a higher rate above a 200k-token
*request* carry their standard rate here. A genuinely long single request is
under-stated, because tiering on the turn total would over-charge every
ordinary multi-step turn instead.

Subagent runs and `/ultra` candidates are billed to the parent turn that paid
for them — tokens, cached tokens and all — so an ultra turn's cost line is
the whole fan-out, not just the main loop.

## Token-aware compaction

History compaction triggers on **either** the byte threshold
(`compact_threshold_bytes`, default 48 kB, measured without the system prompt)
**or** the next prompt exceeding ~80% of the model's context window, when the
window is known. The next prompt is the last size the provider reported plus
an estimate of the reply and tool results added since. The window is
first capped at `max_context_tokens` (default 150k), so the trigger lands at
120k tokens on a model that claims more: 80% of a 500k window is 400k tokens,
which a real session never reaches, and a 100k-token prompt costs prefill on
every step long before it is a correctness problem. Where the window is
known:

- anthropic / openai / xai: static tables per model family
- llama.cpp: live `GET /props` probe for the loaded model's `n_ctx` (cached)
- ollama: the `num_ctx` its chat requests will actually carry — probe-derived
  and capped, defaulting to 16k — rather than the model's trained context
  length, because the server truncates the prompt at that value
- models none of the above recognises: byte threshold only

Compaction also runs *between steps inside a turn*, so a long tool loop
cannot overflow the window mid-turn. The newest messages that fit 40% of the
window stay verbatim (capped at ten), and the cut is allowed to land on an
assistant turn so an in-flight tool loop is actually folded instead of
walking back to the user prompt and summarizing one earlier note.

Everything older becomes one note. Three parts of it do not depend on what
the summarizer chose to write:

- **What you said.** Your messages are repeated word for word: the first one
  always, then the newest that fit a quarter of the kept budget. A message
  longer than half of that is cut to its head and tail with a line giving its
  full length, and a line marks any that were left out. Tool output is never
  kept this way, including under the JSON tool protocol where it has the user
  role.
- **The todo list**, restated from the agent's own copy.
- **A failed summary.** The summary call is tried again on a 429, a 5xx or a
  dropped connection (three retries, the same backoff as any model call). If
  it still fails, the older messages are dropped as before, and the note says
  how many and why.

The summary is one model call when the span fits half the window, and a
rolling summary in window-sized pieces when it does not. The summarizer sees
each tool call's name and subject, and the head and tail of each result.

### When the provider says the prompt is too long

The window is often a guess from the model's name, and a resumed or forked
session has no reported size yet, so a request can still be refused (HTTP 400
`context_length_exceeded`, "prompt is too long", a 413, or the same reported
inside the stream). Wizard then compacts and sends the step again, up to
three times, aiming for half the refused size each time and cutting the
newest tool results to excerpts if cutting whole messages is not enough. This
happens in chat, `-p`, sovereign, continuous and subagent runs, and shows as
the usual one-line compaction notice.

If a pass cannot make the prompt smaller (the system prompt and tool list
alone are over the window, say), the run stops with the provider's message
and "compaction could not make it smaller". The session file is untouched, so
it can be resumed on a model with a larger window. Any other 400 is reported
as before, with no compaction.

### Resume after a compaction

`--resume`, `/resume`, `/rewind` and `--fork-session` load the conversation
from the last compaction: the note, the messages it kept, and everything
since. The session file is append-only and keeps every message, so the
transcript a surface replays on resume is still the whole conversation, with
the note shown as its summary. Rewinding to a turn before a compaction removes the note
with the turn it was written in, and the older messages load in full again.
A session written by an older Wizard loads whole, as it always did.

### Old tool results stop being re-sent

Compaction is not the first thing that shrinks a long prompt. Once the next
call's prompt passes `prune_after_tokens` (off by default), old tool results are
cut down between steps, with no model call and no summary:

- the last ten messages are untouched;
- behind those, the last twelve results keep a head/tail excerpt (8 kB);
- everything older becomes one line naming the tool, what it was called on,
  whether it succeeded, and how many lines were elided.

A pass rewrites nothing unless it reclaims at least 16k characters, since
rewriting the middle of a history costs the provider's cached prefix from
that point on. Nothing is lost: the session JSONL is append-only and still
holds every result in full, which is what the elided line points at.

### Keeping the cached prefix warm

OpenAI and xAI both take a `prompt_cache_key` on a chat request. It does not
turn caching on — both caches are automatic — it says which conversation the
request belongs to, so the turn is routed back to the machine that already
holds its prefix. xAI's cache is per server, and xAI's own grok-4.6 page is
blunt about what happens without one: "you often pay full input price on a
cache-cold server". At grok-4.6's rates that is $2.00 per million input tokens
instead of $0.50.

Wizard sends it to both endpoints, and to nothing else: a key is a field a
strict server can reject, so it goes only where the endpoint documents it.
The key is a short digest of the leading system messages and the model tag,
which makes it stable for the life of a session and different for another
project, mode or model. Mid-history system notes (a tool-failure nudge, a
subagent report) are deliberately left out of the digest — they are not part
of the prefix the server caches, and folding them in would re-key the session
the first time a tool failed.

The other half is not rewriting what is already cached, which is why the
tool-result pass above has a floor and why the `[context pressure]` line is
appended as the last message rather than spliced into the system prompt.

### Drafts from reasoning

Reasoning is not sent back to the model on the next step, so a program it
wrote out while thinking is gone and it writes it again. When a step's
reasoning or reply carries a fenced block of 30 or more lines that no tool
call in that same step wrote to disk, the block is saved to
`~/.wizard/drafts/<session>/` and the next step is told the path in one line,
so the model can move the file instead of retyping it. A step with no long
block in it writes nothing and says nothing.

## Agent-managed context

Wizard already persists every turn to `~/.wizard/sessions/<id>.jsonl` and
auto-compacts as above. Before each model step, when fill is elevated or
higher, an ephemeral `[context pressure]` line is injected so the agent sees
live headroom (not persisted to the session file). The agent is also taught,
via a block in its system prompt, to steward that window deliberately:

| Situation | What the agent should do |
|-----------|--------------------------|
| Long investigation, finished sub-goal, or older tool dumps drowning the current task | Call the native `compact` tool (mid-turn on every surface: TUI, GUI, headless, gateway). Summarizes older history into a progress note; recent tail stays verbatim. The note is also appended to the session JSONL, and a resume starts from it |
| Pressure signal `elevated` / `high` / `critical` | Compact soon (`elevated`) or before more tool work (`high`/`critical`). Auto-compact still fires at the hard threshold |
| User pivots to an unrelated task | Save durable facts with `memory`, rewrite the todo list, then `compact`. Full prior transcript remains on disk as the session JSONL |
| New task must not see the old work at all | Ask the user for `/clear` (agent cannot run it). `/clear` rotates to a fresh session file; the previous JSONL is kept under `~/.wizard/sessions/` |
| Noisy multi-step work | `spawn_subagent` so intermediate steps never enter the parent context, only the final report does |

`run_command` → `/compact` still works on interactive surfaces but only
**after** the current turn ends; prefer the `compact` tool for in-turn
relief. Headless `-p`, the gateway, and continuous mode have the same
`compact` tool and pressure signal. Prefer compacting over asking the user
to clear whenever the prior thread is still useful as a summary.

## Todo list

The native `todo` tool lets the agent maintain a working todo list (action
`write` replaces the whole list of `{content, status}` items; `read` returns
it; statuses: `pending` / `in_progress` / `completed`). It is read-only for
the plan gate, so the agent can draft its list while planning.

- **TUI**: a compact band just above the input mirrors the list (`/todos`
  toggles it; it auto-shows on the first update). The band reserves layout
  space so it never covers chat text, the transcript shrinks above it.
- **Headless**: each update prints `≡ todo: 2/5 done — current: <item>`, or
  just `≡ todo: 2/5 done` when nothing is `in_progress`.
- **Subagents** get the tool too, with their own isolated list.

## Project instructions hierarchy

The system prompt's project-instructions section is assembled from every
directory between the filesystem root and the project root. In each
directory the first of `WIZARD.md` > `AGENTS.md` > `CLAUDE.md` wins, plus
the global `~/.wizard/WIZARD.md`. Files are concatenated outermost-first
(the project root's file has the last word), each prefixed with a comment
naming its path.

A line consisting of `@relative/path` inlines that file (one level deep,
~10 kB per include); the whole block is capped at ~40 kB.

A project's instruction file can only include files from its own directory
subtree. Instruction files are attacker-controlled the moment you clone a
repository, and their contents land in the *system* prompt, so an
`@../../.wizard/credentials.toml` line in someone else's `AGENTS.md` cannot
pull your keys in. Containment is checked after resolving symlinks and `..`, so
neither trick escapes it; a refused include is replaced by a comment naming it
rather than silently dropped. Your own global `~/.wizard/WIZARD.md` is exempt:
you wrote it, and confining it would only break your own includes.

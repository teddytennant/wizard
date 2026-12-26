# Using the TUI

How the terminal UI works day to day: the looks, copying, color, queued messages, subagents,
resuming, what a session costs, how context is kept in bounds, the todo list and project
instructions. Every `/command` is in [commands.md](commands.md).

## The interface

In a Rex terminal, run `wizard` as usual. With the optional [Rex plugin](../contrib/rex/README.md),
press Ctrl+Alt+D to open or refocus a read-only Git diff. Select a hunk with `[` or `]` and
press Enter to insert its `path:line` into your draft without sending it.

Wizard opens in its own TUI and can wear another coding agent's chrome. `/ui` lists the
looks and `/ui <name>` switches:

| Look | What it is |
|------|------------|
| `wizard` (default) | Wizard's own TUI (`wizard-tui`); see [the Wizard TUI](#the-wizard-tui) |
| `codex` | OpenAI Codex's, as its own program (`wizard-ui-codex`): a `>_` banner, `›` for you and `•` for the agent, `Ran <cmd>` headers with a `└` output arm, no composer frame, and `Working (step 3 • 12s • esc to interrupt)` |
| `grok` | Grok Build's, as its own program (`wizard-ui-grok`): a `┃` bar down the left of every block, colored by whose block it is, a boxed composer, and `Thinking… step 3 · 12s` |
| `opencode` | OpenCode's layout, as its own program (`wizard-ui-opencode`) |
| `pi` | Pi's layout (`wizard-ui-pi`) |
| `claude` | Claude Code's layout (`wizard-ui-claude`): the three-line header, the prompt box held at the bottom with the mode line under it, folded tool rows and colored diffs |

Every look is its own program next to `wizard` that talks to `wizard acp`; the installer puts all
six there from the release tarball. `codex` is also drawn by `wizard` itself when its program is
missing, and any look whose program cannot start falls back to `codex` with a line saying how to
install it. A saved `jcode` (that look is gone) opens `wizard`. Inside a look, `/ui <name>` saves the choice and quitting the look starts
the new one. Leaving ends what runs in the background, so with a command or subagent still running
`/ui <name>` says so first and switches on the second go.

`wizard --prompt "task"` opens the Wizard TUI with that first message, and `--resume`, `-c`, `--plan` and
`--mode` reach whichever look starts. `wizard agents` and the completion-review flags open the
in-process TUI.

The `codex` full look runs full screen, as current Codex does: the chat takes the alternate screen
and scrolls its own transcript (wheel, PgUp/PgDn, Esc back to the bottom; drag to select and copy).
For the inline mode, which leaves the conversation in your terminal's scrollback, start it with
`--no-alt-screen` or put `alternate_screen = "never"` in `~/.config/codexw/config.toml`.

A look changes the screen and nothing else. The commands, onboarding, the provider and your keys
stay Wizard's, and the status line still reports Wizard's state (mode, the `ULTRA ×N` multiplier,
background subagents, the context meter). Each look names whose look it is on its home screen.
The full looks add a few display commands of their own
([ui-skins.md](ui-skins.md#slash-commands-in-the-full-looks)).

`/ui` writes `[ui] skin` to `~/.wizard/config.toml`, so the choice survives a restart. The first
run starts in the Wizard TUI without asking. At startup the look comes from `[ui] skin`, then `WIZARD_SKIN`, then `wizard`; a blank
value counts as unset, and `rune`, the old name of `wizard`, still means `wizard`. Each
look brings its own palette ([Color](#color)).

Every look keeps two rules: no background colors (everything paints on the terminal's own
background) and no meaning carried by hue alone (glyphs and brightness say it first, so the looks
read under `NO_COLOR` and on a 16-color terminal). [ui-skins.md](ui-skins.md) covers what a look
controls and where the borrowed ones come from.

### Compact view

This is the view of the in-process TUI (`wizard agents` and the completion-review flags open it).
The Wizard TUI folds as [described below](#the-wizard-tui), and Ctrl-O or `/view` there opens the
whole session.

Compact view is the default. It shows your messages, the model's prose, and what was done to the
machine: each command with the first lines of its output, and each edit as a line diff. Reads,
searches and other tool calls fold into one line, `▸ read 3 files`. So do a turn's older commands
and edits once it has more than five: the latest five stay on screen under `▸ ran 48 commands`.
Click that line, or Tab to it and press Enter, to open every card. Ctrl-T opens or closes every
turn. A long output or diff shows its start and `… +N lines`; click the card for the rest.
`/view full` or Ctrl-O shows every card; `/view compact` or Ctrl-O again goes back. In the full
view Ctrl-T opens or closes the last tool card.

The choice is saved as `[ui] compact`; set `compact = false` to start in the full view. It changes
the screen only: the model still sees every tool result, and a subagent's pane is always full.
`/compact` is an unrelated command that summarizes the model's context.

### The Wizard TUI

`/ui wizard`, or `wizard-tui` on its own, draws on the whole screen: the conversation fills it
from the top, and the composer and a line of model, mode and branch are pinned to the bottom.
The wheel and PgUp/PgDn scroll; End, with an empty composer, goes back to the bottom.

`--inline` (or `WIZARD_TUI_INLINE=1`) never takes the alternate screen or the mouse. Each finished thing
is written once into the terminal's scrollback, so the terminal's search, selection, reflow and
jump-to-prompt work on it and it stays after you quit.

**Selecting.** Drag across the conversation to select and copy it: wrapped lines are copied as they
were written, and a drag held at the top or bottom edge keeps scrolling. Double-click copies a
word, triple-click a line, and a click in the composer moves the cursor. Esc with text selected
only drops the selection. Shift-drag is the terminal's own selection.

**Tool calls.** A running command is shown whole, and says so when it is taller than the screen.
Once they have worked, reads, searches and other calls that only look around share one dim row
(`read 3 files, searched for main`). Commands, edits, subagents and anything that failed keep rows
of their own: a command with the first lines of what it printed, a failure with its last. A call
you stopped or refused says `stopped` or `denied` on its row.

**Diffs.** Wizard sends what an edit asked for, not the file, so the Wizard TUI works out the diff and shows
it only when it can check it. What a file held comes from the copy Wizard makes before an edit, or
from what the Wizard TUI saw the last edit leave; after a command, a subagent or anything else that could
have changed files, that is not used. What an edit replaced has to match the number of places and
the line Wizard reports. When something is not certain the row says so in place of its `+` and `−`
(`old text not known`, `6 places`), and the turn's total leaves it out.

A resumed session shows the diffs the Wizard TUI knew: the text before and after each edit is kept in
`~/.local/state/wizard-tui/edits`, readable only by you (edits up to 256 KB, 2 MB a session, the last 20
sessions; delete it whenever you like). It is used only for a call with the same turn, input and
result, and a rewind in the Wizard TUI deletes that session's. Any other edit in a resumed session is placed
in the file as it is now, where it fits in only one way. An approval shows the change against the
file as it is. Changed lines sit on a red or green tint, with the changed words on a stronger one,
mixed from your terminal's background, red and green; where the terminal does not report those,
the lines are red and green and the words underlined.

**Questions.** A question is pinned above the composer, so scrolling never hides it, and keys
answer it only once all of it has been on screen for a moment. One that arrives while you type
waits until you pause for a second (or press Esc); then your message is put aside and comes back
once you have answered, and typing on brings it back at once. It is never sent as an answer. The
time you take is not counted in the turn's clock. While a plan is scrolled out of view, the first
key goes back to it and answers nothing. With several questions, `←` and `→` move between them,
what you type is added to what you ticked, and your answers are listed for review before Enter
sends them. Wizard's `interview` questions and a pi extension's dialogs (`ctx.ui.select`,
`ctx.ui.confirm`) are asked the same way.

**Status line.** Claude Code's `statusLine` setting (`/statusline <command>`, or `statusLine` in
`~/.claude/settings.json` or the project's) runs its command with the session as JSON on stdin and
shows what it prints above the footer, up to four rows, in its own colours.

**Status row.** While a turn runs, a row under the conversation shows a moon (`◐◓◑◒`), a word
rolled for the turn, the clock and an estimate of the tokens so far (`~1.2k tokens`). The moon
turns quickly while the model writes, slower while a tool runs, and rocks while it thinks.
`thinking` ends as `thought for 22s`. Wizard sends nothing while the model writes a tool call, so
after a few seconds of silence (ten in a thought) the row says `waiting for the model`. Scrolled
back, the row is pinned above the composer and says what is going on out of sight.

When the turn ends the moon lands on one glyph: `✦ Scried for 12s`. `✦` is a turn that finished,
`✕` one that failed or left a check failing, `◼` one you stopped. What went wrong comes first
(`✕ 1 check failing after 12s`). After the clock come only what the rows above do not add up to:
`1 red → green`, the total of several edits, the cost. A check that failed reads `1 red → green`
only once the same check passes in the same directory with no edit since; when the status could
belong to something else (`cargo test; echo done`) the Wizard TUI claims nothing. A turn that changed code
and left every check it ran passing gets a bright band along the line. The word is decoration and
does not come back for dozens of turns (`~/.local/state/wizard-tui/feel.json` keeps the last ones).
`WIZARD_REDUCED_MOTION=1` shows every frame at rest.

**Keys.** `?` on an empty composer lists them.

| Key | What it does |
|-----|--------------|
| Enter | Send, or queue while a turn runs. On an empty composer, send what is queued into the turn now |
| Ctrl-Enter, Ctrl-X Ctrl-S | Send the draft and everything queued into the turn now |
| Ctrl-B | Move the running command to the background |
| `↑` on an empty composer | Take the newest queued message back to edit |
| Esc | Stop the turn; the queue goes next |
| Ctrl-C | Stop the turn and send nothing after; what was queued comes back to the composer. With no turn, clear the draft (`↑` brings it back), then quit |
| Esc Esc | Pick an earlier message and go back to before it ([below](#going-back)) |
| `!cmd` | Run a command as your own, under Wizard's permission rules; it and its output stay in the conversation for the model |
| `@` | Find files and folders |
| Ctrl-V | Attach the image on the clipboard |
| Ctrl-R | Search what you have sent |
| Alt-P | Switch model |
| Shift-Tab | Toggle plan mode |
| Ctrl-G | Write the draft in `$EDITOR` |
| Ctrl-O | The transcript view |
| Ctrl-F | Search the session, in the transcript view |
| Ctrl-W, Ctrl-K, Ctrl-U | Cut a word, to the end of the line, to its start |
| Ctrl-Y | Put back what was cut from this draft; with nothing cut, copy the last reply |
| Shift-Enter, Ctrl-J, `\` Enter | New line |

A long paste stands in the composer as one marker (`[pasted #1 · 60 lines]`), sent as the text and
deleted as one; pasting the same again right after puts the text in its place. `!cmd` waits for
a running turn like a message, and Esc or Ctrl-C stops it like a turn.

`@` searches everything git tracks or would (in any other directory, up to half a million files)
by any part of the path. A folder opens when picked, and `../`, `~/` and `/` browse outside the
project. Wizard reads an `@` path up to its first space, so a path with a space goes into the
message in quotes, without the `@`. A pasted or dropped image path becomes `[image #1 · shot.png]`
and is sent as `@path`. Ctrl-V reads the clipboard of the machine the Wizard TUI runs on (with `wl-paste`,
`xclip` or `pngpaste`); over SSH that is not your clipboard.

`/provider` opens Wizard's providers as a list, and `/model`, `/effort` and `/mode` open lists. A
pick is your default for new sessions ([commands.md](commands.md#model-effort-and-modes)). Picked
during a turn, it applies when the turn ends, and the footer shows
`grok-4.7 → grok-4.6 after this turn` until Wizard confirms it. Plan mode cannot change while a
turn runs either: the footer says `plan after this turn`, then `plan`. `/help` and `/status` open
over the conversation at once. `/resume` and `/clear` change the conversation on screen once
Wizard says it has switched.

`/vim` turns on vim keys in the composer, with the same commands as
[Wizard's own](getting-started.md#vim-mode-ui), and keeps the choice in `[ui] vim`;
`editorMode: "vim"` in Claude's settings turns it on too. The footer shows the mode, and the
cursor is a bar in INSERT and a block in NORMAL. Esc leaves INSERT, and from NORMAL does what it
does without vim, so stopping a turn from INSERT takes two. `/` in NORMAL searches what you sent.

#### Going back

Esc Esc picks an earlier message and goes back to before it: Wizard restores the conversation and
the files, undoing the edits of that message and every one after it and deleting files they
created. The panel names those files first, and there is no undo. Files changed by a shell command
are not restored. If the Wizard TUI cannot tell which of Wizard's turns the message is, it refuses and the
message comes back to the composer.

#### The transcript view

Ctrl-O opens the whole session over the screen: every call's output, subagent steps, the diffs it
knows uncut, the thinking, and dividers where a rewind cut the conversation. It stays live, says on
its last row when Wizard is waiting for an answer, scrolls with `j k space b g G` or the wheel,
searches with `/`, `n` and `N`, and `q` puts the terminal back. In a Rex pane, Ctrl-O opens the
same view in a split beside the pane instead, and again closes it.

#### What the Wizard TUI asks of the terminal

Where the terminal is known to support it:

| Feature | Used for |
|---------|----------|
| OSC 133 | Inline: each of your messages is a prompt mark, so Ghostty's `jump_to_prompt` moves between turns |
| OSC 9;4 | Progress on the tab: busy, the todo list's percent, paused on a question, red on an error (Ghostty, Rex, Windows Terminal) |
| OSC 7501 | Working, blocked and done on the Rex tab |
| OSC 8 | File paths and the working directory are links |
| OSC 10, 11, 4 | The colors of text, background, red and green, for the tints; asked again on focus and when the terminal says its theme changed (mode 2031) |
| Mode 2027 | Cluster widths, then a measurement of some emoji to lay text out the way this terminal draws it |
| OSC 777 | A desktop notification when a turn ends or a question waits and the window is not focused |
| OSC 52 | Copying a selection, and Ctrl-Y |

## Copying text out

- **Drag** across the transcript; the text is copied when you release. Double-click copies a word,
  triple-click a line. Wizard takes the mouse so the wheel scrolls, which replaces your terminal's
  own drag selection; hold Shift while you drag to get the terminal's back. In the in-process TUI
  a click without a drag opens a `▸` line or a tool card instead.
- **`/copy`** (Ctrl-Y in the Wizard TUI) copies the last reply, whole. Use it for an answer: a drag copies only what is on
  screen, and there is nothing to drag with on a serial console or a terminal that eats mouse
  events.

A drag strips the indent the selected rows share (the gutter, the `❯` and `·` markers, the grok
bar) and keeps the indent inside the selection.

Every copy goes out on every route at once, because Wizard cannot know which one you will paste
from:

| Route | What it sets | When |
|-------|--------------|------|
| Native tool | The clipboard of the machine Wizard runs on, through `wl-copy`, `xclip`, `xsel`, `pbcopy` or `clip.exe` | Always locally; over SSH only with a display |
| tmux paste buffer | What `prefix ]` pastes, through `tmux load-buffer -w` | Inside tmux |
| OSC 52 | The clipboard of the terminal you are sitting at | Always, up to 74994 bytes of text |

Over SSH, `xclip` on the server sets a clipboard nobody sees, so OSC 52 is the route that reaches
your machine. Inside tmux, Wizard also writes the bare OSC 52 to the tmux client's terminal
(`#{client_tty}`), so the copy reaches your laptop even with `allow-passthrough` off. Inside
Zellij it does the same with the Zellij client's terminal. Text over 74994 bytes is not sent as OSC
52, since terminals drop an oversized one in silence; Wizard says so, and the other routes still
run.

## Color

The TUI paints from named tokens (`accent`, `muted`, `error`, `tool.running`, `diff.add`, ...) and
a palette file says what each looks like. Each look brings its palette, and there is no separate
setting:

| Palette | Looks | What it is |
|---------|-------|------------|
| `minimal` | `opencode`, `pi`, `claude`, `wizard` | Monochrome, all ANSI-16 names, so it renders the same over SSH and on a serial console |
| `codex` | `codex` | Near-monochrome with one cyan |
| `grok` | `grok` | Violet and steel on neutral gray |

A palette that does not load leaves you on `minimal` with a one-line warning. In a palette file a
value is a color name, an `#rrggbb` string, or an index 0 to 255, and an unknown key is an error.
`assets/themes/minimal.toml` lists every key.

### Color depth

Palettes are degraded on load to what the terminal can render. Highest priority first:

| Signal | Depth |
|--------|-------|
| `NO_COLOR` set and not empty | mono |
| `WIZARD_COLOR` | `mono` (also `none`, `off`, `0`), `16` (`ansi`, `ansi16`, `basic`, `on`, `1`), `256` (`ansi256`, `8bit`), `truecolor` (`24bit`, `16m`, `rgb`). Case and surrounding space are ignored; `auto` or anything else keeps detecting |
| `TERM=dumb` | mono |
| `COLORTERM` contains `truecolor` or `24bit` | truecolor |
| `TERM` contains `256color` or `direct` | 256 colors |
| anything else, including no `TERM` | 16 colors |

Nothing overrides `NO_COLOR`, `WIZARD_COLOR` included. To force color in a `NO_COLOR` shell, unset
it for the one command:

```bash
NO_COLOR= WIZARD_COLOR=truecolor wizard
```

At 256 colors a truecolor value snaps to the nearest cube entry, at 16 to the nearest ANSI color,
and at mono every token is the terminal's default foreground; state still reads through bold,
glyphs (`✓`, `✗`) and layout. `WIZARD_COLOR=mono` captures TUI output without escape sequences.
`wizard doctor` reports the depth it picked.

## Queued user messages

While a turn runs you can keep typing and press Enter. The message waits above the composer
(`↳ fix the tests too`) and is sent when the turn ends. To have the running turn read it sooner,
press Enter again on the empty composer, or Ctrl-Enter: the agent reads it at its next step, a
reply it is still writing is stopped for it, and a running command moves to the background. `↑`
takes the newest one back to edit. Esc stops the turn and the queue goes next. Ctrl-C stops the
turn and puts what was queued back in the composer. A command that cannot run during a turn, such
as `/clear`, waits in the same queue.

## `/btw`, `/fork` and `spawn_subagent`

Three ways to take work off the main thread:

| | Context | Tools | Lands in history | Who starts it |
|---|---|---|---|---|
| `/btw <question>` | The whole conversation | None; one answer | No | You, even mid-turn |
| `/fork <task>` | The whole conversation | The parent's, minus spawning subagents, `run_command`, leaving plan mode, asking you questions and `compact` | Yes, its report when it finishes | You, even mid-turn |
| `spawn_subagent` | Only the task the agent writes | The chosen subagent's | Yes | The agent |

A fork runs beside the main session with nothing to re-explain, and its report comes back as a note
the model sees on its next turn, or right away if you are between turns. It shows on the
[subagent rail](#the-subagent-rail), where Ctrl-X stops it.

## `wizard agents`

`wizard agents` from the shell lists every running Wizard session
on the machine (each one writes a heartbeat to `~/.wizard/running/`). They are grouped under
**Needs input**, **Working**, **Idle** and **Completed**; a failed session sorts under Completed,
so read the row to tell a clean finish from a crash. ↑ and ↓ move, and on a terminal 80 columns or
wider a panel beside the list shows the selected session's recent transcript.

- Type a prompt and press Enter to start a background session: a detached headless sovereign run
  (`wizard --bg`) that shows in the same list and outlives your session.
- Ctrl-X stops the selected background session. `wizard stop <id>` does the same from the shell,
  keeping the conversation, and `wizard rm <id>` forgets a finished one.
- `wizard agents --json` prints the running sessions instead; `--all` adds finished background
  sessions and `--cwd <path>` keeps the ones started under a directory.

Inside a session the agent hands work to subagents with `spawn_subagent`. Whether one runs in the
background is the model's choice; when it does, the turn returns at once and the report lands in
context when it finishes. The Wizard TUI draws a row for each run above the composer, and its
footer shows `1 shell` while a background `execute` task runs (`/tasks` lists those).

## The subagent rail

The Wizard TUI draws up to three rows above the composer, one for each run: its name, what it is
doing and for how long, then how it ended (`done in 1:31`, `stopped after 0:06`). The rows cannot
be selected or opened. What a run returned is under its `spawn subagent` row, and Ctrl-O shows its
steps.

The rail below, with a pane for each run, is the in-process TUI's (`wizard agents` and the
completion-review flags).

Every subagent run, foreground or background, gets a row on the rail between the composer and the
status bar. It takes no space until something has been delegated.

```text
 ❯ ◉ researcher   web_fetch                            0:12
   ● reviewer     auditing the diff                    0:04 +3
   ✔ tester       all 214 tests pass                   1:31
```

A row is a status dot (pulsing while running, `✔` done, `✗` failed), the subagent's name, what it
is doing now (the tool in flight, else its latest message), the clock, and `+N`: how much it has
done since you last looked. At most five rows show, then `+N more`.

Enter opens the selected run: its own conversation replaces the main chat, drawn the same way,
under a header naming it.

```text
 ▌ researcher · running · 0:42 · 6 steps
   find the latest Tokio release notes  esc back · ↑↓ next agent
```

A foreground run is marked `· foreground`: the parent turn waits for it. The composer stays live
while a pane is open, so you can keep talking to the main agent.

| Key | What it does |
|-----|--------------|
| ↓ in the composer | Focus the rail, on the first running run (the last run if none is running). Part-way through input history, ↓ keeps walking history |
| ↑ / ↓ on the rail | Move between runs; ↑ off the top returns to the composer |
| Enter | Open the selected run |
| Esc in a pane | Back to the main chat |
| ↑ / ↓ in a pane | Open the previous or next run, wrapping around; with only one run, scroll it |
| Shift+↑ / Shift+↓ in a pane | Scroll the pane |
| PageUp / PageDown in a pane | Scroll a page |
| Home / End in a pane | Jump to the top or the bottom of the pane |
| Ctrl-X | Stop the selected run. Background runs only; Ctrl-C interrupts the turn a foreground run belongs to |
| Any other key | Back to the composer, and the key is typed there |

A finished run stays on the rail for eight seconds, then leaves it; one you are watching stays
until you leave it. Its report is the output of the `spawn_subagent` card in the main chat, so
nothing is lost. A subagent's own steps stay in its pane. Headless `-p` has no rail; subagent tool
calls print inline as `<name> ▸ <tool>` ([headless.md](headless.md)).

## Resuming

- `wizard --resume` (`-r`), or `wizard resume`, reopens the session in this project that was written to last.
  `wizard -c` continues the same one.
- `/resume` in a session opens a picker of past sessions; `/resume <id>` takes one directly.
- Sessions live in `~/.wizard/sessions/<id>.jsonl`.

### From Claude Code

`wizard resume --claude` continues a conversation Claude Code recorded for this directory:

```bash
wizard resume --claude                 # list them, pick one, continue it
wizard resume --claude --list          # only list them
wizard resume --claude --session 0f2a  # that session id (a unique prefix is enough)
wizard resume --claude --leaf <uuid>   # walk back from another branch of the session
```

Picking one converts its history into a new session under `~/.wizard/sessions/` and continues it.
`~/.claude` is only read, never written.

A Claude Code session file is a tree: editing or rewinding a prompt adds a second branch under the
same parent. The import walks back from the tip Claude Code would resume from, so `--list` reports
how many times a session forked and counts only the messages on that branch; `--leaf` picks
another. A chain that stops before the start (after a `/clear` or a compaction) is imported as far
as it goes, and the import says so.

What does not come across:

- **Reasoning.** A thinking block's signature was issued to another client and would fail the first
  resumed turn.
- **Images returned by tools.** An image attached to a prompt does come across.
- **Rewind points.** `/rewind` cannot cut into imported history; everything after the import is
  normal.

A failed tool result keeps its `error:` prefix in the text, so the resumed model does not read it
as a success.

## Token usage and cost

- **Footer:** how full the context is: a bar and a percentage when the model's window is known,
  else the tokens the next call will put in it (`12.3k ctx`). It is the last reported prompt size,
  or an estimate of the remaining history after `/clear` or `/compact`, not a session total.
- **`/cost`:** the session's prompt and completion totals, and what they cost. The price comes
  from `usd_per_mtok_in` and `usd_per_mtok_out` on the active provider, or from the list price when
  neither is set; a model with no list price, or one you host, gets a line saying how to set the
  rates instead. Calls made on another model are priced as that model's.
  When the session reasoned it names that too: `2100 completion tokens (2000 of them reasoning)`.
- **Headless:** the last line on stderr has the run's prompt and completion tokens
  ([headless.md](headless.md)).
- **Log:** every turn appends a line to `~/.wizard/usage.jsonl`. The completion review, and a
  subagent on another model or provider, get lines of their own under the model that was used:

  ```json
  {"ts":1760000000,"project":"/home/u/proj","model":"claude-fable-5","provider":"claude","prompt_tokens":100000,"completion_tokens":1000,"cache_read_tokens":90000,"cache_write_tokens":0,"cache_write_1h_tokens":0,"reasoning_tokens":700,"cost_usd":0.1263,"price_source":"table","mode":"genie"}
  ```

  `cache_read_tokens` and `cache_write_tokens` are part of `prompt_tokens`,
  `cache_write_1h_tokens` is the part of the writes kept for an hour, and
  `reasoning_tokens` is part of `completion_tokens`, whatever form the provider reported them in.
  Anthropic reports no separate reasoning count, so its records carry `0`. Records written before
  Wizard read the reasoning count have none, which undercounts turns that reasoned on xAI.
- **`wizard usage`:** per-project and per-provider totals from that log (turns, prompt,
  completion and cached tokens, cost). `--since 7d` limits the window. A `reasoning` column appears
  when some row has one. `cached` counts cache reads only; cache writes are in the cost but have no
  column. A cost marked `*` was priced at the fallback rate.

### Where the cost figure comes from

Cost is set when the turn's record is written. `price_source` says which rate was used, first
match wins:

| `price_source` | Meaning |
|----------------|---------|
| `billed` | The provider said what it charged (xAI's `cost_in_usd_ticks`); no rate involved |
| `config` | `usd_per_mtok_in` and `usd_per_mtok_out` from your provider config |
| `local` | A self-hosted backend (llama.cpp, Ollama): `$0.0000` |
| `table` | Wizard's built-in list-price table matched the model |
| `fallback` | A metered model the table does not know, priced at $10 in and $50 out per million tokens and marked `*` |

Cached input is priced at the vendor's published cached rate, and as fresh input where none is
published. Anthropic's cache writes cost 1.25x input, or 2x when kept for an hour; elsewhere a cache write costs what input
does. The table covers the models Wizard's pickers offer from Anthropic, OpenAI, xAI, Google
Gemini, DeepSeek and Moonshot, and most of the Mistral and Groq presets. OpenRouter, Cloudflare
Workers AI, Z.AI and MiniMax fall back. Open-weight models such as `gpt-oss-120b` are priced by the
host in the provider's `base_url` (Groq, Together, Fireworks, Cerebras), since each charges
differently. Models that bill more above a 200k-token request are priced at their standard rate.
Subagent runs and `/ultra` candidates are billed to the turn that started them.

Set your own rates to override any of it:

```toml
[[providers]]
name = "claude"
kind = "anthropic"
# ...
usd_per_mtok_in = 3.0
usd_per_mtok_out = 15.0
```

### Reasoning effort

Reasoning tokens are billed as output and take most of the wall clock. Set
`reasoning_effort = "low"` (or `"medium"`, `"high"`, `"xhigh"`) at the top level of
`~/.wizard/config.toml`, or run `/effort low`, which writes the same key. Unset means the provider's
default, which on Grok 4.x is the highest. It is sent only to models that take it (xAI Grok 4.x,
OpenAI o-series and gpt-5, and Anthropic's thinking models as `effort`). `/status` shows the level.

### Subscription limits

`/usage` (also `/stats`) and `wizard usage --subscriptions` ask each signed-in account for its plan
limits:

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

- **xAI** comes from the Grok CLI proxy (`cli-chat-proxy.grok.com`), which answers the OAuth
  session only; an API key does not unlock it.
- **ChatGPT** comes from `chatgpt.com/backend-api/wham/usage`, the endpoint the Codex CLI's
  `/status` reads. When it does not answer, Wizard shows the windows from the last reply's
  `x-codex-primary-*` and `x-codex-secondary-*` headers, marked "as of the last reply". The call
  never refreshes the sign-in, and is skipped when the token is about to expire.
- **Claude** and **Cursor** show only once you have added them with `/provider`.
- **Claude** comes from `claude` itself: Wizard starts it and asks for the data behind its
  `/usage`, with no message sent, so it costs no tokens. Wizard never reads the sign-in. An older
  Claude Code that cannot answer says to run `claude update`.
- **Cursor** comes from `cursor.com/api/usage-summary` with the session in
  `~/.config/cursor/auth.json`: the billing cycle's included usage and the auto and API meters, as
  Cursor's own percents. An expired token is a note; the sign-in is never refreshed.
- An account with no reading yet says `no request yet this session; limits show after the first
  reply` instead of 0%.
- On an API-key provider the session's token totals follow.

`wizard usage --subscriptions --json` prints it for programs:

```json
{"version":1,"subscriptions":[{"id":"xai","name":"xAI","plan":"SuperGrok Heavy","windows":[{"label":"weekly","usedPercent":20.0,"windowMinutes":10080,"resetsAt":"2026-10-01T21:06:39Z"}],"products":[{"label":"build","usedPercent":12.0}],"source":"account"}]}
```

`windows` is always present, shortest first. `plan`, `products`, `source` (`account` or
`lastReply`) and `note` are left out when empty. Tokens and account ids never appear.

## Compaction

When the conversation gets too big for the model, Wizard summarizes the older part into a progress
note and keeps the recent part verbatim. It runs between steps inside a turn too, so a long tool
loop cannot overflow the window.

- **When:** once the last prompt passes 80% of the model's context window, capped first at
  `max_context_tokens` (default 150000, so compaction starts at 120k tokens on any larger model;
  `0` uses the whole window). When the window is unknown, the history passing
  `compact_threshold_bytes` (default 48000) triggers it instead.
- **What stays:** the newest messages that fit in 40% of the window, at most ten. The summary
  carries over the todo list and the plan file path (`.wizard/plan.md`).
- **Off:** `auto_compact = false` lets the history grow until the provider refuses it; `/compact`
  still works.

The window is known from a per-model table for Anthropic, OpenAI and xAI, from llama.cpp's
`/props`, and from the `num_ctx` Wizard sends to Ollama (probed from the model and capped, 16k by default),
since Ollama cuts the prompt there.

### Old tool results

With `prune_after_tokens` set (off by default), once a prompt passes that size old tool results
are cut down between steps, with no model call. The last ten messages are untouched, the twelve
results behind them keep an 8 KB head and tail, and older ones become one line naming the tool,
its target, whether it succeeded and how many lines were cut. A pass changes nothing unless it
frees at least 16k characters, because rewriting history costs the provider's cached prefix. The
session file keeps every result in full.

### Prompt caching

Requests to OpenAI and xAI carry a `prompt_cache_key` derived from the system prompt and the model,
so each turn goes back to the server that already holds the conversation's prefix. Without it xAI
often charges full input price on a cache-cold server.

### Drafts from reasoning

Reasoning is not sent back on the next step. When a step's reasoning or reply has a fenced block
of 30 or more lines that no tool call in that step wrote to disk, Wizard saves it to
`~/.wizard/drafts/<session>/` and tells the next step the path, so the model can move the file
instead of retyping it.

## Agent-managed context

Before each model step, once the context is half full, a `[context pressure]` line tells the agent
how much room is left (it is not saved to the session file). The system prompt tells it what to do
about it:

| Situation | What the agent does |
|-----------|---------------------|
| Old tool output crowding the task, with the window past 60% full | Calls the `compact` tool. It works mid-turn on every surface, and the note is also written to the session file. Below 60% it does nothing, so the cached prompt stays intact |
| Pressure `high` (70%) or `critical` (past the compaction trigger) | Compacts before more tool work; automatic compaction still fires at the trigger |
| You switch to an unrelated task | Saves lasting facts with `memory`, rewrites the todo list, then compacts |
| The new task must not see the old work | Asks you for `/clear`, which it cannot run. The old session file is kept |
| Noisy multi-step work | Uses `spawn_subagent`, so only the report enters its context |

Headless runs, the gateway and continuous mode have the same tool and signal. A `/compact` the
agent queues with `run_command` waits for the turn to end.

## Todo list

The agent keeps a todo list with the `todo` tool: `write` replaces the list of `{content, status}`
items, `read` returns it, and a status is `pending`, `in_progress` or `completed`. It works in plan
mode.

- **TUI:** the Wizard TUI shows the list above the composer while the turn that wrote it runs
  and something on it is left to do. `/todos` prints it.
- **Headless:** each update prints `≡ todo: 2/5 done`, followed by the item in progress if there is
  one.
- **Subagents** have the tool too, with a list of their own.

## Project instructions

The system prompt's project instructions come from every directory between the filesystem root
and the project root. In each, the first of `WIZARD.md`, `AGENTS.md`, `CLAUDE.md` and
`.claude/CLAUDE.md` is taken. Claude Code's other files count as well: `CLAUDE.local.md` and
`.claude/rules/*.md` at the project root, and `~/.claude/CLAUDE.md` and `~/.claude/rules/*.md`.
Rules with a `paths:` scope are left out. Your global `~/.wizard/WIZARD.md` comes first, then the
rest from the outermost directory in, so the project root's file has the last word. Each file is
headed by a comment naming its path. `CLAUDE_CODE_DISABLE_CLAUDE_MDS` leaves the Claude files out.

A line `@relative/path` inlines that file, one level deep and up to 10 KB; the whole block is
capped at 40 KB. A project's file can include only files from its own directory, checked after
symlinks and `..` are resolved, because a cloned repository's instructions go into the system
prompt and must not be able to pull in your keys. A refused include is replaced by a comment naming
it. Your global `~/.wizard/WIZARD.md` can include anything.

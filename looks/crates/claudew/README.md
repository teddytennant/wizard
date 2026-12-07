# claudew

`wizard-ui-claude`, the `claude` look: Claude Code's layout over `wizard acp`.

No code from Claude Code is copied here, and nothing from its install is read, copied or
redistributed. The look is built from the screen the real program shows, and the tools below
compare the two through the same keys, cell by cell, in a private tmux server (socket
`lookclaude`). They need tmux and python3. Paths are relative to this directory.

## compare.sh

`tools/compare.sh` builds the crate and runs three checks, each of which can fail the run:

- **Claude data:** the look is handed what the reference showed (its commands, models, sessions)
  and compared cell by cell with the reference capture. It prints a mismatch count per scene and
  size and writes a side by side per scene to `$WORK/report`.
- **Wizard data:** the look with a recorded Wizard's models, modes and commands, compared by the
  layout of each row (the `wz-*` scenes).
- **Live:** with `WIZARD_BIN=path/to/wizard`, a real `wizard` behind the look, answering from
  `tools/fake_openai.py`, driven by `tools/live.py`. Skipped without `WIZARD_BIN`.

Sizes are 80x24, 120x40 and 200x50 (`SIZES` changes them). Both programs run in one fixed project
path, since the header shows it and its length decides wraps; `COMPARE_CWD` moves it (keep the
length) when two runs share a machine.

| Variable | Effect |
|----------|--------|
| `REFDIR=dir` | Compare against an earlier capture. The default is `tests/fixtures/ref-2.1.314`; `REFDIR=tests/fixtures/ref` is the older 2.1.300 subscription capture |
| `REF=fake` | Capture the reference first, against `tools/fake_anthropic.py` in a `HOME` of its own: no account, no `~/.claude` |
| `REF=live` | Capture the reference first with the real `claude` (`CLAUDE_BIN`), on whatever account it is signed in to. It sends a few tiny prompts and a `/compact` per size, and never touches `~/.claude` |
| `SAVE=1` | With `REF=fake`, store the capture as `tests/fixtures/ref-2.1.314`. With `REF=live`, store it as `tests/fixtures/ref` and rebuild `tests/fixtures/replay` |
| `REF_GROUPS="turn3 shared"` | Capture only those scene groups |
| `REF_BASE=dir` | Start from an earlier capture, so `REF_GROUPS` adds or redoes a few scenes |
| `LOOK_GROUPS="todo todo-many"` | Run only those groups of the look |
| `CLAUDE_BIN` | The `claude` to capture. The installed one updates itself, so a capture meant for `ref-2.1.314` sets `CLAUDE_BIN=~/.local/share/claude/versions/2.1.314` |

To redo one group over the stored capture:

```sh
REF=fake REF_BASE=tests/fixtures/ref-2.1.314 REF_GROUPS="todo" LOOK_GROUPS="todo" tools/compare.sh
```

`fake_anthropic.py` is an Anthropic Messages endpoint that answers the scenes' fixed prompts with
scripted tool calls. It cannot give the subscription's own screens (plan name, weekly-limit notice,
account-specific commands and models), so a fake capture is for finding differences, not for
replacing `tests/fixtures/ref`. `cargo test` reads `tests/fixtures/ref` for the scenes the two
captures share and `ref-2.1.314` for the later ones.

### explained.tsv

`tools/explained.tsv` takes out cells that differ because the data differs (the plan name, the
model list, usage numbers, Wizard's own commands and keys) rather than the look. Each row is a
scene glob, a side, a row pattern and the reason; `tools/compare.py` has the format, including the
`scroll-ref` rule for a reference whose rows sit higher. Every row says why it is there.

## Scenes and timing

The scenes and their groups are in `tools/drive.py`. Besides the home screen, turns, permissions,
pickers and vim, `statusline` and `statusline-pad` run a test `statusLine` command
(`tools/statusline-a.sh`, `tools/statusline-pad.sh`; `compare.sh` writes the project settings for
them), `todo` and `todo-many` drive the task list, `plan2` approves a plan and `plan3` turns one
down with typed feedback.

Several things on Claude Code 2.1.314's screen depend on the clock, so a capture taken at the
wrong moment differs for no reason the look could fix:

- The `◐ medium · /effort` notice sits right-aligned above the prompt for ten seconds after the
  session opens, and for ten seconds after a panel closes (`/model`, `/resume`, `/help`) or a
  permission prompt is answered. A turn, typing, Ctrl-C and a resize do not bring it back.
- `← for agents` leaves the mode line ten seconds after the session opens; `/clear` does not bring
  it back.
- The first time Shift+Tab reaches auto mode, Claude Code prints a long explanation in the
  transcript. The look has none, because Wizard's modes have no classifier to describe
  (`modes-3`, `modes-4`).
- The shortcuts entry `backslash (\) + return (⏎) for newline` becomes `\⏎ for newline` once a
  newline has been typed that way. The look keeps that in a `backslash-return` file in its state
  directory.

`drive.py` waits for these before the scenes that need them gone: `('since', N)` waits until N
seconds after the program started, `('wait', N)` counts from the scene. The look starts faster
than `claude`, and this puts both in the same state when captured. `turn-spinner` relies on
`fake_anthropic.py` holding its answer for three seconds after the shell command
(`FAKE_BASH_PAUSE`).

## Other tools

- `tools/pix.py SOCK SESSION OUT.png [COLSxROWS]` takes a real pixel screenshot of a tmux session
  (a headless Hyprland output, foot, grim). `PIX_DIR=dir PIX_SCENES=a,b` makes `drive.py` take one
  of each named scene, so the look and `claude` can be compared as a person sees them.
- `tools/vimdiff.py` runs vim-mode key sequences through the real `claude` and records the result,
  the vim-mode counterpart of `compare.sh`.

## Keys, status line and prompt against 2.1.314

account (`tools/`, with `tools/fake_anthropic.py` as the Messages server).

### Vim mode

`../../../tests/fixtures/vim-cases.tsv` holds 500 key sequences. `tools/vimdiff.py` typed each into the real
2.1.314 in vim mode and read back the prompt and the cursor (`../../../tests/fixtures/vim-claude.tsv`);
`vim::tests::matches_claude_code_2_1_314` in `../../../src/vim_tests.rs` replays them against the engine. Where
Claude Code does something other than vim, the engine follows Claude Code. The one case it does not follow
(`3dd` on exactly three lines, which 2.1.314 leaves alone) is listed in `NOT_FOLLOWED` in
`../../../src/vim_tests.rs`.

### Status line

Compared with 2.1.314 using the `sl-*` and `slp-*` scenes, a test command and a real pixel layout. The shared
runner is `../../../src/statusline_run.rs`, compiled into the look with `#[path]` (as `vim.rs` and
`keybindings.rs` are; see `src/lib.rs`).

### Footer placeholder

The `Try "..."` example is kept. 2.1.314 fills it from a cache that only a signed-in account refreshes, so a
capture with a made-up key shows none, and the one in `tests/fixtures/ref` (a subscription) shows it.

The effort notice used to stay 30 seconds after each turn, which was how 2.1.300 behaved; 2.1.314 does not
bring it back when the turn ends.

### Task list

Driving 2.1.314 to show its task list needs `CLAUDE_CODE_ENABLE_TODO_TOOLS=1`: the Task tools are on for models
it knows, and the fake server's `claude-haiku-5-5` is not one. The model also has to ask for them first
(`ToolSearch select:TaskCreate,TaskGet,TaskUpdate`); `tools/fake_anthropic.py` scripts that for the
`Make a task list`, `Make many tasks`, `Make long progress` and `Finish the tasks` prompts. `TodoWrite` stays off
in the interactive 2.1.314 in that setup; only the Task tools show.

### Detailed transcript

2.1.300 wrapped the file name in an OSC 8 `file://` link; 2.1.314 does not, in any view, even where it links
Markdown (checked with the program's raw output in a tmux that reports hyperlinks), so the look no longer does
either.

### Plan mode

Compared state by state with 2.1.314 in the `plan`, `plan-down`, `x-planesc` and `plan-approve` scenes.

### Welcome screen model line

The long price string seen in `tools/compare.sh` runs is the replay's: a Claude model picker row carries its
description in the same field wizard uses for the provider, so the replayed header reads
`Haiku · Haiku 5.5 · Fastest for quick answers ...`. The comparison masks the words of that row
(`tools/explained.tsv`, `norm`), not its colours or its place.

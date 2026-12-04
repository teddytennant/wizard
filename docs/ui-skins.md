# UI skins

`/ui` switches between seven looks: `rune` (Wizard's own, the default), `codex`, `grok`,
`opencode`, `pi`, `jcode` and `claude`. [usage.md](usage.md#the-interface) has what each
looks like, how to switch, and where the choice is saved. This page covers what a look controls,
the commands the full looks add, and where the borrowed looks come from.

Each look is its own program, `wizard-ui-<name>`, built from the cargo workspace in `looks/`,
which `wizard` starts and which talks to `wizard acp`. `codex` and `grok` are also drawn by the
TUI inside `wizard` itself (`src/tui/ui/looks/codex.rs` and `src/tui/ui/looks/grok/`), for when their
program is missing; a missing program of any other look, rune included, falls back to the `codex` frame.

## What a skin controls

The in-process looks share a static table (`Chrome` in `src/tui/skin/mod.rs`) that sets:

| Part | What it sets |
|------|--------------|
| Blocks | For each kind of transcript entry (`user`, `assistant`, `thinking`, `tool`, `notice`): the accent column, the left and right pads, vertical padding, background tint, and the marker in front of the content (`src/tui/skin/layout.rs`) |
| Tool cards | The status glyphs, the label grammar (`bash …` or `Ran …`), and the arm the output hangs off (`└`) |
| Composer | The prompt glyph |
| Spinner | The frames |

Content is wrapped to the content width first, then every row is decorated, so a block's accent
column runs down its full height, padding rows included, and a tint fills the block's full width.

A skin cannot add, hide or rename a command, and everything the status line reports (mode, the
`ULTRA ×N` multiplier, background subagents, the context meter) is Wizard's under every skin.
Colors come from the skin's own palette ([usage.md](usage.md#color)).

### Background tints

`codex` and `grok` sit blocks on slabs, computed as a blend over the terminal's own background so
they lift off a dark terminal and settle onto a light one. Wizard takes the background from
`WIZARD_BG` (an `#rrggbb` you set), then from `COLORFGBG`. When neither says, nothing is tinted.

## Slash commands in the full looks

Every full look has the same `/` menu: what `wizard acp` advertises (the built-in commands, your
own commands and the skills), plus nine the look answers itself because they need its pickers,
its process or its screen:

| Command | What it does |
|---------|--------------|
| `/clear`, `/exit`, `/quit`, `/help` | As in the TUI |
| `/model [tag]`, `/resume [id]` | As in the TUI, with the look's own picker |
| `/provider` | Bare, the look's own list of providers: Enter switches, Del twice removes, the last row adds one. `/provider add`, `use` and `remove` go to Wizard as typed |
| `/export [file]` | Write the conversation as markdown, to `wizard-<session>.md` in the project when no file is named, and never over a file that exists |
| `/settings` | The look's settings (grok's settings window, pi's settings menu), or a line saying it has none |

Anything else typed as `/name` goes to Wizard as typed, which runs it or answers
`Unknown slash command`. With no argument, `/effort`, `/mode` and `/rewind` open a picker in the
looks that have one (opencode: effort and mode; codex: rewind; grok and pi: effort; claude: all
three); elsewhere Wizard answers with the choices.

Each look also keeps a few commands that change only how it draws or takes input:

| Look | Its own commands |
|------|------------------|
| `opencode` | `/theme`, `/timestamps`, `/thinking` (show or collapse thinking), `/copy` |
| `codex` | `/theme`, `/raw`, `/vim`, `/statusline`, `/title`, `/keymap`, `/copy` |
| `grok` | `/theme`, `/timestamps`, `/compact-mode`, `/scroll-keys` (vim keys in the scrollback), `/multiline`, `/copy` |
| `pi` | `/scoped-models`, `/copy` |
| `jcode` | `/cls` (clear the view, keep the conversation) |
| `claude` | `/vim` (editor mode, kept in `~/.claude/settings.json`) |
| `rune` | `/copy`, `/view` (the whole session uncut), `/rewind`, `/keys` |

`/copy` copies the last response in every look that has it.

## Attribution

The `codex` and `grok` looks port code from two Apache-2.0 projects; Wizard is MIT, and Apache-2.0
allows this with attribution, which is this section and `NOTICE`. Each ported function names its
upstream file at the site.

### OpenAI Codex, <https://github.com/openai/codex> (Apache-2.0)

Ported from `codex-rs/tui/src/` into the in-process skin:

| Upstream | Here |
|---|---|
| `color.rs`: `blend`, `is_light` | `src/tui/skin/blend.rs` |
| `style.rs`: `user_message_bg_rgb`'s alphas (white at 0.12 over dark, black at 0.04 over light) | `src/tui/skin/blend.rs::Tint` |
| `shimmer.rs`: the sweeping band (raised cosine, half-width 5, 10 columns of lead-in and out, the DIM/normal/BOLD fallback) | `src/tui/skin/motion.rs::shimmer` |
| `render/line_utils.rs`: `prefix_lines`, and the wrap-then-prefix order | `src/tui/ui/mod.rs::prefix_rows` |
| `exec_cell/render.rs`: the `  └ ` output arm and the head/tail elision | `src/tui/ui/looks/codex.rs` (`arm`, `truncate_rows_middle`) |
| `bottom_pane/chat_composer.rs`: the unframed composer, `LIVE_PREFIX_COLS = 2`, the bold and dim `›` prompt | `src/tui/ui/looks/codex.rs::draw_composer` |
| `status_indicator_widget.rs`: `Working (… • esc to interrupt)` | `src/tui/ui/looks/codex.rs` (the status row) |

The codex full look (`looks/crates/codexw`, `wizard-ui-codex`) follows Codex 0.174.0-alpha.6
(`openai/codex` commit `06f334aa`); its rows and colors are still checked against captures of
0.147.0 where the two did not change. Its screen layer came from the newer release:

| Upstream (`codex-rs/`) | Here (`looks/crates/codexw/src/`) |
|---|---|
| `tui/src/lib.rs` (`determine_alt_screen_mode`), `protocol/src/config_types.rs` (`AltScreenMode`), `tui/src/transcript_mode.rs` | `term/alt_screen.rs` |
| `tui/src/tui/alternate_screen.rs`: entry and leave order, the screen's own keyboard frame, pointer capture, release for an editor, restore from the panic hook | `term/alt_screen.rs`, `term/inline.rs`, `term/modes.rs` |
| `tui/src/tui.rs`: `enter_alt_screen`, `leave_alt_screen`, `leave_alt_screen_for_handoff` | `term/inline.rs`, `app.rs` |
| `tui/src/transcript_view.rs`, `transcript_view/input.rs`, `transcript_view/follow_control.rs`: reading position, scrolling, wheel accumulation, the `↓ Back to bottom` control | `ui/transcript_view.rs` |
| `tui/src/app/owned_transcript.rs`: composer at the bottom, gap row, transcript above | `app.rs` (`draw_owned`) |
| `tui/src/terminal_capabilities.rs` and its `terminal_identity.rs`, `tmux_clipboard.rs`, `terminal_probe.rs`: Terminal.app over SSH, clipboard route, OSC 52 targets | `term/capabilities.rs`, `term/probe.rs`, `clipboard.rs` |
| `terminal-detection/src/color.rs`: `ansi_color_level` (Ghostty over SSH is truecolor without `COLORTERM`) | `term/capabilities.rs`, `style.rs` |

By default the codex full look owns the alternate screen and scrolls its own transcript (wheel,
PgUp/PgDn, Ctrl+Home/Ctrl+End or Alt+</Alt+>, Esc or `↓ Back to bottom` to return). The inline
renderer from 0.147 is kept for `--no-alt-screen`, `alternate_screen = "never"` in
`~/.config/codexw/config.toml` (also read under `[tui]`), or `-c tui.alternate_screen=never`.
`auto` also stays inline for Terminal.app over SSH, and `fullscreen_transcript = false` keeps the
chat inline but opens overlays on the alternate screen. Not ported: upstream's selection and copy
inside the transcript (hold Shift to select with the terminal), search, copy mode, collapsed turn
details, the sidebar, OSC 22 pointer shapes and tmux mouse-policy sampling.

### xAI Grok Build, <https://github.com/xai-org/grok-build> (Apache-2.0)

Ported from `crates/codegen/`:

| Upstream | Here |
|---|---|
| `xai-grok-pager/src/scrollback/layout.rs`: the accent, pad, content, pad columns and their widths (left 2, right 2; the doc comment there says 1 and is stale) | `src/tui/skin/layout.rs` |
| `xai-grok-pager/src/scrollback/scrollback_pane.rs`: the `┃` accent column down a block's full height | `src/tui/skin/layout.rs::decorate` |
| `xai-grok-pager-render/src/theme/tokyonight.rs`: `wave_brightness`, `pulse_brightness` | `src/tui/skin/motion.rs::wave`, `::pulse` |
| `theme/groknight.rs`: the neutral-gray base with violet and steel accents | `assets/themes/grok.toml` (approximated in xterm-256) |

Two differences from Grok Build, both so meaning never rests on hue alone: upstream shows tool
status in color only, and Wizard keeps a distinct glyph for failure; upstream tints tool-output
panels per line, and Wizard leaves them untinted, since the terminal background is often unknown.

### The `claude` look

No code from a closed-source TUI is copied here or in `looks/`; the `claude` look is built from
the screen Claude Code shows. Its header is Wizard's own: its name and a hat of block characters
where Claude Code has its mascot, which is Anthropic's logo and is not drawn. The look reads
`editorMode` and `keybindings.json` the way Claude Code does, and its permission prompt offers
"switch to auto mode", which is Wizard's `sovereign`
([claude-code-parity.md](claude-code-parity.md#keys-and-the-prompt)).
`looks/crates/claudew/README.md` has how it is compared with the real program.

Product names and trademarks belong to their owners. Each borrowed look says whose look it wears
on its own home screen.

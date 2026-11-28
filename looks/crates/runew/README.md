# runew

`wizard-ui-rune`, Wizard's inline look. It never takes the mouse, and the alternate screen only while the `ctrl+o` view is open: what the
session produces is written into the terminal's scrollback as it finishes, and only the running
part at the bottom is redrawn. The terminal's own search, selection, reflow and jump-to-prompt work
on the whole conversation, and it is still there after you quit.

Build it from `looks/` and put it next to `wizard`:

```sh
cargo build --release -p runew
cp target/release/runew "$(dirname "$(command -v wizard)")/wizard-ui-rune"
```

Then `/ui rune` inside wizard, or run `wizard-ui-rune` directly. `RUNEW_BACKEND=mock` runs it
against a scripted backend with no model; the prompt picks the scene (`tools`, `long`, `perm`,
`slow`, `sub`, the rest are listed in `agent-core/src/mock.rs`). `RUNEW_LOG=file` writes every
backend event to `file`.

[docs/usage.md](../../../docs/usage.md#rune) has the keys and the terminal features it uses.

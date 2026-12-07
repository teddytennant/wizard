# wizard-tui

`wizard-tui`, Wizard's own look and the one `wizard` opens. It draws on the whole screen with
the composer pinned to the bottom; `--inline` instead writes the conversation into the terminal's
own scrollback, where the terminal's search, selection, reflow and jump-to-prompt work on it.

The installer and every package put it next to `wizard`. To build it yourself, from `looks/`:

```sh
cargo build --release -p wizard-tui
cp target/release/wizard-tui "$(dirname "$(command -v wizard)")/wizard-tui"
```

Then run `wizard`, or `wizard-tui` directly. `WIZARD_TUI_BACKEND=mock` runs it
against a scripted backend with no model; the prompt picks the scene (`tools`, `long`, `perm`,
`slow`, `sub`, the rest are listed in `agent-core/src/mock.rs`). `WIZARD_TUI_LOG=file` writes every
backend event to `file`. The old `RUNEW_` names still work.

[docs/usage.md](../../../docs/usage.md#the-wizard-tui) has the keys and the terminal features it uses.

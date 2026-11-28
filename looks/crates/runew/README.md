# runew

`wizard-ui-rune`, Wizard's own look. It draws on the whole screen with the composer pinned to the
bottom; `--inline` instead writes the conversation into the terminal's own scrollback, where the
terminal's search, selection, reflow and jump-to-prompt work on it.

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

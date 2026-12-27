# Terminal looks

Wizard starts `wizard-tui`, the native terminal client built from `looks/`. It runs
`wizard acp` for the agent. If the selected client can't start, `wizard` uses its
own built-in terminal UI. See [Using the TUI](usage.md#the-interface) for both views.

## Switching looks

Install optional looks separately from [wizard-clients](https://github.com/teddytennant/wizard-clients).
Its [look table](https://github.com/teddytennant/wizard-clients/blob/main/docs/ui-skins.md)
lists the five alternatives and their binaries.

- `/ui` lists the choices.
- `/ui <name>` switches to an installed look. Switching ends the current client,
  so finish any background work first.
- `/ui wizard` returns to the native TUI.

The choice is saved as `skin` under `[ui]` in `~/.wizard/config.toml`. At startup
Wizard checks that setting, then `WIZARD_SKIN`, then defaults to `wizard`.
Blank values count as unset. Switching looks doesn't change the provider or keys.

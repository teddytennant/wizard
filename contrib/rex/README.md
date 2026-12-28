# Wizard in Rex

Run `wizard` as usual in a Rex terminal. The optional plugin adds a read-only
Git review split. Chat, tools and approvals stay in the Wizard TUI.

## Install

Use the default Wizard TUI on the Rex server host. Enter needs the matching
`wizard-tui` binary beside `wizard` or on the server's `PATH`. For a source
build, see [CONTRIBUTING.md](../../docs/CONTRIBUTING.md).

Copy `wizard*.lua` beside the Rex server's `init.lua`. From the repository
root, for the default Linux config:

```sh
mkdir -p ~/.config/rex
cp contrib/rex/wizard*.lua ~/.config/rex/
```

Add this line to `init.lua` **in place of** the old
`rex.plugin{name='com.wizard', module='wizard'}` registration:

```lua
require('wizard_keys')
```

## Review changes

Reload the Rex server config with `rex config reload`. From your project, run
`wizard` and press **Ctrl+Alt+D** to open or refocus
**Changes**. The shortcut only works when Rex can match Wizard's program
status to the foreground `wizard` process.

The split shows tracked Git changes under Wizard's working directory,
including edits made outside Wizard. Working lists untracked names without
reading their contents. Changes marks truncated lists and patches.

- Click a hunk or use `[` and `]` to select one. Use `n` and `p` to jump files.
- Press Enter to return to Wizard and insert the hunk's `path:line` at the
  cursor as one undoable edit. Nothing is sent.
  Deleted files and some paths have no reference.
  Answer any pending Wizard prompt first.
- Press `s` to switch between unstaged and staged changes, `r` to refresh,
  `?` for keys or `q` to close.
  The split also refreshes on focus and when Wizard finishes,
  reports an error or waits for input.

## Optional standalone review

From a Rex shell with `jq`, open a repository-wide review without a Wizard
session. Enter cannot insert references in this mode.

```sh
rex block new com.wizard.diff "$(jq -cn --arg cwd "$PWD" '{cwd:$cwd}')"
```

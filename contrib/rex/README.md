# Wizard in Rex

A chat block that talks to `wizard acp` on the Rex server. No shell or terminal
process sits between the editor and Wizard. The ordinary Wizard TUI still works
on older versions of Rex.

## Install

Tested with Rex Server 1.1.0-preview.2 and Wizard 2026.12.18. The Lua block API
is experimental. Put `wizard` on the server's PATH and copy the Lua modules next
to its `init.lua`. From this checkout on Linux:

```sh
mkdir -p ~/.config/rex
cp contrib/rex/wizard*.lua ~/.config/rex/
```

Add this once to the server's `init.lua`:

```lua
rex.plugin{name='com.wizard', module='wizard'}
```

Check `rex config check` and `rex block types`. If the server hasn't picked up
the plugin, restart it when it's safe to interrupt your sessions.

## Open a chat

From a project in a Rex terminal, using `sh` and `jq`:

```sh
project=$(jq -cn --arg cwd "$PWD" '{cwd:$cwd}')
chat=$(rex block new com.wizard.chat "$project")
```

Enter sends exactly what you typed. Shift+Enter adds a line, Up in an empty
prompt recalls the last submission, and Ctrl+U clears the draft. Type `/` for
commands and Tab to complete. Esc dismisses suggestions or stops a running
turn. You can draft during a reply. Send it when the reply ends.

From a script, use `rex send --submit -b "$chat" < prompt.txt`. Plain
`rex send` can drop characters in long prompts on Rex preview.2.

Page Up leaves the live tail. End returns to it. Ctrl+R searches up to 50
recent sessions in this directory. Enter opens the selection, Ctrl+N starts a
new conversation. Drafts stay with the conversation while the block is open.
The view keeps the latest 256 messages within a roughly 2 MiB text budget.
Wizard stores the conversation, not the unsent drafts.

Ctrl+O shows tools and agents. Enter inspects a row. Ctrl+B asks Wizard to
background a running tool. For permission requests, review the whole request,
then Ctrl+Y allows it once. Esc denies. Closing the chat stops its ACP process.

## Optional splits

Run either command from the same shell. Activity follows the chat. Changes
shows the tracked Git patch for the project, including edits outside Wizard.

```sh
rex block new -b "$chat" com.wizard.activity "$(jq -cn --arg chat "$chat" '{chat:$chat}')"
rex block new -b "$chat" com.wizard.diff "$project"
```

Changes is read-only. Press `s` to switch between staged and unstaged, `r` to
refresh, `n` or `p` to jump files, and the arrow keys to scroll. Large patches
are marked truncated at 256 KiB or 4,096 lines.

`rex block call -b "$chat" status` returns the model, session ID, turn state
and agents. Pass the ID as `session` alongside `cwd` to reopen a saved chat.

## Test

`python3 contrib/rex/test.py` runs a private Rex server, a real Wizard ACP
process and a local streaming HTTP fixture. Set `REX` to the preview binary if
it's not the default. No provider credentials are needed.

# Interactive commands

A shell command the agent runs can stop to ask a question (`Do you want to continue? [Y/n]`), and
in the TUI you can answer it.

## What a child process sees

| | stdin | Output | Timeout |
|---|---|---|---|
| In the TUI | A pipe Wizard holds open | Streamed as it comes | Unattended time only ([below](#the-timeout)) |
| Everywhere else | `/dev/null` | Delivered when the process exits | Wall clock |

stdin is a pipe, not a terminal, so `isatty(0)` is false either way and nothing that checks it
behaves differently: colors, progress bars, pagers and buffering are as they would be with
`/dev/null`.

The cost is that a program which opens `/dev/tty` itself cannot be answered this way. `sudo`'s
password prompt and `ssh`'s host-key question do that. `sudo -S` reads the password from stdin and
works.

One thing does change in the TUI: a command that reads stdin waits for input instead of seeing end
of file at once. `cat` with no arguments or `grep foo` with no file sits there until you answer,
press Ctrl-D, or the timeout fires.

## Which surface answers

Only the TUI (`wizard`, in the `wizard`, `codex` and `grok` looks) opens a console. Headless
`wizard -p`, the gateway, ACP and the full looks that run over it, and fleet runs give commands
`/dev/null`. So do subagents everywhere, since nobody is watching their commands, and background
tasks (`execute` with `run_in_background`).

## The timeout

In the TUI, `timeout_secs` counts only unattended time. The clock stops while both are true:

1. the TUI holds the command's console (you have not pressed Esc), and
2. the command's last output did not end in a newline and nothing has come for 400 ms, which is
   what a prompt waiting on its line looks like.

Work in progress writes whole lines and `sleep 30` writes nothing, so both keep the wall clock.
Answering restarts the budget from zero. If the TUI never took the console, the full wall clock
applies.

## At the keyboard

Enter keeps talking to the agent until the command first looks like it is waiting (the same test
as the timeout's second condition). Then a notice says
`▶ npm init: enter now types into this command`, and the composer stays bound to the command
until it ends or you press Esc. While a command has the composer, the rule above it becomes
`▶ stdin → npm init`, the prompt glyph
changes from `❯` to `▶` in the warning color, and the hints read
`enter → command · ctrl-d end input · esc detach · ctrl-c stop`.

| Key | What it does |
|-----|--------------|
| Enter | Send the line, newline included. An empty line is sent too, which is how you accept `[Y/n]` |
| Ctrl-D | Close the command's stdin. It does not quit Wizard |
| Esc | Detach. The command keeps running on the wall clock, and Enter talks to the agent again |
| Ctrl-C | Stop the turn, which kills the command's whole process group |

The line goes to the command as typed: no trimming, no `/command` parsing, no `@file` expansion, so
`/usr/local` is a path and not a slash command.

The command's card in the transcript fills in live, showing its newest lines. What you type is
echoed into the card after `❯ `, since a pipe does not echo. It is not masked, so do not type
secrets there: pass them in a file or an environment variable. When the command ends, the live
tail is replaced by the result.

The model does not see what you typed. It reads the command's own output, so it sees `npm init`'s
questions but not your answers; tell it what you chose if that matters.

## What is not built

There is no pseudo-terminal, so full-screen programs, raw key input and `/dev/tty` prompts do not
work; a pty would be a separate, opt-in feature. ACP clients get no console, and neither do
background tasks or subagents, which have nobody to answer.

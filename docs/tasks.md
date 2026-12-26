# Background tasks

Long-running commands (dev servers, builds, watchers) don't have to block the agent loop.

There are two ways a command ends up as a background task: the agent asks for it up front, or it takes too long and Wizard moves it there.

## The handover

A foreground `execute` waits **120 seconds** by default (`[shell] timeout_secs`). Past that the command is not killed; it is handed to the background task registry, still running, with everything it has said so far returned to the model:

```
started
warn
[still running after 120s; moved to background task #2. Output above is what it had
produced by then, and you will be notified when it exits. task_output(2, wait=true)
blocks until it lands; task_output(2) reads the tail now; task_kill(2) stops it.]
```

The budget only answers "how long is it worth blocking the turn for an answer"; the command runs on either way, so a wedged command costs the turn two minutes and a long one is not killed.

Two overrides, and the agent picks by what it knows:

- **`timeout_secs`** on the `execute` call, up to 600: "I would rather wait inline for this one."
- **`task_output(id, wait=true)`** after the fact: "it turns out I do need this before I go on."

Everything else that shells out (the git tools, `search_files`, scripted tools) still gets killed at its budget. Those run short commands whose result is the entire point of the call, and there is nobody to hand a task id to.

## Ctrl+B

The user can hand over sooner. While a turn waits on a foreground `execute`, **Ctrl+B** moves it to the background at once, the same handover: the call returns what the command had printed so far, says the user moved it, and the turn goes on. A line under a command that has run for two seconds shows the key, `(ctrl+b to run in background)`.

Inside tmux the first Ctrl+B is tmux's own prefix, so there the line reads `ctrl+b ctrl+b` and the key is pressed twice. **Ctrl+X Ctrl+B** does the same where that is awkward. With nothing running, Ctrl+B in a look is an ordinary editing key (cursor left in most, nothing in the grok and pi looks); in Wizard's own screen it shows the newest background task and its output, or says there are none. A subagent the turn waits on moves the same way (Claude Code's key does both): the call returns at once with its id, and its report reaches the model when it finishes, as for a subagent started with `background: true`.

**Ctrl+Enter** sends what is typed to the running turn now. The agent reads it at the top of its next step, and a foreground command it is waiting on moves to the background so that step comes at once. Calls of the current step that have not started are not run; each is answered saying you cut in, and the model can ask for it again. A terminal that cannot tell Ctrl+Enter from Enter is served by **Ctrl+X Ctrl+S**, which is also the key a hint under a queued message names (the Wizard TUI's footer offers `↵` instead while the composer is empty). Both are Claude Code's keys. In `piw` Ctrl+X copies the last message, as in Pi, so Ctrl+S is the fallback there, while a turn runs.

## Asking for it up front

The `execute` tool takes an optional `run_in_background` flag:

```json
{ "command": "cargo build --release", "run_in_background": true }
```

The command is spawned detached and registered as a background task; the call returns immediately with

```
Background task #N started: <command>
You will be notified when it finishes; task_output(N, wait=true) blocks until it does, task_kill(N) stops it.
```

The agent keeps working while the task runs.

## Lifecycle

- Each task captures combined stdout/stderr into a per-task buffer capped at ~200 KB; once output exceeds the cap, only the most recent tail is kept
- A task has no time limit. It belongs to the session and is killed when the session ends, so a long build needs no `nohup`
- At the top of every agent step (and every `--continuous` cycle), finished tasks are reported to the model exactly once, as a history note like:

  ```
  [background task #3 finished (exit 0)] cargo build --release
  <last ~2 KB of output>
  ```

- The TUI, the `text` headless format, and `stream-json` (a `task_finished` line) each report a finished task; the `json` format does not, it only carries the run summary
- All still-running tasks are killed when the agent shuts down, with everything they started. A headless run and `wizard acp` wait for that before they exit. A Wizard killed with `kill -9` cannot wait: a small `sh` beside each command ends its process group about a second later, and only what left the group with `setsid` goes on. A service started inside a foreground command with `nohup <cmd> > log 2>&1 &` is not a task and is left alone. When a session is opened again, a background command or subagent it never heard the end of is marked ended when Wizard quit, and the model is told once
- In a `-p` run, a reply that finishes while tasks or background subagents are still running does not end the run. The first time, the model is told what is still running: finish again to wait, `task_kill` what it does not need, and start a server that must outlive the run with `nohup`. A second finish waits until one of them finishes (or a monitor prints), hands the model the note, and goes on, the way `claude -p` does, so the model does not poll. The run's deadline and a signal still end the wait

The spawn still flows through the regular tool dispatch pipeline, so `pre_tool_use`/`post_tool_use` hooks apply to it like any other `execute` call.

## Monitor

`Monitor {description, command, timeout_ms}` (a Claude Code tool name, loaded
with `tool_search`) starts a background task whose stdout lines reach the
model as they arrive. They are put into the conversation as
`[monitor #N 'description'] line...` at the top of each step, with up to 100
lines per batch; a monitor that writes 5000 lines is stopped. `timeout_ms`
defaults to 5 minutes and is capped at 30. Stderr is kept for `task_output` but
is not an event. It is the same task as one started with `run_in_background`,
so `task_output`, `task_kill` and `TaskStop` manage it. Events are delivered
between steps. They do not wake an idle chat; a `-p` run waiting on its
background work wakes for them.

## Managing tasks

Two companion tools:

| Tool | Arguments | Does |
|------|-----------|------|
| `task_output` | `id`, `tail_bytes` (optional, default 20 000, clamped to 28 000), `wait` (optional), `wait_secs` (optional, default 0, clamped to 600) | Return the task's status and the tail of its buffered output. With `wait: true`, blocks until the task finishes, up to 10 minutes, or until the user writes; `wait_secs` blocks for at most that long. A wait that expires reports the task as it stands rather than failing. Read-only, works in plan mode. Observes Ctrl-C while parked. |
| `task_kill` | `id` | Terminate a running task. |

Statuses: `running`, `exit <code>`, `killed`, `timed out` (a monitor past its `timeout_ms`).

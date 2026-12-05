# Pi plugins

Wizard installs [Pi](https://pi.dev) packages. This is in beta: skills, prompt
templates and extensions work, themes don't yet.

A Pi package bundles skills, prompt templates, TypeScript extensions and themes.
The gallery at [pi.dev/packages](https://pi.dev/packages) lists every npm package
tagged `pi-package`.

## From the terminal

```sh
wizard plugin pi search pdf
wizard plugin pi inspect npm:@scope/pi-tools     # what would work, installs nothing
wizard plugin pi install npm:@scope/pi-tools     # for Wizard
wizard plugin pi install pi-tools --for both     # for Wizard, and `pi install` too
wizard plugin pi list
wizard plugin pi remove pi-tools [--for wizard|pi|both]
```

A spec is anything `pi install` takes: an npm name, `npm:<name>@<version>`,
`git:github.com/<owner>/<repo>@<ref>`, a git URL, or a local directory. `--for`
defaults to `wizard`. `--for pi` runs `pi install` or `pi remove`. Every verb takes
`--json`, which prints one object with a `schema` version. Wizard GUI reads that.

In the TUI, `/plugins` searches the gallery in a picker. Enter asks whether the
package goes to Pi and Wizard, only Wizard, or only Pi, and just installs it for
Wizard when Pi isn't installed. `/plugins list` shows what is installed and Enter
removes one. `/plugins install <spec> [--for ...]` and `/plugins remove <name>`
skip the pickers. When an install finishes, skills and commands reload, so you
don't need `/reload` for those. Extensions start on `/reload`.

Wizard GUI does the same from Settings, Plugins, for whichever device the page
targets.

## What maps

| In the package | In Wizard |
| --- | --- |
| Skills (`SKILL.md` directories, or a loose `.md` in a skills root) | Copied whole to `~/.wizard/skills/<name>/` |
| Prompt templates (`.md`) | Commands in `~/.wizard/commands/<name>.md` |
| Extensions (`.ts`, `.js`) | The package is copied to `~/.wizard/extensions/<package>/` and each extension runs in Node |
| Themes (`.json`) | Not supported yet |

Discovery follows Pi's: the `pi` key in `package.json` when there is one (paths,
globs, and `!`, `+`, `-` overrides), otherwise the `skills/`, `prompts/`,
`extensions/` and `themes/` directories.

Skills use the same Agent Skills format in both, so they work as they are. Some
frontmatter keys don't carry over, and `inspect` and `install` list them per skill:

- `disable-model-invocation: true` is Pi-only. Wizard still lists the skill to the
  model, and has no `/skill:name` command.
- A skill with no `description` is skipped by Pi. Wizard lists it by name only.

Prompt templates become commands with `syntax: pi` in their frontmatter, so they
expand the way Pi expands them: `$1`, `$@`, `$ARGUMENTS`, `${1:-default}`,
`${@:2}`, `${@:2:1}`, with quoted arguments kept together. The description comes
from the frontmatter, or from the first line, as in Pi. A template named after a
built-in command (`/model`, `/plan`) is skipped, since the built-in would always
win.

## Extensions

Each extension runs in its own Node process (22.18 or newer, which strips
TypeScript types itself). The TUI starts them after its first frame, ACP on a
session's first prompt, and `wizard -p` before its prompt; other commands never
start Node. `/reload` starts new extensions, stops removed ones, restarts ones whose
files changed, and retries ones that failed to load. Pi's host packages
(`@earendil-works/pi-coding-agent`, `@earendil-works/pi-ai`, `typebox` and their old
names) resolve to small built-in stand-ins, so write type imports as `import type`.
Pi loads extensions with jiti, where `require`, `__filename` and `__dirname` exist in
every file. Wizard runs them as ES modules and defines those three as globals for the
entry file. In the package's other files they still name the entry, not that file: use
`import.meta.dirname` or `createRequire(import.meta.url)` there.

What works:

- `pi.registerTool`: the model gets the tool. Its calls go through Wizard's
  permissions like any tool that runs code.
- `pi.registerCommand`: a slash command. Whatever the handler passes to
  `ctx.ui.notify` is its output.
- `pi.on` for `tool_call` (block, or change `event.input`), `tool_result` (read
  only), `before_agent_start` (a returned `message` is added to the prompt) and
  `agent_end`. They run as hooks, in the same chain as `hooks.toml`. In
  `tool_call` and `tool_result`, Wizard's tools carry pi's names (`bash`, `read`,
  `write`, `edit`, `grep`, `find`) and Wizard's arguments. A `tool_call` handler
  that throws, or an extension that has exited, blocks the call, as in pi.
- `session_start` fires when the extension starts and again when the Wizard
  session changes (`/clear`, `/resume`); `session_shutdown` fires as Wizard exits,
  which waits up to two seconds for it.
- In the TUI, and in the looks and other ACP clients that opt in to questions
  ([acp.md](acp.md#questions-and--commands)), `ctx.hasUI` is true and `ctx.ui.select`,
  `confirm` and `input` ask there. In headless runs `ctx.hasUI` is false and they throw.
- `pi.appendEntry` keeps data with the Wizard session, and
  `ctx.sessionManager.getEntries()` (or `getBranch()`) reads it back, so state
  survives a restart and `/resume`. Only custom entries are there, not messages.
- `pi.sendUserMessage` queues the text as your next message in the TUI and in every
  look (over ACP it arrives as `_wizard/message`); headless it is dropped with a
  warning in the log. `ctx.isIdle()` is always true. It starts a turn when none runs and
  waits behind the running one, whatever `deliverAs` says.
- `pi.exec`, `pi.events`, and `ctx.cwd`. `setStatus`, `setWidget` and `setTitle` do
  nothing, and message and tool renderers are ignored.

Anything else (`pi.registerProvider`, `ctx.ui.custom`, `ctx.ui.editor`, flags,
shortcuts, events Wizard doesn't fire) throws `... is not supported in Wizard` when
called, or is named in a warning in the log when the extension loads. Returning
`systemPrompt` from `before_agent_start`, or a new result from `tool_result`, is an
error rather than being dropped.

To write one, put it in `~/.wizard/extensions/`, as `<name>.ts` or as
`<name>/index.ts`:

```ts
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

export default function (pi: ExtensionAPI) {
  pi.registerTool({
    name: "greet",
    description: "Greet someone by name",
    parameters: Type.Object({ name: Type.String() }),
    async execute(_id, params) {
      return { content: [{ type: "text", text: `Hello, ${params.name}!` }], details: {} };
    },
  });
}
```

then `/reload`. If it fails to load, the error is shown as a notice. Files there are
yours and load without a question, like `~/.wizard/plugins` and
`~/.wizard/hooks.toml`. Ask the agent for a tool or a guard on its tool calls and it
can write one for you.

Extensions pi itself would load, from `~/.pi/agent/extensions/` and a project's
`.pi/extensions/`, are offered when the TUI starts: Wizard lists the files that
would run and asks once. The answer is kept in `~/.wizard/pi-extension-answers.json`
with a hash of those files, so a changed file is asked about again. Without a yes
they never run, and headless runs only use answers already given.

## Bookkeeping

What an install wrote is recorded in `~/.wizard/pi-plugins.json`. `remove` deletes
exactly those paths, and a reinstall drops what the new version no longer has. An
install never overwrites a skill or command you wrote, or one another package
installed; that item is skipped and the output says why. A package with nothing
Wizard can run is refused for Wizard.

Wizard doesn't run `npm install` for a package's dependencies. A skill script or
extension that imports one needs `npm install` in its own directory, and the output
notes when a package declares dependencies.

## Trust

A package's skills steer the agent, its scripts run with your permissions, and its
extensions run as your user in every session from then on. Installing is the
approval. Only install packages you trust. For Wizard, an npm download is checked against the
registry's sha512 before it is unpacked, and nothing from the package runs during the
install. `--for pi` hands the package to `pi install`, which runs npm.

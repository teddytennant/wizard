# Plugins

Every model backend, MCP, the mesh's session tee, the web tools and the `git`,
`publish` and `json` tools are kernel plugins. A kernel plugin is either a Rust
module compiled in behind a cargo feature (`src/llm/providers/`,
`src/services/`, `src/tools/web.rs`, `src/ext/mcp/protocol/`), or a script (a
LuaJIT `plugin.lua` or a QuickJS `plugin.js`) bundled in the binary or loaded
from `~/.wizard/plugins/<name>/`. They register through the same `ctx` API, so
any one can be left out of a build. `wizard acp`, `fleet`, `gateway`,
`mcp-serve` and `peers` call their module directly; on a build without it they
say which feature to add.

Unrelated: `wizard plugin pi` installs Pi packages ([pi-plugins.md](pi-plugins.md)),
and `wizard plugin` manages Claude-format plugins, as `claude plugin` does.

## Writing a script plugin

A script plugin is a directory under `~/.wizard/plugins/` (or
`$WIZARD_HOME/plugins/`) holding `manifest.toml` and `plugin.lua` or
`plugin.js`; the file name picks the engine. With both, the Lua one loads and a
warning is logged.

Plugins load once, in sorted order, when Wizard starts, after the ones bundled
in the binary. The first claim on a tool or command name wins. A plugin that
fails to load is a warning in [the log](logging.md). Restart Wizard to pick up
an edit.

### manifest.toml

```toml
name = "todos"
version = "0.1.0"
description = "Count TODO lines in a file"
capabilities = []
```

| Key | Required | Meaning |
| --- | --- | --- |
| `name` | yes | ASCII letters, digits, `_` and `-`. The key for everything the plugin registers. |
| `version` | yes | Any non-empty string. |
| `description` | no | Shown by `wizard plugin builtins show`. |
| `capabilities` | no | Grants, from the table below. Default: none. |
| `optional_deps` | no | Services this plugin will `inject` but can run without. Advisory only. |
| `profiles` | no | Build profiles the plugin belongs to. Only checked for plugins shipped in the binary. |

Unknown keys and capability names are load errors.

### Capabilities

From `src/ext/kernel/manifest.rs`. A namespace whose capability is not granted is
absent, so `if wizard.http then` is how a plugin asks.

| Capability | Grants |
| --- | --- |
| `filesystem` | `wizard.fs` unconfined, `wizard.paths`, and in Lua `io.open`, `os.remove`, `os.rename` |
| `process` | `wizard.process.run` and `.exec`, and in Lua `os.execute`, `io.popen`, `os.getenv` |
| `network` | `wizard.http.get`, `.post`, `.put`, through the web tools' URL guard, honoring `[web] allow_local` and `fetch_max_bytes` |
| `model` | `wizard.model.complete`, billed to your account |
| `ui` | `wizard.ui.notify`, a line in the transcript |
| `agent` | `wizard.agent.spawn`, which starts a subagent; not implied by `model` |

With neither `filesystem` nor `process`, a Lua plugin has no `os` or `io`, and
one does not bring in the other's functions. No Lua plugin gets `require` or
`package`; no JS plugin gets `require`, `import`, `process`, `fetch` or
`setTimeout`.

### First-party and installed

Where a plugin came from decides its bounds:

| Source | Where | Bounds |
| --- | --- | --- |
| first-party | bundled in the binary (`include_str!` in `src/ext/plugins/bundled/mod.rs`) | no per-call deadline, LuaJIT's JIT on |
| installed | `~/.wizard/plugins/<name>/` | 30 s of compute per call, 64 MB of memory, Lua runs with the JIT off |

An installed plugin gets the capabilities its manifest declares without asking
you, so read the manifest before you drop a plugin in, and check what it holds
with `wizard plugin builtins show <name>`. The install-time grant prompt
(`decide_trust` and `grant_prompt` in `src/ext/registry.rs`, skipped with
`--grant-full-stdlib`) belongs to `wizard skills install`, which installs
registry skills and Lua tools, not kernel plugins; see [market.md](market.md).

### Example

`~/.wizard/plugins/todos/plugin.lua`, with the manifest above. It needs no
capability: `wizard.fs.read` without `filesystem` is confined to the project
directory, which is all this tool needs.

```lua
return {
  name = "todos",

  apply = function(ctx)
    ctx:tool {
      name = "todo_count",
      description = "Count the lines containing TODO in one project file.",
      parameters = {
        type = "object",
        properties = {
          path = { type = "string", description = "File to scan, relative to the project" },
        },
        required = { "path" },
      },
      access = "read_only",
      execute = function(args)
        local text = wizard.fs.read(args.path)
        local count = 0
        for line in text:gmatch("[^\n]+") do
          if line:find("TODO", 1, true) then
            count = count + 1
          end
        end
        return string.format("%d TODO lines in %s", count, args.path)
      end,
    }
  end,
}
```

As `plugin.js`, the same plugin default-exports `{ name, apply(ctx) { ... } }`
and calls `ctx.tool({...})` with the same fields. `wizard plugin builtins list` then
shows `todos` with backend `lua` and source `installed`. For longer real plugins
read `src/ext/plugins/lua/git/plugin.lua` and `src/ext/plugins/js/json/plugin.js`.

`access` is `"read_only"`, `"edit"` or `"execute"` (the default); plan mode
runs only `"read_only"` tools. `execute(args, call)` gets `call.cwd`. Return a string for content, a
table or object for JSON, or `{ content = ..., is_error = true }` for bad news;
raise an error only when the tool itself broke.

### The host API

[`wizard-plugin.d.ts`](wizard-plugin.d.ts) is the typed reference. Its header
shows how to type-check a `plugin.js` with `tsc --checkJs` or compile
TypeScript to one. `ctx` is the same in every language (Lua calls it as
`ctx:tool{...}`):

| Call | Does |
| --- | --- |
| `tool(spec)` | Register a tool the model can call |
| `command(spec)` | Register a slash command: `name`, `description`, `args`, `surfaces` (`tui`, `gui`, `gateway`, `acp`), `run(args)` |
| `provider(spec)` | Always errors in a script; model backends are Rust |
| `on(event, handler, priority)` | Subscribe to a lifecycle event; a handler may return `{ payload }` to rewrite or `{ veto }` to refuse |
| `emit(event, payload)` | Publish an event and wait for every handler |
| `provide(name, value)` / `inject(name)` | Share a JSON value with other plugins; `inject` returns nil when nothing provides it |
| `plugin(name, config)` | Load a child plugin from `~/.wizard/plugins/<name>`, unloaded with this one |
| `effect(fn, label)` | Register a teardown that runs at unload |
| `config()` | This plugin's `[plugins.<name>]` table from `config.toml` |
| `name()` | The manifest name |

Events Wizard fires, each after the shell hooks for the same moment and with
the same payload a `hooks.toml` hook reads: `session_start`, `session_end`,
`user_prompt` (`UserPromptSubmit`), `turn_start`, `turn_end`, `pre_tool_use`,
`post_tool_use` and `compaction` (`PreCompact`). A veto on `pre_tool_use`
denies the call, on `user_prompt` drops the prompt and on `compaction` cancels
it. A `pre_tool_use` handler that rewrites `args` changes the call's
arguments. Plugins do not run when a shell hook already blocked.

`pre_model_call`, `post_model_call`, `checkpoint`, `plugin_loaded`,
`plugin_unloaded` and `config_reload` are reserved: a plugin can subscribe to
them and `emit` them, but Wizard does not fire them.

`wizard`, always present: `plugin`, `runtime` (`"luajit"` or `"quickjs"`),
`fs.read` and `fs.write`, `limits` (byte budgets `output`, `diff`, `search`,
`listing`, `error`), `truncate(text, max_bytes)`, `sleep(ms)` (capped at 60 s),
and `log(message)`. Lua also has `json_encode` and `json_decode`; JS has `JSON`
and a `console` that writes to Wizard's log. Everything else is behind a
capability, as in the table above.

## Bundled scripted plugins

These ship inside the binary as first-party plugins, loaded by `bundled()` in
`src/ext/plugins/bundled/mod.rs`.

| Plugin | Feature | Engine | Registers | Capabilities | Profiles |
| --- | --- | --- | --- | --- | --- |
| `git` | `tool-git` | Lua | `git_status`, `git_diff` | `process` | all four |
| `publish` | `tool-publish` | Lua | the `publish` tool, used by `/publish` and `wizard --publish` | `process`, `filesystem` | `server`, `default` |
| `json` | `tool-json` | JS | `json_query` | none | `server`, `default` |

## `wizard plugin builtins`

Reports the plugin set of the binary you run, with no config, model or network.
Every subcommand takes `--json`.

| Command | Shows |
| --- | --- |
| `wizard plugin builtins` or `wizard plugin builtins list` | One row per loaded plugin: backend (`rust`, `lua`, `js`), source (`first-party`, `installed`), what it registered, and the plugin directory |
| `wizard plugin builtins show <name>` | Version, backend, bounds, feature, each capability and what it grants, every tool, command, provider and entrypoint. Exits 1 if the plugin is not in this build |
| `wizard plugin builtins missing` | Plugin features this build lacks, and the flag that brings each back |
| `wizard plugin builtins profiles` | The build profiles, the cargo command and `install.sh` setting for each, and which one this binary is |

## Profiles

A profile is a named feature set. `install.sh` builds one when you set
`WIZARD_PROFILE`:

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | WIZARD_PROFILE=minimal bash
```

Unset or `default` downloads the release binary. Any other profile is built from
source with `cargo build --release --no-default-features --features <list>`, the
line `wizard plugin builtins profiles` prints. An unknown name is an error.

| Profile | For | Features |
| --- | --- | --- |
| `minimal` | CI containers and second machines: one API key, git | `provider-anthropic`, `provider-openai`, `tool-git` |
| `pi` | Raspberry Pi and small ARM: a local model, no cloud provider, no JS backend | `provider-llamacpp`, `provider-ollama`, `tool-git` |
| `server` | headless boxes: every provider and remote surface, no P2P mesh | `default` minus `mesh` |
| `default` | everyone else; the stock build and every release binary | all of Cargo's `default` list, no flags |

The table is in `src/ext/plugins/profile.rs` and in `install.sh`
(`profile_features`); a test fails if the two disagree. For any other set, pass
`--no-default-features --features <list>` to cargo yourself.

## Cargo features

Every feature below is in Cargo's `default` list, and each can be left out.

| Feature | Adds | Links | Not in |
| --- | --- | --- | --- |
| `acp` | `wizard acp`, the Agent Client Protocol server ([acp.md](acp.md)) | `agent-client-protocol` | minimal, pi |
| `fleet` | `wizard fleet` ([fleet.md](fleet.md)) | | minimal, pi |
| `gateway` | `wizard --gateway` and `wizard gateway <verb>` ([gateway.md](gateway.md)) | | minimal, pi |
| `provider-anthropic` | `kind = "anthropic"` | | pi |
| `provider-chatgpt` | `kind = "chatgptoauth"` | | minimal, pi |
| `provider-claude-code` | `kind = "claudecode"`, through your `claude` binary | | minimal, pi |
| `provider-cloudflare` | `kind = "cloudflare"` | | minimal, pi |
| `provider-cursor` | `kind = "cursor"`, through your `cursor-agent` binary | | minimal, pi |
| `provider-llamacpp` | `kind = "llamacpp"`, the GGUF download and `llama-server` lifecycle behind `/server` | | minimal |
| `provider-ollama` | `kind = "ollama"` | | minimal |
| `provider-openai` | `kind = "openai"` and `kind = "openrouter"` | | pi |
| `provider-xai` | `kind = "xai"` and `kind = "xaioauth"` | | minimal, pi |
| `mcp` | MCP servers from `~/.wizard/mcp.toml`, and `wizard mcp-serve` ([mcp.md](mcp.md)) | | minimal, pi |
| `mesh` | the P2P mesh: `wizard peers` and the session tee ([mesh.md](mesh.md)) | `quinn`, `rustls`, `mdns-sd` | minimal, pi, server |
| `tool-web` | `web_fetch`, `web_search`, `x_search` | | minimal, pi |
| `tool-git` | the `git` Lua plugin | | |
| `tool-publish` | the `publish` Lua plugin | | minimal, pi |
| `plugin-js` | the QuickJS backend, needed for any `plugin.js` | `rquickjs` | minimal, pi |
| `tool-json` | the `json` JS plugin. Enables `plugin-js` | | minimal, pi |

A build without a feature says so by name: a missing provider `kind`, a
missing command such as `wizard acp` or `/publish`, and a `plugin.js` without
`plugin-js` each fail with a message naming the feature. A missing tool is left
out of what the model is told about.

`contrib/bench-plugins.sh size` builds every profile and prints each binary's
size against `default`.

## Checking a feature set

`contrib/check-provider-plugins.sh` builds and tests with each `provider-*`
feature left out in turn, then with none. `contrib/check-tool-plugins.sh` does
the same for the other features, dropping `plugin-js` and `tool-json`
together, since one needs the other. Each leg is a near-full rebuild;
`--build-only` skips the tests. `contrib/check-plugin-work.sh` is the broader
gate: format, file-size ratchet, clippy, unused dependencies, the full suite,
and a `--no-default-features` build and test.

## Adding a plugin to the binary

A Rust plugin implements `kernel::Plugin` (`manifest()` and `apply(ctx)`) and
gets a row in `compiled_in()` in `src/ext/plugins/mod.rs`; a bundled script gets a
row in `bundled()` in `src/ext/plugins/bundled/mod.rs`. Either needs a feature in
`Cargo.toml`'s `default` list, a row in `src/ext/plugins/catalogue.rs` (what
`wizard plugin builtins missing` prints) and a place in the profile tables. Tests fail
if those disagree with each other or with a manifest's `profiles`.

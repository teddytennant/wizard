# MCP

Wizard speaks the [Model Context Protocol](https://modelcontextprotocol.io/) in both directions: it connects to MCP servers and adds their tools, and `wizard mcp-serve` offers its own tools to other MCP clients.

## Adding a server

`wizard mcp` takes Claude Code's verbs and flags:

```bash
wizard mcp add my-server -e API_KEY=xxx -- npx my-mcp-server
wizard mcp add --transport http sentry https://mcp.sentry.dev/mcp
wizard mcp list            # health-checks every server
wizard mcp remove my-server
```

`--scope` picks where the entry goes: `local` (the default, this project only, kept in `~/.wizard/local-mcp.json`), `user` (`~/.wizard/mcp.toml`, every project) or `project` (`.mcp.json` in the repo, Claude's format, which asks for approval before it loads). Servers in `~/.claude.json` load too. `-t sse` is refused; there is no SSE client.

`~/.wizard/mcp.toml` can also be edited by hand:

```toml
[[server]]
name = "playwright"
transport = "stdio"
command = "npx"
args = ["@playwright/mcp@latest"]

[[server]]
name = "remote"
transport = "http"
url = "https://mcp.example.com/mcp"
[server.headers]
X-Api-Key = "env:MY_API_KEY"   # read from the environment at connect time
```

New servers are picked up on `/reload`. `/evolve` can add one for you ([Self-extension](evolve.md#mcp-servers)). Under the default token profile, MCP tools are listed by name and their schemas load when the model calls `tool_search` ([Token profiles](token-profiles.md)).

A stdio server does not inherit Wizard's environment. It gets `PATH`, `HOME`, `LANG`, `LC_ALL`, `TERM`, `USER`, `SHELL` and `TMPDIR`, plus its own `[server.env]`, so pass any key it needs there. In `[server.headers]`, an `env:VAR` value is read from the environment when the server connects. `LD_PRELOAD`, `LD_LIBRARY_PATH`, `LD_AUDIT`, `DYLD_INSERT_LIBRARIES` and `DYLD_LIBRARY_PATH` are dropped from `[server.env]` with a warning. Starting and `initialize` get 20 s (`MCP_TIMEOUT`, in milliseconds), one `tools/list` page 30 s, one `tools/call` 120 s (`MCP_TOOL_TIMEOUT`). A server runs with your privileges, like any shell command.

MCP support is the `mcp` cargo feature, on in every published binary. A build without it connects to nothing, says so when `mcp.toml` lists servers, and `wizard mcp-serve` names the feature to turn back on ([Plugins](plugins.md)).

## Resources

When at least one server is connected, two more tools join the MCP tools:
`ListMcpResourcesTool {server?}` runs `resources/list` on every server (or the
one named), and `ReadMcpResourceTool {server, uri}` runs `resources/read`. A
server that does not implement resources lists as empty and reads as
"does not support resources".

## `wizard mcp-serve`

```bash
wizard mcp-serve
```

Runs a Model Context Protocol server on stdin/stdout, advertising Wizard's
native tools:

`read_file`, `write_file`, `edit_file`, `apply_patch`, `list_files`, `search_files`, `execute`,
`git_status`, `git_diff`, `json_query`, `memory`, `turing`, `todo`, `manual`, `web_fetch`, `web_search`,
`x_search`, `generate_image`, `publish`, `task_output`, `task_kill`, `subagent_status`,
`subagent_kill`, `run_command` and `compact`.

It needs no provider and never onboards or calls a model. It serves until
stdin closes. Note that `run_command` is only useful inside an interactive
Wizard surface that drains the slash-command queue; over plain MCP it will
refuse most calls because there is no TUI/GUI attached. `compact` likewise only
runs inside the main agent loop (it needs live conversation history); over plain
MCP it returns an error explaining that. `manual` works anywhere, since it only
reads sections of the operating charter compiled into the binary, so a foreign
client that calls it gets Wizard's own `WIZARD.md` back rather than anything
about the project being served.

`computer` joins the list once `wizard computer setup` has turned it on ([Computer use](computer-use.md)). It then drives the whole desktop for any client pointed at this server, not just the served directory.

Tools run in the directory the server starts in; pass `--cwd <dir>` to serve a
specific project. Add `--scripted` to also advertise agent-authored scripted
tools from `~/.wizard/tools/`. Agent-loop-only tools such as `spawn_subagent`,
`exit_plan`, `interview` and `evolve` are not on this server.

```bash
wizard --cwd ~/code/myproject mcp-serve --scripted
```

## Wiring it into a client

Point any stdio-transport MCP client at the command. For Claude Code, in
`~/.mcp.json` (or a project `.mcp.json`):

```json
{
  "mcpServers": {
    "wizard": {
      "command": "wizard",
      "args": ["--cwd", "/abs/path/to/project", "mcp-serve"]
    }
  }
}
```

The client then sees Wizard's tools alongside its own.

## Protocol

Newline-delimited JSON-RPC 2.0 over stdio, protocol revision `2025-03-26`
(the same revision Wizard's client speaks). Methods answered:

| Method | Result |
| --- | --- |
| `initialize` | `protocolVersion`, `capabilities.tools`, `serverInfo` (`wizard` + version) |
| `tools/list` | every native tool as `{ name, description, inputSchema }` |
| `tools/call` | dispatches to the registry; returns `content` blocks + `isError` |
| `ping` | `{}` |

A tool that runs but reports failure (missing file, non-zero exit) returns a
normal result with `isError: true`. A call that cannot be carried out at all
(unknown tool, unparseable arguments) returns a JSON-RPC error. Notifications
(no `id`, e.g. `notifications/initialized`) are accepted and not answered.

## Scope

The server is intentionally minimal: stdio only (no HTTP/SSE transport), no
auth, and it does not chain the tools of MCP servers Wizard is itself a client
of, it advertises Wizard's own tools. Run it behind a client you trust; the
`execute` tool runs shell commands with your privileges, exactly as it does
inside a Wizard session.

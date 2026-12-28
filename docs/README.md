# Wizard documentation

New here: [Getting started](getting-started.md), then [Using the TUI](usage.md).

## Getting started

| Page | What it covers |
| --- | --- |
| [Getting started](getting-started.md) | Install, providers and sign-in, the first run, updating, uninstalling |
| [Local models](byom.md) | llama.cpp, Ollama, any GGUF, remote servers |
| [Coming from Claude Code](claude-code-parity.md) | Which Claude Code tools, commands, flags, settings and files Wizard answers to |

## Using it

| Page | What it covers |
| --- | --- |
| [Using the TUI](usage.md) | The interface, resuming, cost and limits, compaction, the todo list, project instructions |
| [Commands](commands.md) | Every slash command, your own commands, `@file` references |
| [Looks](ui-skins.md) | The native TUI, its fallback and switching to an installed look with `/ui` |
| [Running Wizard](modes.md) | Headless runs, `--continuous`, plan mode, quality gates, completion review |
| [Headless](headless.md) | `wizard -p` and `--print`, JSON and stream-JSON output, exit codes |
| [Sample](sample.md) | `wizard sample`: model calls for another program, JSON lines in and out |
| [The lab](lab.md) | `wizard lab`: agent runs that can be replayed, forked and bisected, and measuring harnesses |
| [Checkpoints](checkpoints.md) | `/rewind` and what it restores |
| [Memory](memory.md) | Markdown memory under `~/.wizard/memory/` |
| [Background tasks](tasks.md) | Shell commands that keep running, and `Monitor` |
| [Interactive commands](interactive-commands.md) | Answering a shell command that stops to ask |
| [Images](image.md) | Showing the model an image, and generating one |
| [Web](web.md) | `web_fetch`, web search, `x_search` |

## More than one agent

| Page | What it covers |
| --- | --- |
| [Workflows](workflows.md) | `Workflow` and `/workflows`: scripts that fan subagents out |
| [Fleet](fleet.md) | `wizard fleet`: parallel headless workers in their own worktrees |
| [Ultra](ultra.md) | `/ultra`: several read-only subagents, then a judge |
| [Fusion](fusion.md) | `/fusion`: a panel of models that critique each other |
| [Scheduler](scheduler.md) | `wizard schedule`: cron-fired headless runs |

## Configuring

| Page | What it covers |
| --- | --- |
| [Permissions](permissions.md) | Allow, ask and deny rules, permission modes, settings files |
| [Hooks](hooks.md) | Commands that run around tool calls and turns, and project trust |
| [MCP](mcp.md) | Adding MCP servers, and `wizard mcp-serve` |
| [Token profiles](token-profiles.md) | `safe`, `stock`, `lean`, `min`: how much harness each request carries |
| [Decision routing](decisions.md) | `[decisions]`: a small model picks the prompt sections and skills a request needs |
| [Sync](sync.md) | `wizard sync`: moving config and skills between machines |

## Other ways to run it

| Page | What it covers |
| --- | --- |
| [Optional clients](https://github.com/teddytennant/wizard-clients) | Install the desktop app (`wizard gui`), Android app (SSH) or [five other terminal looks](https://github.com/teddytennant/wizard-clients/blob/main/docs/ui-skins.md) |
| [ACP](acp.md) | `wizard acp` for Zed, Neovim, Emacs and Buzz |
| [Gateway](gateway.md) | The Telegram bot and its allow-list |
| [Services](services.md) | Keeping the gateway and scheduler running as systemd or launchd units |
| [Cloud features, run locally](cloud-equivalents.md) | `Artifact`, `RemoteTrigger`, `/teleport`, `/remote-control`, Bedrock and Vertex without Anthropic's servers |

## Extending it

| Page | What it covers |
| --- | --- |
| [Self-extension](evolve.md) | `/evolve`: skills, MCP servers, scripted tools and subagents, or a rebuilt binary |
| [Code mode](code-mode.md) | `run_code`: one Lua program per call that calls Wizard's tools |
| [Plugins](plugins.md) | Lua and JavaScript plugins, `wizard plugin builtins`, build profiles |
| [Pi packages](pi-plugins.md) | `wizard plugin pi`: Pi packages in Wizard (beta) |
| [Registry and forks](market.md) | `wizard skills`, and `/publish` for your own fork |
| [Default loadout](loadout.md) | The browser MCP server and subagents the installer sets up |
| [Computer use](computer-use.md) | Desktop control in a VM or on your own desktop, off until set up |

## When something is wrong

| Page | What it covers |
| --- | --- |
| [Doctor](doctor.md) | `wizard doctor`, `/status`, and `--bundle` for bug reports |
| [Logging](logging.md) | The JSONL logs under `~/.wizard/logs` and `WIZARD_LOG` |
| [SECURITY.md](SECURITY.md) | The threat model: every tool runs as you |

## Internals

| Page | What it covers |
| --- | --- |
| [Architecture](architecture.md) | How the crate fits together, and what lives where on disk |
| [Harness engineering](harness-engineering.md) | How the default prompts and token profile were chosen |
| [Startup benchmark](../bench/startup/README.md) | Start time, memory and install size next to six other agents |
| [Harness tasks](../bench/README.md) | The tasks `wizard lab bench` runs, and how to check them |
| [Terminal-Bench](../bench/tbench/README.md) | The Terminal-Bench adapter and how to run it |

[CHANGELOG.md](../CHANGELOG.md) lists every release, with the breaking changes to read before upgrading a 1.x install. [CONTRIBUTING.md](CONTRIBUTING.md) covers building and testing.

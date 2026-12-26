# Wizard

A coding agent for the terminal. One Rust binary that works with any model provider, runs interactively or headless, and reads the skills, subagents, hooks, MCP servers and settings Claude Code leaves on disk.

[![wizard, claude code, pi and opencode started with one keypress, then wizard fixing a failing test with Claude Opus 5.5](demo/wizard.webp)](demo/wizard.mp4)

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash
```

That works on Linux and macOS. On Windows, [build it from source](docs/getting-started.md#windows). Other ways in:

```bash
brew install teddytennant/tap/wizard     # Homebrew
nix run github:teddytennant/wizard       # Nix
cargo build --release                    # from a clone of this repo
```

`wizard update` replaces the binary with the latest release. Termux, local models and the installer's options are in [Getting started](docs/getting-started.md#install).

## Run

```bash
wizard                                    # open the TUI in the current directory
wizard fix the failing test               # open it with this task in the prompt; without a terminal, the same as -p
wizard --print "what does src/main.rs do" # headless: print the answer and exit
wizard resume                             # reopen this project's last session
```

Wizard starts in fast mode with a shorter prompt and loads tool descriptions on demand. Use `WIZARD_FAST=0 wizard` for the full prompt. Fast mode does not change permissions or completion review.

The first run asks for a provider: an API key (xAI, OpenAI, Anthropic, Gemini, DeepSeek, OpenRouter, anything OpenAI-compatible), a ChatGPT, Grok, Claude or Cursor subscription, or a local model through llama.cpp or Ollama. Inside the TUI, `/help` lists the commands, `/ui` switches between Wizard's own TUI, `wizard`, and ones modeled on `codex`, `grok`, `opencode`, `pi` and `claude`. `/provider` changes which one answers, and `wizard setup` in a shell goes through setup again: the same providers and sign-ins, then the mode, the look and web search.

Coming from Claude Code: `CLAUDE.md`, skills, subagents, MCP servers in `~/.claude.json`, Claude-format hooks, permission rules and plugins are read as they are, the tools answer to Claude's names (`Read`, `Bash`, `Agent`, ...), and `wizard resume --claude` continues a Claude Code conversation. [Claude Code parity](docs/claude-code-parity.md) lists every tool, flag, command and setting.

Pi packages and extensions install with `wizard plugin pi install` and run as they are ([Pi packages](docs/pi-plugins.md)).

Tools run with your privileges, there is no sandbox, and nothing asks before a tool runs unless you turn prompts on with `--permission-mode default` ([Permissions](docs/permissions.md)). Read [SECURITY.md](SECURITY.md) before an unattended run.

## The lab

`wizard lab` is a second, much smaller agent, made to be experimented on. Every run is a log you can replay to the byte and fork from any step, files and git state included:

```bash
wizard lab run 'make the parser take decimals' --check 'make test' -n 4   # four copies, keep the first that passes
wizard lab bisect r12                                                    # which step lost this run
wizard lab bench --tasks bench/hard --harness default --harness mine.json # is my harness better, and by how much
```

The agent has the same commands, so it can fork itself when it isn't sure which way to go. The harness (prompt, tools, limits) is one JSON file, and `wizard lab search` tunes it for a model and keeps a change only if tasks it hasn't seen agree. The logic is a pure Python function, and the Rust binary has the same one, held to it byte for byte. [The lab](docs/lab.md) has the rest.

## Documentation

[docs/README.md](docs/README.md) is the index. [Getting started](docs/getting-started.md) covers install, providers and the first run, and [Using the TUI](docs/usage.md) the day-to-day.

`wizard gui` opens [Wizard GUI](gui/README.md), a desktop app forked from [Zeron](https://github.com/zeronsh/zeron). The [Android app](android/README.md) drives Wizard over SSH ([wizard-android.apk](https://github.com/teddytennant/wizard/releases/latest/download/wizard-android.apk)).

## Benchmarks against pi

Measured 2026-09-26 with Wizard 3.5 (`safe` token profile) and pi 0.87.1, both on Grok 4.6.

<!-- BENCH:pi -->
| agent | passed | wall time per task | prompt tokens | output tokens | est. cost per task |
|---|---:|---:|---:|---:|---:|
| **wizard** | **16/16** | **262 s** | 522k | **12.2k** | $0.54 |
| pi 0.87.1 | 16/16 | 460 s | **377k** | 21.6k | **$0.43** |
<!-- /BENCH -->

Eight tasks from a real project's history, each a commit that adds failing tests followed by the commit that makes them pass, two tries each, graded on the original tests. Wizard was 1.8x faster on average and up to 3x on one task, and wrote 43% fewer output tokens. It sent 38% more prompt tokens, most of them cache reads at a quarter of the price, so it cost 25% more on average and less than pi on the two longest tasks. The row predates deferred MCP tools, so the current default sends less than it shows. [Harness engineering](docs/harness-engineering.md) has how the defaults were chosen, and [Token profiles](docs/token-profiles.md) has `--token-profile min`, whose first request (1,724 tokens) is smaller than pi's (1,817).

## Terminal-Bench

<!-- BENCH:tbench -->
| agent | model | resolved of 89 |
|---|---|---:|
| wizard | Grok 4.6 | 66 (74.2%) |
| Terminus 2, same box | Grok 4.6 | 69 (77.5%) |
| Grok Build 1.0.24, same box | Grok 4.6 | 69 (77.5%) |
| Terminus 2, public reference (Artificial Analysis, on e2b) | Grok 4.6 | 88.4% |
<!-- /BENCH -->

One trial per task with every public copy of the benchmark blocked. Wizard's prompts were tuned on 10 of these 89 tasks (`terminal-bench-sample@2.0`), so its score is not a held-out result. The run is from before the hints for those tasks were cut from the prompts, so it measures the older prompts. [Per-task results](tbench/RESULTS.md).

## License

`MIT AND Apache-2.0`. Wizard's own code is MIT ([LICENSE-MIT](LICENSE-MIT)). Terminal-UI code ported from OpenAI Codex and xAI grok-build stays Apache-2.0 ([LICENSE-APACHE](LICENSE-APACHE), [NOTICE](NOTICE)). Wizard GUI is MIT, from Zeron.

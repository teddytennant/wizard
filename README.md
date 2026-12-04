# Wizard

A coding agent for the terminal. One Rust binary that works with any model provider, runs interactively or headless, and reads the skills, subagents, hooks, MCP servers and settings Claude Code leaves on disk.

[![Wizard fixing a failing test, then the same conversation in the codex, grok, opencode, pi, jcode and claude looks](demo/wizard.webp)](demo/wizard.mp4)

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash
```

That works on Linux and macOS. Windows runs it under WSL2. Other ways in:

```bash
brew install teddytennant/tap/wizard     # Homebrew
nix run github:teddytennant/wizard       # Nix
cargo build --release                    # from a clone of this repo
```

`wizard update` replaces the binary with the latest release. Termux, local models and the installer's options are in [Getting started](docs/getting-started.md#install).

## Run

```bash
wizard                                    # open the TUI in the current directory
wizard fix the failing test               # open it with this task in the prompt
wizard --print "what does src/main.rs do" # headless: print the answer and exit
wizard resume                             # reopen this project's last session
```

The first run asks for a provider: an API key (xAI, OpenAI, Anthropic, Gemini, DeepSeek, OpenRouter, anything OpenAI-compatible), a ChatGPT, Grok, Claude or Cursor subscription, or a local model through llama.cpp or Ollama. Inside the TUI, `/help` lists the commands, `/ui` switches between Wizard's own look, rune, and ones modeled on `codex`, `grok`, `opencode`, `pi`, `jcode` and `claude`, and `/setup` changes anything the first run asked.

Coming from Claude Code: `CLAUDE.md`, skills, subagents, MCP servers in `~/.claude.json`, Claude-format hooks, permission rules and plugins are read as they are, the tools answer to Claude's names (`Read`, `Bash`, `Agent`, ...), and `wizard resume --claude` continues a Claude Code conversation. [Claude Code parity](docs/claude-code-parity.md) lists every tool, flag, command and setting.

Pi packages and extensions install with `wizard plugin pi install` and run as they are ([Pi packages](docs/pi-plugins.md)).

Tools run with your privileges, there is no sandbox, and nothing asks before a tool runs unless you turn prompts on with `--permission-mode default` ([Permissions](docs/permissions.md)). Read [SECURITY.md](SECURITY.md) before an unattended run.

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

## Startup

<!-- BENCH:startup -->
| agent | warm start | cold start | RSS at the prompt | install |
|---|---:|---:|---:|---:|
| wizard | 6 ms | 135 ms | 20 MB | 26 MB |
| Codex CLI 0.154.0 | 34 ms | 511 ms | 179 MB | 553 MB |
| Goose 1.50.0 | 54 ms | 414 ms | 72 MB | 315 MB |
| Crush 0.93.1 | 80 ms | 445 ms | 81 MB | 96 MB |
| Claude Code 2.1.268 | 268 ms | 1035 ms | 241 MB | 219 MB |
| Aider 0.86.2 | 822 ms | 6747 ms | 200 MB | 664 MB |
| OpenCode 1.18.30 | 2847 ms | 6230 ms | 786 MB | 185 MB |
<!-- /BENCH -->

Measured 2026-09-11: ten pty starts per agent, each in its own ubuntu:24.04 container, page cache dropped before the first. [Method, per-agent notes and the script](bench/startup/results.md).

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

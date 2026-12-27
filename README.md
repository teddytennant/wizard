# Wizard

Wizard is a terminal coding agent that runs natively on **Windows, macOS and Linux**. Use your existing subscription, an API key or a local model.

<a href="https://cdn.jsdelivr.net/gh/teddytennant/wizard@ac063e67ac18cddbe2dbdc78ce406b5c6f8cb3ee/demo/wizard.mp4">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="demo/poster.png">
    <img src="demo/wizard.webp" width="100%" alt="Wizard adds rain to fire.py. Pressing r puts out the flames. Pressing it again brings them back.">
  </picture>
</a>

Wizard made seven edits and tested six grid sizes in 52 seconds. I restarted `fire.py` and pressed `r` twice. Playback is 2× with waits cut.

[Install](#install) · [Watch in 1080p60](https://cdn.jsdelivr.net/gh/teddytennant/wizard@ac063e67ac18cddbe2dbdc78ce406b5c6f8cb3ee/demo/wizard.mp4) · [Uncut session](https://cdn.jsdelivr.net/gh/teddytennant/wizard@ac063e67ac18cddbe2dbdc78ce406b5c6f8cb3ee/demo/turn.mp4) · [Run it yourself](demo/) · [Docs](docs/README.md) · [Codegen](#how-wizard-generates-its-own-rust) · [Discord](https://discord.gg/PCfBSW3Wv2)

We gave Wizard, Microsoft FreeHand and Codex the same GPT model and **one shot at each of eight real bugs.**

All three fixed all eight. FreeHand took **9% less time** and cost **17% less** than Codex on average. Wizard finished before Codex on every bug and [cost **22% less than FreeHand and 35% less than Codex**](#wizard-vs-freehand-and-codex) at list prices.

## Install

**Linux and macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash
wizard
```

**Windows 10 and 11** (x64): [build from source](docs/getting-started.md#windows) with Rust and the Visual Studio C++ build tools. Wizard runs commands in PowerShell. No WSL required.

[Homebrew](docs/getting-started.md#homebrew-and-arch) · [Nix](docs/getting-started.md#nix--nixos) · [Termux](docs/getting-started.md#termux-android) · [Build from source](docs/getting-started.md#build-from-source)

Sign in with ChatGPT, Claude, Grok or Cursor on first run, or [connect another provider](docs/getting-started.md#providers). Use `/provider` to switch mid-session.

```bash
wizard "fix the failing test and run it again"
wizard resume                      # pick up where you left off
wizard -p "what changed in HEAD?"  # print the answer and exit
```

**Tools run as you, without a sandbox or approval prompts by default.** Use `wizard --permission-mode default` to turn on [prompts](docs/permissions.md). Read [SECURITY.md](SECURITY.md) before an unattended run.

## Wizard vs FreeHand and Codex

**Why FreeHand?** Microsoft built this research harness to see how far a model could get with about 200 words of instructions, a single Bash tool and control over its own context. In [Microsoft's benchmarks](https://github.com/microsoft/FreeHand#results), FreeHand outscored Pi at a lower cost per task.

A listener registered with `once()` kept firing until the stack overflowed. That was one of eight bugs we took from real projects. Each agent got the bug report and the broken repo, minus the git history. We checked that each hidden test failed before the upstream fix and passed after it.

| Harness | Bugs fixed | Mean time | Tokens per fix | Mean cost (est.) |
| --- | ---: | ---: | ---: | ---: |
| **Wizard fast** | **8/8** | **38.76 s** | **22,086** | **$0.0973** |
| Microsoft FreeHand | 8/8 | 41.12 s | 30,040 | $0.1245 |
| Codex CLI | 8/8 | 45.02 s | 130,495 | $0.1504 |

Wizard used **83% fewer tokens per fix than Codex**, counting cached input. Most of Codex's tokens were cache hits, so the gap in dollars was smaller.

Wizard finished before FreeHand on five of eight bugs. We used the default fast mode, which loads tool descriptions on demand, and turned off the extra headless review with `--no-completion-review`.

[Read the bug reports](bench/holdout-cases.json) · [Check every attempt](bench/holdout.jsonl) · [See the test protocol](docs/holdout.md)

**Wizard also beat Pi on speed [head to head](https://github.com/teddytennant/wizard/blob/0e4fad080e5c921dda4a2a70951bafa4347c5630/README.md#benchmarks-against-pi).** In a separate test with Grok 4.6, both passed 16/16. Wizard averaged 262 seconds per task to Pi's 460, **43% less time**.

On [48 Python repairs](docs/better.md) run three times each, Wizard was faster and cheaper on average **while posting the highest pass rate**: 144/144 against FreeHand's 143/144 and Codex's 142/144. FreeHand cost less than Codex here too, though Codex was faster. Three misses across 432 attempts are too few to establish an accuracy lead.

On [15 harder tasks](bench/README.md#what-was-measured) with Sonnet 5.6, the harness Wizard Lab picked passed **30/30** attempts at an estimated **33% less per run** than Claude Code (29/30). The one Claude Code miss was a timeout on a busy machine.

Once I have some more tokens to burn, I'll benchmark Wizard against Claude Code and Codex again. Based on the previous comparisons, I think it's very unlikely either has an edge in accuracy, token efficiency, speed or cost.

**Terminal-Bench.** On the ten tasks we used to tune the prompts, Wizard's [first-try pass rate rose from 80% to 100%](docs/harness-engineering.md) with Grok 4.5. On [Terminal-Bench 2.1](tbench/RESULTS.md) with Grok 4.6, Wizard 3.1.1 passed 66/89 (74.2%), including the tuning set in the count.

## How Wizard generates its own Rust

The agent in [Wizard Lab](docs/lab.md) makes one decision over and over: given everything that's happened so far, what should I do next? We write that function in [Python](lab/lab/core.py). Wizard generates the [Rust version](src/agent/kernel.rs) so you can run the same agent without Python on Linux and macOS with `wizard -p --harness`.

1. Three agents each write a version of `kernel.rs` in parallel.
2. A [separate checker](lab/codegen/check.py) takes only that file. It replays recorded runs and 20,000 new logs the agents never saw. **If Rust picks a different action than Python even once, that version is out.**
3. The [codegen script](lab/codegen/codegen.py) times the survivors one at a time. To replace a passing kernel, a challenger has to cut runtime by more than 3%.

You can [run the same check](lab/codegen/README.md) from a clone without paying for a model call:

```bash
python3 lab/codegen/check.py --fuzz 20000
```

## The lab

Say a Lab run had the fix at step 7 and spent the next ten steps rewriting the parser. You can go back to step 7, files and conversation intact, and try four ways forward.

```bash
wizard lab fork r12 --at 7 -n 4
```

[Lab forks](docs/lab.md#forks) need Linux with user namespaces. `wizard lab search` tests different prompts and tools on tasks you supply.

## Already using another agent?

- **Claude Code:** `wizard resume --claude` continues a conversation. Wizard reads your `CLAUDE.md`, skills, hooks, subagents and MCP servers [in place](docs/claude-code-parity.md).
- **Pi:** `wizard plugin pi install` installs [Pi packages and extensions](docs/pi-plugins.md).

## Optional clients

Wizard ships with its own terminal UI (`wizard-tui`). If it can't start, `wizard` has a native fallback.

Install the desktop app, Android app or [five other terminal looks](https://github.com/teddytennant/wizard-clients/blob/main/docs/ui-skins.md) separately from [wizard-clients](https://github.com/teddytennant/wizard-clients). Run `wizard gui` to open the installed desktop app or use `/ui` to switch looks.

[Getting started](docs/getting-started.md) · [Terminal guide](docs/usage.md) · [All docs](docs/README.md)

## License

Wizard core is [MIT licensed](LICENSE-MIT).

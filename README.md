<h1 align="center">
  <img src="assets/wizard.svg" width="68" alt=""><br>
  Wizard
</h1>

<p align="center">
  A coding agent for your terminal, written in Rust.<br>
  Switch models mid-conversation or pick up where Claude Code left off.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="#benchmarks">Benchmarks</a> &nbsp;
  <a href="https://github.com/teddytennant/wizard/actions/workflows/ci.yml"><img align="middle" src="https://github.com/teddytennant/wizard/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status on main"></a>
</p>

<a href="https://cdn.jsdelivr.net/gh/teddytennant/wizard@76d0ba5a040ebbedb49225fd390eae9679964066/demo/wizard.mp4">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="assets/demo/poster.png">
    <img src="assets/session.webp" width="100%" alt="Wizard fixes two URL helpers in unjs/ufo, adds regression tests and runs the suite. Then git diff piped into wizard -p supplies the commit message.">
  </picture>
</a>

`/admin/dashboard` is under `/admin`. `/admin-dashboard` isn't. Wizard fixes [the bug in ufo](https://github.com/unjs/ufo/pull/313), runs the tests and writes a commit message from the diff.

[Watch in 1080p](https://cdn.jsdelivr.net/gh/teddytennant/wizard@76d0ba5a040ebbedb49225fd390eae9679964066/demo/wizard.mp4) · [Recording notes](assets/demo/)

## Install <a href="https://github.com/teddytennant/wizard/releases/latest"><img align="right" src="https://img.shields.io/github/v/release/teddytennant/wizard?color=567899" alt="Latest release"></a>

**macOS and Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash
```

[Homebrew](docs/getting-started.md#homebrew-and-arch) · [Nix](docs/getting-started.md#nix--nixos) · [Termux](docs/getting-started.md#termux-android)

**Windows x64**

Download `wizard-x86_64-pc-windows-msvc.tar.gz` from [GitHub Releases](https://github.com/teddytennant/wizard/releases/latest). [Verify and unpack it in PowerShell](docs/getting-started.md#windows), then run `wizard.exe`. Keep `wizard-tui.exe` beside it.

## First run

**Tools run as you, without a sandbox or approval prompts.** To ask before edits and shell commands, add `--permission-mode default`. Despite the name, [that mode is opt-in](docs/permissions.md).

```sh
wizard                    # start in the current directory
wizard resume             # reopen the last session here
wizard resume --claude    # pick a Claude Code conversation
```

On first launch, choose a [subscription or API key](docs/getting-started.md#providers), or [use a local model](docs/byom.md). Type `/provider` to switch mid-session.

`wizard resume --claude` [imports a copy](docs/usage.md#from-claude-code) and leaves the original conversation alone. Wizard reads your [skills, hooks and MCP servers](docs/claude-code-parity.md) in place.

For scripts, [`-p`](docs/headless.md) writes just the answer to stdout:

```sh
git diff --staged | wizard -p 'Write a one-line commit message'
```

## Wizard Lab

Say the agent found the bug in six steps. On step seven it decided to rewrite the parser.

With [Wizard Lab](docs/lab.md), you can keep the first six steps and try four different fixes from there. [Forks](docs/lab.md#forks) need Linux with user namespaces, Python 3.10+ and Git. They isolate the checkout, not your machine. Lab commands can write outside the project and don't use Wizard's [permission rules](docs/permissions.md).

```sh
wizard lab run 'Fix the parser' --check 'python3 test_parser.py'
```

If that run has ID `r12`, fork it just before step seven:

```sh
wizard lab fork r12 --at 7 -n 4
```

What if the conversation already contains `cd /work/parser`? Each fork sees its own snapshot at **the same absolute path**, so the command still lands in the right copy. To bring a fix back, pass the fork's ID to `wizard lab apply`.

### Checking the Rust kernel against Python

Lab's [decision function](lab/lab/core.py) takes an event log and returns the next action. It never reads the clock. If time matters, it has to be in the log.

That lets us replay the same run through Python and the [Rust kernel](src/agent/kernel.rs) behind `wizard -p --harness`, without calling a model. The [checker](lab/codegen/check.py) compares every action on recorded runs and 20,000 generated logs. A single byte of disagreement disqualifies a new kernel.

```sh
python3 lab/codegen/check.py --fuzz 20000
```

[How Wizard generates and times the Rust code](lab/codegen/README.md)

## Benchmarks

### 48 Python repairs

Wizard passed all 144 attempts and finished 3 seconds sooner than Codex and 5 seconds sooner than FreeHand on average. All three agents used the same GPT model at low reasoning effort, with three attempts per repair. Wizard ran in fast mode with completion review off.

| Agent | Passed | Mean time | Est. cost per attempt |
| :--- | ---: | ---: | ---: |
| Wizard | 144/144 | 42.05 s | $0.1138 |
| Microsoft FreeHand | 143/144 | 47.27 s | $0.1243 |
| Codex CLI | 142/144 | 45.10 s | $0.1315 |

Three failures in 432 attempts are too few to establish an accuracy lead. The table combines several rounds, including a rerun of four repairs after a cache fix. Using the original runs instead puts Wizard slightly above FreeHand on cost without changing the pass counts.

[Results and setup](docs/better.md) · [Raw data, first rounds](bench/better-direct.jsonl) · [Later rounds](bench/better-context.jsonl)

### Eight upstream bugs

We gave each agent the same eight bug reports, including the URL bug above, and a checkout with the Git history removed. Each got one attempt per bug with GPT-6.3 Astra at low reasoning effort. Wizard used its [fast configuration](docs/holdout.md), which loads tool descriptions on demand.

| Agent | Passed | Mean time | Est. cost per fix |
| :--- | ---: | ---: | ---: |
| Wizard | 8/8 | 38.8 s | $0.097 |
| Microsoft FreeHand | 8/8 | 41.1 s | $0.125 |
| Codex CLI | 8/8 | 45.0 s | $0.150 |

Wizard finished before Codex on all eight bugs and before FreeHand on five. All three passed every hidden test, so this run tells us little about differences in accuracy.

[Full results and setup](docs/holdout.md) · [Bug reports](bench/holdout-cases.json) · [Raw data](bench/holdout.jsonl)

---

[Terminal guide](docs/usage.md) · [Pi extensions](docs/pi-plugins.md) · [Other clients](https://github.com/teddytennant/wizard-clients) · [Discord](https://discord.gg/PCfBSW3Wv2) · [MIT license](LICENSE-MIT)

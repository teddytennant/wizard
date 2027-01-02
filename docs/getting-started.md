# Getting started

Wizard is a terminal coding agent. The installer puts down the binary and the [default loadout](loadout.md); the first `wizard` run asks which model to use. That can be a sign-in (xAI, ChatGPT, a Claude or Cursor subscription), an API key for Anthropic, OpenAI, xAI, OpenRouter, Cloudflare Workers AI or any OpenAI-compatible endpoint, or a model on your own machine ([Bring your own model](byom.md)).

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash
```

This works on Linux and macOS. The script:

1. Detects your OS and CPU architecture.
2. Downloads the release tarball from GitHub (or a [mirror](#the-download-mirror)), checks `checksums.txt` against its minisign signature and the tarball against `checksums.txt`, and aborts on any failure. The check needs `minisign`, an OpenSSL with ed25519 and blake2b, or `python3`; see [SECURITY.md](SECURITY.md#release-signing).
3. Installs `wizard` and its native terminal client, `wizard-tui`, into `WIZARD_INSTALL_DIR`.
4. Writes the default loadout: `~/.wizard/mcp.toml` (Playwright browser MCP) and `~/.wizard/subagents/*.toml` (reviewer, researcher, tester, documenter), each file only if it isn't there yet.

It installs no model and writes no `config.toml`. When no prebuilt asset runs on the machine, it builds from source instead.

### Homebrew and Arch

```bash
brew install teddytennant/tap/wizard
```

Homebrew installs the same signed tarball, pinned by sha256. Update it with `brew upgrade wizard`; `wizard update` defers to Homebrew on such an install.

On Arch, `contrib/aur/wizard-bin` packages the release tarball and `contrib/aur/wizard` builds the tag with cargo. Run `makepkg -si` in either directory; neither is on the AUR yet.

### Nix / NixOS

```bash
nix run github:teddytennant/wizard              # run without installing
nix profile install github:teddytennant/wizard  # add to your profile
```

The flake exposes `packages.default` (also `.wizard`), `apps.default`, `devShells.default` (Rust toolchain and `llama-cpp`), `overlays.default` and `homeModules.default` for Home Manager. `homeManagerModules.default` still works as an alias.

On NixOS the curl installer prints these commands. If you run it anyway, it installs the static musl build into `~/.local/bin`.

### Termux (Android)

There is no Android release asset, so Termux always builds from source:

```bash
pkg install rust git clang make pkg-config openssl curl
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash
```

The installer builds the newest release tag into `$PREFIX/bin` (no `sudo`). It skips the llama.cpp and Ollama installers even with `WIZARD_BYOM` or `WIZARD_USE_OLLAMA`. Pick a cloud provider on first run, or put a Termux-built `llama-server` on `PATH` or in `~/.wizard/bin`. `wizard update` on Termux builds the new tag from source.

### Build from source

```bash
git clone https://github.com/teddytennant/wizard
cd wizard
cargo build --release
cargo build --release --manifest-path looks/Cargo.toml -p wizard-tui
mkdir -p ~/.local/bin
install -m755 target/release/wizard looks/target/release/wizard-tui ~/.local/bin/
```

Use stable Rust (1.88 or newer) and put `~/.local/bin` on your `PATH`. The native `wizard-tui` is built separately from the agent. Without it, `wizard` uses its built-in terminal UI. `WIZARD_BUILD_FROM_SOURCE=1` tells the installer to build from the latest release tag.

### Windows

On Windows 10 or 11 x64, download `wizard-x86_64-pc-windows-msvc.tar.gz`, `checksums.txt` and `checksums.txt.minisig` from the [same release](https://github.com/teddytennant/wizard/releases/latest). Save [wizard-release.pub](https://raw.githubusercontent.com/teddytennant/wizard/main/wizard-release.pub) in the same folder.

With [minisign](https://jedisct1.github.io/minisign/) on your `PATH`, open PowerShell in that folder. This checks the signature and the download before unpacking both programs:

```powershell
& {
    $ErrorActionPreference = 'Stop'
    $asset = 'wizard-x86_64-pc-windows-msvc.tar.gz'
    minisign -Vm checksums.txt -p wizard-release.pub
    if ($LASTEXITCODE) { throw 'Invalid release signature' }
    $hash = (Get-FileHash $asset -Algorithm SHA256).Hash
    if ((Get-Content checksums.txt) -notcontains "$hash  $asset") { throw 'Checksum mismatch' }
    $dir = Join-Path $env:LOCALAPPDATA 'Programs\Wizard'
    New-Item -ItemType Directory -Force $dir | Out-Null
    tar.exe -xzf $asset -C $dir
    if ($LASTEXITCODE) { throw 'Extraction failed' }
    & "$dir\wizard.exe" --version
}
```

Add `%LOCALAPPDATA%\Programs\Wizard` to your user `Path`, open a new terminal and run `wizard`. Keep `wizard.exe` and `wizard-tui.exe` together. Use `wizard update` for later releases. Neither install nor update needs Rust or Visual Studio.

Start it from any shell. The agent's own commands run in PowerShell: `pwsh` when PowerShell 7 is installed, else the Windows PowerShell 5.1 that comes with Windows. The model is told which. To use another shell, name it in `~/.wizard/config.toml`:

```toml
[shell]
program = "nu"
```

What differs from Linux and macOS:

- `wizard gateway install` and `wizard scheduler install` need systemd or launchd ([Services](services.md)).
- `wizard lab`, `wizard core` and `--harness` do not run.
- `/ui` has `wizard` only. The looks modeled on other agents are not ported.
- Ctrl+Z does not suspend Wizard, because Windows cannot suspend a program.

### Platforms

| Platform | Notes |
|----------|-------|
| Linux x86_64, aarch64 | Prebuilt glibc and static musl binaries; NixOS gets musl |
| macOS Apple silicon, Intel | Prebuilt binaries; the local stack uses a Metal `llama-server` |
| Termux (Android) | Source build into `$PREFIX/bin`; no local model runtime from the installer |
| Windows 10, 11 x86_64 | [Prebuilt binaries](#windows); the default look only |

### Install flavors

The flavors are mutually exclusive; combining `WIZARD_LOCAL`, `WIZARD_MINIMAL` and `WIZARD_BYOM` is an error.

| Install | What you get |
|---------|--------------|
| (default) | Binary, looks and loadout. The first run starts [onboarding](#first-run) |
| `WIZARD_LOCAL=1` | Default plus llama.cpp, a GGUF sized to your hardware, and `config.toml` ([details](byom.md#model-tiers)) |
| `WIZARD_USE_OLLAMA=1` | Like `WIZARD_LOCAL=1`, but installs Ollama and pulls the tier's tag. Implies `WIZARD_LOCAL` |
| `WIZARD_BYOM=1` | Default plus Ollama; you pick the model in onboarding ([details](byom.md#the-installers-byom-flavor)) |
| `WIZARD_MINIMAL=1` | `wizard` and `wizard-tui`, no loadout |

Set the variable on the `bash` side of the pipe: `curl -fsSL …/install.sh | WIZARD_LOCAL=1 bash`.

### Installer environment variables

| Variable | Default | Description |
|----------|---------|-------------|
| `WIZARD_INSTALL_DIR` | `/usr/local/bin` (`~/.local/bin` on NixOS, `$PREFIX/bin` on Termux) | Where the binary goes |
| `WIZARD_VERSION` | latest release | Release tag to install, such as `v2026.11.30`. Also the ref a source build clones |
| `WIZARD_LOCAL` | `0` | `1` preinstalls llama.cpp and a model |
| `WIZARD_USE_OLLAMA` | `0` | `1` preinstalls Ollama and a model |
| `WIZARD_BYOM` | `0` | `1` installs Ollama and leaves the model to onboarding |
| `WIZARD_MINIMAL` | `0` | `1` installs only `wizard` and `wizard-tui`. `WIZARD_BESPOKE=1` is a deprecated alias |
| `WIZARD_MODEL` | detected | Local flavors: force a tier (`qwen3.6:35b`, `qwen3.6:27b`, `qwen3.5:9b`, `qwen3.5:4b`). With `WIZARD_BYOM=1`: pull this tag and write the config |
| `WIZARD_SKIP_MODEL_PULL` | `0` | `1` skips the model download |
| `WIZARD_SKIP_LLAMACPP_INSTALL` | `0` | `1` when `llama-server` is managed elsewhere |
| `WIZARD_LLAMACPP_NO_CUDA` | `0` | `1` never compiles a CUDA `llama-server`; uses the prebuilt Vulkan or CPU build |
| `WIZARD_SKIP_OLLAMA_INSTALL` | `0` | `1` when Ollama is managed elsewhere |
| `WIZARD_WITH_TOOLCHAIN` | `0` | `1` installs a Rust toolchain for [deep evolve](evolve.md) |
| `WIZARD_REPO` | `teddytennant/wizard` | `owner/repo` to install from, for a fork |
| `WIZARD_MIRROR` | none | Download mirror to try before GitHub. `off`, `none`, `0` or empty disable it |
| `WIZARD_REF` | latest release tag | Git ref for a source build; overrides `WIZARD_VERSION` there. Falls back to `main` only when the repo has no release |
| `WIZARD_BUILD_FROM_SOURCE` | `0` (`1` on Termux) | `1` builds from source instead of downloading |

The old `install-byom.sh` URL runs `install.sh` with `WIZARD_BYOM=1` and passes every other variable through. It also reads `WIZARD_INSTALLER_REF` (default `main`), the ref it fetches `install.sh` from.

### The download mirror

`install.sh` and `wizard update` both read `WIZARD_MIRROR`:

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh \
  | WIZARD_MIRROR=https://dl.example.com bash

WIZARD_MIRROR=https://dl.example.com wizard update
```

Assets are read from `<mirror>/<tag>/<asset>`, for example `https://dl.example.com/v2026.11.30/wizard-x86_64-unknown-linux-gnu.tar.gz`. The tag always comes from GitHub, so a stale mirror can't hold you on an old release. Any mirror failure (DNS, a 404, a release it hasn't picked up) falls back to GitHub and says so. A mirror's files get the same signature and digest checks as GitHub's, and a file that fails them is refused outright rather than replaced from GitHub. There is no default mirror.

## Optional clients

Run `wizard gui` or `wizard ui pi` to fetch a missing client when a signed build is available for your platform. For source builds see [wizard-clients](https://github.com/teddytennant/wizard-clients):

- **Desktop:** `wizard gui` opens the installed app. `wizard gui --path` prints its location.
- **Android:** connect over SSH to run `wizard acp` on another machine. To run Wizard directly on Android, use [Termux](#termux-android).
- **Terminal:** pick one of the [five optional looks](https://github.com/teddytennant/wizard-clients/blob/main/docs/ui-skins.md) and switch with `/ui <name>`. `/ui wizard` returns to the native TUI.

## First run

```bash
wizard
```

With no config, Wizard asks "How do you want to run Wizard?":

- **Sign in with xAI**: browser sign-in, no API key. An xAI provider with no pinned model follows the newest flagship Grok; picking one with `/model` pins it.
- **Sign in with ChatGPT**: browser sign-in on your ChatGPT plan. The model is `gpt-6-astra`, or `gpt-5.6-sol` on accounts it hasn't reached.
- **Use your Claude subscription**: a Claude Pro or Max plan through Claude Code ([details](#using-a-claude-subscription)).
- **Paste an API key**: pick the provider (Anthropic, OpenAI, xAI, OpenRouter, TrustedRouter, MartLLM, Cloudflare Workers AI, Gemini, DeepSeek, Groq, Mistral and more) and paste the key. If the provider's variable (`ANTHROPIC_API_KEY` and so on) is already exported, that provider is preselected and Enter keeps the variable. Wizard checks the key with one request; a rejected key comes back with the reason and nothing is saved, and a provider that doesn't answer within 3 seconds is saved unchecked. The last row, **Another OpenAI-compatible endpoint**, asks for a base URL (default `http://127.0.0.1:8080/v1`), a model id and an optional key, for vLLM, LM Studio, `llama-server` and similar servers.
- **Run a model locally**: shows the model and download size for this machine and asks before downloading. Wizard then installs and runs `llama-server` itself, or uses an Ollama install it finds ([details](byom.md)).

Wizard writes `~/.wizard/config.toml` and opens the TUI. Esc goes back one screen; Ctrl-C quits without saving. While the transcript is empty, the card offers up to three starter prompts drawn from the directory: ↓ then Enter runs one.

Inside Wizard, `/provider`, `/model`, `/effort` and `/ui` change their setting and save it. `wizard setup` (or `wizard --onboard`) asks about everything from the shell: providers, including the BYOM llama.cpp and Ollama ones, model, interface, web search, the Telegram gateway and importing from Claude Code.

`wizard -p "<task>"`, piped input, `wizard acp` and `wizard mcp-serve` never open onboarding. Without a config they exit with ``no config yet: run `wizard` once to pick a provider``, unless the run names `--provider` or is a `-p` job, which runs on the defaults and the `WIZARD_*` environment. See [Headless runs](headless.md).

To time the first run on your machine, `contrib/first-run-pty.py --bin target/release/wizard --out /tmp/screens` drives it under a pty with a fresh HOME. `--scenario oauth` times the xAI sign-in and `--scenario compat` a local endpoint; with `WIZARD_PTY_KEY` set it pastes that key, and without it the run is offline.

Type a task and press Enter:

```
> Add error handling to the fetch_user function in src/api.rs
```

Shift+Enter inserts a newline (Alt+Enter, Ctrl+J or `\` then Enter on terminals without the keyboard-enhancement protocol). `!cmd` runs a shell command and puts its output in the conversation. Enter while a turn is running queues the message for when it finishes ([Queued user messages](usage.md#queued-user-messages)).

## Providers

`/provider` opens the provider list: every provider with its state (ready, needs key, signed out, not installed, not running), on the one in use. Enter switches. Del asks once and a second Del removes the provider and its stored key. The last row opens what can be added, with what is already on the machine first: an exported key such as `OPENAI_API_KEY`, a running Ollama, an installed `claude` or `cursor-agent`. Those add with Enter and nothing to type.

Any other row asks only for what it needs: a key, typed hidden, for the providers that take one (xAI, Anthropic, OpenAI, OpenRouter, TrustedRouter, MartLLM, Google Gemini, DeepSeek, Groq, Mistral, Moonshot AI, Z.AI, MiniMax, Together AI, Fireworks AI, Cerebras), an account id and a token for Cloudflare Workers AI, a base URL and an optional key for any OpenAI-compatible server. The model starts as the provider's default, or the first one a server lists, and `/model` changes it. Wizard sends one request before it saves, so a key the provider refuses is never stored and the field asks again, and a server that doesn't answer is saved with a note saying so. Keys go to `~/.wizard/credentials.toml` (mode 0600). The list comes back on the provider that was added.

This is the same in Wizard's own screen and in every look. A bare `/provider` opens the list; a typed `/provider add ...`, `use` or `remove` still runs as the commands below.

`/model` lists the models of every ready provider, the one in use first; picking another provider's model switches to that provider.

### From a script

The same steps as commands, for scripts and for the looks without the list:

```
/provider add openai sk-...            a name and its key
/provider add openai                   uses $OPENAI_API_KEY when it is exported
/provider add claude sk-ant-... claude-haiku-5-5
/provider add ollama                   the Ollama on this machine ($OLLAMA_HOST)
/provider add http://127.0.0.1:8080/v1 any OpenAI-compatible server, key optional
/provider add cloudflare <token> <account id>
/provider use openai
/provider remove openai
/provider list
```

`/provider add` alone lists the names. A server added by URL is never sent an exported `OPENAI_API_KEY`: it gets the key you give it, or none. A look's history keeps `/provider add openai` and drops the key.

The long form names every field, and takes the name of the variable that holds the key instead of the key:

```
/provider add gemini openai https://generativelanguage.googleapis.com/v1beta/openai gemini-3.5-flash GEMINI_API_KEY
```

When a provider has both, the exported variable wins over the stored key.

### Using OpenRouter

`/provider add openrouter openrouter https://openrouter.ai/api/v1 openrouter/auto OPENROUTER_API_KEY` adds it. `openrouter/auto` lets OpenRouter pick a model per prompt; any `vendor/model` id works instead. Wizard sends OpenRouter's `HTTP-Referer` and `X-Title` attribution headers.

### Using TrustedRouter

`/provider add trustedrouter <key>` adds [TrustedRouter](https://trustedrouter.com/console/api-keys); without a key it uses `$TRUSTEDROUTER_API_KEY`. Models are `vendor/model` ids, and `trustedrouter/auto` picks one per prompt. `/model` shows the text models of its [public list](https://api.trustedrouter.com/v1/models), which Wizard asks for without your key. Wizard sends an `X-Title: Wizard` header.

### Using MartLLM

`/provider add martllm <key>` adds [MartLLM](https://martllm.com/signup?ref=agent:wizard&next=/dashboard/keys); without a key it uses `$MARTLLM_API_KEY`. Models are `vendor/model` ids, and the default is `deepseek/deepseek-v4.1-flash`, which calls tools. `/model` shows the chat models of its [public list](https://api.martllm.com/v1/models), newest first, which Wizard asks for without your key; a model no seller serves right now is left out. Wizard checks the key with `GET /v1/balance` and sends an `X-Title: Wizard` header.

### Using Cloudflare Workers AI

Workers AI needs your account id (dashboard → Workers AI, or `wrangler whoami`) and an API token with the Workers AI permission. In `/provider`, pick **Cloudflare Workers AI (API token)** and paste both. Scripted, the account id goes in the URL:

```
export CLOUDFLARE_API_TOKEN=...
/provider add cloudflare cloudflare https://api.cloudflare.com/client/v4/accounts/<ACCOUNT_ID>/ai/v1 @cf/zai-org/glm-5.2 CLOUDFLARE_API_TOKEN
/provider use cloudflare
```

The default model is `@cf/zai-org/glm-5.2`; any `@cf/...` text-generation model from [the catalog](https://developers.cloudflare.com/workers-ai/models/) works, and `/model` lists what your account serves.

### Signing in with an xAI account

```bash
wizard --login xai     # or /login xai in the TUI
```

Wizard opens the browser, catches the callback on localhost, stores the tokens in `~/.wizard/xai_oauth.json` (mode 0600) and refreshes them itself. It then adds the `xai-oauth` provider and switches to it. With a live session, `--login xai` does nothing; `/login xai force` replaces it. xAI limits OAuth API access to some SuperGrok plans, so an HTTP 403 means you need an API key instead (`kind = "xai"` with `XAI_API_KEY`).

### Signing in with a ChatGPT account

`wizard --login chatgpt` (or `/login chatgpt` in the TUI, or the "ChatGPT subscription" row of `/provider add`) signs in to OpenAI's Codex backend (not the public API), stores tokens in `~/.wizard/chatgpt_oauth.json` (mode 0600) and adds a `chatgptoauth` provider and switches to it. Once signed in, `/provider add` lists it as found. A 403 or a failed exchange usually means the plan isn't eligible.

In the TUI the sign-in waits in the background: the URL is printed in case no browser opens, the session stays usable, and Esc or a second `/login` ends the wait. It gives up after five minutes. An editor that drives `wizard acp` cannot run it and is told to use `wizard --login chatgpt` in a shell. The same goes for xAI.

### Using a Claude subscription

**Add provider… → Claude (subscription)** in `/provider` runs Wizard on a Claude Pro or Max plan. It needs [Claude Code](https://code.claude.com/docs/en/setup) 2.1.0 or newer, installed and signed in. If `claude` is missing, Wizard shows Anthropic's install command and asks before running it; if it's signed out, Wizard starts `claude auth login`. `wizard --login claude` repeats that.

Wizard starts your `claude` binary and keeps it running for the conversation. It never reads Claude Code's credentials or calls Anthropic itself. Wizard's prompt, tools and permission rules stay in charge: Claude Code sees Wizard's tools over a local connection and Wizard runs each call. `/model` lists the models your Claude Code offers and takes the aliases `opus`, `fable`, `sonnet` and `haiku` or any Claude model id. The context window is the one `claude` reports for the model (1M where your plan has it, 200k when it doesn't say). The provider is stored as `kind = "claudecode"`.

When Claude's safeguards flag a request, Claude Code can answer it with another model and stay on that one. Wizard shows a notice with both models and the reason, and the footer names the model that took over, for example `claude-opus-4-8 (fallback from Fable 5.2)`. A new conversation starts on the model you chose.

Claude Code bills an exported `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` ahead of your subscription. With one set, Wizard asks you to choose with `api_key_env` on the `claude-code` provider: `""` ignores the key and uses the subscription, and the variable's name uses the key.

A `wizard -p` run has nobody pausing between turns, so Wizard sets `CLAUDE_CODE_MESSAGES_PROMPT_CACHE_TTL=5m` for the `claude` it starts: the conversation is cached at the 5-minute price and the system prompt and tools stay on the hour. To keep that cache from expiring, a tool wait in such a run is cut off at 200 seconds. A cache lifetime you set yourself (`CLAUDE_CODE_PROMPT_CACHE_TTL`, `CLAUDE_CODE_MESSAGES_PROMPT_CACHE_TTL` or `FORCE_PROMPT_CACHING_5M`) is left alone (the cap still applies if yours is 5m). Interactive sessions keep the hour.

`wizard --provider claude` sets this up for one run without touching `config.toml`. It looks for `claude` on `PATH`, then in `~/.local/bin` and `~/.claude/local`. Add `--yes` to run Anthropic's installer without asking, which is the only way it runs without a terminal. `wizard doctor` shows where `claude` was found, its version and whether it's signed in.

### Cursor subscription

**Add provider… → Cursor (subscription)** runs Wizard on your Cursor plan. It needs [`cursor-agent`](https://cursor.com/cli) installed and signed in; Wizard prints Cursor's install command if it's missing and starts `cursor-agent login` if it's signed out. `wizard --login cursor` repeats the sign-in.

Each request runs `cursor-agent -p` in a throwaway workspace, with Wizard's system prompt as that workspace's `AGENTS.md`, Cursor's own tools denied, and Wizard's tools offered over a private MCP server. Wizard never reads Cursor's credentials. `/model` takes any id from `cursor-agent models`; the default is `auto`. Two limits come from `cursor-agent`: the model can still see its disabled tools, and a tool call that runs past about 50 seconds is reported as still running, then its result is replayed on the next turn. The provider is stored as `kind = "cursor"`.

### Signing in over SSH

The xAI sign-in redirects to `127.0.0.1:56121/callback` and ChatGPT's to `localhost:1455/auth/callback`. Over SSH, that loopback address is your laptop, not the server. `wizard --login` detects an SSH session and prints two ways through:

1. Forward the port from the machine with the browser (`ssh -N -L 56121:127.0.0.1:56121 you@your-server`, or 1455 for ChatGPT), then open the printed URL there.
2. Open the URL anyway. When the final redirect fails to load, copy its address (or just the `code=…` value) and paste it at the `or paste the redirect URL here:` prompt.

Only `wizard --login` offers the paste prompt. `/login xai` in the TUI prints the forwarding command, and the tunnel is the only way through from there.

## Configuration

Settings live in `~/.wizard/config.toml`. `WIZARD_HOME` moves the whole `~/.wizard` directory. Onboarding's Local pick writes:

```toml
active_provider = "local"
max_steps = 0

[[providers]]
name = "local"
kind = "llamacpp"
base_url = "http://127.0.0.1:11435"
model = "Qwen3.6-27B-Q4_K_M"
gguf_path = "/home/you/.wizard/models/Qwen3.6-27B-Q4_K_M.gguf"
```

The keys most people change:

| Key | What it does |
|-----|--------------|
| `active_provider` | Name of the `[[providers]]` entry to use. `/provider use <name>` sets it |
| `reasoning_effort` | `low`, `medium`, `high` or `xhigh`, sent to models that take one (Grok 4.x, OpenAI o-series and gpt-5, Anthropic thinking models). Unset uses the provider's default. `/effort` sets it |
| `max_steps` | Model-to-tool round trips allowed per turn. `0` (default) means no limit |
| `[ui] skin` | Terminal client: `wizard` (default), `claude`, `codex`, `grok`, `opencode` or `pi`. `/ui` sets it ([UI skins](ui-skins.md)) |
| `[ui] vim` | `true` starts the composer in vim mode |
| `[ui] splash` | `false` turns off the hat that `wizard-tui` draws in an empty session. It plays once, only on a new session in a window with room, and holds still; the pointer can turn it and a click pokes it. `WIZARD_REDUCED_MOTION` shows the still and nothing else |
| `[ui] spinner_verbs` | Words shown beside the busy spinner, one picked per turn, such as `["Pondering", "Musing"]` |
| `[update]` | `notify` (default `true`), `auto` (default `false`), `repo`, `interval_hours` (default `24`), `claude_code` (default `true`), `claude_code_interval_hours` (default `6`). See [Updating](#updating) |

`[[providers]]` entries take `name`, `kind`, `base_url`, `model`, `api_key_env` and, for `kind = "llamacpp"`, `gguf_path`. To move your config, skills and subagents to another machine, see [Sync](sync.md).

### Vim mode (`[ui]`)

`/vim` toggles modal editing in the composer, and `vim = true` under `[ui]` makes it the default. The composer starts in INSERT; Esc switches to NORMAL, and the status bar shows the mode. Enter submits from INSERT or NORMAL. The keys follow Claude Code's:

- Motions: `h j k l`, `w b e`, `W B E`, `0 ^ $`, `gg G`, `f F t T` with `;` and `,`, `%`, with counts.
- Operators: `d c y` with a motion, doubled (`dd`), or a text object (`iw aw iW aW`, quotes, brackets).
- Edits: `x X r s S D C Y p P J ~ >> << u .`, `i a I A o O` to insert, and VISUAL and VISUAL LINE modes.

The readline keys (`Ctrl-A`, `Ctrl-E`, `Alt-B`, `Alt-F`, `Ctrl-U`, `Ctrl-W`, `Ctrl-K`, `Alt-D`, `Alt-Backspace`, `Ctrl-Y`) work in both modes.

### Runtime environment variables

| Variable | Description |
|----------|-------------|
| `WIZARD_HOME` | Use this directory instead of `~/.wizard` |
| `WIZARD_MODEL` | Override the active provider's model |
| `WIZARD_LLAMACPP_HOST` | Override the `llama-server` URL (default `http://127.0.0.1:11435`) |
| `WIZARD_GGUF_PATH` | Override the GGUF Wizard starts `llama-server` with |
| `WIZARD_OLLAMA_HOST` | Override `ollama_host` for configured Ollama providers |
| `WIZARD_SKIN` | `wizard`, `codex` or `grok`. `[ui] skin` in `config.toml` wins over it |
| `WIZARD_COLOR` | Force a color depth: `mono`, `16`, `256`, `truecolor` or `auto`. A non-empty `NO_COLOR` still wins ([Color depth](usage.md#color-depth)) |
| `WIZARD_LOG` | Log filter in `RUST_LOG` syntax, default `off,wizard=warn` ([Logs](logging.md)) |
| `WIZARD_TRUST_PROJECT` | `1` trusts an undecided project's `.wizard/hooks.toml` for this process ([Hooks](hooks.md#trusting-a-project-without-the-prompt)) |

## Working in a project

Run `wizard` from your repository; the current directory is the project root (`--cwd` overrides it).

Wizard reads project instructions from every directory between the filesystem root and the project root, taking the first of `WIZARD.md`, `AGENTS.md`, `CLAUDE.md` or `.claude/CLAUDE.md` in each. The project root's file comes last, so it has the final word. Your own `~/.wizard/WIZARD.md` and `~/.claude/CLAUDE.md` come first, and a `CLAUDE.local.md` beside the project's file is read too. A line `@relative/path` pulls in another file.

Put the build and test commands, style rules and anything the agent must not touch in that file.

## Updating

```bash
wizard update              # install the latest release
wizard update --check      # report current and latest versions; install nothing
wizard update --to v2026.11.30   # install a specific tag
wizard update --rollback   # restore the previous binary from <name>.bak
```

`wizard update` fetches `checksums.txt` and its minisign signature first, checks the signature against the key compiled into the binary and the tarball against `checksums.txt`, then swaps the binary in with an atomic rename. Any failure leaves the current binary alone, and there is no way to skip the check ([SECURITY.md](SECURITY.md#release-signing)). The new version runs from the next launch. With `WIZARD_MIRROR` set it tries the [mirror](#the-download-mirror) first.

If Homebrew, pacman or Nix installed the binary, `wizard update` prints that manager's command (`brew upgrade wizard`, `sudo pacman -Syu wizard-bin`, `nix profile upgrade wizard`) instead; `--force` updates anyway. When no published asset runs on the machine (Termux, for one), it builds the tag from source with `cargo build --release --locked`.

In a root-owned directory such as `/usr/local/bin`, `wizard update` runs `sudo` twice from a terminal: once to copy the old binary to `<name>.bak`, once to install. Without a terminal it prints the `sudo install` command instead.

At startup Wizard checks for a new release every `interval_hours` (cached in `~/.wizard/update-check.json`) and prints a notice. With `auto = true` under `[update]` it downloads and installs the release in the background instead, for the next launch; that is skipped when the install directory needs `sudo`, and it never builds from source.

With a `claude-code` provider configured, Wizard also keeps Claude Code current: every `claude_code_interval_hours` (tracked in `~/.wizard/claude-update-check.json`) it runs `claude update` in the background, and again while a session stays open, then refreshes the claude-code model list so a new Claude model shows up in `/model`. Set `claude_code = false` under `[update]`, or export `DISABLE_AUTOUPDATER=1`, to leave Claude Code alone.

Re-running the installer also updates, and leaves `~/.wizard/config.toml` alone. Add `WIZARD_VERSION=<tag>` to install or roll back to a specific release.

## Uninstall

```bash
kill "$(cat ~/.wizard/llama-server.pid)" 2>/dev/null   # a llama-server Wizard started
cd /usr/local/bin   # or your WIZARD_INSTALL_DIR; rm needs sudo here
rm -f wizard wizard.bak wizard.prev wizard.undone wizard-tui llama-server
rm -rf ~/.wizard    # config, credentials, sessions, models, llama.cpp
```

`wizard.bak`, `.prev` and `.undone` are the rollback copies left by `wizard update`, deep evolve and `wizard evolve undo`.

If the installer set up Ollama (`WIZARD_USE_OLLAMA=1` or `WIZARD_BYOM=1`), remove it the way Ollama's docs say.

## Troubleshooting

Local model problems (`llama-server` not starting, running out of memory, Ollama not running) are in [Bring your own model](byom.md#troubleshooting).

### Logs

Wizard writes diagnostics to `~/.wizard/logs/<timestamp>-<pid>.jsonl`, never to the terminal. By default only its own warnings and errors are kept; `WIZARD_LOG` widens that:

```bash
WIZARD_LOG=wizard=debug wizard
tail -f ~/.wizard/logs/*.jsonl        # in another terminal
```

Panics are always logged with a backtrace. See [Logs](logging.md).

### Collect a bug report

```bash
wizard doctor --bundle
```

This writes the doctor checks, your config (allowlisted), the newest session transcript and the latest logs to `~/.wizard/bundles/doctor-<timestamp>/` with secrets stripped. The transcript is your own text, so read it before you attach it. See [Doctor & status](doctor.md#bug-report-bundles).

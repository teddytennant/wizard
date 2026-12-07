# Bring your own model (BYOM)

Wizard runs local models through llama.cpp's `llama-server` (the default) or Ollama. You can let Wizard pick a model sized to your hardware, or bring any GGUF or Ollama tag. Hosted models are set up with `/provider` ([Providers](getting-started.md#providers)).

There are three ways in:

- **Run a model locally** on the first-run screen, or `WIZARD_LOCAL=1` at install: Wizard picks a [tier](#model-tiers), downloads it, and runs `llama-server` itself.
- `wizard --onboard` and pick **BYOM: llama.cpp** or **BYOM: Ollama**: choose any GGUF or tag.
- Edit `~/.wizard/config.toml` by hand.

Onboarding only records the choice. The next `wizard` run fetches what's missing: a known-tier GGUF is downloaded, and a missing Ollama tag is pulled through Ollama's API, both with progress shown.

## Model tiers

The first-run Local pick, onboarding's pickers and the `WIZARD_LOCAL=1` / `WIZARD_USE_OLLAMA=1` installs size the model to your memory. The GGUFs are [unsloth](https://huggingface.co/unsloth)'s Q4_K_M requants on Hugging Face, downloaded into `~/.wizard/models/`.

| Memory budget | GGUF | Ollama tag | Approx. size |
|---------------|------|------------|--------------|
| 24 GB and up | `Qwen3.6-35B-A3B-UD-Q4_K_M.gguf` | `qwen3.6:35b` | ~20 GB (MoE, 3B active, but every expert must fit in memory) |
| 18 to 24 GB | `Qwen3.6-27B-Q4_K_M.gguf` | `qwen3.6:27b` | ~16 GB |
| 8 to 18 GB | `Qwen3.5-9B-Q4_K_M.gguf` | `qwen3.5:9b` | ~6 GB |
| under 8 GB | `Qwen3.5-4B-Q4_K_M.gguf` | `qwen3.5:4b` | ~3 GB |

The budget is the largest GPU's VRAM (`nvidia-smi`, then `rocm-smi`, then `/sys/class/drm/card*/device/mem_info_vram_total`), else Apple silicon's unified memory (`sysctl hw.memsize`), else system RAM. On Linux, system RAM is capped by the cgroup memory limit, so a container is sized to its own limit. If nothing can be read, Wizard uses the smallest tier.

Inside Wizard, a VRAM reading is also capped by usable system RAM, because the weights load through system memory: a 24 GB card in an 8 GB host gets the 9B. `install.sh` does not apply that cap. On a big-card, small-RAM machine (or a GPU container with a small memory limit), set `WIZARD_MODEL` when installing, or install with `WIZARD_SKIP_MODEL_PULL=1` and let `wizard --onboard` pick.

The 4B is the floor: a 9B needs about 8 GB once `llama-server`'s KV cache and buffers are counted. Expect it to need more steering than the larger tiers.

## The managed llama.cpp server

With a `kind = "llamacpp"` provider, each launch:

1. Probes `GET <base_url>/health` (default `http://127.0.0.1:11435`).
2. If nothing answers, starts `llama-server` with your `gguf_path` and waits up to 60 s for the model to load.

Wizard starts the server only when `base_url` is on this machine and the provider has a `gguf_path`. Otherwise it prints the command to run yourself (`llama-server -m <model.gguf> --port 11435`). It looks for `llama-server` on `PATH`, in `~/.wizard/bin` and in `~/.wizard/llama.cpp`, and installs llama.cpp if it finds none. A missing `gguf_path` file is downloaded when its name is one of the tiers above.

The server is detached and keeps running after Wizard exits, so the next launch connects at once. Its output goes to `~/.wizard/llama-server.log` and its PID to `~/.wizard/llama-server.pid`. Wizard starts it with `--jinja` (for native tool calls) and `--ctx-size 16384`.

```
/server status   # ready, loading its model, or not running
/server start    # start llama-server for the active provider
/server stop     # stop the server Wizard started (refuses anything else)
```

Before starting it, Wizard checks that the model plus 2 GB of headroom fits in usable RAM. If it doesn't, it refuses and names the largest tier that fits.

## Any GGUF with llama.cpp

Run `wizard --onboard`, pick **BYOM: llama.cpp**, and choose a file. GGUFs already in `~/.wizard/models/` are listed first, then the tiers, then **Type a custom GGUF path…**. Or write the provider yourself:

```toml
[[providers]]
name = "local"
kind = "llamacpp"
base_url = "http://127.0.0.1:11435"
model = "my-coder-Q4_K_M"
gguf_path = "/home/you/.wizard/models/my-coder-Q4_K_M.gguf"
```

`model` is only a label here; `llama-server` serves whatever `gguf_path` loads. For one run, `WIZARD_GGUF_PATH=/path/to/model.gguf` overrides the file and `WIZARD_MODEL=<name>` the label.

From the TUI:

```
/provider add local-llamacpp llamacpp http://127.0.0.1:11435 Qwen3.6-27B-Q4_K_M
/provider use local-llamacpp
```

then add `gguf_path` to that entry in `config.toml`.

To switch models, put the new GGUF in `~/.wizard/models/`, change `model` and `gguf_path`, and run `/server stop` then `/server start` (or restart Wizard).

## Any Ollama tag

Run `wizard --onboard` and pick **BYOM: Ollama**. The picker lists the models your Ollama already has (including ones you created), then the hardware tiers, then **Type a custom tag…** for anything else: a library model from [ollama.com/library](https://ollama.com/library) such as `qwen3-coder:30b`, or a namespaced tag such as `myorg/internal-coder:latest`.

If the tag isn't installed, the next `wizard` run pulls it with a progress bar. This only happens for an Ollama on this machine; see [Remote servers](#remote-servers).

By hand:

```toml
[[providers]]
name = "local"
kind = "ollama"
base_url = "http://127.0.0.1:11434"
model = "my-custom-model"
```

### Custom models via Modelfile

To run your own weights under Ollama, create the model, then pick it in onboarding:

```dockerfile
# Modelfile
FROM /path/to/your-model.Q4_K_M.gguf
PARAMETER temperature 0.6
PARAMETER num_ctx 131072
SYSTEM You are a careful assistant. Use tools precisely.
```

```bash
ollama create my-coder -f Modelfile
wizard --onboard   # BYOM: Ollama, then my-coder
```

`FROM` also takes a Hugging Face URL, such as `https://huggingface.co/SomeOrg/SomeModel/resolve/main/model-Q4_K_M.gguf`.

Check it works:

```bash
ollama run my-coder "write a hello world in Rust"
wizard -p "list files in the current directory"
```

### Migrating from Ollama

The local default is llama.cpp. Explicit `kind = "ollama"` providers work as they always did. A config that only sets the old top-level `model` / `ollama_host` keys now resolves to llama.cpp at `http://127.0.0.1:11435`; to stay on Ollama, add a provider:

```
/provider add local ollama http://127.0.0.1:11434 <model>
```

If a local provider can't start, Wizard falls back to any other configured provider, then to one built from `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `XAI_API_KEY` or `OPENROUTER_API_KEY`, then to onboarding.

## Installing with Ollama

`WIZARD_USE_OLLAMA=1` installs Ollama, starts it, pulls the tier for your hardware and writes the config:

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | WIZARD_USE_OLLAMA=1 bash
```

### The installer's BYOM flavor

```bash
curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | WIZARD_BYOM=1 bash
```

This installs and starts Ollama, installs the binary and loadout, and leaves the model to onboarding. For a headless install, add `WIZARD_MODEL=<tag>`: the installer pulls the tag and writes the config. A new config gets a full Ollama `[[providers]]` entry. An existing config keeps everything else and has its one `model =` line updated (or one appended if it has none); a config with several `model =` lines is left alone.

`install-byom.sh` still works: it runs `install.sh` with `WIZARD_BYOM=1`.

## Model requirements

| Capability | Required | Notes |
|------------|----------|-------|
| Streaming chat | Yes | `llama-server`'s `/v1/chat/completions` or Ollama's `/api/chat` |
| Tool calling | Recommended | Native is better; without it Wizard falls back to a JSON tool protocol in the prompt |
| Context of 32K or more | Recommended | 128K for large codebases. A `llama-server` Wizard starts gets `--ctx-size 16384`; your own server or Ollama is not capped |
| Coding focus | Recommended | Coding models do best |

Wizard probes for native tool support at startup (for Ollama, `capabilities` from `/api/show`). A failed probe, such as a server that isn't up yet, also falls back to the JSON protocol for that session. The JSON path is less reliable on weaker models.

## Remote servers

Point a provider at another machine and Wizard connects instead of starting or pulling anything. It never downloads a model onto a remote server, so load or pull it there yourself.

```toml
[[providers]]
name = "gpu-box"
kind = "llamacpp"
base_url = "http://gpu-server.local:8080"
model = "Qwen3.6-27B-Q4_K_M"

[[providers]]
name = "gpu-box-ollama"
kind = "ollama"
base_url = "http://gpu-server.local:11434"
model = "qwen3.6:27b"
```

## Troubleshooting

### llama-server won't start

```bash
tail -50 ~/.wizard/llama-server.log
```

Usually the GGUF at `gguf_path` is truncated (for a tier file, delete it and run `wizard` to download it again), the model doesn't fit (below), or port 11435 is taken by something other than a `llama-server` Wizard started.

### llama-server not found

Wizard looks on `PATH`, in `~/.wizard/bin` and in `~/.wizard/llama.cpp`, and installs llama.cpp when it finds nothing. To install it yourself:

```bash
brew install llama.cpp                  # Homebrew
nix profile install nixpkgs#llama-cpp   # Nix
```

### "loading its model"

Large GGUFs take tens of seconds to load. `/server status` says `ready` when it's done.

### Out of memory

The preflight check refuses a model that won't fit and names the largest tier that does:

```
the model /home/you/.wizard/models/Qwen3.6-27B-Q4_K_M.gguf is ~16 GB but this machine has
only 7 GB of usable RAM, so llama-server would be killed loading it; run `wizard --onboard`
and pick Qwen3.5 4B (~3 GB, the largest tier that fits), or point `gguf_path` in
~/.wizard/config.toml at a model that does
```

If `llama-server` is killed for memory anyway, the error quotes its log and names a tier smaller than the one that failed. When no smaller tier exists, it says to free memory or use a cloud provider. When no tier fits at all, it says local inference won't work on this machine.

`wizard --onboard` re-detects memory and offers the tier that fits. The 4B is the smallest tier (about 5 GB of RAM in use); below that, pick a cloud provider.

### Ollama not running

```bash
ollama serve
sudo systemctl start ollama   # systemd
```

## Disclaimer

Wizard does not ship or maintain model weights, including the tiers it downloads, which are third-party requants on Hugging Face. You are responsible for following each model's license and terms. The default `install.sh` downloads no weights.

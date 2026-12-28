# Contributing

Thanks for wanting to improve Wizard. Short guide so PRs land cleanly.

## Setup

Rust stable (edition 2024). Clone and build:

```bash
git clone https://github.com/teddytennant/wizard
cd wizard
cargo build --release
cargo build --release --manifest-path looks/Cargo.toml -p wizard-tui
cp looks/target/release/wizard-tui target/release/
./target/release/wizard
```

The native `wizard-tui` lives in a separate Cargo workspace under `looks/`. Without it, `wizard` uses its built-in terminal UI. On Windows use the MSVC toolchain and Visual Studio C++ build tools. Copy `looks\target\release\wizard-tui.exe` next to `target\release\wizard.exe`.

Or `nix develop` for a shell with the Rust toolchain and `llama-cpp`.

## Before you open a PR

Match what CI runs (see `.github/workflows/ci.yml`):

```bash
contrib/check-file-size.sh
cargo machete
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
```

For native TUI changes, also run `cargo test --locked --manifest-path looks/Cargo.toml`.

Optional supply-chain check:

```bash
cargo deny --locked check
```

Keep `Cargo.lock` in sync (`--locked` fails on drift). Prefer small, focused diffs that match existing style. No `todo!()` / bare `unwrap()` on fallible paths.

## What to send

- Bug fixes and tests
- Docs that match the code
- Focused changes to the harness, native terminal UI, benchmarks or research

Send changes to the desktop app, Android app and five optional looks to [wizard-clients](https://github.com/teddytennant/wizard-clients).

Open an issue first for large or architectural changes. Security-sensitive reports: see [SECURITY.md](SECURITY.md).

## Behavior and docs

- [WIZARD.md](../WIZARD.md) is the agent charter forks inherit; change it only when the behavior change is intentional.
- User-facing docs live under `docs/`. Update them when you change commands, flags, or flows.
- Read [SECURITY.md](SECURITY.md) before changing tools, hooks, MCP, install, or trust boundaries.

## License

By contributing to Wizard core, you agree to license your work under the [MIT license](../LICENSE-MIT).

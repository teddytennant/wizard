//! Wizard — a single-binary agent.
//!
//! A Ratatui front end on top of a multi-provider agent loop (local
//! llama.cpp/Ollama or remote APIs) with an extensible tool set
//! (native + LuaJIT-scripted + MCP) and tiered self-extension.
//! See `docs/architecture.md` for the full design.

pub mod advisor;
pub mod agent;
pub mod app;
pub mod artifact;
pub mod checkpoint;
pub mod claude_dir;
pub mod claude_resume;
pub mod claude_session;
pub mod claude_stream;
pub mod cli;
pub mod cli_claude;
pub mod cli_compat;
pub mod cloudroute;
pub mod commands;
pub mod config;
pub mod credentials;
pub mod decisions;
pub mod desktop_app;
pub mod dispatch;
pub mod doctor;
pub mod entrypoint;
pub mod event;
pub mod evolve;
pub mod fuse;
pub mod gates;
pub mod git_util;
pub mod hardware;
pub mod harness;
pub mod headless;
pub mod hooks;
pub mod image_view;
pub mod images;
pub mod import_claude;
pub mod instructions;
pub mod kernel;
pub mod llm;
pub mod logging;
pub mod mcp;
pub mod memory;
pub mod minihttp;
pub mod mux;
pub mod onboarding;
pub mod output;
pub mod permissions;
pub mod pi_plugins;
pub mod platform;
pub mod starter;
pub mod statusline_run;
pub mod turing;
// Compiled-in plugins and the process kernel they load into. The one module
// core is allowed to name, because it is the table rather than a plugin.
pub mod keybindings;
pub mod plugins;
pub mod progress;
pub mod registry_client;
pub mod schedule;
pub mod server;
pub mod session_flags;
pub mod session_registry;
pub mod skills;
pub mod skin;
pub mod subscription_usage;
pub mod sync;
pub mod teleport;
pub(crate) mod text;
pub mod theme;
pub mod token_profile;
pub mod tools;
pub mod transcript;
pub mod trigger;
pub mod trust;
pub mod ui;
pub mod update;
pub mod usage;
pub mod usersettings;
pub mod vim;
pub mod voice;
pub mod workflow;

use std::io::IsTerminal;

use anyhow::Result;

use crate::config::{Config, Mode};

/// Top-level entry point: load config, apply CLI overrides, and dispatch to
/// the selected run mode (genie TUI, sovereign headless loop, or `--evolve`).
///
/// Returns the process exit code: headless runs map their outcome through
/// [`output::exit_code`] (0 completed, 2 max-steps, 3 circuit breaker, 4 time
/// limit); every other mode exits 0 on success. Hard errors surface as `Err`
/// and exit 1 from `main`.
pub async fn run(mut cli: cli::Cli) -> Result<i32> {
    // Claude Code's flags settle first: the words after the flags become the
    // prompt, `--print` reads stdin, `--worktree` picks the project root.
    cli_claude::prepare(&mut cli)?;
    prune_old_sessions(cli.claude.resume_id.as_deref());

    // Bring the plugin kernel up before anything can dispatch. It is here,
    // above the chain rather than inside a surface, because the seventeen arms
    // below are every way into Wizard there is — the TUI, `wizard -p`, the
    // gateway, ACP, `mcp serve`, fleet, doctor, the scheduler — and they must
    // all get the same plugin set. Wiring each one separately would be
    // seventeen places to forget, and the forgotten ones are the headless
    // surfaces nobody watches.
    //
    // `--cwd` is passed rather than applied: each arm does its own chdir
    // further down, and the kernel needs the project root now, to confine a
    // sandboxed plugin's file helpers to the directory the user actually
    // meant. Nothing here can fail — a plugin that will not load is a warning
    // in the log; see `plugins::boot`.
    let boot = logging::timing::scope(logging::timing::Kind::Startup, "plugins");
    plugins::boot(cli.cwd.as_deref()).await;
    drop(boot);

    // Top-level flags are not global: the self-contained subcommands below
    // read none of them (only --cwd). Reject the combination loudly instead
    // of silently dropping the flags (`wizard --plan fleet run` must not run
    // an un-planned fleet). `wizard agents` is exempt: it goes through the
    // normal config path, where the flags do apply.
    //
    // Every subcommand reaches this check, `resume` included. That is the
    // reason it has to run before the dispatch chain rather than inside it:
    // `resume` clears its own subcommand on the way past (it rewrites the
    // invocation into the `--resume` one it is equivalent to), so a check
    // placed after the chain would see no subcommand and let
    // `wizard --plan resume` through with the flag silently dropped.
    rewrite_setup_subcommand(&mut cli);
    if let Some(command) = &cli.command
        && !matches!(command, cli::Command::Agents { .. })
    {
        let ignored = cli.ignored_top_level_flags();
        if !ignored.is_empty() {
            anyhow::bail!(
                "{} cannot be combined with a `wizard` subcommand; these top-level flags \
                 would be ignored, so drop them (only --cwd applies)",
                ignored.join(", ")
            );
        }
    }

    // Claude Code's subcommands (`mcp`, `plugin`, `auth`, `install`, `purge`,
    // ...). The ones that are a spelling of something below rewrite `cli` and
    // fall through; the rest finish here, before any config load.
    if let Some(code) = cli_compat::dispatch(&mut cli).await? {
        return Ok(code);
    }

    // Harness bundle tooling is self-contained: no config, no LLM.
    // (`--harness-dir` itself is published as `$WIZARD_HARNESS_DIR` in
    // `main`, pre-runtime.)
    if let Some(cli::Command::Harness { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return harness::run(cmd.clone()).map(|()| 0);
    }

    // `wizard builtins`: the report on this binary's own plugin set. Self-
    // contained — no config, no onboarding, no LLM — and dispatched here rather
    // than further down for a reason specific to it: the whole point of the
    // surface is that it works on a build where nothing else does. A
    // `--no-default-features` binary has no provider to load a config against,
    // so a `wizard builtins list` placed after the config load would fail on the
    // one build somebody most needs to inspect.
    //
    // `plugins::boot` has already run at the top of this function, so the
    // kernel holds the Rust plugins, the bundled scripted ones and anything in
    // ~/.wizard/plugins. That is what makes this a report on the *process*
    // rather than on the feature flags.
    if let Some(cli::Command::Plugin { cmd }) = &cli.command {
        let cmd = cmd
            .clone()
            // A bare `wizard builtins` is the listing. Every other verb has to be
            // typed, and the one people will type most is the one they should
            // not have to.
            .unwrap_or(cli::PluginCmd::List { json: false });
        return plugins::inventory::run(cmd).await;
    }

    // `desktop-setup` is system provisioning for the `computer` tool: it
    // installs OS packages and reports permissions, so it wants no config, no
    // onboarding and no LLM.
    if let Some(cli::Command::DesktopSetup) = &cli.command {
        return tools::computer::setup::run().map(|()| 0);
    }

    // `wizard computer`: detection, the VM and the setup flow. Like
    // `desktop-setup` it starts no agent itself; the one step that needs a
    // model (writing a driver) runs a child `wizard -p`.
    if let Some(cli::Command::Computer { cmd }) = &cli.command {
        let cmd = cmd.clone().unwrap_or(cli::ComputerCmd::Status);
        return tools::computer::command::run(cmd);
    }

    // MCP server: expose Wizard's tools over stdio to another MCP client.
    // Self-contained — no config, no onboarding, no LLM — so it dispatches
    // before the config load like the other tooling subcommands.
    //
    // A plugin, and looked up the way the window, the ACP server, the fleet
    // and the gateway are: `plugins::boot` above has already loaded whatever
    // this build compiled in, and there is no `#[cfg]` in this arm. The `None`
    // arm is `entrypoint::absent` rather than a longer message, for the reason
    // `acp`'s is: `mcp` is on by default and in every published binary, so the
    // only way to be reading it is to have built the tree without the flag.
    if let Some(cli::Command::McpServe(cmd)) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        let Some(server) = entrypoint::installed(entrypoint::MCP_SERVE) else {
            return Err(entrypoint::absent(
                entrypoint::MCP_SERVE,
                "mcp",
                "It serves this Wizard's own tools over stdio to another MCP client — Claude \
                 Code, Cursor, another Wizard.",
            ));
        };
        return server.run(*cmd).await;
    }

    // Usage rollup: reads ~/.wizard/usage.jsonl only. `--subscriptions` asks
    // the signed-in accounts instead: it reads their token files, and the
    // config file only for the list of provider kinds, which says whether
    // Claude and Cursor were added. It never loads a session's config, which
    // is what lets the desktop app run it beside a live one.
    if let Some(cli::Command::Usage {
        since,
        subscriptions,
        json,
    }) = &cli.command
    {
        if *subscriptions {
            return subscription_usage::run_cli(*json).await;
        }
        return usage::run_cli(since.as_deref());
    }

    // A fresh xAI bearer for Wizard GUI's voice mode. Reads and refreshes
    // ~/.wizard/xai_oauth.json under its lock; never loads config.
    if let Some(cli::Command::XaiToken) = &cli.command {
        return llm::xai_oauth::print_access_token().await;
    }

    // The desktop app is Wizard GUI, built from gui/ and carried inside
    // release binaries; this unpacks it if needed and starts it.
    if let Some(cli::Command::Gui { path, native: _ }) = &cli.command {
        if *path {
            return desktop_app::print_path().map(|()| 0);
        }
        return desktop_app::open(cli.cwd.as_deref()).map(|()| 0);
    }

    // ACP server: an editor drives Wizard over stdin/stdout, so it must not
    // onboard or open a TUI. Loads config directly (defaults on a fresh
    // install) like the window, then serves until the client closes the pipe.
    //
    // A plugin too, and looked up the same way — the difference from the
    // window above is only in the `None` arm, because `acp` is on by default
    // and needs no install advice beyond the flag.
    if let Some(cli::Command::Acp) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        let Some(server) = entrypoint::installed(entrypoint::ACP) else {
            return Err(entrypoint::absent(
                entrypoint::ACP,
                "acp",
                "It is the Agent Client Protocol server: an editor (Zed, Neovim, Emacs) \
                 drives Wizard over stdio and gets the same agent the TUI does.",
            ));
        };
        let mut config = config::Config::load()?;
        if let Some(name) = std::env::var(skin::ENV_PROVIDER)
            .ok()
            .filter(|name| !name.is_empty())
        {
            config = apply_provider_name(config, name, false).await?;
        }
        // Same resolution as the TUI path below: an editor session should not
        // keep running a stamped Grok the account has moved past.
        llm::xai_oauth::refresh_unpinned_flagship(&mut config).await;
        logging::timing::decide(config.timing);
        return server.run(config).await;
    }

    // Evolution history: reads ~/.wizard/evolution.jsonl and touches the
    // recorded artifacts directly (list / undo) — no config, no LLM.
    if let Some(cli::Command::Evolve { cmd }) = &cli.command {
        return evolve::run_history_cli(cmd.clone());
    }

    // Self-update: `wizard update` downloads a release binary from GitHub,
    // verifies its checksum, and swaps it in. Self-contained — no config, no
    // onboarding, no LLM — so it dispatches before the config load too.
    if let Some(cli::Command::Update {
        check,
        to,
        force,
        rollback,
    }) = &cli.command
    {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return update::run(*check, to.clone(), *force, *rollback).await;
    }

    // Config/skills sync: `wizard sync` packs and pulls signed bundles of
    // portable ~/.wizard state. Self-contained — no config load (pull reads
    // `[sync].source` from config.toml directly), no onboarding, no LLM — so
    // it dispatches before the config load like `update`.
    if let Some(cli::Command::Sync { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return sync::run(cmd.clone()).await;
    }

    // Doctor diagnoses the environment, starting with "does the config
    // parse?", so it too dispatches before the config load and can never
    // trigger onboarding. Exits 0 when no check failed, 1 otherwise; with
    // `--bundle` it also writes the redacted bug-report bundle.
    if let Some(cli::Command::Doctor {
        timing: Some(run),
        json,
        ..
    }) = &cli.command
    {
        return doctor::run_timing(run.as_deref(), *json);
    }
    if let Some(bundle) = doctor_request(&cli) {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return doctor::run(bundle).await;
    }

    // Schedule CRUD and the scheduler daemon are config-independent too:
    // they only touch ~/.wizard/schedule.toml, and the jobs they spawn are
    // wizard child processes that load config themselves. `schedule run`
    // propagates the child's exit code.
    if let Some(cli::Command::Schedule { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return schedule::run(cmd.clone()).await;
    }
    // Local artifacts read and serve ~/.wizard/artifacts and need no model.
    if let Some(cli::Command::Artifact { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return artifact::serve::run(cmd.clone()).await;
    }
    // Teleport copies a session file between machines; no model.
    if let Some(cli::Command::Teleport { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return teleport::run(cmd.clone()).await;
    }
    // Triggers are schedule entries and a token-guarded listener; no model.
    if let Some(cli::Command::Trigger { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return trigger::serve::run(cmd.clone()).await;
    }
    // `wizard scheduler` bare is still the foreground daemon; with a
    // subcommand it manages that daemon as a background service. Both are
    // config-independent, so both dispatch here.
    if let Some(cli::Command::Scheduler { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        return match cmd {
            Some(cmd) => schedule::run_service(*cmd),
            None => schedule::run_daemon().await,
        };
    }

    // Gateway service management writes a unit under ~/.config/systemd/user
    // (or ~/Library/LaunchAgents) and talks to the supervisor. The chdir here
    // is load-bearing: `install` captures the current directory as the
    // gateway's project root, and a gateway turn runs in a project. It happens
    // on this side of the lookup because the plugin is handed a parsed verb
    // and nothing else — the working directory it should capture is the one
    // the user typed the command in, not the one the plugin can reconstruct.
    //
    // The second of the gateway's two names; see `entrypoint::GATEWAY_SERVICE`
    // for why one name could not carry both. This is `wizard fleet`'s shape —
    // core parses the tree because `--help` has to keep listing the verbs on a
    // build with no gateway in it, and the parsed `GatewayCmd` is what crosses.
    if let Some(cli::Command::Gateway { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        let Some(admin) = entrypoint::installed(entrypoint::GATEWAY_SERVICE) else {
            return Err(entrypoint::absent(
                "gateway",
                "gateway",
                "It sets a chat bot up and installs the long-running `wizard --gateway` \
                 process as a systemd user unit or a launchd agent.",
            ));
        };
        return admin.run(*cmd).await;
    }

    // Fleet dispatches before the normal flow too, but it loads no config
    // here: `fleet run` loads its own (its planning and synthesis turns drive
    // a real in-process agent), and `fleet status` / `fleet stop` only touch
    // the project's `.wizard/fleet/` directory. So this is the one entrypoint
    // whose argument is the parsed subcommand rather than a `Config` — the
    // lookup below is `Entrypoint<FleetCmd>` and reads identically only
    // because inference takes the type from the `.run(cmd)` two lines down.
    // See `entrypoint::Entrypoint` for why the argument is a type parameter.
    //
    // It also keeps its own exit code: `fleet stop` with nothing running says
    // so in one line and exits 1, which is neither an error nor a success.
    if let Some(cli::Command::Fleet { cmd }) = &cli.command {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        let Some(fleet) = entrypoint::installed(entrypoint::FLEET) else {
            return Err(entrypoint::absent(
                entrypoint::FLEET,
                "fleet",
                "It decomposes a mission into independent tasks and runs them as parallel \
                 headless workers, each on its own branch in its own git worktree, then \
                 merges the branches back.",
            ));
        };
        return fleet.run(cmd.clone()).await;
    }

    // The registry client, Pi plugins and the mesh peer store are self-contained in the
    // way `sync` is: no config, no onboarding, no LLM. Neither one reads the
    // working directory (both work entirely under ~/.wizard), which is why
    // they are the only arms in this chain without a chdir.
    if let Some(cli::Command::Skills { cmd }) = &cli.command {
        return registry_client::run_cli(cmd.clone()).await;
    }
    if let Some(cli::Command::Plugins { cmd }) = &cli.command {
        return pi_plugins::run_cli(cmd.clone()).await;
    }
    // `wizard peers` is the second CLI subcommand whose body ships in a
    // plugin, and the first that carries arguments. Core parsed `peers` and
    // nothing after it; the vector goes to whoever registered the tree. Same
    // shape as `wizard gui` above: a string, a lookup, and a sentence when
    // nothing answers.
    if let Some(cli::Command::Peers { args }) = &cli.command {
        if let Some(peers) = entrypoint::installed_subcommand(entrypoint::PEERS) {
            return peers.run(args.clone()).await;
        }
        anyhow::bail!(
            "this build has no mesh — it was built without the `mesh` feature.\n\
             \n\
             The mesh is what `wizard peers` administers: peer identity, the QUIC\n\
             transport under it, and the trust decisions that let another machine watch\n\
             a session here. Without it there are no peers to list, nothing to bind, and\n\
             `[mesh]` in config.toml does nothing.\n\
             \n\
             Rebuild with it:\n\
             \n\
                 cargo install --path . --features mesh\n\
             \n\
             It is on by default, so a stock `cargo install --path .` has it. See\n\
             docs/mesh.md."
        );
    }

    // `wizard resume` is the subcommand spelling of `--resume`, so unlike
    // every arm above it does not return: it rewrites this invocation into the
    // equivalent `--resume` one and falls through into the normal flow below.
    // With `--claude` the rewrite converts a Claude Code conversation into a
    // Wizard session first (see [`claude_resume`]), which is why it runs ahead
    // of the config load rather than inside the resume path proper: it decides
    // *which* session the `--resume` below will then find. It also applies
    // `--cwd` itself, before the chdir further down, because Claude Code files
    // its sessions under a slug of the working directory and a listing taken
    // from the wrong directory is a different project's.
    if let Some(request) = claude_resume::Request::from_cli(&cli) {
        // Detached before the rewrite: what comes back is a plain `--resume`
        // invocation, and leaving the subcommand attached would send it
        // straight back into this arm.
        cli.command = None;
        match claude_resume::prepare(cli, request)? {
            Some(rewritten) => cli = rewritten,
            // `--list` printed what it was asked for, or the picker was
            // cancelled. Either way there is nothing left to resume, and
            // neither is an error.
            None => return Ok(0),
        }
    }

    // `--login` is a one-shot credential flow: no config, no onboarding,
    // no TUI. Tokens land in a dedicated file under ~/.wizard/.
    if let Some(provider) = &cli.login {
        // This flow owns the terminal, so a session whose browser cannot reach
        // our loopback listener — an SSH login without a forwarded port — can
        // still carry the redirect back by hand. Piped stdin has no human to
        // prompt, and its EOF would only close the channel again.
        let paste = if std::io::stdin().is_terminal() {
            llm::oauth_callback::PasteChannel::Stdin
        } else {
            llm::oauth_callback::PasteChannel::Disabled
        };
        // `chatgpt` is gated because its whole sign-in lives in the plugin
        // (`crate::plugins::chatgpt::oauth`) and a build without that feature
        // has nothing to sign into. `xai` is not, because its token store is
        // core: `web_search` and `generate_image` authenticate with it whatever
        // chat backend is configured, so signing in stays useful even where
        // `kind = "xai"` resolves to nothing. See `src/plugins/xai.rs`.
        return match provider.as_str() {
            "xai" => llm::xai_oauth::login(|line: &str| println!("{line}"), paste, false)
                .await
                .map(|()| 0),
            #[cfg(feature = "provider-chatgpt")]
            "chatgpt" => {
                crate::plugins::chatgpt::oauth::login(|line: &str| println!("{line}"), paste)
                    .await
                    .map(|()| 0)
            }
            #[cfg(feature = "provider-claude-code")]
            "claude" => tokio::task::spawn_blocking(plugins::claude_code::setup::ensure_ready)
                .await?
                .map(|_| 0),
            #[cfg(feature = "provider-cursor")]
            "cursor" => tokio::task::spawn_blocking(plugins::cursor::setup::ensure_ready)
                .await?
                .map(|_| 0),
            other => {
                anyhow::bail!(
                    "unknown login provider '{other}' (supported: xai, chatgpt, claude, cursor)"
                )
            }
        };
    }

    // First-run onboarding: one screen on a fresh install in an interactive
    // terminal; the full wizard when `--onboard` (or `wizard setup`) asked
    // for it. A cancelled wizard exits gracefully without touching anything.
    let mut first_run: Option<onboarding::FirstRun> = None;
    let mut config = if should_onboard(&cli)? {
        let outcome = if cli.onboard {
            onboarding::run_full().await?
        } else {
            match onboarding::run().await? {
                Some((config, card)) => {
                    first_run = Some(card);
                    Some(config)
                }
                None => None,
            }
        };
        match outcome {
            Some(config) => config,
            None => {
                println!("cancelled; run wizard again any time");
                return Ok(0);
            }
        }
    } else {
        // No config and no wizard: a headless job still runs on the defaults
        // (`WIZARD_LLAMACPP_HOST` and friends are how a cron or fleet child
        // is configured); anything else is told to run `wizard` once.
        if !config::Config::path()?.exists() && !headless_job(&cli) && cli.provider.is_none() {
            anyhow::bail!("no config yet: run `wizard` once to pick a provider");
        }
        config::Config::load()?
    };
    // An unpinned xAI provider follows the newest flagship. Resolve it before
    // the session is built so the first turn already uses it, and persist the
    // resolved id so a later offline start does not fall back to a stale stamp.
    let boot = logging::timing::scope(logging::timing::Kind::Startup, "provider");
    llm::xai_oauth::refresh_unpinned_flagship(&mut config).await;
    config = apply_provider_flag(config, &cli).await?;
    drop(boot);
    config.apply_cli(&cli);
    crate::token_profile::init(config.token_profile.as_deref());
    logging::timing::decide(config.timing);

    if let Some(dir) = &cli.cwd {
        std::env::set_current_dir(dir)?;
    }

    if cli.publish {
        // `--publish` prints what the tool says, because the tool is where the
        // wording lives now: the plugin composes one summary and the TUI, the
        // window, the gateway and this arm all print it. The CLI used to lay
        // the same four facts out as its own labelled block, which was a fifth
        // spelling of one answer.
        let branch = cli
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let args = serde_json::json!({ "branch": branch });
        return match plugins::run_tool("publish", "tool-publish", args).await {
            Ok(summary) => {
                println!("{summary}");
                Ok(0)
            }
            Err(message) => Err(anyhow::anyhow!("{message}")),
        };
    }

    if cli.evolve {
        return evolve::run_cli(config, cli).await.map(|()| 0);
    }

    // `wizard --gateway` is a flag rather than a subcommand for historical
    // reasons, and it reaches the same door everything else does. The absent
    // message names `gateway` (the flag the user typed is `--gateway`, and the
    // feature is spelled without the dashes) and says what the surface would
    // have done, because a build that dropped it is one somebody assembled on
    // purpose and the only useful thing to say is which flag puts it back.
    if cli.gateway {
        let Some(serve) = entrypoint::installed(entrypoint::GATEWAY) else {
            return Err(entrypoint::absent(
                "--gateway",
                "gateway",
                "It runs a long-lived headless process that turns each inbound chat message \
                 into one autonomous agent turn and sends the reply back.",
            ));
        };
        return serve.run(config).await;
    }

    // `wizard agents` always opens the TUI dashboard, regardless of the
    // configured default mode.
    if matches!(cli.command, Some(cli::Command::Agents { .. })) {
        // Passive self-update: print any cached "update available" notice now,
        // before the TUI takes the alternate screen, then refresh the cache in
        // the background (fire-and-forget, so it never delays the TUI).
        // Sovereign is headless and skips both (handled in the match below).
        update::print_startup_notice(&config.update);
        update::maybe_check_on_startup(&config.update).await;
        return run_interactive(config, cli, first_run).await;
    }

    // `--print` is the one flag that decides the surface: answer and exit,
    // whatever mode the config saved.
    if cli.claude.wants_print() {
        return headless::run(config, cli).await;
    }

    match config.mode {
        Mode::Genie => {
            update::print_startup_notice(&config.update);
            update::maybe_check_on_startup(&config.update).await;
            run_interactive(config, cli, first_run).await
        }
        // `/sovereign` in the TUI saves the mode, so a saved sovereign is not a
        // request to run headless: plain `wizard` at a terminal still opens the
        // TUI, in sovereign mode. `--mode sovereign`, `-p`, continuous and
        // anything without a terminal run headless as they always did.
        Mode::Sovereign
            if saved_sovereign_opens_the_tui(
                &config,
                &cli,
                std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            ) =>
        {
            update::print_startup_notice(&config.update);
            update::maybe_check_on_startup(&config.update).await;
            run_interactive(config, cli, first_run).await
        }
        Mode::Sovereign => headless::run(config, cli).await,
        // `wizard --mode chat -p "question"` answers once and exits, which is
        // what a script or a quick question from a shell wants. Without `-p`
        // it is the TUI, in chat mode.
        Mode::Chat if cli.prompt.is_some() => headless::run(config, cli).await,
        Mode::Chat => {
            update::print_startup_notice(&config.update);
            update::maybe_check_on_startup(&config.update).await;
            run_interactive(config, cli, first_run).await
        }
    }
}

/// `--provider NAME` for this run. `claude` installs and signs in Claude Code
/// first, on the terminal, before anything else starts; any other name has to
/// be a provider already in `config.toml`.
async fn apply_provider_flag(config: Config, cli: &cli::Cli) -> Result<Config> {
    match cli.provider.clone() {
        Some(name) => apply_provider_name(config, name, cli.yes).await,
        None => Ok(config),
    }
}

/// `--provider NAME`, by name. A full look runs `wizard acp` as a child that
/// never sees the flag, so the launcher hands the name down in
/// [`skin::ENV_PROVIDER`] and that child applies it here.
async fn apply_provider_name(mut config: Config, name: String, assume_yes: bool) -> Result<Config> {
    if matches!(name.as_str(), "claude" | "claude-code" | "claudecode") {
        #[cfg(feature = "provider-claude-code")]
        {
            return tokio::task::spawn_blocking(move || {
                plugins::claude_code::setup::select_for_run(&mut config, assume_yes)?;
                Ok(config)
            })
            .await?;
        }
        #[cfg(not(feature = "provider-claude-code"))]
        anyhow::bail!("this build has no Claude Code provider (feature `provider-claude-code`)");
    }
    if !config.providers.iter().any(|p| p.name == name) {
        let known: Vec<_> = config.providers.iter().map(|p| p.name.as_str()).collect();
        anyhow::bail!(
            "no provider named '{name}' in config.toml (have: {}); `claude` also works",
            known.join(", ")
        );
    }
    config.active_provider = Some(name);
    Ok(config)
}

/// Whether a sovereign mode that came from `config.toml` rather than this
/// command line opens the TUI.
fn saved_sovereign_opens_the_tui(config: &Config, cli: &cli::Cli, terminal: bool) -> bool {
    terminal && cli.mode.is_none() && cli.prompt.is_none() && !cli.continuous && !config.continuous
}

/// The house TUI, or the full look `[ui] skin` names, until one of them quits
/// for good. `/ui` in the TUI quits into a look. A look that changed
/// `[ui] skin` while it ran (`/ui` over its `wizard acp`) hands over to what
/// that now names when it exits; otherwise its exit code is this process's.
async fn run_interactive(
    mut config: Config,
    mut cli: cli::Cli,
    mut first_run: Option<onboarding::FirstRun>,
) -> Result<i32> {
    print_company_announcement();
    let mut look = startup_look(&config, &cli);
    let mut handoff = None;
    loop {
        if let Some(skin) = look.take() {
            let saved = config.ui.skin.clone();
            // Only what this look leaves on its way out counts.
            let _ = skin::handoff::Handoff::take();
            match skin::launch::run(skin, handoff.take().as_ref(), cli.provider.as_deref()).await {
                Ok(code) => {
                    config = apply_provider_flag(Config::load()?, &cli).await?;
                    config.apply_cli(&cli);
                    if config.ui.skin == saved {
                        return Ok(code);
                    }
                    handoff = skin::handoff::Handoff::take();
                    look = full_look(config_skin(&config));
                    if look.is_some() {
                        continue;
                    }
                }
                Err(err) => {
                    eprintln!("warning: {err:#}");
                    eprintln!(
                        "starting the house UI instead. /ui switches once that look is installed."
                    );
                }
            }
        }
        match app::run_tui(
            config.clone(),
            cli.clone(),
            first_run.take(),
            handoff.take(),
        )
        .await?
        {
            app::TuiExit::Quit(code) => return Ok(code),
            app::TuiExit::Look(skin, from_tui) => {
                // The prompt was this TUI's first message; the next house TUI
                // starts clean rather than sending it again.
                cli.prompt = None;
                config = apply_provider_flag(Config::load()?, &cli).await?;
                config.apply_cli(&cli);
                look = Some(skin);
                handoff = from_tui;
            }
        }
    }
}

/// The full look to start in, if any. A look is started with no arguments,
/// so a subcommand (`wizard agents`), a prompt, `--resume` or a mode flag
/// keeps the house TUI that knows what to do with them.
fn startup_look(config: &Config, cli: &cli::Cli) -> Option<skin::Skin> {
    let asks_the_house = cli.command.is_some()
        || cli.prompt.is_some()
        || cli.resume
        || cli.mode.is_some()
        || cli.plan
        || cli.omakase
        || cli.completion_review
        || cli.no_completion_review;
    if asks_the_house {
        return None;
    }
    let env = std::env::var(skin::ENV_SKIN).ok();
    full_look(chosen_skin(config, env.as_deref()))
}

/// The skin `[ui] skin` and `WIZARD_SKIN` pick between them, in the order
/// [`skin::resolve_name`] documents: the config key (what `/ui` saves) first.
fn chosen_skin(config: &Config, env: Option<&str>) -> Option<skin::Skin> {
    skin::Skin::from_key(&skin::resolve_name(config.ui.skin.as_deref(), env))
}

fn config_skin(config: &Config) -> Option<skin::Skin> {
    config.ui.skin.as_deref().and_then(skin::Skin::from_key)
}

/// `skin` when it starts another process. Codex and Grok do only when their
/// binary is installed; otherwise this process draws them. Opencode, Pi,
/// Jcode, Claude and Rune always do, and a missing binary is the warning in [`run_interactive`].
fn full_look(skin: Option<skin::Skin>) -> Option<skin::Skin> {
    let skin = skin?;
    let bin = skin.companion_bin()?;
    (!skin.in_process() || skin::launch::companion_installed(bin)).then_some(skin)
}

/// `Some(bundle)` when this invocation is a doctor run, where `bundle` is the
/// `--bundle` flag; `None` otherwise.
///
/// Split out of [`run`] so the wiring from the parsed flag to
/// [`doctor::run_bundle`] is unit-testable: [`run`] itself probes every
/// configured provider over the network and writes under `~/.wizard`, so no
/// test can call it. `wizard doctor --bundle` shipped dead once already
/// (the subcommand was a unit variant and clap rejected the flag), and the
/// only reason nothing caught it was that this decision had no name.
fn doctor_request(cli: &cli::Cli) -> Option<bool> {
    match &cli.command {
        Some(cli::Command::Doctor { bundle, .. }) => Some(*bundle),
        _ => None,
    }
}

/// A prompt run with no human at it: sovereign, chat or continuous with `-p`.
/// The one case a missing config is not an error, because such a run is
/// configured by its environment.
fn headless_job(cli: &cli::Cli) -> bool {
    cli.prompt.is_some()
        && (matches!(cli.mode, Some(Mode::Sovereign | Mode::Chat)) || cli.continuous)
}

/// `wizard setup` is `wizard --onboard` spelled as a subcommand: the full
/// wizard, then the TUI. Rewritten before the subcommand checks so the two
/// take the same path and the same top-level flags.
fn rewrite_setup_subcommand(cli: &mut cli::Cli) {
    if matches!(cli.command, Some(cli::Command::Setup)) {
        cli.command = None;
        cli.onboard = true;
    }
}

/// Decide whether to run onboarding before the normal flow.
///
/// `--onboard` forces it (when a terminal is available); otherwise it runs
/// only on a genuine first run: the config file is absent, stdin/stdout are a
/// terminal, and this is not a publish / evolve / gateway invocation or a run
/// given a prompt on the command line. A non-interactive run never onboards,
/// so piping into Wizard never blocks.
fn should_onboard(cli: &cli::Cli) -> Result<bool> {
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    should_onboard_given(cli, interactive)
}

/// Testable core of [`should_onboard`]; `interactive` is whether stdin and
/// stdout are both terminals.
fn should_onboard_given(cli: &cli::Cli, interactive: bool) -> Result<bool> {
    // Subcommands are dispatched before this is ever consulted; the
    // check here is a defensive guarantee that they can never onboard.
    if cli.command.is_some() {
        return Ok(false);
    }
    if cli.publish || cli.evolve || cli.gateway || cli.login.is_some() {
        return Ok(false);
    }
    if !interactive {
        return Ok(false);
    }
    if cli.onboard {
        return Ok(true);
    }
    // `--provider` already answers the first question.
    if cli.provider.is_some() {
        return Ok(false);
    }
    // A prompt on the command line is a job, not a first visit: it never
    // stops to ask questions, whatever the mode.
    if cli.prompt.is_some() {
        return Ok(false);
    }
    Ok(!config::Config::path()?.exists())
}

/// One line of `companyAnnouncements`, picked by the clock when there are
/// several, printed before the terminal UI takes the screen.
fn print_company_announcement() {
    if !std::io::stdout().is_terminal() {
        return;
    }
    let Ok(root) = std::env::current_dir() else {
        return;
    };
    let settings = config::claude::load(&root, config::claude::Trust::Refused);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as usize);
    if let Some(line) = settings.announcement(seed) {
        println!("{line}");
    }
}

/// `cleanupPeriodDays` from the Claude-format settings: delete the sessions
/// older than that. Nothing happens when the key is not set.
fn prune_old_sessions(keep: Option<&str>) {
    let Ok(root) = std::env::current_dir() else {
        return;
    };
    let settings = config::claude::load(&root, config::claude::Trust::Refused);
    if let (Some(days), Ok(dir)) = (settings.cleanup_period_days, config::Config::sessions_dir()) {
        let removed = session_flags::prune(&dir, days, keep);
        if removed > 0 {
            tracing::info!("cleanupPeriodDays: removed {removed} old sessions");
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn parse(args: &[&str]) -> cli::Cli {
        cli::Cli::try_parse_from(args).expect("cli parses")
    }

    #[test]
    fn onboard_flag_forces_onboarding_in_an_interactive_terminal() {
        assert!(should_onboard_given(&parse(&["wizard", "--onboard"]), true).unwrap());
    }

    #[test]
    fn a_provider_flag_skips_first_run_onboarding() {
        let cli = parse(&["wizard", "--provider", "claude"]);
        assert!(!should_onboard_given(&cli, true).unwrap());
        assert!(
            should_onboard_given(
                &parse(&["wizard", "--provider", "claude", "--onboard"]),
                true
            )
            .unwrap()
        );
    }

    #[test]
    fn yes_needs_a_provider() {
        assert!(cli::Cli::try_parse_from(["wizard", "--yes"]).is_err());
    }

    #[test]
    fn non_interactive_runs_never_onboard() {
        assert!(!should_onboard_given(&parse(&["wizard", "--onboard"]), false).unwrap());
        assert!(!should_onboard_given(&parse(&["wizard"]), false).unwrap());
    }

    #[test]
    fn arguments_a_look_would_drop_keep_the_house_tui() {
        let mut config = Config::default();
        config.ui.skin = Some("pi".to_string());
        for args in [
            &["wizard", "agents"][..],
            &["wizard", "-p", "fix the build"],
            &["wizard", "--resume"],
            &["wizard", "--plan"],
            &["wizard", "--mode", "chat"],
        ] {
            assert_eq!(startup_look(&config, &parse(args)), None, "{args:?}");
        }
    }

    #[test]
    fn the_saved_skin_beats_the_environment() {
        let mut config = Config::default();
        assert_eq!(chosen_skin(&config, Some("pi")), Some(skin::Skin::Pi));
        config.ui.skin = Some("codex".to_string());
        assert_eq!(chosen_skin(&config, Some("pi")), Some(skin::Skin::Codex));
        config.ui.skin = Some("  ".to_string());
        assert_eq!(chosen_skin(&config, Some("pi")), Some(skin::Skin::Pi));
    }

    #[test]
    fn a_saved_sovereign_mode_still_opens_the_tui() {
        let mut config = Config {
            mode: Mode::Sovereign,
            ..Config::default()
        };
        assert!(saved_sovereign_opens_the_tui(
            &config,
            &parse(&["wizard"]),
            true
        ));
        assert!(!saved_sovereign_opens_the_tui(
            &config,
            &parse(&["wizard"]),
            false
        ));
        for args in [
            &["wizard", "--mode", "sovereign"][..],
            &["wizard", "-p", "fix the build"],
            &["wizard", "--continuous"],
        ] {
            assert!(
                !saved_sovereign_opens_the_tui(&config, &parse(args), true),
                "{args:?}"
            );
        }
        config.continuous = true;
        assert!(!saved_sovereign_opens_the_tui(
            &config,
            &parse(&["wizard"]),
            true
        ));
    }

    #[test]
    fn subcommands_never_onboard() {
        assert!(!should_onboard_given(&parse(&["wizard", "doctor"]), true).unwrap());
        assert!(!should_onboard_given(&parse(&["wizard", "agents"]), true).unwrap());
    }

    #[test]
    fn dedicated_run_modes_suppress_onboarding() {
        for args in [
            &["wizard", "--gateway"][..],
            &["wizard", "--publish"],
            &["wizard", "--evolve"],
            &["wizard", "--login", "xai"],
        ] {
            assert!(
                !should_onboard_given(&parse(args), true).unwrap(),
                "{args:?} must not onboard"
            );
        }
    }

    #[test]
    fn doctor_subcommand_routes_bundle_to_the_bundle_run() {
        // `wizard doctor` prints the report; `wizard doctor --bundle` must
        // reach doctor::run_bundle. The flag used to be invisible to clap, so
        // the bundle was only reachable through an undocumented env var.
        assert_eq!(doctor_request(&parse(&["wizard", "doctor"])), Some(false));
        assert_eq!(
            doctor_request(&parse(&["wizard", "doctor", "--bundle"])),
            Some(true)
        );
        assert!(doctor::bundle_requested(true));
        // Any other invocation is not a doctor run at all.
        assert_eq!(doctor_request(&parse(&["wizard", "agents"])), None);
        assert_eq!(doctor_request(&parse(&["wizard"])), None);
    }

    #[test]
    fn headless_sovereign_prompts_skip_onboarding_even_when_interactive() {
        let sovereign = parse(&["wizard", "--mode", "sovereign", "-p", "task"]);
        assert!(!should_onboard_given(&sovereign, true).unwrap());
        let continuous = parse(&["wizard", "--continuous", "-p", "task"]);
        assert!(!should_onboard_given(&continuous, true).unwrap());
    }

    #[test]
    fn only_a_sovereign_chat_or_continuous_prompt_is_a_headless_job() {
        assert!(headless_job(&parse(&[
            "wizard",
            "--mode",
            "sovereign",
            "-p",
            "t"
        ])));
        assert!(headless_job(&parse(&[
            "wizard", "--mode", "chat", "-p", "t"
        ])));
        assert!(headless_job(&parse(&["wizard", "--continuous", "-p", "t"])));
        assert!(!headless_job(&parse(&["wizard", "-p", "t"])));
        assert!(!headless_job(&parse(&["wizard", "--mode", "sovereign"])));
        assert!(!headless_job(&parse(&["wizard", "--mode", "chat"])));
    }

    #[test]
    fn a_prompt_on_the_command_line_never_onboards() {
        assert!(!should_onboard_given(&parse(&["wizard", "-p", "task"]), true).unwrap());
        assert!(!should_onboard_given(&parse(&["wizard", "-p", "task"]), false).unwrap());
    }

    #[test]
    fn the_editor_and_mcp_surfaces_never_onboard() {
        for args in [&["wizard", "acp"][..], &["wizard", "mcp-serve"]] {
            for interactive in [true, false] {
                assert!(
                    !should_onboard_given(&parse(args), interactive).unwrap(),
                    "{args:?} must not onboard"
                );
            }
        }
    }

    #[test]
    fn wizard_setup_is_the_onboard_flag() {
        let mut cli = parse(&["wizard", "setup"]);
        rewrite_setup_subcommand(&mut cli);
        assert!(cli.command.is_none());
        assert!(cli.onboard);
        assert!(should_onboard_given(&cli, true).unwrap());
        assert!(!should_onboard_given(&cli, false).unwrap());
    }
}

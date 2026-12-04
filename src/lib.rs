//! Wizard, a single-binary agent.
//!
//! A Ratatui front end on top of a multi-provider agent loop (local
//! llama.cpp/Ollama or remote APIs) with an extensible tool set
//! (native + LuaJIT-scripted + MCP) and tiered self-extension.
//! See `docs/architecture.md` for the full design.
//!
//! # Layers
//!
//! Dependencies point down. A module may name its own layer and the ones
//! below it, never one above:
//!
//! ```text
//! tui  headless  cli  commands  claude    front ends
//! agent  ext  services                     the loop and what plugs into it
//! tools
//! llm
//! config
//! platform                                 files, processes, logging, secrets
//! ```
//!
//! A front end hands the layers below it values (a theme name, a progress
//! sink); a lower layer never reaches up to ask. `tests/integration/layers.rs`
//! scans the source and fails on a new upward `crate::` path. Its `KNOWN` list
//! is the debt from before the rule, and only gets shorter.

pub mod agent;
pub mod claude;
pub mod cli;
pub mod commands;
pub mod config;
pub mod ext;
pub mod headless;
pub mod llm;
pub mod platform;
pub mod services;
pub mod tools;
pub mod tui;

use std::io::IsTerminal;

use anyhow::Result;

use crate::config::{Config, Mode};

/// Top-level entry point: load config, apply CLI overrides, and dispatch to
/// the selected run mode (genie TUI, sovereign headless loop, or `--evolve`).
///
/// Returns the process exit code: headless runs map their outcome through
/// [`headless::output::exit_code`] (0 completed, 2 max-steps, 3 circuit breaker, 4 time
/// limit); every other mode exits 0 on success. Hard errors surface as `Err`
/// and exit 1 from `main`.
pub async fn run(mut cli: cli::Cli) -> Result<i32> {
    // Claude Code's flags settle first: the words after the flags become the
    // prompt, `--print` reads stdin, `--worktree` picks the project root.
    claude::flags::prepare(&mut cli)?;
    prune_old_sessions(cli.claude.resume_id.as_deref());

    // Bring the plugin kernel up before anything can dispatch. It is here,
    // above the chain rather than inside a surface, because the seventeen arms
    // below are every way into Wizard there is, the TUI, `wizard -p`, the
    // gateway, ACP, `mcp serve`, fleet, doctor, the scheduler, and they must
    // all get the same plugin set. Wiring each one separately would be
    // seventeen places to forget, and the forgotten ones are the headless
    // surfaces nobody watches.
    //
    // `--cwd` is passed rather than applied: each arm does its own chdir
    // further down, and the kernel needs the project root now, to confine a
    // sandboxed plugin's file helpers to the directory the user actually
    // meant. Nothing here can fail, a plugin that will not load is a warning
    // in the log; see `ext::plugins::boot`.
    let boot =
        platform::logging::timing::scope(platform::logging::timing::Kind::Startup, "plugins");
    ext::plugins::boot(cli.cwd.as_deref()).await;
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
    if let Some(code) = claude::subcommands::dispatch(&mut cli).await? {
        return Ok(code);
    }

    if let Some(code) = run_standalone(&cli).await? {
        return Ok(code);
    }

    // `wizard resume` is the subcommand spelling of `--resume`, so unlike
    // every arm above it does not return: it rewrites this invocation into the
    // equivalent `--resume` one and falls through into the normal flow below.
    // With `--claude` the rewrite converts a Claude Code conversation into a
    // Wizard session first (see [`claude::resume`]), which is why it runs ahead
    // of the config load rather than inside the resume path proper: it decides
    // *which* session the `--resume` below will then find. It also applies
    // `--cwd` itself, before the chdir further down, because Claude Code files
    // its sessions under a slug of the working directory and a listing taken
    // from the wrong directory is a different project's.
    if let Some(request) = claude::resume::Request::from_cli(&cli) {
        // Detached before the rewrite: what comes back is a plain `--resume`
        // invocation, and leaving the subcommand attached would send it
        // straight back into this arm.
        cli.command = None;
        match claude::resume::prepare(cli, request)? {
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
        // our loopback listener, an SSH login without a forwarded port, can
        // still carry the redirect back by hand. Piped stdin has no human to
        // prompt, and its EOF would only close the channel again.
        let paste = if std::io::stdin().is_terminal() {
            llm::oauth_callback::PasteChannel::Stdin
        } else {
            llm::oauth_callback::PasteChannel::Disabled
        };
        // `chatgpt` is gated because its whole sign-in lives in the plugin
        // (`crate::llm::providers::chatgpt::oauth`) and a build without that feature
        // has nothing to sign into. `xai` is not, because its token store is
        // core: `web_search` and `generate_image` authenticate with it whatever
        // chat backend is configured, so signing in stays useful even where
        // `kind = "xai"` resolves to nothing. See `src/llm/providers/xai.rs`.
        return match provider.as_str() {
            "xai" => llm::xai_oauth::login(|line: &str| println!("{line}"), paste, false)
                .await
                .map(|()| 0),
            #[cfg(feature = "provider-chatgpt")]
            "chatgpt" => {
                crate::llm::providers::chatgpt::oauth::login(|line: &str| println!("{line}"), paste)
                    .await
                    .map(|()| 0)
            }
            #[cfg(feature = "provider-claude-code")]
            "claude" => {
                tokio::task::spawn_blocking(llm::providers::claude_code::setup::ensure_ready)
                    .await?
                    .map(|_| 0)
            }
            #[cfg(feature = "provider-cursor")]
            "cursor" => tokio::task::spawn_blocking(llm::providers::cursor::setup::ensure_ready)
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
    let mut first_run: Option<tui::onboarding::FirstRun> = None;
    let mut config = if should_onboard(&cli)? {
        let outcome = if cli.onboard {
            tui::onboarding::run_full().await?
        } else {
            match tui::onboarding::run().await? {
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
    let boot =
        platform::logging::timing::scope(platform::logging::timing::Kind::Startup, "provider");
    llm::xai_oauth::refresh_unpinned_flagship(&mut config).await;
    config = apply_provider_flag(config, &cli).await?;
    drop(boot);
    config.apply_cli(&cli);
    crate::agent::token_profile::init(config.token_profile.as_deref());
    platform::logging::timing::decide(config.timing);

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
        return match ext::plugins::run_tool("publish", "tool-publish", args).await {
            Ok(summary) => {
                println!("{summary}");
                Ok(0)
            }
            Err(message) => Err(anyhow::anyhow!("{message}")),
        };
    }

    if cli.evolve {
        return ext::evolve::run_cli(config, cli).await.map(|()| 0);
    }

    // `wizard --gateway` is a flag rather than a subcommand for historical
    // reasons.
    if cli.gateway {
        return gateway(config).await;
    }

    // `wizard agents` always opens the TUI dashboard, regardless of the
    // configured default mode.
    if matches!(cli.command, Some(cli::Command::Agents { .. })) {
        // Passive self-update: print any cached "update available" notice now,
        // before the TUI takes the alternate screen, then refresh the cache in
        // the background (fire-and-forget, so it never delays the TUI).
        // Sovereign is headless and skips both (handled in the match below).
        platform::update::print_startup_notice(&config.update);
        platform::update::maybe_check_on_startup(&config.update).await;
        return run_interactive(config, cli, first_run).await;
    }

    // `--print` is the one flag that decides the surface: answer and exit,
    // whatever mode the config saved.
    if cli.claude.wants_print() {
        return headless::run(config, cli).await;
    }

    match config.mode {
        Mode::Genie => {
            platform::update::print_startup_notice(&config.update);
            platform::update::maybe_check_on_startup(&config.update).await;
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
            platform::update::print_startup_notice(&config.update);
            platform::update::maybe_check_on_startup(&config.update).await;
            run_interactive(config, cli, first_run).await
        }
        Mode::Sovereign => headless::run(config, cli).await,
        // `wizard --mode chat -p "question"` answers once and exits, which is
        // what a script or a quick question from a shell wants. Without `-p`
        // it is the TUI, in chat mode.
        Mode::Chat if cli.prompt.is_some() => headless::run(config, cli).await,
        Mode::Chat => {
            platform::update::print_startup_notice(&config.update);
            platform::update::maybe_check_on_startup(&config.update).await;
            run_interactive(config, cli, first_run).await
        }
    }
}

/// The subcommands that load no config, start no onboarding and finish here,
/// with the exit code each returns. [`None`] for everything that goes on to
/// load config and open a session.
///
/// The ones that act on a project change into `--cwd` first. `gateway install`
/// records the working directory as the gateway's project root, so its chdir is
/// load-bearing. The rest work under `~/.wizard` and ignore it.
async fn run_standalone(cli: &cli::Cli) -> Result<Option<i32>> {
    use cli::Command as C;

    let Some(command) = &cli.command else {
        return Ok(None);
    };
    let chdir = || -> Result<()> {
        if let Some(dir) = &cli.cwd {
            std::env::set_current_dir(dir)?;
        }
        Ok(())
    };
    let code = match command {
        C::Harness { cmd } => {
            chdir()?;
            ext::harness::run(cmd.clone()).map(|()| 0)?
        }
        // Before the config load, so it works on a build with no provider to
        // load a config against, which is the build somebody most needs to
        // inspect. A bare `wizard builtins` is the listing.
        C::Plugin { cmd } => {
            let cmd = cmd.clone().unwrap_or(cli::PluginCmd::List { json: false });
            ext::plugins::inventory::run(cmd).await?
        }
        C::DesktopSetup => tools::computer::setup::run().map(|()| 0)?,
        C::Computer { cmd } => {
            tools::computer::command::run(cmd.clone().unwrap_or(cli::ComputerCmd::Status))?
        }
        C::McpServe(cmd) => {
            chdir()?;
            mcp_serve(*cmd).await?
        }
        // `--subscriptions` reads the signed-in accounts' token files and the
        // config only for its provider kinds, so the desktop app can run it
        // beside a live session.
        C::Usage {
            since,
            subscriptions,
            json,
        } => {
            if *subscriptions {
                llm::subscription_usage::run_cli(*json).await?
            } else {
                llm::usage::run_cli(since.as_deref())?
            }
        }
        // A fresh xAI bearer for Wizard GUI's voice mode.
        C::XaiToken => llm::xai_oauth::print_access_token().await?,
        C::Gui { path, native: _ } => {
            if *path {
                platform::desktop_app::print_path()?;
            } else {
                platform::desktop_app::open(cli.cwd.as_deref())?;
            }
            0
        }
        C::Acp => {
            chdir()?;
            acp().await?
        }
        C::Evolve { cmd } => ext::evolve::run_history_cli(cmd.clone())?,
        C::Update {
            check,
            to,
            force,
            rollback,
        } => {
            chdir()?;
            platform::update::run(*check, to.clone(), *force, *rollback).await?
        }
        C::Sync { cmd } => {
            chdir()?;
            services::sync::run(cmd.clone()).await?
        }
        // Doctor starts with "does the config parse?", so it can never trigger
        // onboarding. Exits 0 when no check failed, 1 otherwise.
        C::Doctor {
            timing: Some(run),
            json,
            ..
        } => commands::doctor::run_timing(run.as_deref(), *json)?,
        C::Doctor { bundle, .. } => {
            chdir()?;
            commands::doctor::run(*bundle).await?
        }
        // `schedule run` propagates the child's exit code.
        C::Schedule { cmd } => {
            chdir()?;
            services::schedule::run(cmd.clone()).await?
        }
        C::Artifact { cmd } => {
            chdir()?;
            claude::artifact::serve::run(cmd.clone()).await?
        }
        C::Teleport { cmd } => {
            chdir()?;
            services::teleport::run(cmd.clone()).await?
        }
        C::Trigger { cmd } => {
            chdir()?;
            services::trigger::serve::run(cmd.clone()).await?
        }
        // Bare, the foreground daemon; with a verb, the background service.
        C::Scheduler { cmd } => {
            chdir()?;
            match cmd {
                Some(cmd) => services::schedule::run_service(*cmd)?,
                None => services::schedule::run_daemon().await?,
            }
        }
        C::Gateway { cmd } => {
            chdir()?;
            gateway_service(*cmd).await?
        }
        // `fleet stop` with nothing running says so and exits 1.
        C::Fleet { cmd } => {
            chdir()?;
            fleet(cmd.clone()).await?
        }
        C::Skills { cmd } => ext::registry::run_cli(cmd.clone()).await?,
        C::Plugins { cmd } => ext::pi::run_cli(cmd.clone()).await?,
        C::Peers { args } => peers(args.clone()).await?,
        _ => return Ok(None),
    };
    Ok(Some(code))
}

// The surfaces a cargo feature can leave out. Each has a stand-in on a build
// without it that says which feature it needs; the subcommand still parses.

#[cfg(feature = "mcp")]
async fn mcp_serve(cmd: cli::McpServeCmd) -> Result<i32> {
    ext::mcp::protocol::serve::run(cmd.scripted)
        .await
        .map(|()| 0)
}

#[cfg(not(feature = "mcp"))]
async fn mcp_serve(_: cli::McpServeCmd) -> Result<i32> {
    Err(cli::not_built(
        "mcp-serve",
        "mcp",
        "It serves this Wizard's own tools over stdio to another MCP client — Claude \
         Code, Cursor, another Wizard.",
    ))
}

/// An editor drives Wizard over stdin/stdout, so it must not onboard or open
/// a TUI. Config defaults on a fresh install, like the window.
#[cfg(feature = "acp")]
async fn acp() -> Result<i32> {
    let mut config = config::Config::load()?;
    if let Some(name) = std::env::var(tui::skin::ENV_PROVIDER)
        .ok()
        .filter(|name| !name.is_empty())
    {
        config = apply_provider_name(config, name, false).await?;
    }
    // Same resolution as the TUI: an editor session should not keep running a
    // stamped Grok the account has moved past.
    llm::xai_oauth::refresh_unpinned_flagship(&mut config).await;
    platform::logging::timing::decide(config.timing);
    services::acp::run(config).await.map(|()| 0)
}

#[cfg(not(feature = "acp"))]
async fn acp() -> Result<i32> {
    Err(cli::not_built(
        "acp",
        "acp",
        "It is the Agent Client Protocol server: an editor (Zed, Neovim, Emacs) drives \
         Wizard over stdio and gets the same agent the TUI does.",
    ))
}

#[cfg(feature = "gateway")]
async fn gateway(config: Config) -> Result<i32> {
    services::gateway::run(config).await.map(|()| 0)
}

/// Names `--gateway`, the flag the user typed.
#[cfg(not(feature = "gateway"))]
async fn gateway(_: Config) -> Result<i32> {
    Err(cli::not_built(
        "--gateway",
        "gateway",
        "It runs a long-lived headless process that turns each inbound chat message into \
         one autonomous agent turn and sends the reply back.",
    ))
}

#[cfg(feature = "gateway")]
async fn gateway_service(cmd: cli::GatewayCmd) -> Result<i32> {
    services::gateway::run_service(cmd).await
}

#[cfg(not(feature = "gateway"))]
async fn gateway_service(_: cli::GatewayCmd) -> Result<i32> {
    Err(cli::not_built(
        "gateway",
        "gateway",
        "It sets a chat bot up and installs the long-running `wizard --gateway` process \
         as a systemd user unit or a launchd agent.",
    ))
}

#[cfg(feature = "fleet")]
async fn fleet(cmd: cli::FleetCmd) -> Result<i32> {
    services::fleet::run(cmd).await
}

#[cfg(not(feature = "fleet"))]
async fn fleet(_: cli::FleetCmd) -> Result<i32> {
    Err(cli::not_built(
        "fleet",
        "fleet",
        "It decomposes a mission into independent tasks and runs them as parallel \
         headless workers, each on its own branch in its own git worktree, then merges \
         the branches back.",
    ))
}

/// Everything after `peers` goes to the mesh, which parses its own tree.
#[cfg(feature = "mesh")]
async fn peers(args: Vec<String>) -> Result<i32> {
    services::mesh::cli::run_args(args).await
}

#[cfg(not(feature = "mesh"))]
async fn peers(_: Vec<String>) -> Result<i32> {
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
    )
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
/// [`tui::skin::ENV_PROVIDER`] and that child applies it here.
async fn apply_provider_name(mut config: Config, name: String, assume_yes: bool) -> Result<Config> {
    if matches!(name.as_str(), "claude" | "claude-code" | "claudecode") {
        #[cfg(feature = "provider-claude-code")]
        {
            return tokio::task::spawn_blocking(move || {
                llm::providers::claude_code::setup::select_for_run(&mut config, assume_yes)?;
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

/// The look `[ui] skin` names, or the in-process TUI, until one of them quits
/// for good. `/ui` in the TUI quits into a look. A look that changed
/// `[ui] skin` while it ran (`/ui` over its `wizard acp`) hands over to what
/// that now names when it exits; otherwise its exit code is this process's.
async fn run_interactive(
    mut config: Config,
    mut cli: cli::Cli,
    mut first_run: Option<tui::onboarding::FirstRun>,
) -> Result<i32> {
    print_company_announcement();
    let (mut look, mut args) = startup_look(&config, &cli).unzip();
    let mut handoff = look.and_then(|_| start_handoff(&config, &cli));
    loop {
        if let Some(skin) = look.take() {
            let saved = config.ui.skin.clone();
            // Only what this look leaves on its way out counts.
            let _ = tui::skin::handoff::Handoff::take();
            let args = args.take().unwrap_or_default();
            match tui::skin::launch::run(
                skin,
                &args,
                handoff.take().as_ref(),
                cli.provider.as_deref(),
            )
            .await
            {
                Ok(code) => {
                    config = apply_provider_flag(Config::load()?, &cli).await?;
                    config.apply_cli(&cli);
                    if config.ui.skin == saved {
                        return Ok(code);
                    }
                    handoff = tui::skin::handoff::Handoff::take();
                    look = full_look(config_skin(&config));
                    if look.is_some() {
                        continue;
                    }
                }
                Err(err) => {
                    eprintln!("warning: {err:#}");
                    eprintln!(
                        "using the codex look until it is installed: curl -fsSL \
                         https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh | bash"
                    );
                }
            }
        }
        match tui::app::run_tui(
            config.clone(),
            cli.clone(),
            first_run.take(),
            handoff.take(),
        )
        .await?
        {
            tui::app::TuiExit::Quit(code) => return Ok(code),
            tui::app::TuiExit::Look(skin, from_tui) => {
                // The prompt was this TUI's first message; the next TUI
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

/// The look to start in, and the arguments it gets. A subcommand
/// (`wizard agents`) or a completion-review flag keeps the in-process TUI,
/// which knows what to do with them, and so does a prompt for any look but
/// rune, the one that takes `--prompt`.
fn startup_look(config: &Config, cli: &cli::Cli) -> Option<(tui::skin::Skin, Vec<String>)> {
    if cli.command.is_some() || cli.completion_review || cli.no_completion_review {
        return None;
    }
    let env = std::env::var(tui::skin::ENV_SKIN).ok();
    let skin = full_look(chosen_skin(config, env.as_deref()))?;
    let args = match &cli.prompt {
        Some(prompt) if skin == tui::skin::Skin::Rune => vec!["--prompt".into(), prompt.clone()],
        Some(_) => return None,
        None => Vec::new(),
    };
    Some((skin, args))
}

/// What the look started from this command line resumes and runs in: the
/// session `--resume` or `-c` names (the newest one here when it names none),
/// plan mode and the mode. `None` when the command line asks for none of it.
fn start_handoff(config: &Config, cli: &cli::Cli) -> Option<tui::skin::handoff::Handoff> {
    if !(cli.resume || cli.plan || cli.omakase || cli.mode.is_some()) {
        return None;
    }
    let session = match &cli.claude.resume_id {
        Some(id) => Some(id.clone()),
        None if cli.resume => Config::sessions_dir()
            .ok()
            .and_then(|dir| agent::session::Session::open_latest(&dir).ok().flatten())
            .map(|session| session.id),
        None => None,
    };
    let active = config.active();
    Some(tui::skin::handoff::Handoff {
        session,
        provider: active.name,
        model: active.model,
        mode: config.mode,
        effort: config.reasoning_effort,
        plan: cli.plan || cli.omakase,
        omakase: cli.omakase,
    })
}

/// The skin `[ui] skin` and `WIZARD_SKIN` pick between them, in the order
/// [`tui::skin::resolve_name`] documents: the config key (what `/ui` saves) first.
fn chosen_skin(config: &Config, env: Option<&str>) -> Option<tui::skin::Skin> {
    tui::skin::Skin::from_key(&tui::skin::resolve_name(config.ui.skin.as_deref(), env))
}

fn config_skin(config: &Config) -> Option<tui::skin::Skin> {
    config
        .ui
        .skin
        .as_deref()
        .and_then(tui::skin::Skin::from_key)
}

/// `skin` when it starts another process. Codex and Grok do only when their
/// binary is installed; otherwise this process draws them. The others always
/// do, and a missing binary is the warning in [`run_interactive`].
fn full_look(skin: Option<tui::skin::Skin>) -> Option<tui::skin::Skin> {
    let skin = skin?;
    (!skin.in_process() || tui::skin::launch::companion_installed(skin.companion_bin()))
        .then_some(skin)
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
        let removed = claude::session_flags::prune(&dir, days, keep);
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

    /// Every `.rs` file under `dir`.
    fn sources(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }

    /// The looks compile a few of this crate's files into their own crates with `#[path]`.
    /// Such a file can name nothing else of this crate: a look has no `crate::claude`, and only
    /// the looks' own build would say so. This says so in this crate's tests.
    #[test]
    fn files_the_looks_compile_name_nothing_else_of_this_crate() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut looks = Vec::new();
        sources(&root.join("looks/crates"), &mut looks);
        let mut shared = std::collections::BTreeSet::new();
        for file in &looks {
            let text = std::fs::read_to_string(file).expect("a look's source");
            for line in text.lines() {
                let Some(path) = line.trim().strip_prefix("#[path = \"") else {
                    continue;
                };
                let path = path.trim_end_matches("\"]");
                let target = file.parent().expect("in a directory").join(path);
                if let Ok(target) = target.canonicalize()
                    && target.starts_with(root.join("src"))
                {
                    shared.insert(target);
                }
            }
        }
        assert!(
            shared.iter().any(|file| file.ends_with("src/tui/vim.rs")),
            "the scan found no shared files: {shared:?}"
        );
        for file in shared {
            let text = std::fs::read_to_string(&file).expect("a shared source");
            for (number, line) in text.lines().enumerate() {
                assert!(
                    !line.contains("crate::") && !line.starts_with("use super::"),
                    "{}:{} is compiled into a look, which has no such module: {}",
                    file.display(),
                    number + 1,
                    line.trim()
                );
            }
        }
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
    fn arguments_a_look_would_drop_keep_the_tui() {
        let mut config = Config::default();
        config.ui.skin = Some("pi".to_string());
        for args in [
            &["wizard", "agents"][..],
            &["wizard", "-p", "fix the build"],
            &["wizard", "--completion-review"],
        ] {
            assert_eq!(startup_look(&config, &parse(args)), None, "{args:?}");
        }
        let pi = Some((tui::skin::Skin::Pi, Vec::new()));
        assert_eq!(startup_look(&config, &parse(&["wizard", "--plan"])), pi);
    }

    #[test]
    fn rune_opens_by_default_and_takes_the_prompt() {
        let config = Config::default();
        let rune = |args: &[&str]| {
            Some((
                tui::skin::Skin::Rune,
                args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            ))
        };
        assert_eq!(startup_look(&config, &parse(&["wizard"])), rune(&[]));
        assert_eq!(
            startup_look(&config, &parse(&["wizard", "--prompt", "fix it"])),
            rune(&["--prompt", "fix it"])
        );
    }

    #[test]
    fn resume_plan_and_mode_reach_the_look_in_its_handoff() {
        let config = Config::default();
        assert_eq!(start_handoff(&config, &parse(&["wizard"])), None);
        let mut cli = parse(&["wizard", "--plan"]);
        cli.claude.resume_id = Some("s1".into());
        cli.resume = true;
        let handoff = start_handoff(&config, &cli).expect("a handoff");
        assert_eq!(handoff.session.as_deref(), Some("s1"));
        assert!(handoff.plan && !handoff.omakase);
    }

    #[test]
    fn the_saved_skin_beats_the_environment() {
        let mut config = Config::default();
        assert_eq!(chosen_skin(&config, Some("pi")), Some(tui::skin::Skin::Pi));
        config.ui.skin = Some("codex".to_string());
        assert_eq!(
            chosen_skin(&config, Some("pi")),
            Some(tui::skin::Skin::Codex)
        );
        config.ui.skin = Some("  ".to_string());
        assert_eq!(chosen_skin(&config, Some("pi")), Some(tui::skin::Skin::Pi));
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
        // reach commands::doctor::run_bundle. The flag used to be invisible to clap, so
        // the bundle was only reachable through an undocumented env var.
        assert!(matches!(
            parse(&["wizard", "doctor"]).command,
            Some(cli::Command::Doctor { bundle: false, .. })
        ));
        assert!(matches!(
            parse(&["wizard", "doctor", "--bundle"]).command,
            Some(cli::Command::Doctor { bundle: true, .. })
        ));
        assert!(commands::doctor::bundle_requested(true));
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

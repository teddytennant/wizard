//! Binary entry point: parse arguments, install a terminal-restoring panic
//! hook, and hand off to the library runner. Every routing decision (the genie
//! TUI, the sovereign headless loop, `--evolve`, and each subcommand) lives in
//! [`wizard::run`], so there is exactly one place that answers "what does this
//! invocation do".
//!
//! What stays here is only what cannot happen anywhere else: the environment
//! writes below are safe *because* no other thread exists yet, and the panic
//! hook has to be installed before any surface that could take the terminal
//! away has started.

use std::io::Write;

const FOLDER_GONE: &str = "error: the folder this shell is in is gone (it was deleted). cd to \
                           another folder and run wizard again.";

fn folder_is_gone() -> bool {
    std::env::current_dir().is_err_and(|why| why.kind() == std::io::ErrorKind::NotFound)
}

fn main() {
    // A child of `wizard-tui` leaves when its parent does, even by `kill -9`.
    // Before the runtime: it edits the environment.
    wizard::platform::process::exit_with_parent();
    // The flags a `wizard` above a look handed down, out of the environment
    // before anything is started. SAFETY: no other threads yet.
    unsafe { wizard::cli::run_flags::take_env() };
    // And the window a look was started in, for its `wizard acp`. SAFETY: still none.
    unsafe { wizard::tui::skin::handoff::take_env() };
    // The clock for `--timing` starts here; nothing is written unless the
    // flag, the config or the environment turns it on.
    wizard::platform::logging::timing::begin();
    // `cli::parse` rather than `Cli::parse`: `-h` gets the short listing.
    let cli = wizard::cli::parse();

    // Publish `--harness-dir` as `$WIZARD_HARNESS_DIR` before the tokio
    // runtime exists: every subsystem (prompts, registry, skills, subagents)
    // and every spawned wizard child process then resolves the same bundle
    // from one source.
    // SAFETY: no other threads have been spawned yet.
    if let Some(dir) = &cli.harness_dir {
        unsafe { std::env::set_var("WIZARD_HARNESS_DIR", dir) };
    }
    // Same for `--token-profile`: subagents and fleet workers are wizard
    // processes and inherit the profile through the environment.
    // SAFETY: no other threads have been spawned yet.
    if let Some(profile) = &cli.token_profile {
        unsafe { std::env::set_var(wizard::agent::token_profile::ENV, profile) };
    }

    // Claude Code's flags that other subsystems read (`--append-system-prompt`,
    // `--bare`, `--plugin-dir`, `--mcp-config`, ...), published the same way.
    // SAFETY: no other threads have been spawned yet.
    unsafe { cli.claude.publish() };
    // And `--timing`, so child Wizard processes time themselves too.
    // SAFETY: no other threads have been spawned yet.
    if cli.timing {
        unsafe { std::env::set_var(wizard::platform::logging::timing::ENV, "1") };
    }

    // Diagnostics before any surface starts. Every `tracing` event emitted
    // before the subscriber is installed is dropped, and the surfaces below
    // (the TUI, the ACP and MCP stdio servers, the GUI) are exactly the ones
    // that cannot print a diagnostic themselves. Failure is silent by design:
    // see `wizard::platform::logging::init`.
    let _ = wizard::platform::logging::init();

    // If the TUI is up when something panics, raw mode and the alternate
    // screen must be torn down before the panic message prints, or the
    // terminal is left unusable. The panic also goes to the session log: on
    // the alternate screen, or inside `wizard acp` where the editor swallows
    // the process's stderr, the printed message is often never seen at all.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        wizard::tui::app::restore_terminal_best_effort();
        wizard::platform::logging::log_panic(info);
        default_hook(info);
    }));

    // Bare `wizard` would open, and fail on the first thing it did.
    if cli.command.is_none() && folder_is_gone() {
        wizard::platform::stdio::eprint_line(FOLDER_GONE);
        std::process::exit(1);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    let code = match runtime.block_on(async {
        let code = wizard::run(cli).await;
        // pi extensions get to run their `session_shutdown` handlers.
        wizard::ext::pi::ext::shutdown().await;
        code
    }) {
        Ok(code) => code,
        Err(err) => {
            // Make sure the error lands on a sane terminal even when the TUI
            // errored out mid-frame.
            wizard::tui::app::restore_terminal_best_effort();
            // Whatever failed first, with no folder to run in it says only
            // "No such file or directory".
            wizard::platform::stdio::eprint_line(&if folder_is_gone() {
                FOLDER_GONE.to_string()
            } else {
                format!("error: {}", wizard::llm::plain_error(&err))
            });
            if err.is::<wizard::cli::Refused>() {
                2
            } else {
                1
            }
        }
    };
    let code = match wizard::platform::stdio::stdout_lost() {
        Some(why) => {
            wizard::platform::stdio::eprint_line(&format!(
                "error: could not write to stdout: {why}"
            ));
            2
        }
        None => code,
    };
    // Headless runs encode their outcome in the exit code (see
    // `wizard::headless::output::exit_code`); flush before exiting so structured
    // output is never cut off.
    let _ = std::io::stdout().flush();
    wizard::platform::logging::timing::finish(code);
    wizard::llm::providers::close_idle_children();
    std::process::exit(code);
}

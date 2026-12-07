// OWNER: shared (arguments, runtime, terminal guard)
//! `openw`: opencode's terminal UI on the wizard backend.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::flags::{self, Extra, Look};
use agent_core::Request;
use anyhow::{Context, Result};
use openw::app::{self, App, AppOpts, Msg};
use tokio::sync::mpsc::unbounded_channel;
use tuikit::term::{TermGuard, TermOptions};

const LOOK: Look = Look {
    name: "wizard-ui-opencode",
    takes: &[
        "--prompt",
        "--continue",
        "--resume",
        "--model",
        "--cwd",
        "--permission-mode",
    ],
    extras: &[Extra {
        flag: "--theme",
        value: Some("NAME"),
        help: "Theme name (default: opencode)",
    }],
    aliases: &[("-s", "--session")],
    ignored: &[],
    ignored_value: &[],
    refused: &[],
    env: "  OPENW_BACKEND=mock   Scripted backend, no model calls
  OPENW_WIZARD_BIN     Path to the wizard binary
  OPENW_STATE_DIR      Where history and settings are kept
",
};

type Parsed = flags::Parsed<Box<AppOpts>>;

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    flags::parse(&LOOK, args)?.build(|f| {
        let mut o = AppOpts {
            continue_latest: f.continue_latest || f.resume_bare,
            resume: f.resume.clone(),
            model: f.model.clone(),
            prompt: f.prompt.clone(),
            ..AppOpts::default()
        };
        if let Some(name) = f.extra("--theme") {
            if tuikit::Theme::builtin_mode(name, tuikit::Mode::Dark).is_none() {
                return Err(format!("unknown theme {name}"));
            }
            o.theme = Some(name.to_string());
        }
        // `wizard-ui-opencode [project]`: one word that names a directory opens it
        let mut cwd = f.cwd.clone();
        match f.words.as_slice() {
            [dir] if cwd.is_none() && std::path::Path::new(dir).is_dir() => cwd = Some(dir.into()),
            [] => {}
            _ => o.prompt = f.task(),
        }
        o.cwd = flags::absolute_dir(cwd.as_deref())?;
        o.mock = std::env::var("OPENW_BACKEND").is_ok_and(|v| v == "mock");
        o.state_dir = flags::state_dir("OPENW_STATE_DIR", "openw", o.mock);
        o.config_dir = match std::env::var_os("OPENW_CONFIG_DIR") {
            Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
            _ if o.mock => None,
            _ => openw::ui::dialogs::prefs::default_dir(),
        };
        o.wizard_dir = match std::env::var_os("OPENW_WIZARD_DIR") {
            Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
            _ if o.mock => None,
            _ => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".wizard")),
        };
        o.seed = std::env::var("OPENW_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.subsec_nanos() as u64 / 7)
            });
        Ok(Box::new(o))
    })
}

async fn real_main(opts: AppOpts) -> Result<()> {
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(
        opts.cwd.clone(),
        opts.resume.clone(),
        opts.mock,
        msg_tx.clone(),
    )?;
    let mut app = App::new(opts, tx, msg_tx.clone());
    app.branch = tuikit::git::head(&app.opts.cwd).map(|h| h.short());

    let cwd = app.opts.cwd.clone();
    let files_tx = msg_tx.clone();
    tokio::task::spawn_blocking(move || {
        let _ = files_tx.send(Msg::Files(app::list_files(&cwd)));
    });

    let mut guard = TermGuard::enter(TermOptions {
        mouse: true,
        bracketed_paste: true,
        focus_events: true,
        ..Default::default()
    })
    .context("could not set up the terminal")?;
    if let Some(rgb) = tuikit::theme::rgb_of(app.theme.text) {
        let _ = guard.set_cursor_color(rgb);
    }
    let mut terminal = guard.terminal()?;
    let result = app::run(&mut app, &mut terminal, &mut guard, msg_rx).await;

    // A `!cmd` still running goes with us, and so does what it started.
    app.kill_shell();
    // Give the terminal back first: wizard may take a few seconds to clean up its session, and
    // a frozen alt screen looks like a hang.
    let _ = app.tx.send(Request::Shutdown);
    drop(terminal);
    guard.restore();
    if let Some(e) = app.epilogue() {
        print!("{e}");
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    result
}

fn main() -> ExitCode {
    let opts = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run(o)) => *o,
        Ok(Parsed::Exit(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wizard-ui-opencode: {e}");
            return ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("wizard-ui-opencode: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(real_main(opts)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wizard-ui-opencode: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn flags_parse() {
        let Ok(Parsed::Run(o)) = parse_args(args(&[
            "-c", "--model", "a/b", "--theme", "nord", "--prompt", "hi",
        ])) else {
            panic!("did not parse")
        };
        assert!(o.continue_latest);
        assert_eq!(o.model.as_deref(), Some("a/b"));
        assert_eq!(o.theme.as_deref(), Some("nord"));
        assert_eq!(o.prompt.as_deref(), Some("hi"));
        let Ok(Parsed::Run(o)) = parse_args(args(&["-s", "abc"])) else {
            panic!()
        };
        assert_eq!(o.resume.as_deref(), Some("abc"));
    }

    #[test]
    fn version_help_and_errors() {
        assert!(
            matches!(parse_args(args(&["--version"])), Ok(Parsed::Exit(s)) if s.starts_with("wizard-ui-opencode "))
        );
        assert!(matches!(parse_args(args(&["--help"])), Ok(Parsed::Exit(_))));
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--model"])).is_err());
        assert!(parse_args(args(&["--cwd", "/definitely/not/here"])).is_err());
        // a theme that does not exist is an error, not a silent fall back to the default
        assert!(matches!(
            parse_args(args(&["--theme", "nosuchtheme"])),
            Err(e) if e.contains("unknown theme nosuchtheme")
        ));
    }
}

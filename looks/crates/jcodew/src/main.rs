//! `jcodew`: jcode's terminal UI on the wizard backend.

use std::process::ExitCode;
use std::time::Duration;

use agent_core::flags::{self, Look};
use agent_core::Request;
use anyhow::{Context, Result};
use jcodew::app::{self, App, AppOpts, Msg};
use tokio::sync::mpsc::unbounded_channel;
use tuikit::term::{TermGuard, TermOptions};

const LOOK: Look = Look {
    name: "jcode",
    takes: &[
        "--prompt",
        "--continue",
        "--resume",
        "--model",
        "--effort",
        "--cwd",
    ],
    extras: &[],
    aliases: &[],
    ignored: &["--no-update", "--no-selfdev", "--quiet"],
    ignored_value: &[],
    // jcode has these and a look on wizard cannot honour them
    refused: &[
        "--provider",
        "--provider-profile",
        "--ssh",
        "--socket",
        "--tools",
        "--tool-profile",
        "--disabled-tools",
        "--mcp-tools",
        "--remote-working-dir",
    ],
    env: "  JCODEW_BACKEND=mock   Scripted backend, no model calls
  JCODEW_STATE_DIR      Where prompt history is kept
  JCODEW_WIZARD_BIN     Path to the wizard binary
",
};

enum Parsed {
    Run(Box<AppOpts>),
    Exit(String),
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let f = match flags::parse(&LOOK, args)? {
        flags::Parsed::Run(f) => f,
        flags::Parsed::Exit(text) => return Ok(Parsed::Exit(text)),
    };
    let mock = std::env::var("JCODEW_BACKEND").is_ok_and(|v| v == "mock");
    Ok(Parsed::Run(Box::new(AppOpts {
        cwd: f.cwd()?,
        continue_latest: f.continue_latest,
        pick_session: f.resume_bare,
        resume: f.resume.clone(),
        model: f.model.clone(),
        effort: f.effort.clone(),
        prompts: f.task().into_iter().collect(),
        mock,
        state_dir: flags::state_dir("JCODEW_STATE_DIR", "jcodew", mock),
    })))
}

async fn real_main(opts: AppOpts) -> Result<()> {
    std::thread::spawn(jcodew::ui::markdown::warm);
    jcodew::theme::set_truecolor(jcodew::theme::detect_truecolor());
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(
        opts.cwd.clone(),
        opts.resume.clone(),
        opts.mock,
        msg_tx.clone(),
    )?;
    let mut app = App::new(opts, tx, msg_tx.clone());
    app.git.branch = app::git_info(&app.opts.cwd).branch;

    let mut guard =
        TermGuard::enter(TermOptions::default()).context("could not set up the terminal")?;
    let _ = guard.set_title("wizard");
    let mut terminal = guard.terminal()?;
    let result = app::run(&mut app, &mut terminal, &mut guard, msg_rx).await;

    let _ = app.tx.send(Request::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    drop(terminal);
    guard.restore();
    eprint!("{}", app.epilogue());
    result
}

fn main() -> ExitCode {
    if let Some(bin) = std::env::var_os("JCODEW_WIZARD_BIN") {
        std::env::set_var("OPENW_WIZARD_BIN", bin);
    }
    let opts = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run(o)) => *o,
        Ok(Parsed::Exit(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wizard-ui-jcode: {e}");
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
            eprintln!("wizard-ui-jcode: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(real_main(opts)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wizard-ui-jcode: {e:#}");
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
        let Ok(Parsed::Run(o)) =
            parse_args(args(&["-c", "-m", "a/b", "--effort", "high", "fix", "it"]))
        else {
            panic!("did not parse")
        };
        assert!(o.continue_latest);
        assert_eq!(o.model.as_deref(), Some("a/b"));
        assert_eq!(o.effort.as_deref(), Some("high"));
        assert_eq!(o.prompts, ["fix it"]);
    }

    #[test]
    fn resume_takes_an_id_or_opens_the_picker() {
        let Ok(Parsed::Run(o)) = parse_args(args(&["--resume", "0123456789abcdef"])) else {
            panic!()
        };
        assert_eq!(o.resume.as_deref(), Some("0123456789abcdef"));
        let Ok(Parsed::Run(o)) = parse_args(args(&["--resume"])) else {
            panic!()
        };
        assert!(o.pick_session && o.resume.is_none());
    }

    #[test]
    fn version_help_and_refusals() {
        assert!(
            matches!(parse_args(args(&["--version"])), Ok(Parsed::Exit(s)) if s.starts_with("wizard-ui-jcode "))
        );
        assert!(matches!(parse_args(args(&["--help"])), Ok(Parsed::Exit(_))));
        assert!(parse_args(args(&["--provider", "x"])).is_err());
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--model"])).is_err());
    }
}

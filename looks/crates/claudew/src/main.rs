//! `claudew`: Claude Code's terminal UI on the wizard backend.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::flags::{self, Extra, Look};
use agent_core::Request;
use anyhow::{Context, Result};
use claudew::app::{self, App, AppOpts, BackendKind, Msg};
use tokio::sync::mpsc::unbounded_channel;
use tuikit::term::{TermGuard, TermOptions};

const LOOK: Look = Look {
    name: "wizard-ui-claude",
    takes: &[
        "--print",
        "--prompt",
        "--continue",
        "--resume",
        "--model",
        "--effort",
        "--cwd",
        "--permission-mode",
        "--plan",
    ],
    extras: &[Extra {
        flag: "--theme",
        value: Some("dark|light|auto"),
        help: "Colours; auto reads COLORFGBG, and so does no flag",
    }],
    aliases: &[],
    ignored: &[],
    ignored_value: &[],
    refused: &[],
    env: "  CLAUDEW_BACKEND=mock     Scripted backend, no model calls
  CLAUDEW_BACKEND=replay   Play back the events in the file CLAUDEW_REPLAY names
  CLAUDEW_WIZARD_BIN       Path to the wizard binary
  CLAUDEW_THEME=light|dark Colours, over what COLORFGBG says
",
};

type Parsed = flags::Parsed<(Box<AppOpts>, Option<String>)>;

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    flags::parse(&LOOK, args)?.build(|f| {
        let mut o = AppOpts {
            light: light_terminal(),
            model: f.model.clone(),
            effort: f.effort.clone(),
            plan: f.plan,
            // a bare --resume is the latest session; this look has no picker
            continue_latest: f.continue_latest || f.resume_bare,
            resume: f.resume.clone(),
            cwd: f.cwd()?,
            ..AppOpts::default()
        };
        match f.extra("--theme") {
            None | Some("auto") => {}
            Some("light") => o.light = true,
            Some("dark") => o.light = false,
            Some(other) => return Err(format!("unknown theme {other}")),
        }
        let task = f.task();
        if f.print && task.is_none() {
            return Err("--print needs a prompt".into());
        }
        let single = f.print.then(|| task.clone().unwrap_or_default());
        if !f.print {
            o.prompts = task.into_iter().collect();
        }
        o.backend = match std::env::var("CLAUDEW_BACKEND").as_deref() {
            Ok("mock") => BackendKind::Mock,
            Ok("replay") => match std::env::var_os("CLAUDEW_REPLAY") {
                Some(p) => BackendKind::Replay(PathBuf::from(p)),
                None => return Err("CLAUDEW_BACKEND=replay needs CLAUDEW_REPLAY=<file>".into()),
            },
            _ => BackendKind::Wizard,
        };
        Ok((Box::new(o), single))
    })
}

/// A light background, as the terminal reports it in `COLORFGBG` (`15;0` is light on dark,
/// `0;15` dark on light), or as `CLAUDEW_THEME` says.
fn light_terminal() -> bool {
    match std::env::var("CLAUDEW_THEME").as_deref() {
        Ok("light") => return true,
        Ok("dark") => return false,
        _ => {}
    }
    std::env::var("COLORFGBG")
        .ok()
        .and_then(|v| v.rsplit(';').next().and_then(|b| b.parse::<u8>().ok()))
        .is_some_and(|bg| bg == 7 || bg >= 9)
}

/// `-p`: send the prompt, print what the model said, exit. Tool calls run inside wizard.
async fn single_mode(opts: AppOpts, prompt: String) -> Result<()> {
    use agent_core::Event;
    let (msg_tx, mut msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(&opts, msg_tx)?;
    let mut sent = false;
    let mut out = String::new();
    while let Some(msg) = msg_rx.recv().await {
        let Msg::Backend(ev) = msg else { continue };
        match ev {
            Event::Ready { .. } if !sent => {
                sent = true;
                if let Some(m) = &opts.model {
                    let _ = tx.send(Request::UseModel(m.clone()));
                }
                if let Some(e) = &opts.effort {
                    let _ = tx.send(Request::UseEffort(e.clone()));
                }
                let _ = tx.send(Request::Prompt(prompt.clone()));
            }
            Event::TextDelta(t) => out.push_str(&t),
            Event::Notice { text, .. } if !text.is_empty() => eprintln!("{text}"),
            Event::TurnEnd(_) => break,
            Event::Fatal(e) => {
                let _ = tx.send(Request::Shutdown);
                anyhow::bail!(e);
            }
            _ => {}
        }
    }
    println!("{}", out.trim_end());
    let _ = tx.send(Request::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    Ok(())
}

async fn real_main(opts: AppOpts) -> Result<()> {
    std::thread::spawn(claudew::ui::diff::warm);
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(&opts, msg_tx.clone())?;
    let wizard = opts.backend == BackendKind::Wizard;
    let mut app = App::new(opts, tx, msg_tx.clone());
    app.init_modal();
    app.load_status_line();
    // the header names wizard's version from the first frame, before the session answers
    if wizard && app.cfg.backend.is_empty() {
        if let Some(v) = wizard_version() {
            app.cfg.backend = format!("wizard {v}");
        }
    }
    let cwd = app.opts.cwd.clone();
    tokio::task::spawn_blocking(move || {
        let _ = msg_tx.send(Msg::Files(app::list_files(&cwd)));
    });

    let mut guard = TermGuard::enter(TermOptions {
        focus_events: true,
        ..TermOptions::default()
    })
    .context("could not set up the terminal")?;
    // the cursor is never asked for once the input reader owns stdin
    let mut terminal = ratatui::Terminal::new(claudew::term::Quiet::new(
        ratatui::backend::CrosstermBackend::new(std::io::stdout()),
        false,
    ))?;
    let result = app::run(&mut app, &mut terminal, &mut guard, msg_rx).await;

    // Let wizard clean up its session before the process goes away.
    let _ = app.tx.send(Request::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    drop(terminal);
    guard.restore();
    print!("{}", app.epilogue());
    result
}

/// `wizard --version`'s number, or nothing if it does not answer within a second.
fn wizard_version() -> Option<String> {
    let bin = ["WIZARD_BIN", "OPENW_WIZARD_BIN"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|b| !b.is_empty())
        .unwrap_or_else(|| "wizard".into());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let out = std::process::Command::new(bin)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        let _ = tx.send(out);
    });
    let out = rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let v = text.split_whitespace().last()?.to_string();
    v.chars().next()?.is_ascii_digit().then_some(v)
}

fn main() -> ExitCode {
    // the shared wizard backend reads the old name, OPENW_WIZARD_BIN
    if let Some(bin) = std::env::var_os("CLAUDEW_WIZARD_BIN") {
        std::env::set_var("OPENW_WIZARD_BIN", bin);
    }
    let (opts, single) = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run((o, s))) => (*o, s),
        Ok(Parsed::Exit(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wizard-ui-claude: {e}");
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
            eprintln!("wizard-ui-claude: {e}");
            return ExitCode::FAILURE;
        }
    };
    let res = match single {
        Some(p) => rt.block_on(single_mode(opts, p)),
        None => rt.block_on(real_main(opts)),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wizard-ui-claude: {e:#}");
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
        let Ok(Parsed::Run((o, single))) = parse_args(args(&[
            "-c", "--model", "a/b", "--effort", "high", "fix", "the", "bug",
        ])) else {
            panic!("did not parse")
        };
        assert!(o.continue_latest && single.is_none());
        assert_eq!(o.model.as_deref(), Some("a/b"));
        assert_eq!(o.effort.as_deref(), Some("high"));
        assert_eq!(o.prompts, ["fix the bug"]);
        let Ok(Parsed::Run((o, single))) =
            parse_args(args(&["--permission-mode=plan", "-p", "hi"]))
        else {
            panic!()
        };
        assert!(o.plan);
        assert_eq!(single.as_deref(), Some("hi"));
    }

    #[test]
    fn resume_takes_an_id_or_means_the_latest() {
        let Ok(Parsed::Run((o, _))) = parse_args(args(&["-r", "0123456789abcdef"])) else {
            panic!()
        };
        assert_eq!(o.resume.as_deref(), Some("0123456789abcdef"));
        let Ok(Parsed::Run((o, _))) = parse_args(args(&["--resume"])) else {
            panic!()
        };
        assert!(o.continue_latest && o.resume.is_none());
    }

    #[test]
    fn version_help_and_refusals() {
        assert!(
            matches!(parse_args(args(&["--version"])), Ok(Parsed::Exit(s)) if s.starts_with("wizard-ui-claude "))
        );
        assert!(matches!(parse_args(args(&["--help"])), Ok(Parsed::Exit(_))));
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--model"])).is_err());
        assert!(parse_args(args(&["--theme", "sepia"])).is_err());
    }
}

// OWNER: shared (arguments, runtime, terminal guard)
//! `grokw`: Grok Build's terminal UI on the wizard backend.

use std::process::ExitCode;
use std::time::Duration;

use agent_core::flags::{self, Extra, Look};
use agent_core::Request;
use anyhow::{Context, Result};
use grokw::app::{self, App, AppOpts, Msg};
use grokw::term::TermGuard;
use tokio::sync::mpsc::unbounded_channel;

const LOOK: Look = Look {
    name: "wizard-ui-grok",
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
    extras: &[
        Extra {
            flag: "--no-alt-screen",
            value: None,
            help: "Draw in the normal screen, and leave the last frame in the scrollback",
        },
        Extra {
            flag: "--minimal",
            value: None,
            help: "A few live rows at the bottom; finished blocks go to the terminal's scrollback",
        },
    ],
    aliases: &[],
    // Grok's own flags for what wizard already does
    ignored: &[
        "--always-approve",
        "--fullscreen",
        "--oauth",
        "--debug",
        "--verbatim",
        "--no-plan",
        "--no-subagents",
        "--disable-web-search",
    ],
    ignored_value: &[],
    // Grok has these and a clone on wizard cannot honour them
    refused: &[
        "-w",
        "--worktree",
        "--worktree-ref",
        "--ref",
        "-s",
        "--session-id",
        "--agent",
        "--agents",
        "--allow",
        "--deny",
        "--tools",
        "--disallowed-tools",
        "--sandbox",
        "--fork-session",
        "--restore-code",
        "--json-schema",
        "--output-format",
        "--prompt-file",
        "--prompt-json",
        "--system-prompt-override",
        "--rules",
    ],
    env: "  GROKW_BACKEND=mock   Scripted backend, no model calls
  GROKW_STATE_DIR      Where prompt history and the tip cursor are kept
  GROKW_WIZARD_BIN     Path to the wizard binary
",
};

type Parsed = flags::Parsed<(Box<AppOpts>, Option<String>)>;

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    flags::parse(&LOOK, args)?.build(|f| {
        let task = f.task();
        if f.print && task.is_none() {
            return Err("--print needs a prompt".into());
        }
        let mock = std::env::var("GROKW_BACKEND").is_ok_and(|v| v == "mock");
        let o = AppOpts {
            cwd: f.cwd()?,
            // a bare --resume is the latest session; this look has no picker
            continue_latest: f.continue_latest || f.resume_bare,
            resume: f.resume.clone(),
            model: f.model.clone(),
            effort: f.effort.clone(),
            plan: f.plan,
            prompts: if f.print {
                Vec::new()
            } else {
                task.clone().into_iter().collect()
            },
            mock,
            state_dir: flags::state_dir("GROKW_STATE_DIR", "grokw", mock),
            screen: if f.has("--minimal") {
                grokw::term::ScreenMode::Minimal
            } else if f.has("--no-alt-screen") {
                grokw::term::ScreenMode::Inline
            } else {
                grokw::term::ScreenMode::Fullscreen
            },
            ..AppOpts::default()
        };
        Ok((Box::new(o), f.print.then(|| task.unwrap_or_default())))
    })
}

/// `-p`: send the prompt, print what the model said, exit. Tool calls run inside wizard.
async fn single_mode(opts: AppOpts, prompt: String) -> Result<()> {
    use agent_core::Event;
    let (msg_tx, mut msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(opts.cwd.clone(), opts.resume.clone(), opts.mock, msg_tx)?;
    let mut sent = false;
    let mut out = String::new();
    while let Some(Msg::Backend(ev)) = msg_rx.recv().await {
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
    std::thread::spawn(grokw::ui::syntax::warm);
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(
        opts.cwd.clone(),
        opts.resume.clone(),
        opts.mock,
        msg_tx.clone(),
    )?;
    let mut app = App::new(opts, tx, msg_tx.clone());
    if app.opts.screen == grokw::term::ScreenMode::Minimal {
        // no welcome screen, and the colours are the terminal's own
        app.screen = app::Screen::Session;
        app.theme = grokw::theme::Theme::terminal();
    }
    app.home.warnings = grokw::ui::welcome::probe_warnings();
    app.branch = tuikit::git::head(&app.opts.cwd).map(|h| h.name().to_string());
    let cwd = app.opts.cwd.clone();
    let files_tx = msg_tx.clone();
    tokio::task::spawn_blocking(move || {
        let _ = files_tx.send(Msg::Files(app::list_files(&cwd)));
    });

    let mut guard = TermGuard::enter(app.opts.screen).context("could not set up the terminal")?;
    let mut terminal = guard.terminal()?;
    let result = app::run(&mut app, &mut terminal, &mut guard, msg_rx).await;

    // Let wizard clean up its session before the process goes away.
    let _ = app.tx.send(Request::Shutdown);
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    drop(terminal);
    guard.restore();
    let w = crossterm::terminal::size().map_or(app.size.0, |s| s.0);
    print!("{}", app.epilogue(w));
    result
}

fn main() -> ExitCode {
    // the shared wizard backend reads the old name, OPENW_WIZARD_BIN
    if let Some(bin) = std::env::var_os("GROKW_WIZARD_BIN") {
        std::env::set_var("OPENW_WIZARD_BIN", bin);
    }
    let (opts, single) = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run((o, s))) => (*o, s),
        Ok(Parsed::Exit(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wizard-ui-grok: {e}");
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
            eprintln!("wizard-ui-grok: {e}");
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
            eprintln!("wizard-ui-grok: {e:#}");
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
            "-c", "-m", "a/b", "--effort", "high", "fix", "the", "bug",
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
    fn screen_modes_parse() {
        use grokw::term::ScreenMode;
        let mode = |a: &[&str]| match parse_args(args(a)) {
            Ok(Parsed::Run((o, _))) => o.screen,
            _ => panic!("did not parse"),
        };
        assert_eq!(mode(&[]), ScreenMode::Fullscreen);
        assert_eq!(mode(&["--no-alt-screen"]), ScreenMode::Inline);
        assert_eq!(mode(&["--minimal"]), ScreenMode::Minimal);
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
            matches!(parse_args(args(&["--version"])), Ok(Parsed::Exit(s)) if s.starts_with("wizard-ui-grok "))
        );
        assert!(matches!(parse_args(args(&["--help"])), Ok(Parsed::Exit(_))));
        assert!(parse_args(args(&["--worktree"])).is_err());
        assert!(parse_args(args(&["--worktree=x"])).is_err());
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(parse_args(args(&["--model"])).is_err());
    }
}

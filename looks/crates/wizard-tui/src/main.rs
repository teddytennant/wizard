//! `wizard-tui`: Wizard in the terminal's own scrollback.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::flags::{self, Extra, Look};
use agent_core::{Backend, BackendHandle, Request};
use tokio::sync::mpsc::unbounded_channel;
use wizard_tui::app::App;
use wizard_tui::run::{self, Msg};
use wizard_tui::termcap::Caps;

const LOOK: Look = Look {
    name: "wizard-tui",
    takes: &[
        "--prompt",
        "--resume",
        "--model",
        "--cwd",
        "--permission-mode",
    ],
    extras: &[
        Extra {
            flag: "--inline",
            value: None,
            help: "Draw inline above the shell instead of on the whole screen",
        },
        // the TUI runs this in a Rex split
        Extra {
            flag: "--follow",
            value: Some("SOCKET"),
            help: "",
        },
    ],
    aliases: &[],
    ignored: &[],
    ignored_value: &[],
    refused: &[],
    env: "  WIZARD_TUI_BACKEND=mock   Scripted backend, no model calls
  WIZARD_TUI_WIZARD_BIN     The wizard binary to run as `wizard acp`
  WIZARD_REDUCED_MOTION=1   Nothing moves
  NO_COLOR=1                No color, the glyphs still say everything
",
};

/// A setting of this look: `WIZARD_TUI_<name>`, or `RUNEW_<name>` as the look was called before.
fn env(name: &str) -> Option<std::ffi::OsString> {
    ["WIZARD_TUI_", "RUNEW_"]
        .iter()
        .find_map(|prefix| std::env::var_os(format!("{prefix}{name}")).filter(|v| !v.is_empty()))
}

/// What reopens this session, in this look. Started by `wizard` (with `[ui] skin = "wizard"`),
/// `wizard --resume` comes back here; started on its own, it is this binary as it was typed.
/// With the session's id, since another window may have the project's latest one. `wizard lab tui` has sessions
/// of its own and says how in `WIZARD_TUI_RESUME`.
fn resume_command(by_wizard: bool, session: &str) -> String {
    if let Some(command) = env("RESUME") {
        return format!("{} {session}", command.to_string_lossy());
    }
    if by_wizard {
        return format!("wizard --resume {session}");
    }
    let me = std::env::args()
        .next()
        .unwrap_or_else(|| "wizard-tui".into());
    let path = std::path::Path::new(&me);
    // a name found on PATH is shown as the name, anything else as the path that ran
    let on_path = path.parent().is_some_and(|d| {
        std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|x| x == d))
    });
    let shown = if !me.contains('/') || on_path {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(me.clone())
    } else {
        me.clone()
    };
    format!("{shown} -r {session}")
}

struct Opts {
    cwd: PathBuf,
    /// Be the viewer of the TUI that listens here.
    follow: Option<PathBuf>,
    resume: Option<String>,
    model: Option<String>,
    prompt: Option<String>,
    mock: bool,
    inline: bool,
    /// `wizard` started this look (it names itself in the env it passes down).
    by_wizard: bool,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Result<Opts, String>, String> {
    let f = match flags::parse(&LOOK, args)? {
        flags::Parsed::Run(f) => f,
        flags::Parsed::Exit(text) => return Ok(Err(text)),
    };
    if f.resume_bare {
        return Err("--resume needs a session id".into());
    }
    Ok(Ok(Opts {
        cwd: f.cwd()?,
        follow: f.extra("--follow").map(PathBuf::from),
        resume: f.resume.clone(),
        model: f.model.clone(),
        prompt: f.task(),
        mock: env("BACKEND").is_some_and(|v| v == "mock"),
        inline: f.has("--inline") || env("INLINE").is_some_and(|v| v != "0"),
        // wizard sets WIZARD_BIN when it starts a look; a person sets only the look's own variable
        by_wizard: std::env::var_os("WIZARD_BIN").is_some_and(|b| !b.is_empty()),
    }))
}

fn state_dir() -> Option<PathBuf> {
    if let Some(d) = env("STATE_DIR") {
        return Some(PathBuf::from(d));
    }
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    let dir = base.join("wizard-tui");
    // what this look kept while it was called rune comes along
    let old = base.join("rune");
    if !dir.exists() && old.is_dir() {
        let _ = std::fs::rename(old, &dir);
    }
    Some(dir)
}

async fn real_main(o: Opts) -> anyhow::Result<()> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        anyhow::bail!("this needs a terminal; for scripts use `wizard -p`");
    }
    let BackendHandle { tx, mut rx } = if o.mock {
        agent_core::mock::MockBackend::spawn(o.cwd.clone(), o.resume.clone())?
    } else {
        backend_wizard::WizardBackend::spawn_with(o.cwd.clone(), o.resume.clone(), true)?
    };
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    #[cfg(unix)]
    run::watch_job_signals(msg_tx.clone());
    let fwd_tx = msg_tx.clone();
    // WIZARD_TUI_LOG=file: every backend event, one per line, for a bug report
    let mut log = env("LOG").filter(|p| !p.is_empty()).and_then(|p| {
        #[cfg(unix)]
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut open = std::fs::OpenOptions::new();
        #[cfg(unix)]
        open.mode(0o600);
        let f = open.create(true).append(true).open(p).ok()?;
        // the whole session is in it, and one that was there can be open to others
        #[cfg(unix)]
        f.set_permissions(PermissionsExt::from_mode(0o600)).ok()?;
        Some(f)
    });
    let fwd = tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let Some(f) = log.as_mut() {
                use std::io::Write;
                let _ = writeln!(f, "{ev:?}");
            }
            if fwd_tx.send(Msg::Backend(Box::new(ev))).is_err() {
                break;
            }
        }
    });
    let caps = Caps::from_env();
    let mut app = App::new(caps, o.cwd.clone(), tx.clone());
    app.fullscreen = !o.inline;
    app.hold = o.resume.as_ref().map(|_| wizard_tui::app::Hold::Start);
    if o.resume.is_some() || o.prompt.is_some() {
        app.splash.off();
    }
    if !o.mock || env("STATE_DIR").is_some() {
        if let Some(d) = state_dir() {
            app.load_history(d.join("history.jsonl"));
            app.kept = wizard_tui::kept::Kept::new(d.join("edits"));
            app.feel = wizard_tui::app::FeelState::load(d.join("feel.json"));
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let config = agent_core::home::dir_in(&home).join("config.toml");
            let on = wizard_tui::modal::starts_on(&config, &home, &o.cwd);
            app.vim.set_enabled(on);
            app.vim_config = Some(config);
            app.load_status_line(&home);
        }
    }
    if let Some(m) = &o.model {
        let _ = tx.send(Request::UseModel(m.clone()));
    }
    app.version = if o.mock {
        String::new()
    } else {
        wizard_version().unwrap_or_default()
    };
    // the line under the hat, only when the hat will be drawn: news is said once, so a
    // resumed session or a one-shot prompt must not use it up
    let hat = !o.mock
        && app.fullscreen
        && o.resume.is_none()
        && o.prompt.is_none()
        && wizard_tui::splash::enabled(app.vim_config.as_deref());
    if hat {
        if let Some(d) = state_dir() {
            app.news = wizard_tui::news::once(&d, &app.version);
        }
        if app.news.is_none() {
            let _ = tx.send(Request::ListSessions);
        }
    }
    app.commit_header();
    if let Some(plan) = agent_core::handed_plan() {
        app.quiet_command(plan);
    }
    if let Some(p) = o.prompt {
        // behind the plan command, when there is one
        app.submit(p);
    }
    let result = run::run(&mut app, msg_tx, msg_rx).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    // whatever wizard left running (a tool in a group of its own) goes with us
    agent_core::procs::kill_all();
    if app.switch_to.is_none() && !app.session_id.is_empty() && app.spoken && !o.mock {
        println!(
            "\x1b[2mresume with  {}\x1b[0m",
            resume_command(o.by_wizard, &app.session_id)
        );
    }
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
    let out = rx.recv_timeout(Duration::from_secs(1)).ok()?.ok()?;
    let v = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .last()?
        .to_string();
    v.chars().next()?.is_ascii_digit().then_some(v)
}

fn main() -> ExitCode {
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--rex-reference")) {
        return match wizard_tui::reference::send(&std::env::args().skip(2).collect::<Vec<_>>()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    // Before the runtime: it edits the environment, and `wizard` may be dead already.
    agent_core::home::settle();
    agent_core::parent::exit_with_parent();
    if let Some(bin) = env("WIZARD_BIN") {
        std::env::set_var("OPENW_WIZARD_BIN", bin);
    }
    let o = match parse(std::env::args().skip(1)) {
        Ok(Ok(o)) => o,
        Ok(Err(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wizard-tui: {e}");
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
            eprintln!("wizard-tui: {e}");
            return ExitCode::FAILURE;
        }
    };
    let done = match &o.follow {
        #[cfg(windows)]
        Some(_) => Err(anyhow::anyhow!("--follow is not there on Windows")),
        #[cfg(unix)]
        Some(socket) => rt.block_on(wizard_tui::pop::follow(socket)),
        None => rt.block_on(real_main(o)),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wizard-tui: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_way_back_names_this_session() {
        assert_eq!(resume_command(true, "s1"), "wizard --resume s1");
        assert!(resume_command(false, "2026-11-28T17-13-54").ends_with(" -r 2026-11-28T17-13-54"));
    }

    #[test]
    fn flags_and_a_prompt() {
        let o = parse(args(&["-m", "x/y", "fix", "it"])).unwrap().unwrap();
        assert_eq!(o.model.as_deref(), Some("x/y"));
        assert_eq!(o.prompt.as_deref(), Some("fix it"));
        assert!(parse(args(&["--bogus"])).is_err());
        assert!(matches!(parse(args(&["--help"])), Ok(Err(_))));
    }
}

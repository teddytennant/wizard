//! `wizard-ui-rune`: Wizard in the terminal's own scrollback.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use agent_core::{Backend, BackendHandle, Request};
use runew::app::App;
use runew::run::{self, Msg};
use runew::termcap::Caps;
use tokio::sync::mpsc::unbounded_channel;

const HELP: &str = "wizard-ui-rune: Wizard in the terminal's own scrollback

Usage: wizard-ui-rune [OPTIONS] [PROMPT]

Options:
      --cwd <DIR>        Working directory
      --inline           Draw inline above the shell instead of on the whole screen
  -r, --resume <ID>      Resume a session
  -m, --model <MODEL>    Model id, as /model lists them
  -h, --help             Print help
  -V, --version          Print version

Environment:
  RUNEW_BACKEND=mock        Scripted backend, no model calls
  RUNEW_WIZARD_BIN          The wizard binary to run as `wizard acp`
  WIZARD_REDUCED_MOTION=1   Nothing moves
  NO_COLOR=1                No color, the glyphs still say everything
";

/// What reopens this session, in this look. Started by `wizard` (with `[ui] skin = "rune"`),
/// `wizard --resume` comes back here with the newest session of the project; started on its
/// own, it is this binary as it was typed, with the session's id.
fn resume_command(by_wizard: bool, session: &str) -> String {
    if by_wizard {
        return "wizard --resume".to_string();
    }
    let me = std::env::args()
        .next()
        .unwrap_or_else(|| "wizard-ui-rune".into());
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
    /// Be the viewer of the rune that listens here.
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
    let mut cwd = None;
    let mut follow = None;
    let mut resume = None;
    let mut model = None;
    let mut inline_mode =
        std::env::var_os("RUNEW_INLINE").is_some_and(|v| !v.is_empty() && v != "0");
    let mut words = Vec::new();
    let mut it = args.into_iter();
    let mut rest = false;
    while let Some(a) = it.next() {
        if rest || !a.starts_with('-') || a == "-" {
            words.push(a);
            continue;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or(format!("{name} needs a value"))
        };
        match flag.as_str() {
            "-h" | "--help" => return Ok(Err(HELP.to_string())),
            "-V" | "--version" => {
                return Ok(Err(format!("wizard-ui-rune {}", env!("CARGO_PKG_VERSION"))))
            }
            "--cwd" => cwd = Some(PathBuf::from(value("--cwd")?)),
            "--inline" => inline_mode = true,
            // not in the help: rune runs this in a Rex split
            "--follow" => follow = Some(PathBuf::from(value("--follow")?)),
            "-r" | "--resume" => resume = Some(value("--resume")?),
            "-m" | "--model" => model = Some(value("--model")?),
            "--" => rest = true,
            f => return Err(format!("unknown option {f}\n\n{HELP}")),
        }
    }
    let cwd = match cwd {
        Some(c) => std::path::absolute(&c).map_err(|e| format!("bad directory: {e}"))?,
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    if !cwd.is_dir() {
        return Err(format!("not a directory: {}", cwd.display()));
    }
    Ok(Ok(Opts {
        cwd,
        follow,
        resume,
        model,
        prompt: (!words.is_empty()).then(|| words.join(" ")),
        mock: std::env::var("RUNEW_BACKEND").as_deref() == Ok("mock"),
        inline: inline_mode,
        // wizard sets every look's variable when it starts one; a person sets only this one
        by_wizard: ["RUNEW_WIZARD_BIN", "CLAUDEW_WIZARD_BIN"]
            .iter()
            .all(|k| std::env::var_os(k).is_some_and(|b| !b.is_empty())),
    }))
}

fn state_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("RUNEW_STATE_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(|s| PathBuf::from(s).join("rune"))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/rune")))
}

async fn real_main(o: Opts) -> anyhow::Result<()> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        anyhow::bail!("rune draws in a terminal; for scripts use `wizard -p`");
    }
    let BackendHandle { tx, mut rx } = if o.mock {
        agent_core::mock::MockBackend::spawn(o.cwd.clone(), o.resume.clone())?
    } else {
        backend_wizard::WizardBackend::spawn_with(o.cwd.clone(), o.resume.clone(), true, true)?
    };
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    run::watch_job_signals(msg_tx.clone());
    let fwd_tx = msg_tx.clone();
    // RUNEW_LOG=file: every backend event, one per line, for a bug report
    let mut log = std::env::var_os("RUNEW_LOG")
        .filter(|p| !p.is_empty())
        .and_then(|p| {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(p)
                .ok()?;
            // the whole session is in it, and one that was there can be open to others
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
    app.hold = o.resume.as_ref().map(|_| runew::app::Hold::Start);
    if !o.mock || std::env::var_os("RUNEW_STATE_DIR").is_some() {
        if let Some(d) = state_dir() {
            app.load_history(d.join("history.jsonl"));
            app.kept = runew::kept::Kept::new(d.join("edits"));
            app.feel = runew::app::FeelState::load(d.join("feel.json"));
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let config = std::env::var_os("WIZARD_HOME")
                .filter(|d| !d.is_empty())
                .map_or_else(|| home.join(".wizard"), PathBuf::from)
                .join("config.toml");
            let on = runew::modal::starts_on(&config, &home, &o.cwd);
            app.vim.set_enabled(on);
            app.vim_config = Some(config);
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
    let bin = std::env::var_os("OPENW_WIZARD_BIN")
        .filter(|b| !b.is_empty())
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
    if let Some(bin) = std::env::var_os("RUNEW_WIZARD_BIN").filter(|b| !b.is_empty()) {
        std::env::set_var("OPENW_WIZARD_BIN", bin);
    }
    let o = match parse(std::env::args().skip(1)) {
        Ok(Ok(o)) => o,
        Ok(Err(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("wizard-ui-rune: {e}");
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
            eprintln!("wizard-ui-rune: {e}");
            return ExitCode::FAILURE;
        }
    };
    let done = match &o.follow {
        Some(socket) => rt.block_on(runew::pop::follow(socket)),
        None => rt.block_on(real_main(o)),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wizard-ui-rune: {e:#}");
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
        assert_eq!(resume_command(true, "s1"), "wizard --resume");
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

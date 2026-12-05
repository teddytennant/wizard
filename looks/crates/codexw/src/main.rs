// OWNER: shared (arguments, runtime, terminal setup and teardown)
//! `codexw`: the OpenAI Codex CLI terminal UI (0.174.0-alpha.6) on the wizard backend.

use std::io::{BufWriter, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use agent_core::Request;
use agent_core::flags::{self, Extra, Look};
use anyhow::{Context, Result, bail};
use codexw::app::{self, App, AppOpts, Msg};
use codexw::style::{ColorLevel, Palette, set_palette};
use codexw::term::alt_screen::{AltScreenMode, TranscriptMode, determine_alt_screen_mode};
use codexw::term::{capabilities, modes, probe};
use ratatui::layout::{Position, Size};
use tokio::sync::mpsc::unbounded_channel;
use tuikit::input::Input;
use tuikit::term::EventPump;

const LOOK: Look = Look {
    name: "wizard-ui-codex",
    takes: &[
        "--prompt",
        "--continue",
        "--resume",
        "--model",
        "--cwd",
        "--permission-mode",
    ],
    extras: &[
        Extra {
            flag: "--config",
            value: Some("KEY=VALUE"),
            help: "Override `model=\"...\"`, `tui.status_line=[]`, `tui.alternate_screen=auto|always|never` or `tui.fullscreen_transcript=true|false` (also -c KEY=VALUE)",
        },
        Extra {
            flag: "--no-alt-screen",
            value: None,
            help: "Keep the chat inline, in the terminal's scrollback",
        },
        Extra {
            flag: "--last",
            value: None,
            help: "With `resume`: the most recent session, no picker",
        },
        Extra {
            flag: "--sandbox",
            value: Some("MODE"),
            help: "Accepted; wizard has no sandbox and runs with danger-full-access",
        },
        Extra {
            flag: "--ask-for-approval",
            value: Some("POLICY"),
            help: "Accepted; wizard never asks for approval",
        },
    ],
    aliases: &[("-s", "--sandbox"), ("-a", "--ask-for-approval")],
    ignored: &["--dangerously-bypass-approvals-and-sandbox", "--all"],
    ignored_value: &[],
    // Codex has these and wizard cannot back them: named rather than silently ignored
    refused: &[
        "--enable",
        "--disable",
        "--remote",
        "--remote-auth-token-env",
        "--strict-config",
        "-i",
        "--image",
        "--oss",
        "--local-provider",
        "--profile",
        "--approve-for-me",
        "--dangerously-bypass-hook-trust",
        "--add-dir",
        "--search",
    ],
    env: "  CODEXW_BACKEND=mock   Scripted backend, no model calls
  CODEXW_WIZARD_BIN     Path to the wizard binary
  CODEXW_STATE_DIR      Where prompt history is kept (default $XDG_STATE_HOME/codexw)

Full screen by default: the chat owns the alternate screen and scrolls its own transcript (wheel,
PgUp/PgDn, Ctrl+Home/Ctrl+End, Esc back to the bottom). `alternate_screen = \"never\"` in
~/.config/codexw/config.toml also keeps it inline; `auto` stays inline for Terminal.app over SSH.
",
};

type Parsed = flags::Parsed<Box<AppOpts>>;

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    flags::parse(&LOOK, args)?.build(|f| {
        for (flag, allowed) in [
            (
                "--sandbox",
                &["read-only", "workspace-write", "danger-full-access"][..],
            ),
            (
                "--ask-for-approval",
                &["untrusted", "on-request", "never"][..],
            ),
        ] {
            if let Some(v) = f.extra(flag).filter(|v| !allowed.contains(v)) {
                return Err(format!("invalid value '{v}' for '{flag}'"));
            }
        }
        let mut o = AppOpts {
            cwd: f.cwd()?,
            model: f.model.clone(),
            resume: f.resume.clone(),
            resume_picker: f.resume_bare,
            resume_last: f.continue_latest || f.has("--last"),
            no_alt_screen: f.has("--no-alt-screen"),
            mock: std::env::var("CODEXW_BACKEND").is_ok_and(|v| v == "mock"),
            // Test knob: pin the composer placeholder (0 to 7) so screenshots are repeatable.
            placeholder: std::env::var("CODEXW_PLACEHOLDER")
                .ok()
                .and_then(|s| s.parse().ok()),
            ..AppOpts::default()
        };
        for kv in f.extra_all("--config") {
            if let Some(m) = kv.strip_prefix("model=") {
                o.model = Some(m.trim_matches('"').to_string());
            } else if kv.replace(' ', "") == "tui.status_line=[]" {
                o.status_line_off = true;
            } else if let Some(v) = kv.strip_prefix("tui.alternate_screen=") {
                o.alt_screen_mode = Some(AltScreenMode::parse(v).ok_or_else(|| {
                format!(
                    "invalid value '{v}' for 'tui.alternate_screen': expected auto, always or never"
                )
            })?);
            } else if let Some(v) = kv.strip_prefix("tui.fullscreen_transcript=") {
                o.fullscreen_transcript = Some(parse_bool(v).ok_or_else(|| {
                format!(
                    "invalid value '{v}' for 'tui.fullscreen_transcript': expected true or false"
                )
            })?);
            }
        }
        // `wizard-ui-codex resume [SESSION_ID] [PROMPT]`
        let mut words = f.words.clone();
        if words.first().is_some_and(|w| w == "resume") {
            words.remove(0);
            if !o.resume_last && o.resume.is_none() {
                match words.is_empty() {
                    true => o.resume_picker = true,
                    false => o.resume = Some(words.remove(0)),
                }
            }
        }
        o.prompt = f
            .prompt
            .clone()
            .or_else(|| (!words.is_empty()).then(|| words.join(" ")));
        Ok(Box::new(o))
    })
}

fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().trim_matches('"') {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The screen setting: `-c` first, then `~/.config/codexw/config.toml` (`alternate_screen`,
/// `fullscreen_transcript`, read under `[tui]` too, as Codex spells them), then the defaults
/// (`auto`, owned transcript on).
fn screen_settings(o: &AppOpts) -> (AltScreenMode, bool) {
    let file = std::env::var("HOME").ok().map(|h| codexw::config::path(&h));
    let read = |key: &str| file.as_deref().and_then(|p| codexw::config::get(p, key));
    let mode = o
        .alt_screen_mode
        .or_else(|| read("alternate_screen").and_then(|v| AltScreenMode::parse(&v)))
        .unwrap_or_default();
    let fullscreen = o
        .fullscreen_transcript
        .or_else(|| read("fullscreen_transcript").and_then(|v| parse_bool(&v)))
        .unwrap_or(true);
    (mode, fullscreen)
}

/// Codex `lib.rs`: the alternate screen per `determine_alt_screen_mode`, the transcript owned per
/// `TranscriptMode::resolve`. Returns `(alternate screen allowed, transcript owned)`.
fn resolve_screen(
    no_alt_screen: bool,
    mode: AltScreenMode,
    fullscreen_transcript: bool,
    prefer_inline_screen: bool,
) -> (bool, bool) {
    let use_alt = determine_alt_screen_mode(no_alt_screen, mode, prefer_inline_screen);
    (
        use_alt,
        TranscriptMode::resolve(fullscreen_transcript, use_alt).is_owned(),
    )
}

fn flush_stdin() {
    modes::flush_input();
}

async fn real_main(mut opts: AppOpts) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!("stdin is not a terminal");
    }
    if !std::io::stdout().is_terminal() {
        bail!("stdout is not a terminal");
    }
    let (msg_tx, msg_rx) = unbounded_channel::<Msg>();
    let (tx, fwd) = app::spawn_backend(
        opts.cwd.clone(),
        opts.resume.clone(),
        opts.mock,
        msg_tx.clone(),
    )?;

    let mut out = BufWriter::with_capacity(64 * 1024, std::io::stdout());
    modes::set_modes(&mut out).context("could not set up the terminal")?;
    modes::install_signal_restore();
    flush_stdin();
    let (mode, fullscreen) = screen_settings(&opts);
    // Only `auto` asks who the terminal is, and only over a direct SSH session.
    let identity = !opts.no_alt_screen
        && mode == AltScreenMode::Auto
        && capabilities::should_probe_inline_screen(&capabilities::process_env);
    let pr = probe::run(!modes::keyboard_enhancement_disabled(), identity);
    let (use_alt, owned) = resolve_screen(
        opts.no_alt_screen,
        mode,
        fullscreen,
        pr.prefer_inline_screen.unwrap_or(false),
    );
    opts.no_alt_screen = !use_alt;
    opts.owned_screen = owned;
    set_palette(Palette::new(pr.fg, pr.bg, ColorLevel::from_env()));
    let (w, h) = crossterm::terminal::size().context("could not read the terminal size")?;
    let cursor = pr.cursor.map_or(Position::new(0, 0), |(x, y)| {
        Position::new(x, y.min(h.saturating_sub(1)))
    });
    tuikit::status::keep_own_title();
    let _ = modes::set_title(
        &mut out,
        &opts
            .cwd
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
    );

    let mut app = App::new(opts, tx, out, Size::new(w, h), cursor);
    app.msg_tx = Some(msg_tx.clone());
    app.pane.composer.set_paste_burst(true);
    app.pane.composer.enable_history_persistence();
    let input = Input::spawn().context("could not read the terminal")?;
    app.input_ctl = Some(input.control());
    // Backend events reach the loop through `msg_rx`; the pump merges them with key events.
    let pump = EventPump::spawn_raw(input, Duration::ZERO, msg_rx);
    let result = app::run(&mut app, pump).await;

    app.finish_screen();
    let lines = app.exit_lines(std::io::stdout().is_terminal());
    let _ = app.tx.send(Request::Shutdown);
    drop(app);
    modes::restore_after_exit();
    let mut so = std::io::stdout();
    for l in lines {
        let _ = writeln!(so, "{l}");
    }
    let _ = so.flush();
    let _ = tokio::time::timeout(Duration::from_secs(3), fwd).await;
    result
}

fn main() -> ExitCode {
    // the shared wizard backend reads the old name, OPENW_WIZARD_BIN
    if let Some(bin) = std::env::var_os("CODEXW_WIZARD_BIN") {
        // SAFETY: the process is still one thread; the runtime starts below.
        unsafe { std::env::set_var("OPENW_WIZARD_BIN", bin) };
    }
    let opts = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run(o)) => *o,
        Ok(Parsed::Exit(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("error: {e}");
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
            eprintln!("wizard-ui-codex: {e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(real_main(opts)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ERROR: {e:#}");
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
        let Ok(Parsed::Run(o)) = parse_args(args(&["-m", "a/b", "--no-alt-screen", "hello"]))
        else {
            panic!("did not parse")
        };
        assert_eq!(o.model.as_deref(), Some("a/b"));
        assert!(o.no_alt_screen);
        assert_eq!(o.prompt.as_deref(), Some("hello"));
    }

    #[test]
    fn screen_overrides_parse() {
        let Ok(Parsed::Run(o)) = parse_args(args(&[
            "-c",
            "tui.alternate_screen=\"never\"",
            "-c",
            "tui.fullscreen_transcript=false",
        ])) else {
            panic!("did not parse")
        };
        assert_eq!(o.alt_screen_mode, Some(AltScreenMode::Never));
        assert_eq!(o.fullscreen_transcript, Some(false));
        assert!(parse_args(args(&["-c", "tui.alternate_screen=maybe"])).is_err());
        assert!(parse_args(args(&["-c", "tui.fullscreen_transcript=1"])).is_err());
    }

    #[test]
    fn the_screen_defaults_to_owned_and_flags_take_it_back() {
        // default: auto, nothing preferring inline
        assert_eq!(
            resolve_screen(false, AltScreenMode::Auto, true, false),
            (true, true)
        );
        // --no-alt-screen: inline, overlays included
        assert_eq!(
            resolve_screen(true, AltScreenMode::Always, true, false),
            (false, false)
        );
        // Terminal.app over SSH under auto
        assert_eq!(
            resolve_screen(false, AltScreenMode::Auto, true, true),
            (false, false)
        );
        assert_eq!(
            resolve_screen(false, AltScreenMode::Always, true, true),
            (true, true)
        );
        assert_eq!(
            resolve_screen(false, AltScreenMode::Never, true, false),
            (false, false)
        );
        // the 0.147 behaviour: inline chat, overlays on the alternate screen
        assert_eq!(
            resolve_screen(false, AltScreenMode::Auto, false, false),
            (true, false)
        );
    }

    #[test]
    fn resume_forms() {
        let Ok(Parsed::Run(o)) = parse_args(args(&["resume", "--last"])) else {
            panic!()
        };
        assert!(o.resume_last);
        let Ok(Parsed::Run(o)) = parse_args(args(&["resume", "abc", "go"])) else {
            panic!()
        };
        assert_eq!(o.resume.as_deref(), Some("abc"));
        assert_eq!(o.prompt.as_deref(), Some("go"));
        let Ok(Parsed::Run(o)) = parse_args(args(&["resume"])) else {
            panic!()
        };
        assert!(o.resume_picker);
    }

    #[test]
    fn version_help_and_errors() {
        assert!(
            matches!(parse_args(args(&["--version"])), Ok(Parsed::Exit(s)) if s.starts_with("wizard-ui-codex "))
        );
        assert!(matches!(parse_args(args(&["-h"])), Ok(Parsed::Exit(_))));
        assert!(parse_args(args(&["--bogus"])).is_err());
        assert!(
            parse_args(args(&["--oss"]))
                .unwrap_err()
                .contains("not supported by wizard")
        );
        assert!(parse_args(args(&["-m"])).is_err());
        assert!(parse_args(args(&["-s", "bad"])).is_err());
    }
}

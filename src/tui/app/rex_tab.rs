//! The Rex tab's name.
//!
//! Wizard reports itself to Rex as Prime Agent, for the logo (see
//! `program_status`). Rex then names the tab "Prime Agent" and ignores the
//! window title. So under Rex the window is renamed here: "Wizard" at first,
//! then the session's title each time it changes.
//!
//! The title comes from two places. The in-process TUI hands it over directly
//! ([`show`]). A look is a child process that reports to Rex itself, so its
//! title is read back from `rex events`, as the root status record Rex keeps
//! for this block. Both feed one worker thread, which makes every `rex` call:
//! nothing here waits on Rex from the UI.
//!
//! A tab that is split, or that the user named, is left alone, also when they
//! name it later: before each rename the label must still be the one this
//! wrote last, and if it is not this stops for good. On the way out the label
//! is emptied, so Rex names the tab again, if it is still this one's.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::program_status::{APP_NAME, is_wizard};
use crate::platform::process::ProcessGroupExt;

/// The tab's name before the session has one.
const DEFAULT: &str = "Wizard";
/// Longest name, in characters.
const NAME_CHARS: usize = 60;
/// What every `rex` call passes: never start a server, and give up quickly.
const OPTS: [&str; 3] = ["--autostart=false", "--timeout", "2s"];
/// How long a `rex` call gets before it is killed.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Set to `0` to leave the tab to Rex.
const ENV_OPT_OUT: &str = "WIZARD_REX_TAB";

/// What the worker shares with [`finish`], which may run on another thread
/// (a signal) while it is mid-call.
#[derive(Default)]
struct State {
    /// No more renames: the session is ending, or the user took the tab.
    stopped: bool,
    session: String,
    window: Option<String>,
    /// The label this wrote last.
    ours: Option<String>,
    events: Option<Child>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static TITLES: Mutex<Option<Sender<String>>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The process's surroundings, as far as the gate cares.
#[derive(Debug, Default, Clone)]
struct Surroundings {
    session: Option<String>,
    block: Option<String>,
    tmux: bool,
    opt_out: Option<String>,
    ttys: bool,
    rex: bool,
    /// Not `-p`, `--print`, `--prompt` or a subcommand.
    interactive: bool,
    /// The name reports go under is not Wizard's own.
    borrowed: bool,
}

/// The Rex session and block to name the tab of, when this should.
fn gate(s: &Surroundings) -> Option<(String, String)> {
    let session = s.session.clone().filter(|v| !v.is_empty())?;
    let block = s.block.clone().filter(|v| !v.is_empty())?;
    let on = !s.tmux
        && s.ttys
        && s.rex
        && s.interactive
        && s.borrowed
        && s.opt_out.as_deref() != Some("0");
    on.then_some((session, block))
}

/// Names the tab while it lives; puts the label back when dropped.
pub struct Tab(());

impl Tab {
    /// Start naming the tab, when this is an interactive session under Rex.
    pub fn start(cli: &crate::cli::Cli) -> Option<Self> {
        use std::io::IsTerminal;
        let env = |name| std::env::var(name).ok();
        let surroundings = Surroundings {
            session: env("REX_SESSION"),
            block: env("REX_BLOCK"),
            tmux: std::env::var_os("TMUX").is_some(),
            opt_out: env(ENV_OPT_OUT),
            ttys: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
            rex: crate::platform::host::on_path("rex"),
            interactive: cli.command.is_none()
                && cli.prompt.is_none()
                && !cli.claude.wants_print()
                && cli.claude.task.is_empty(),
            borrowed: !is_wizard(APP_NAME),
        };
        let (session, block) = gate(&surroundings)?;
        let (tx, rx) = channel();
        *TITLES.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        *state() = Some(State {
            session: session.clone(),
            ..State::default()
        });
        std::thread::Builder::new()
            .name("rex-tab".into())
            .spawn(move || work(&session, &block, tx, &rx))
            .ok()?;
        Some(Self(()))
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        finish();
    }
}

/// The session's title changed to `title`. Never waits.
pub(super) fn show(title: &str) {
    if let Some(tx) = TITLES.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send(title.to_string());
    }
}

/// Stop naming the tab, and put its label back if it is still this one's.
/// Safe to call more than once and from any thread; the process is about to
/// exit.
pub(crate) fn finish() {
    TITLES.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut guard = state();
    let Some(st) = guard.as_mut() else {
        return;
    };
    if std::mem::replace(&mut st.stopped, true) {
        return;
    }
    stop_events(st);
    if let (Some(window), Some(ours)) = (st.window.clone(), st.ours.take())
        && label(&st.session, &window).as_deref() == Some(ours.as_str())
    {
        rename(&st.session, &window, "");
    }
}

fn stop_events(st: &mut State) {
    if let Some(mut events) = st.events.take() {
        let _ = events.kill();
        let _ = events.wait();
    }
}

/// The worker: find the window, then rename it for every title that comes.
fn work(session: &str, block: &str, tx: Sender<String>, rx: &Receiver<String>) {
    let window = rex_json(&["block", "inspect", "-s", session, "--json", block])
        .and_then(|v| v["block"]["window_id"].as_str().map(str::to_string));
    let Some(window) = window else {
        return;
    };
    let alone = rex(&["block", "ls", "-s", session, "-w", &window]).is_some_and(|out| alone(&out));
    if !alone || !label(session, &window).is_some_and(|l| default_label(&l)) {
        return;
    }
    {
        let mut guard = state();
        let Some(st) = guard.as_mut().filter(|st| !st.stopped) else {
            return;
        };
        st.window = Some(window.clone());
        // `tx` goes to the events thread, so the titles end with [`finish`].
        st.events = watch(session, block, tx);
    }
    rename_to(&window, DEFAULT);
    // What a look reported before the events began.
    let records = rex_json(&[
        "block",
        "call",
        "-s",
        session,
        "-b",
        block,
        "program_status",
    ]);
    if let Some(title) = records.as_ref().and_then(root_title) {
        rename_to(&window, &name(&title));
    }
    while let Ok(title) = rx.recv() {
        if !rename_to(&window, &name(&title)) {
            return;
        }
    }
}

/// Rename `window` to `new`, unless the user has renamed it since this last
/// did. False once this has stopped.
fn rename_to(window: &str, new: &str) -> bool {
    let mut guard = state();
    let Some(st) = guard.as_mut().filter(|st| !st.stopped) else {
        return false;
    };
    if st.ours.as_deref() == Some(new) {
        return true;
    }
    if let Some(ours) = &st.ours {
        match label(&st.session, window) {
            // Rex did not answer: try again with the next title.
            None => return true,
            Some(now) if now != *ours => {
                // The user named the tab: it is theirs now.
                st.stopped = true;
                st.ours = None;
                stop_events(st);
                return false;
            }
            Some(_) => {}
        }
    }
    // A rename that failed leaves the label as it was, and `ours` with it.
    if rename(&st.session, window, new) {
        st.ours = Some(new.to_string());
    }
    true
}

/// `rex events`, with a thread that sends this block's titles to `tx`.
fn watch(session: &str, block: &str, tx: Sender<String>) -> Option<Child> {
    let mut cmd = Command::new("rex");
    cmd.args(["events", "-s", session, "--json", "--autostart=false"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .own_process_group();
    // A `kill -9` of this process runs no destructor: the kernel ends the
    // stream on Linux, and the reaper elsewhere.
    #[cfg(unix)]
    {
        use crate::platform::process::DieWithParentExt;
        cmd.die_with_parent(libc::SIGKILL);
    }
    let mut child = cmd.spawn().ok()?;
    crate::platform::process::reap_group_with(std::process::id(), child.id());
    let stdout = child.stdout.take()?;
    let block = block.to_string();
    let _ = std::thread::Builder::new()
        .name("rex-events".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if let Some(title) = event_title(&line, &block)
                    && tx.send(title).is_err()
                {
                    return;
                }
            }
        });
    Some(child)
}

/// The title in a `rex events --json` line, when it is a change to this
/// block's root status record under [`APP_NAME`].
fn event_title(line: &str, block: &str) -> Option<String> {
    if !line.contains("\"program_status_changed\"") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let said = &value["payload"]["event"]["payload"];
    if said["block_id"].as_str() != Some(block) || said["name"] != "program_status_changed" {
        return None;
    }
    let payload = &said["payload"];
    if !no_id(&payload["id"]) {
        return None;
    }
    record_title(&payload["record"])
}

/// The title of the root record in `rex block call ... program_status`.
fn root_title(value: &serde_json::Value) -> Option<String> {
    value["records"]
        .as_array()?
        .iter()
        .filter(|record| no_id(&record["id"]))
        .find_map(record_title)
}

/// A record's id is missing or empty on the root one.
fn no_id(id: &serde_json::Value) -> bool {
    match id {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.is_empty(),
        _ => false,
    }
}

fn record_title(record: &serde_json::Value) -> Option<String> {
    (record["app"].as_str() == Some(APP_NAME))
        .then(|| record["title"].as_str().unwrap_or_default().to_string())
}

/// The tab's name for a title: anything unprintable a space, trimmed, at most
/// [`NAME_CHARS`], and [`DEFAULT`] when nothing is left.
fn name(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| if printable(c) { c } else { ' ' })
        .collect();
    let name: String = clean.trim().chars().take(NAME_CHARS).collect();
    let name = name.trim_end();
    if name.is_empty() {
        DEFAULT.to_string()
    } else {
        name.to_string()
    }
}

/// Close to Python's `str.isprintable`: no controls, no whitespace but the
/// space, and no invisible formatting characters.
fn printable(c: char) -> bool {
    !(c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}'))
}

/// A label Rex made up, which the user has not changed: `Window 1a2b3c4d`.
fn default_label(label: &str) -> bool {
    label.strip_prefix("Window ").is_some_and(|id| {
        id.len() == 8
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// `rex block ls` of a window with this block alone in it: a heading and a row.
fn alone(out: &str) -> bool {
    out.trim().lines().count() == 2
}

fn label(session: &str, window: &str) -> Option<String> {
    rex_json(&["window", "ls", "-s", session, "--json"])?["windows"]
        .as_array()?
        .iter()
        .find(|w| w["window_id"].as_str() == Some(window))
        .and_then(|w| w["label"].as_str().map(str::to_string))
}

fn rename(session: &str, window: &str, label: &str) -> bool {
    // `--` so a title that starts with `-` is not read as a flag.
    rex(&["window", "rename", "-s", session, "--", window, label]).is_some()
}

fn rex_json(args: &[&str]) -> Option<serde_json::Value> {
    let out = rex(args)?;
    out.trim_start()
        .starts_with('{')
        .then(|| serde_json::from_str(&out).ok())?
}

/// Run `rex` with `args` and [`OPTS`]: its output when it succeeds within
/// [`CALL_TIMEOUT`], `None` otherwise.
fn rex(args: &[&str]) -> Option<String> {
    let (head, tail) = args.split_at(args.len().min(2));
    let mut child = Command::new("rex")
        .args(head)
        .args(OPTS)
        .args(tail)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });
    let deadline = Instant::now() + CALL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().ok()?;
    status.filter(|s| s.success()).map(|_| out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rex_tab() -> Surroundings {
        Surroundings {
            session: Some("main".into()),
            block: Some("b1".into()),
            tmux: false,
            opt_out: None,
            ttys: true,
            rex: true,
            interactive: true,
            borrowed: true,
        }
    }

    #[test]
    fn the_tab_is_named_only_for_an_interactive_session_under_rex() {
        assert_eq!(gate(&rex_tab()), Some(("main".into(), "b1".into())));
        assert_eq!(
            gate(&Surroundings {
                opt_out: Some("1".into()),
                ..rex_tab()
            }),
            Some(("main".into(), "b1".into()))
        );
        let off: [fn(&mut Surroundings); 9] = [
            |s| s.session = None,
            |s| s.block = Some(String::new()),
            |s| s.tmux = true,
            |s| s.opt_out = Some("0".into()),
            |s| s.ttys = false,
            |s| s.rex = false,
            |s| s.interactive = false,
            |s| s.borrowed = false,
            |s| s.block = None,
        ];
        for (i, change) in off.iter().enumerate() {
            let mut s = rex_tab();
            change(&mut s);
            assert_eq!(gate(&s), None, "case {i}");
        }
    }

    #[test]
    fn a_title_becomes_a_short_printable_name() {
        assert_eq!(name("fix the parser"), "fix the parser");
        assert_eq!(name("  fix\tthe\nparser\x1b "), "fix the parser");
        assert_eq!(name("a\u{200b}b\u{7f}c"), "a b c");
        assert_eq!(name(""), "Wizard");
        assert_eq!(name(" \n\t\u{feff} "), "Wizard");
        assert_eq!(name(&"🧙".repeat(80)), "🧙".repeat(60));
        assert_eq!(name(&format!("{} b", "a".repeat(59))), "a".repeat(59));
        assert_eq!(name("é ünïcode 名前"), "é ünïcode 名前");
    }

    #[test]
    fn only_a_label_rex_made_up_is_a_default() {
        assert!(default_label("Window 0a1b2c3d"));
        assert!(!default_label("Window 0A1B2C3D"));
        assert!(!default_label("Window 0a1b2c3"));
        assert!(!default_label("Window 0a1b2c3d4"));
        assert!(!default_label("Window 0a1b2c3g"));
        assert!(!default_label(" Window 0a1b2c3d"));
        assert!(!default_label("Wizard"));
        assert!(!default_label(""));
    }

    #[test]
    fn a_window_is_alone_with_a_heading_and_one_row() {
        assert!(alone("ID  TITLE\nb1  fish\n"));
        assert!(!alone("ID  TITLE\nb1  fish\nb2  vim\n"));
        assert!(!alone("ID  TITLE\n"));
        assert!(!alone(""));
    }

    fn event(block: &str, id: Option<&str>, app: &str, title: Option<&str>) -> String {
        let mut record = serde_json::json!({ "app": app, "state": "working" });
        if let Some(title) = title {
            record["title"] = title.into();
        }
        let mut payload = serde_json::json!({ "record": record });
        if let Some(id) = id {
            payload["id"] = id.into();
        }
        serde_json::json!({
            "type": "event",
            "payload": { "event": { "name": "block_event", "payload": {
                "block_id": block,
                "name": "program_status_changed",
                "payload": payload,
            }}}
        })
        .to_string()
    }

    #[test]
    fn an_event_line_gives_this_blocks_root_title() {
        let line = event("b1", None, APP_NAME, Some("fix it"));
        assert_eq!(event_title(&line, "b1").as_deref(), Some("fix it"));
        assert_eq!(event_title(&line, "b2"), None);
        let line = event("b1", Some(""), APP_NAME, None);
        assert_eq!(event_title(&line, "b1").as_deref(), Some(""));
        assert_eq!(
            event_title(&event("b1", Some("sub-1"), APP_NAME, Some("x")), "b1"),
            None
        );
        assert_eq!(
            event_title(&event("b1", None, "claude", Some("x")), "b1"),
            None
        );
        assert_eq!(event_title("{\"type\":\"block_created\"}", "b1"), None);
        assert_eq!(
            event_title("not json \"program_status_changed\"", "b1"),
            None
        );
    }

    #[test]
    fn the_root_record_is_the_one_without_an_id() {
        let value = serde_json::json!({ "records": [
            { "id": "sub", "app": APP_NAME, "title": "a subagent" },
            { "app": "other", "title": "someone else" },
            { "app": APP_NAME, "title": "the session" },
        ]});
        assert_eq!(root_title(&value).as_deref(), Some("the session"));
        assert_eq!(root_title(&serde_json::json!({})), None);
    }

    #[test]
    fn nothing_happens_before_the_tab_is_started() {
        show("fix it");
        finish();
        assert!(state().is_none());
    }
}

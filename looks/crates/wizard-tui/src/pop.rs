//! ctrl+o in Rex: the session in a split beside the TUI, as it happens.
//!
//! The split runs itself again, as a viewer. It is fed over a socket that only the user can
//! reach and nothing of the session is written to disk. It says how wide it is, so the session
//! is laid out for it, and it ends when the TUI does. Not on Windows, which has no such socket:
//! there ctrl+o shows it in place.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::style::{Color, Modifier, Style};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tuikit::term::{Event as TermEvent, EventPump, TermGuard};

use crate::app::App;
use crate::run::Msg;
use crate::text::{Join, Line, Span};
use crate::view::{State, View};

/// The least time between two updates.
const EVERY: Duration = Duration::from_millis(250);
/// How long `rex` and the viewer can take to open the split.
const OPEN_WITHIN: Duration = Duration::from_secs(10);

type Key = ((usize, usize, usize), usize, State);

/// A viewer that is connected.
pub struct Pop {
    tx: UnboundedSender<String>,
    /// An update is on its way. The next one waits for it, so a viewer that does not read
    /// costs nothing.
    busy: Arc<AtomicBool>,
    cols: usize,
    rows: crate::app::Rows,
    key: Option<Key>,
    at: Instant,
}

impl Pop {
    fn key(&self, app: &App) -> Key {
        (app.transcript_stamp(), self.cols, State::of(app))
    }
}

/// The socket a viewer connects to. Dropping it takes it away.
pub struct Listener {
    pub(crate) path: PathBuf,
    pub(crate) task: tokio::task::JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Sockets of viewers that were killed and could not take them away.
#[cfg(unix)]
pub(crate) fn sweep(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        let pid = name.split('-').next().and_then(|p| p.parse::<i32>().ok());
        // SAFETY: signal 0 only asks whether the process is there.
        let gone = |p: i32| unsafe { libc::kill(p, 0) } != 0;
        if name.ends_with(".sock") && pid.is_some_and(|p| p > 0 && gone(p)) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// Wait for a viewer. What it does comes as messages.
#[cfg(unix)]
pub fn listen(dir: &Path, tx: UnboundedSender<Msg>) -> Result<Listener> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    crate::files::private_dir(dir)?;
    sweep(dir);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("{}-{n}.sock", std::process::id()));
    let socket = UnixListener::bind(&path).context("opening a socket for the split")?;
    let task = tokio::spawn(async move {
        let opened = tokio::time::timeout(OPEN_WITHIN, accept(&socket)).await;
        let Ok(Some(stream)) = opened else {
            let _ = tx.send(Msg::PopGone(Some("the split did not open".into())));
            return;
        };
        serve(stream, &tx).await;
        let _ = tx.send(Msg::PopGone(None));
    });
    Ok(Listener { path, task })
}

impl Listener {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The first connection from this user.
#[cfg(unix)]
pub(crate) async fn accept(socket: &UnixListener) -> Option<UnixStream> {
    loop {
        let (stream, _) = socket.accept().await.ok()?;
        // SAFETY: geteuid has no preconditions.
        let us = unsafe { libc::geteuid() };
        if stream.peer_cred().is_ok_and(|c| c.uid() == us) {
            return Some(stream);
        }
    }
}

#[cfg(unix)]
async fn serve(stream: UnixStream, tx: &UnboundedSender<Msg>) {
    let (read, mut write) = stream.into_split();
    let (out, mut updates) = unbounded_channel::<String>();
    let busy = Arc::new(AtomicBool::new(false));
    let _ = tx.send(Msg::PopOpen(out, busy.clone()));
    let sending = async move {
        while let Some(line) = updates.recv().await {
            let sent = async {
                write.write_all(line.as_bytes()).await?;
                write.write_all(b"\n").await
            };
            if sent.await.is_err() {
                return;
            }
            busy.store(false, Ordering::SeqCst);
        }
    };
    let reading = async {
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if let Ok(cols) = l.trim().parse::<usize>() {
                let _ = tx.send(Msg::PopCols(cols.clamp(10, 2000)));
            }
        }
    };
    tokio::select! {
        () = sending => {}
        () = reading => {}
    }
}

/// Have Rex open the split. Its answer comes as a message if it is not a good one.
#[cfg(unix)]
pub fn open(app: &App, socket: &Path, tx: UnboundedSender<Msg>) {
    let mut cmd = tokio::process::Command::new("rex");
    cmd.arg("split");
    if let Some(s) = &app.caps.rex_session {
        cmd.args(["-s", s]);
    }
    if let Some(b) = &app.caps.rex_block {
        cmd.args(["-b", b]);
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| "wizard-tui".into());
    // a viewer that was replaced while it runs is still at its path
    let exe = exe
        .to_string_lossy()
        .trim_end_matches(" (deleted)")
        .to_string();
    cmd.args(["--split=right", "--ratio", "45"])
        .args(["--label", "transcript", "-c"])
        .arg(&app.cwd)
        .args(["--", &exe, "--follow"])
        .arg(socket)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    tokio::spawn(async move {
        let failed = match tokio::time::timeout(OPEN_WITHIN, cmd.output()).await {
            Ok(Ok(out)) if out.status.success() => return,
            Ok(Ok(out)) => {
                let e = String::from_utf8_lossy(&out.stderr);
                e.lines().next().unwrap_or("it failed").to_string()
            }
            Ok(Err(e)) => e.to_string(),
            Err(_) => "it took too long".into(),
        };
        let _ = tx.send(Msg::PopGone(Some(format!("rex split: {failed}"))));
    });
}

impl App {
    pub fn pop_opened(&mut self, tx: UnboundedSender<String>, busy: Arc<AtomicBool>) {
        self.pop = Some(Pop {
            tx,
            busy,
            cols: 0,
            rows: Default::default(),
            key: None,
            at: Instant::now() - EVERY,
        });
    }

    pub fn pop_cols(&mut self, cols: usize) {
        if let Some(p) = &mut self.pop {
            p.cols = cols;
        }
    }

    /// How long until the viewer is sent what changed. `None` when nothing did.
    pub fn pop_due(&self) -> Option<Duration> {
        let p = self.pop.as_ref().filter(|p| p.cols > 0)?;
        let changed = p.key.as_ref() != Some(&p.key(self));
        changed.then(|| {
            EVERY
                .saturating_sub(p.at.elapsed())
                .max(Duration::from_millis(10))
        })
    }

    /// Send the viewer what changed: the rows from the first that is different.
    pub fn feed_pop(&mut self) {
        let Some(mut p) = self.pop.take() else { return };
        let key = p.key(self);
        let wait = p.cols == 0 || p.key.as_ref() == Some(&key) || p.at.elapsed() < EVERY;
        if !wait && !p.busy.swap(true, Ordering::SeqCst) {
            let keep = p.rows.update(self, p.cols);
            let update = json!({
                "keep": keep,
                "rows": p.rows.all[keep..].iter().map(line_json).collect::<Vec<_>>(),
                "cols": p.cols,
                "waiting": key.2.waiting,
                "running": key.2.running,
            });
            if p.tx.send(update.to_string()).is_err() {
                return;
            }
            (p.key, p.at) = (Some(key), Instant::now());
        }
        self.pop = Some(p);
    }
}

fn line_json(l: &Line) -> Value {
    let span = |s: &Span| {
        let fg = s.style.fg.map(|c| c.to_string());
        json!([s.text, fg, s.style.add_modifier.bits(), s.link.as_deref()])
    };
    let spans: Vec<Value> = l.spans.iter().map(span).collect();
    match &l.join {
        Some(j) => json!({"s": spans, "j": [j.glue, j.skip]}),
        None => json!({ "s": spans }),
    }
}

fn line_of(v: &Value) -> Line {
    let span = |s: &Value| {
        let style = Style {
            fg: s[1].as_str().and_then(|c| c.parse::<Color>().ok()),
            ..Style::default()
        };
        let bits = s[2].as_u64().unwrap_or(0) as u16;
        let span = crate::text::span(
            s[0].as_str().unwrap_or(""),
            style.add_modifier(Modifier::from_bits_truncate(bits)),
        );
        match s[3].as_str() {
            Some(link) => span.link(link),
            None => span,
        }
    };
    let mut l = Line::new(v["s"].as_array().into_iter().flatten().map(span).collect());
    l.join = v["j"].as_array().map(|j| Join {
        glue: j[0].as_str().unwrap_or("").to_string(),
        skip: j[1].as_u64().unwrap_or(0) as usize,
    });
    l
}

/// Put an update, the `n`th, into the view.
fn apply(view: &mut View, update: &Value, n: usize) -> State {
    let number = |k: &str| update[k].as_u64().unwrap_or(0) as usize;
    let rows = update["rows"].as_array().into_iter().flatten();
    view.set(
        number("keep"),
        rows.map(line_of).collect(),
        ((n, 0, 0), number("cols")),
    );
    State {
        waiting: update["waiting"] == true,
        running: update["running"] == true,
    }
}

enum Fed {
    Update(Value),
    Ended,
}

/// The viewer, in the split.
#[cfg(unix)]
pub async fn follow(socket: &Path) -> Result<()> {
    let stream = UnixStream::connect(socket)
        .await
        .context("the session this belongs to is gone")?;
    let (read, mut write) = stream.into_split();
    let (tx, rx) = unbounded_channel::<Fed>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if let Ok(update) = serde_json::from_str(&l) {
                if tx.send(Fed::Update(update)).is_err() {
                    return;
                }
            }
        }
        let _ = tx.send(Fed::Ended);
    });
    let caps = crate::termcap::Caps::from_env();
    let mut guard = TermGuard::enter(crate::run::options(true))?;
    guard.note_synchronized_output();
    crate::tint::set_any(caps.any_color && !caps.no_color);
    if let Ok(said) = guard.match_widths(crate::tint::QUERY) {
        crate::tint::learn_all(&said);
    }
    let input = tuikit::input::Input::spawn()?;
    let mut pump = EventPump::<Fed>::spawn_raw(input, Duration::ZERO, rx);
    let mut view = View::default();
    let mut state = State::default();
    let (mut told, mut last, mut updates) = (0, String::new(), 0);
    loop {
        let (cols, height) = crossterm::terminal::size().unwrap_or((80, 24));
        let (cols, height) = ((cols as usize).saturating_sub(1).max(1), height as usize);
        if cols != told {
            told = cols;
            if write
                .write_all(format!("{cols}\n").as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
        let frame = view.draw(cols, height, caps.no_color, state);
        if frame != last {
            crate::termcap::emit(&frame);
            last = frame;
        }
        let event = tokio::select! {
            e = pump.next() => e,
            () = tokio::time::sleep(crate::feel::TICK), if view.select.edge != 0 => {
                Some(TermEvent::Tick)
            }
        };
        match event {
            None | Some(TermEvent::Msg(Fed::Ended)) => break,
            Some(TermEvent::Msg(Fed::Update(u))) => {
                updates += 1;
                state = apply(&mut view, &u, updates);
            }
            Some(TermEvent::Key(k)) if k.kind != KeyEventKind::Release => {
                let open = pressed(&mut view, k, height);
                if !open {
                    break;
                }
            }
            Some(TermEvent::Mouse(m)) => {
                if let Some(text) = view.mouse(m) {
                    crate::termcap::emit(&crate::termcap::copy_seq(&caps, &text));
                    view.note = crate::transcript::copied(&text);
                }
            }
            Some(TermEvent::Tick) => view.edge_scroll(),
            _ => {}
        }
    }
    drop(pump);
    guard.restore();
    Ok(())
}

/// A key in the viewer. False when it closes. Any key drops the selection, and an Esc that
/// dropped one does only that: the view does not get it, so it does not also close.
fn pressed(view: &mut View, k: KeyEvent, height: usize) -> bool {
    let dropped = view.select.clear();
    (dropped && k.code == KeyCode::Esc) || view.key(k, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A view of three rows with the first four cells of the top one selected.
    fn selecting() -> View {
        use crossterm::event::{KeyModifiers, MouseButton::Left, MouseEvent, MouseEventKind};
        let row = |t: &str| Line::new(vec![crate::text::plain(t)]);
        let mut view = View::default();
        let rows = [row("first row"), row("second row"), row("third row")];
        view.set(0, rows.to_vec(), ((1, 0, 0), 20));
        view.draw(20, 4, true, State::default());
        let mut at = |kind, column| {
            view.mouse(MouseEvent {
                kind,
                column,
                row: 0,
                modifiers: KeyModifiers::NONE,
            })
        };
        at(MouseEventKind::Down(Left), 0);
        at(MouseEventKind::Drag(Left), 4);
        assert!(at(MouseEventKind::Up(Left), 4).is_some());
        assert!(view.select.active());
        view
    }

    #[test]
    fn esc_that_drops_a_selection_is_not_given_to_the_view() {
        use crossterm::event::KeyModifiers;
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        // `View::key` clears the note and takes Esc as the end of a search or of the view,
        // so all three stay as they were when it is not called
        let mut view = selecting();
        view.note = "copied".into();
        view.typing = Some("fir".into());
        assert!(pressed(&mut view, key(KeyCode::Esc), 4));
        assert!(!view.select.active());
        assert_eq!(view.typing.as_deref(), Some("fir"));
        view.typing = None;
        view.select = selecting().select;
        assert!(pressed(&mut view, key(KeyCode::Esc), 4));
        assert!(!view.select.active());
        assert_eq!(view.note, "copied");
        // with nothing left to drop, the next Esc is the view's, and closes it
        assert!(!pressed(&mut view, key(KeyCode::Esc), 4));
        assert_eq!(view.note, "");
        // any other key drops the selection and is the view's as well
        let mut view = selecting();
        view.note = "copied".into();
        assert!(pressed(&mut view, key(KeyCode::Up), 4));
        assert!(!view.select.active());
        assert_eq!((view.up, view.note.as_str()), (1, ""));
        let mut view = selecting();
        assert!(!pressed(&mut view, key(KeyCode::Char('q')), 4));
        assert!(!view.select.active());
    }

    #[test]
    fn rows_are_the_same_on_the_other_side() {
        let src = "# A title\n\nSome **bold** text that goes on past the end of a row, `code`, \
                   and a [link](https://example.com).\n\n```rust\nfn main() {}\n```\n";
        let mut rows = crate::transcript::markdown(src, 30);
        rows.push(Line::new(vec![
            crate::text::plain("日本 x").link("file:///a b")
        ]));
        for l in &rows {
            let there = serde_json::from_str(&line_json(l).to_string()).unwrap();
            assert_eq!(line_of(&there), *l);
        }
        assert!(rows.iter().any(|l| l.join.is_some()));
    }

    #[test]
    fn an_update_replaces_the_rows_after_those_it_keeps() {
        let row = |t: &str| Line::new(vec![crate::text::plain(t)]);
        let mut view = View::default();
        let first = [row("first"), row("second"), row("gone")];
        view.set(0, first.to_vec(), ((1, 0, 0), 20));
        let update =
            json!({"keep": 1, "rows": [line_json(&row("new"))], "cols": 20, "running": true});
        let state = apply(&mut view, &update, 2);
        let frame = view.draw(20, 6, true, state);
        assert!(
            frame.contains("first") && frame.contains("new") && !frame.contains("gone"),
            "{frame:?}"
        );
        assert!(state.running && !state.waiting);
    }

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Msg>) -> Msg {
        let m = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        m.expect("nothing in 5s").expect("closed")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_viewer_is_told_what_changes_and_leaves_no_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("wizard-tui-pop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, mut rx) = unbounded_channel();
        // one that a killed viewer left, and one that is another's
        crate::files::private_dir(&dir).unwrap();
        std::fs::write(dir.join("999999999-0.sock"), "").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let listener = listen(&dir, tx).unwrap();
        assert!(!dir.join("999999999-0.sock").exists() && dir.join("notes.txt").exists());
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);

        let mut viewer = UnixStream::connect(listener.path()).await.unwrap();
        let Msg::PopOpen(out, busy) = next(&mut rx).await else {
            panic!("not open")
        };
        viewer.write_all(b"72\n").await.unwrap();
        assert!(matches!(next(&mut rx).await, Msg::PopCols(72)));
        busy.store(true, Ordering::SeqCst);
        out.send("{\"keep\":0}".into()).unwrap();
        let mut got = String::new();
        BufReader::new(&mut viewer)
            .read_line(&mut got)
            .await
            .unwrap();
        assert_eq!(got, "{\"keep\":0}\n");
        while busy.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(viewer);
        assert!(matches!(next(&mut rx).await, Msg::PopGone(None)));
        let path = listener.path().to_path_buf();
        assert!(path.exists());
        drop(listener);
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

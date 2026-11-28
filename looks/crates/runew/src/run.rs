//! The loop: terminal in, frames out, and the few things that take the terminal away for a
//! moment (a pager, `$EDITOR`, ctrl+z).

use std::path::PathBuf;
use std::time::Duration;

use agent_core::{Event, Request};
use anyhow::{Context, Result};
use futures_util::FutureExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tuikit::term::{Event as TermEvent, EventPump, TermGuard, TermOptions};

use crate::app::{App, Effect};
use crate::screen::Screen;
use crate::termcap::{self, Progress};
use crate::text::{span, Encoding, Line};
use crate::{feel, keys, live, style, transcript};

pub enum Msg {
    Backend(Box<Event>),
    Files(Vec<String>),
    ShellDone {
        cmd: String,
        output: String,
        code: Option<i32>,
    },
    /// Stopped from outside (SIGTSTP from a script, the shell's `suspend`).
    Stop,
    /// Continued (SIGCONT), after any stop: one rune could tidy up for or not (SIGSTOP).
    Cont,
}

/// Turn SIGTSTP and SIGCONT into messages for the loop, which owns the terminal. A stop from
/// anywhere then puts the terminal back before the process stops, and a continue takes the
/// terminal again and draws everything, the way rune's own ctrl+z does.
pub fn watch_job_signals(tx: UnboundedSender<Msg>) {
    use signal_hook::consts::{SIGCONT, SIGTSTP};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGTSTP, SIGCONT]) else {
        return;
    };
    std::thread::spawn(move || {
        for sig in signals.forever() {
            let m = if sig == SIGTSTP { Msg::Stop } else { Msg::Cont };
            if tx.send(m).is_err() {
                break;
            }
        }
    });
}

/// Full screen takes the alternate screen and the mouse's buttons, drags and wheel (not every
/// movement), and does the selecting itself; inline takes neither, so the conversation is the terminal's own
/// scrollback. tuikit undoes both on every way out, a signal or a panic included.
pub fn options(full: bool) -> TermOptions {
    TermOptions {
        alt_screen: full,
        mouse: false,
        wheel: full,
        bracketed_paste: true,
        focus_events: true,
        keyboard_enhancement: true,
        hide_cursor: false,
    }
}

/// A status rune never posts, so the next real one always goes out.
fn unsent_status() -> agent_core::status::Status {
    agent_core::status::Status {
        state: agent_core::status::State::Error,
        msg: "\0".into(),
        title: String::new(),
    }
}

/// The terminal's size from the tty itself, with no file opened. crossterm's size opens
/// /dev/tty, which the loop would do on every frame.
fn term_size() -> Option<(u16, u16)> {
    // SAFETY: TIOCGWINSZ fills a winsize, and the fd is ours for the whole program.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            Some((ws.ws_col, ws.ws_row))
        } else {
            None
        }
    }
}

/// The two ways rune draws: the whole screen, or inline above the shell's prompt.
pub enum Render {
    Inline(Screen),
    Full(crate::full::Full),
}

impl Render {
    fn cols(&self) -> u16 {
        match self {
            Render::Inline(s) => s.cols(),
            Render::Full(f) => f.cols(),
        }
    }
    fn rows(&self) -> u16 {
        match self {
            Render::Inline(s) => s.rows(),
            Render::Full(f) => f.rows(),
        }
    }
    fn row_cols(&self) -> usize {
        match self {
            Render::Inline(s) => s.row_cols(),
            Render::Full(f) => f.row_cols(),
        }
    }
    fn resize(&mut self, c: u16, r: u16) {
        match self {
            Render::Inline(s) => s.resize(c, r),
            Render::Full(f) => f.resize(c, r),
        }
    }
    fn forget(&mut self) {
        match self {
            Render::Inline(s) => s.forget(),
            Render::Full(f) => f.forget(),
        }
    }
    /// What wipes our drawing before the terminal is handed to something else.
    fn clear(&mut self) -> String {
        match self {
            Render::Inline(s) => s.clear(),
            Render::Full(f) => {
                f.forget();
                String::new()
            }
        }
    }
    /// One frame. `live[..flow]` is what is still moving in the conversation (the block
    /// being written, running calls, a question); the rest is pinned to the bottom.
    fn frame(
        &mut self,
        commits: Vec<crate::piece::Piece>,
        ctx: &crate::piece::Ctx,
        live: &[Line],
        flow: usize,
        cursor: Option<(usize, usize)>,
    ) -> String {
        match self {
            Render::Inline(s) => {
                let w = s.row_cols();
                let rows: Vec<Line> = commits.iter().flat_map(|p| p.render(w, ctx)).collect();
                s.frame(&rows, live, cursor)
            }
            Render::Full(f) => {
                f.push(commits, ctx);
                f.frame(ctx, live, flow, cursor)
            }
        }
    }
    fn is_full(&self) -> bool {
        matches!(self, Render::Full(_))
    }
}

pub async fn run(
    app: &mut App,
    msg_tx: UnboundedSender<Msg>,
    msg_rx: UnboundedReceiver<Msg>,
) -> Result<()> {
    let mut guard =
        TermGuard::enter(options(app.fullscreen)).context("could not set up the terminal")?;
    guard.note_synchronized_output();

    let (cols, rows) = term_size().unwrap_or((80, 24));
    let enc = Encoding {
        color: !app.caps.no_color,
        links: true,
    };
    let mut screen = if app.fullscreen {
        Render::Full(crate::full::Full::new(cols, rows, enc))
    } else {
        Render::Inline(Screen::new(cols, rows, enc))
    };
    app.cols = screen.row_cols();
    app.rows = rows as usize;
    let input = tuikit::input::Input::spawn()?;
    let input_ctl = input.control();
    let mut pump = EventPump::<Msg>::spawn_raw(input, Duration::ZERO, msg_rx);
    let mut dirty = true;
    let mut own_stop = false;
    // not a status rune would post, so the first frame says "idle" too
    let mut last_status = unsent_status();
    let mut last_view = String::new();
    let mut in_view = false;
    loop {
        if dirty {
            dirty = false;
            // the size the terminal has now, not the one the last resize event said: a frame
            // drawn at the old width after the terminal has reflowed lands on the wrong rows
            if let Some((c, r)) = term_size() {
                if (c, r) != (screen.cols(), screen.rows()) {
                    screen.resize(c, r);
                    app.cols = screen.row_cols();
                    app.rows = r as usize;
                }
            }
            app.expire();
            if app.progress_due().is_some_and(|d| d.is_zero()) {
                app.send_progress();
            }
            // the tab says what the session is doing; the pump writes it between frames
            let status = app.tab_status();
            if status != last_status {
                agent_core::status::post(status.clone());
                last_status = status;
            }
            if let Some(mut v) = app.view.take() {
                // the main screen waits under the view; its live region is drawn on the way out
                if !in_view {
                    // full screen is on the alternate screen already
                    if !screen.is_full() {
                        termcap::emit(crate::view::ENTER);
                    }
                    in_view = true;
                    last_view.clear();
                }
                app.question_drawn(false);
                let bytes = v.frame(app, screen.rows() as usize);
                if bytes != last_view {
                    termcap::emit(&bytes);
                    last_view = bytes;
                }
                app.view = Some(v);
            } else {
                if in_view {
                    if screen.is_full() {
                        screen.forget();
                    } else {
                        termcap::emit(crate::view::LEAVE);
                    }
                    in_view = false;
                }
                draw(app, &mut screen);
            }
        }
        if app.quit {
            break;
        }
        for effect in std::mem::take(&mut app.effects) {
            match effect {
                Effect::Redraw => {
                    termcap::emit(&screen.clear());
                }
                Effect::Pager { title, text } => {
                    if app.caps.in_rex() {
                        match rex_split(app, &title, &text) {
                            Ok(id) => {
                                app.popout_block = id;
                                app.flash("opened beside this pane · q closes it");
                            }
                            Err(e) => app.flash(format!("rex split failed: {e}")),
                        }
                    } else {
                        termcap::emit(&screen.clear());
                        input_ctl.pause();
                        guard.suspend();
                        let _ = page(&text);
                        let _ = guard.resume();
                        app.send_progress();
                        input_ctl.resume();
                        screen.forget();
                    }
                }
                Effect::EditDraft => {
                    app.question_drawn(false);
                    termcap::emit(&screen.clear());
                    let draft = app.pastes.expand(app.editor.text());
                    let cwd = app.cwd.clone();
                    match tuikit::input::external_editor(
                        &mut guard,
                        &input_ctl,
                        &cwd,
                        "rune",
                        &draft,
                        Some("vi"),
                    ) {
                        tuikit::input::EditorOutcome::Edited(t) => {
                            let t = app.pastes.collapse(t.trim_end_matches('\n'));
                            app.editor.set_text(&t);
                        }
                        tuikit::input::EditorOutcome::NoEditor => {
                            app.flash("set $EDITOR to write the draft in it")
                        }
                        tuikit::input::EditorOutcome::Failed(e) => app.flash(e),
                    }
                    app.send_progress();
                    screen.forget();
                }
                Effect::Shell(cmd) => {
                    shell_start(app, &cmd);
                    let tx = msg_tx.clone();
                    let cwd = app.cwd.clone();
                    tokio::spawn(async move {
                        let (output, code) = shell(&cmd, &cwd).await;
                        let _ = tx.send(Msg::ShellDone { cmd, output, code });
                    });
                }
                Effect::Suspend => {
                    app.question_drawn(false);
                    termcap::emit(&screen.clear());
                    guard.suspend();
                    // the stopped job is not this session working
                    tuikit::status::clear();
                    termcap::emit("rune is suspended · fg to bring it back\r\n");
                    // the whole job stops, not just this process: wizard, and the commands it
                    // runs in process groups of their own, would otherwise go on editing the
                    // tree while the shell says the job is stopped
                    let others = agent_core::procs::descendant_groups();
                    // SAFETY: signals to process groups we started (and our own).
                    unsafe {
                        for g in &others {
                            libc::kill(-g, libc::SIGSTOP);
                        }
                        // SIGTSTP is ours (see watch_job_signals), so the stop is SIGSTOP. When
                        // it returns, the shell has continued our group: take the terminal back
                        // before anything is drawn, and let the SIGCONT that woke us pass
                        libc::kill(0, libc::SIGSTOP);
                        for g in &others {
                            libc::kill(-g, libc::SIGCONT);
                        }
                    }
                    let _ = guard.resume();
                    app.send_progress();
                    screen.forget();
                    // the terminal dropped the status when the job stopped: send it again
                    last_status = unsent_status();
                    own_stop = true;
                }
                Effect::Continue => {
                    if std::mem::take(&mut own_stop) {
                        // the continue that ended our own stop, handled above
                    } else {
                        // a stop we never saw (a debugger's SIGSTOP): the shell may have put
                        // the tty back in cooked mode, so take it again
                        guard.suspend();
                        let _ = guard.resume();
                        app.send_progress();
                        screen.forget();
                        last_status = unsent_status();
                    }
                }
            }
            dirty = true;
        }
        if dirty {
            continue;
        }
        let edge = match (&app.view, &screen) {
            (Some(v), _) => v.select.edge,
            (None, Render::Full(f)) => f.select.edge,
            _ => 0,
        };
        let wait = if app.animating() || edge != 0 {
            Some(feel::TICK)
        } else {
            app.progress_due()
        };
        let first = match wait {
            Some(d) => tokio::select! {
                e = pump.next() => e,
                _ = tokio::time::sleep(d) => Some(TermEvent::Tick),
            },
            None => pump.next().await,
        };
        let Some(first) = first else { break };
        handle(app, &mut screen, first);
        // take everything that is already waiting before drawing: a burst of deltas is one
        // frame, not one frame each
        while !app.quit {
            match pump.next().now_or_never() {
                Some(Some(e)) => handle(app, &mut screen, e),
                Some(None) => {
                    app.quit = true;
                }
                None => break,
            }
        }
        dirty = true;
    }
    if (app.view.take().is_some() || in_view) && !screen.is_full() {
        termcap::emit(crate::view::LEAVE);
    }
    if !screen.is_full() {
        // leave the scrollback as the record: finished rows stay, the live region goes
        app.flush_text(true);
        app.land_payout();
        let commits = std::mem::take(&mut app.commits);
        if !commits.is_empty() {
            let ctx = crate::piece::Ctx {
                caps: &app.caps,
                cwd: &app.cwd,
            };
            termcap::emit(&screen.frame(commits, &ctx, &[], 0, None));
        }
        termcap::emit(&screen.clear());
    }
    if app.caps.progress() && app.progress != Progress::Off {
        termcap::emit(&termcap::progress_seq(Progress::Off));
    }
    // tools wizard runs in groups of their own go now, while they can still be found under
    // it; wizard itself shares our group and shuts down cleanly
    agent_core::procs::kill_all();
    let _ = app.tx.send(Request::Shutdown);
    drop(pump);
    guard.restore();
    Ok(())
}

/// One frame of the main screen.
fn draw(app: &mut App, screen: &mut Render) {
    if let (true, Render::Full(f)) = (std::mem::take(&mut app.to_end), &mut *screen) {
        f.to_end();
    }
    // the footer says how much is below the window, which is only known once the frame is
    // laid out: when that changed, the rows are built once more
    for _ in 0..2 {
        let (live, cursor, flow) = live::build(app);
        let commits = std::mem::take(&mut app.commits);
        let ctx = crate::piece::Ctx {
            caps: &app.caps,
            cwd: &app.cwd,
        };
        let bytes = screen.frame(commits, &ctx, &live, flow, cursor);
        termcap::emit(&bytes);
        let below = match &*screen {
            Render::Full(f) => f.below(),
            Render::Inline(_) => 0,
        };
        let settled = below == app.below;
        app.below = below;
        app.question_drawn(live.len() - flow <= screen.rows() as usize);
        if settled {
            break;
        }
    }
}

fn handle(app: &mut App, screen: &mut Render, ev: TermEvent<Msg>) {
    match ev {
        TermEvent::Key(k) => {
            use crossterm::event::{KeyCode, KeyModifiers};
            // a key drops the selection, and Esc only does that: it must not also stop the turn
            let dropped = k.kind != crossterm::event::KeyEventKind::Release
                && match (&mut app.view, &mut *screen) {
                    (Some(v), _) => v.select.clear(),
                    (None, Render::Full(f)) => f.select.clear(),
                    _ => false,
                };
            if dropped && k.code == KeyCode::Esc {
                return;
            }
            if let Some(mut v) = app.view.take() {
                // closing it leaves `view` empty, and the next frame leaves the alternate screen
                if k.kind == crossterm::event::KeyEventKind::Release
                    || v.key(k, screen.rows() as usize)
                {
                    app.view = Some(v);
                }
                return;
            }
            if k.code == KeyCode::Char('z') && k.modifiers.contains(KeyModifiers::CONTROL) {
                app.effects.push(Effect::Suspend);
                return;
            }
            if let Render::Full(f) = screen {
                // the transcript scrolls with the page keys; End goes back to the bottom
                let view = f.view_rows(12);
                match k.code {
                    KeyCode::PageUp => return f.scroll(view as isize, view),
                    KeyCode::PageDown => return f.scroll(-(view as isize), view),
                    KeyCode::End if app.editor.is_empty() && f.below() > 0 => {
                        return f.scroll(-(f.below() as isize), view)
                    }
                    _ => {}
                }
                if k.code == KeyCode::Enter && app.menu.is_none() && app.pending.is_none() {
                    f.scroll(-(f.below() as isize), view);
                }
            }
            keys::on_key(app, k);
        }
        TermEvent::Paste(t) => keys::on_paste(app, &t),
        TermEvent::Resize(c, r) => {
            screen.resize(c, r);
            app.cols = screen.row_cols();
            app.rows = r as usize;
        }
        TermEvent::FocusGained => app.focused = true,
        TermEvent::FocusLost => app.focused = false,
        TermEvent::Msg(Msg::Backend(e)) => app.on_event(*e),
        TermEvent::Msg(Msg::Files(f)) => app.files = f,
        TermEvent::Msg(Msg::Stop) => app.effects.push(Effect::Suspend),
        TermEvent::Msg(Msg::Cont) => app.effects.push(Effect::Continue),
        TermEvent::Msg(Msg::ShellDone { cmd, output, code }) => {
            shell_done(app, &cmd, &output, code)
        }
        TermEvent::Mouse(m) => mouse(app, screen, m),
        TermEvent::Tick => match (&mut app.view, screen) {
            (Some(v), _) => v.edge_scroll(),
            (None, Render::Full(f)) => f.edge_scroll(),
            _ => {}
        },
        TermEvent::ColorScheme(_) => {}
    }
}

fn mouse(app: &mut App, screen: &mut Render, m: crossterm::event::MouseEvent) {
    use crossterm::event::{MouseButton::Left, MouseEventKind as Kind};
    let Render::Full(f) = screen else { return };
    let (row, col) = (m.row as usize, m.column as usize);
    let mut copied = None;
    if let Some(v) = app.view.as_mut() {
        match m.kind {
            Kind::ScrollUp => v.up += 3,
            Kind::ScrollDown => v.up = v.up.saturating_sub(3),
            Kind::Down(Left) if row < v.window().rows => v.select.down(v.window(), row, col),
            Kind::Drag(Left) => v.select.drag(v.window(), row, col),
            Kind::Up(Left) if v.select.up() => {
                let text = v.selected();
                if text.trim().is_empty() {
                    v.select.clear();
                }
                copied = Some(text);
            }
            _ => {}
        }
        if let Some(text) = copied.filter(|t: &String| !t.trim().is_empty()) {
            app.copy_selected(&text);
            if let (Some(v), Some((said, _))) = (app.view.as_mut(), &app.flash) {
                v.note = said.clone();
            }
        }
        return;
    }
    match m.kind {
        Kind::ScrollUp => f.scroll(3, 0),
        Kind::ScrollDown => f.scroll(-3, 0),
        Kind::Down(Left) if row < f.window().rows => f.select.down(f.window(), row, col),
        Kind::Down(Left) => {
            f.select.clear();
            live::click(app, row - f.window().rows, col);
        }
        Kind::Drag(Left) => f.drag(row, col),
        Kind::Up(Left) if f.select.up() => {
            let text = f.selected();
            if text.trim().is_empty() {
                // nothing shows as selected, so Esc must not go to dropping it
                f.select.clear();
            }
            app.copy_selected(&text);
        }
        _ => {}
    }
}

fn shell_start(app: &mut App, cmd: &str) {
    app.land_payout();
    app.echo_user(&format!("!{cmd}"));
    app.flash(format!("running {cmd}"));
    app.spoken = true;
}

fn shell_done(app: &mut App, cmd: &str, output: &str, code: Option<i32>) {
    let ok = code == Some(0);
    let mut head = Line::new(vec![
        span(" ".repeat(transcript::INDENT), Default::default()),
        span(
            if ok { "●" } else { "✕" },
            if ok { style::ok() } else { style::err() },
        ),
        span(" ", Default::default()),
        span("shell", style::accent()),
        span(format!("  {cmd}"), Default::default()),
    ]);
    if !ok {
        head.push(span(
            match code {
                Some(c) => format!("  exit {c}"),
                None => "  killed".to_string(),
            },
            style::err(),
        ));
    }
    app.gap(crate::app::Block::Tool);
    app.commits.push(crate::piece::Piece::Rows(vec![head]));
    let clean = crate::text::clean(output);
    let rows: Vec<Line> = clean
        .lines()
        .map(|l| {
            Line::new(vec![
                span(" ".repeat(transcript::INDENT + 2), Default::default()),
                span(l.to_string(), style::dim()),
            ])
        })
        .collect();
    app.commits
        .push(crate::piece::Piece::Wrapped(rows, transcript::INDENT + 2));
    // the model sees it with the next message, the way it would have if it had run it
    let mut kept: String = clean.chars().take(8000).collect();
    if kept.len() < clean.len() {
        kept.push_str("\n[output cut]");
    }
    app.shell_context.push(format!(
        "I ran this in my shell:\n$ {cmd}\n```\n{kept}\n```\nexit {}",
        code.map_or("killed".to_string(), |c| c.to_string())
    ));
    app.flash("output goes to the model with your next message");
}

async fn shell(cmd: &str, cwd: &std::path::Path) -> (String, Option<i32>) {
    let child = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(600), child).await {
        Ok(Ok(out)) => {
            let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
            let e = String::from_utf8_lossy(&out.stderr);
            if !e.trim().is_empty() {
                if !s.is_empty() && !s.ends_with('\n') {
                    s.push('\n');
                }
                s.push_str(&e);
            }
            (s, out.status.code())
        }
        Ok(Err(e)) => (format!("could not start sh: {e}"), None),
        Err(_) => ("timed out after 10 minutes".into(), None),
    }
}

fn scratch_file(stem: &str, text: &str) -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("rune");
    std::fs::create_dir_all(&dir)?;
    let safe: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    let path = dir.join(format!("{}-{safe}.txt", std::process::id()));
    std::fs::write(&path, text)?;
    Ok(path)
}

/// The text in a Rex split to the right of this pane. `q` closes it.
/// The next pop-out replaces the last one rather than stacking another beside it. Returns
/// the new block's id.
fn rex_split(app: &App, title: &str, text: &str) -> Result<Option<String>> {
    let path = scratch_file(title, text)?;
    if let Some(old) = &app.popout_block {
        let mut close = std::process::Command::new("rex");
        close.args(["block", "close"]);
        if let Some(s) = &app.caps.rex_session {
            close.args(["-s", s]);
        }
        let _ = close
            .arg(old)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let mut cmd = std::process::Command::new("rex");
    cmd.arg("split");
    if let Some(s) = &app.caps.rex_session {
        cmd.args(["-s", s]);
    }
    if let Some(b) = &app.caps.rex_block {
        cmd.args(["-b", b]);
    }
    let label: String = title.chars().take(40).collect();
    cmd.args([
        "--split=right",
        "--ratio",
        "45",
        "--json",
        "--label",
        &label,
        "-c",
    ])
    .arg(&app.cwd)
    .args(["--", "less", "-R", "-+F", "+G"])
    .arg(&path)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let out = cmd.output().context("running rex")?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("{}", e.lines().next().unwrap_or("failed"));
    }
    let id = serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v.get("block_ids")?.get(0)?.as_str().map(str::to_string));
    Ok(id)
}

/// The text in `$PAGER` (or `less -R`), taking the terminal until it quits.
fn page(text: &str) -> Result<()> {
    let path = scratch_file("view", text)?;
    let pager = std::env::var("PAGER")
        .ok()
        .filter(|p| !p.trim().is_empty() && !p.contains("cat"));
    let status = match pager {
        Some(p) => std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{p} \"$1\""))
            .arg("sh")
            .arg(&path)
            .status(),
        None => std::process::Command::new("less")
            .args(["-R", "-+F", "-+X", "+G"])
            .arg(&path)
            .status(),
    };
    let _ = std::fs::remove_file(&path);
    status.context("running the pager")?;
    Ok(())
}

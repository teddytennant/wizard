//! The loop: terminal in, frames out, and the few things that take the terminal away for a
//! moment (a pager, `$EDITOR`, ctrl+z).

use std::time::{Duration, Instant};

use agent_core::{Event, Request};
use anyhow::{Context, Result};
use futures_util::FutureExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tuikit::term::{Event as TermEvent, EventPump, TermGuard, TermOptions};

use crate::app::{App, Effect};
use crate::screen::Screen;
use crate::termcap::{self, Progress};
use crate::text::{Encoding, Line};
use crate::{keys, live};

/// How long events that are waiting are taken for before the next frame.
const BURST: Duration = Duration::from_millis(10);

pub enum Msg {
    Reference(crate::reference::Edit),
    Backend(Box<Event>),
    Found(crate::finder::Found),
    /// The terminal said what its colors are: the next frame has them.
    Colors,
    /// What was on the clipboard, for ctrl+v.
    Image(Option<std::path::PathBuf>),
    /// The viewer in a Rex split connected, said how wide it is, or is gone, and why.
    PopOpen(
        UnboundedSender<String>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ),
    PopCols(usize),
    PopGone(Option<String>),
    /// Stopped from outside (SIGTSTP from a script, the shell's `suspend`).
    Stop,
    /// Continued (SIGCONT), after any stop: one the TUI could tidy up for or not (SIGSTOP).
    Cont,
}

/// Turn SIGTSTP and SIGCONT into messages for the loop, which owns the terminal. A stop from
/// anywhere then puts the terminal back before the process stops, and a continue takes the
/// terminal again and draws everything, the way the TUI's own ctrl+z does.
#[cfg(unix)]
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

/// A status the TUI never posts, so the next real one always goes out.
fn unsent_status() -> agent_core::status::Status {
    agent_core::status::Status {
        state: agent_core::status::State::Error,
        msg: "\0".into(),
        title: String::new(),
    }
}

#[cfg(windows)]
fn term_size() -> Option<(u16, u16)> {
    crossterm::terminal::size().ok()
}

/// The terminal's size from the tty itself, with no file opened. crossterm's size opens
/// /dev/tty, which the loop would do on every frame.
#[cfg(unix)]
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

/// The two ways the TUI draws: the whole screen, or inline above the shell's prompt.
pub enum Render {
    Inline(Screen),
    Full(Box<crate::full::Full>),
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
    crate::tint::set_any(app.caps.any_color && !app.caps.no_color);
    if let Ok(said) = guard.match_widths(crate::tint::QUERY) {
        crate::tint::learn_all(&said);
    }
    // told when the theme changes, to ask for its colors again
    let _ = guard.enable_scheme_notifications();

    let (cols, rows) = term_size().unwrap_or((80, 24));
    let enc = Encoding {
        color: !app.caps.no_color,
        links: true,
    };
    let mut screen = if app.fullscreen {
        Render::Full(Box::new(crate::full::Full::new(cols, rows, enc)))
    } else {
        Render::Inline(Screen::new(cols, rows, enc))
    };
    app.cols = screen.row_cols();
    app.rows = rows as usize;
    #[cfg(unix)]
    let _draft = app
        .caps
        .in_rex()
        .then(|| crate::reference::listen(msg_tx.clone()))
        .and_then(Result::ok);

    let found = msg_tx.clone();
    let answer = move |f| found.send(Msg::Found(f)).is_ok();
    app.finder = Some(crate::finder::spawn(app.cwd.clone(), answer));
    let (input, mut replies) = tuikit::input::Input::spawn_with_replies(Vec::new())?;
    let heard = msg_tx.clone();
    tokio::spawn(async move {
        while let Some(reply) = replies.recv().await {
            crate::tint::learn(&reply);
            if heard.send(Msg::Colors).is_err() {
                return;
            }
        }
    });
    let input_ctl = input.control();
    let mut pump = EventPump::<Msg>::spawn_raw(input, Duration::ZERO, msg_rx);
    let mut dirty = true;
    let mut drawn = Instant::now();
    let mut own_stop = false;
    // not a status the TUI would post, so the first frame says "idle" too
    let mut last_status = unsent_status();
    let mut last_view = String::new();
    let mut in_view = false;
    loop {
        if dirty {
            dirty = false;
            drawn = Instant::now();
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
            app.feed_pop();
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
                #[cfg(windows)]
                Effect::PopOut => {}
                #[cfg(unix)]
                Effect::PopOut => {
                    let dir = crate::files::socket_dir("wizard-tui-view");
                    match crate::pop::listen(&dir, msg_tx.clone()) {
                        Ok(l) => {
                            crate::pop::open(app, l.path(), msg_tx.clone());
                            app.pop_listener = Some(l);
                        }
                        Err(e) => app.flash(format!("{e:#}")),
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
                        "wizard-tui",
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
                    app.splash.forget_motion();
                    app.send_progress();
                    screen.forget();
                }
                Effect::PasteImage => {
                    let tx = msg_tx.clone();
                    tokio::spawn(async move {
                        let dir = crate::paste::image_dir();
                        let _ = tx.send(Msg::Image(crate::paste::clipboard_image(dir).await));
                    });
                }
                #[cfg(windows)]
                Effect::Suspend => app.flash("Windows has no way to suspend a program"),
                #[cfg(unix)]
                Effect::Suspend => {
                    app.question_drawn(false);
                    termcap::emit(&screen.clear());
                    guard.suspend();
                    // the stopped job is not this session working
                    tuikit::status::clear();
                    termcap::emit("the TUI is suspended · fg to bring it back\r\n");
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
                        // `bg` continues us without the terminal, which is nothing we can do
                        // anything with: stop again, and what we run stays stopped, until `fg`
                        while libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() {
                            libc::kill(0, libc::SIGSTOP);
                        }
                        for g in &others {
                            libc::kill(-g, libc::SIGCONT);
                        }
                    }
                    let _ = guard.resume();
                    app.splash.forget_motion();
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
                        app.splash.forget_motion();
                        app.send_progress();
                        screen.forget();
                        last_status = unsent_status();
                    }
                }
            }
            dirty = true;
        }
        dirty |= app.statusline_tick();
        if dirty {
            continue;
        }
        let edge = match (&app.view, &screen) {
            (Some(v), _) => v.select.edge,
            (None, Render::Full(f)) => f.select.edge,
            _ => 0,
        };
        let wait = if app.animating() || edge != 0 {
            Some(app.frame())
        } else {
            [
                app.progress_due(),
                app.pop_due(),
                app.hold_due(),
                app.statusline_due(),
            ]
            .into_iter()
            .flatten()
            .min()
        };
        let first = match wait {
            Some(d) => tokio::select! {
                e = pump.next() => e,
                _ = tokio::time::sleep(d) => Some(TermEvent::Tick),
            },
            None => pump.next().await,
        };
        let Some(first) = first else { break };
        let mut quiet = only_moved(&first);
        handle(app, &mut screen, first);
        // take what is already waiting before drawing: a burst of deltas is one frame, not one
        // frame each. Not for long, or what comes faster than it is taken is never drawn
        let began = Instant::now();
        while !app.quit && began.elapsed() < BURST {
            match pump.next().now_or_never() {
                Some(Some(e)) => {
                    quiet &= only_moved(&e);
                    handle(app, &mut screen, e)
                }
                Some(None) => {
                    app.quit = true;
                }
                None => break,
            }
        }
        // the pointer moving alone changes nothing but the hat, and only while it moves: then at
        // most every 30 ms, and the tick draws what is left
        dirty = !quiet || (app.splash.moving() && drawn.elapsed() >= Duration::from_millis(30));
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
    // a bar where keys are typed, a block where they are commands
    tuikit::term::set_cursor_shape(match crate::modal::commands(app) {
        true => 2,
        false if crate::modal::active(app) => 6,
        false => 0,
    });
    if let (true, Render::Full(f)) = (std::mem::take(&mut app.to_end), &mut *screen) {
        f.to_end();
    }
    // the footer says how much is below the window, which is only known once the frame is
    // laid out: when that changed, the rows are built once more
    for _ in 0..2 {
        let (live, cursor, flow) = live::build(app);
        let commits = std::mem::take(&mut app.commits);
        let splash = match &*screen {
            Render::Full(f) => crate::splash::show(app, f.pieces() + commits.len()),
            Render::Inline(_) => None,
        };
        // every movement of the pointer is asked for only while there is a hat to answer it
        if let Some(on) = app.splash.motion_change() {
            tuikit::term::motion(on);
        }
        let ctx = crate::piece::Ctx {
            caps: &app.caps,
            cwd: &app.cwd,
        };
        let start_over = std::mem::take(&mut app.start_over);
        if let Render::Full(f) = &mut *screen {
            if start_over {
                f.start_over();
            }
            f.overlay = std::mem::take(&mut app.overlay);
            f.note = splash.as_ref().and_then(|_| crate::splash::note(app));
            f.splash = splash;
        }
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
            let press = k.kind != crossterm::event::KeyEventKind::Release;
            let dropped = press
                && match (&mut app.view, &mut *screen) {
                    (Some(v), _) => v.select.clear(),
                    (None, Render::Full(f)) => f.select.clear(),
                    _ => false,
                };
            let dropped = dropped | (press && app.composer_pick.take().is_some());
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
        TermEvent::FocusGained => {
            app.focused = true;
            // another window may show it now, with colors of its own, or the first one that
            // can say what they are
            termcap::emit(crate::tint::QUERY);
        }
        TermEvent::FocusLost => app.focused = false,
        TermEvent::Msg(Msg::Reference(edit)) => edit.apply(app),
        TermEvent::Msg(Msg::Backend(e)) => app.on_event(*e),
        TermEvent::Msg(Msg::Found(f)) => keys::on_found(app, f),
        TermEvent::Msg(Msg::Stop) => app.effects.push(Effect::Suspend),
        TermEvent::Msg(Msg::Cont) => app.effects.push(Effect::Continue),
        TermEvent::Msg(Msg::Image(Some(image))) => keys::attach(app, &image),
        TermEvent::Msg(Msg::Image(None)) => {
            app.flash("no image on the clipboard of the machine the TUI runs on")
        }
        TermEvent::Msg(Msg::PopOpen(tx, busy)) => app.pop_opened(tx, busy),
        TermEvent::Msg(Msg::PopCols(cols)) => app.pop_cols(cols),
        TermEvent::Msg(Msg::PopGone(why)) => {
            (app.pop, app.pop_listener) = (None, None);
            if let Some(why) = why {
                app.flash(why);
            }
        }
        TermEvent::Mouse(m) => mouse(app, screen, m),
        TermEvent::Tick => match (&mut app.view, screen) {
            (Some(v), _) => v.edge_scroll(),
            (None, Render::Full(f)) => f.edge_scroll(),
            _ => {}
        },
        TermEvent::ColorScheme(_) => termcap::emit(crate::tint::QUERY),
        TermEvent::Msg(Msg::Colors) => {}
    }
}

/// A movement of the pointer with no button down, and nothing else.
fn only_moved(ev: &TermEvent<Msg>) -> bool {
    matches!(ev, TermEvent::Mouse(m) if m.kind == crossterm::event::MouseEventKind::Moved)
}

fn mouse(app: &mut App, screen: &mut Render, m: crossterm::event::MouseEvent) {
    use crossterm::event::{MouseButton::Left, MouseEventKind as Kind};
    let Render::Full(f) = screen else { return };
    let (row, col) = (m.row as usize, m.column as usize);
    if let Some((left, top)) = f.splash_at() {
        let press = matches!(m.kind, Kind::Down(Left));
        if press || m.kind == Kind::Moved || matches!(m.kind, Kind::Drag(_)) {
            let (c, r) = (col as i32 - left as i32, row as i32 - top as i32);
            app.splash.touch(app.ms(), c, r, press);
        }
    }
    if let Some(text) = app.view.as_mut().and_then(|v| v.mouse(m)) {
        app.copy_selected(&text);
        if let Some(v) = app.view.as_mut() {
            v.note = crate::transcript::copied(&text);
        }
    }
    if app.view.is_some() {
        return;
    }
    match m.kind {
        Kind::ScrollUp => f.scroll(3, 0),
        Kind::ScrollDown => f.scroll(-3, 0),
        Kind::Down(Left) if row < f.window().rows => {
            app.composer_pick = None;
            f.select.down(f.window(), row, col)
        }
        Kind::Down(Left) => {
            f.select.clear();
            app.composer_pick = None;
            live::click(app, row - f.window().rows, col);
        }
        Kind::Drag(Left) if app.composer_pick.is_some_and(|p| p.held) => {
            live::drag(app, row as isize - f.window().rows as isize, col)
        }
        Kind::Drag(Left) => f.drag(row, col),
        Kind::Up(Left) if app.composer_pick.is_some_and(|p| p.held) => {
            if let Some(text) = live::release(app) {
                app.copy_selected(&text);
            }
        }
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

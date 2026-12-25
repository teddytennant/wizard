//! What each key does. The composer is readline (tuikit's editor); what is here is everything
//! around it, in the order it is tried: a question waiting on the user, an open list, the
//! keys that work anywhere, then the editor.

use std::time::{Duration, Instant};

use agent_core::{DecideScope, Request};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tuikit::editor::KeyOutcome;

use crate::app::{answer_options, questions, Answer, App, Effect, Setting};
use crate::finder::Ask;
use crate::menu::{self, Kind, List};

pub const LOCAL: &[(&str, &str)] = &[
    ("clear", "start a new session"),
    ("resume", "open an earlier session"),
    ("model", "switch model"),
    ("provider", "switch provider"),
    ("effort", "how hard the model thinks"),
    ("mode", "wizard's mode"),
    ("status", "the session, its model and its context"),
    ("help", "what the keys do"),
    ("copy", "copy the last reply"),
    ("view", "the whole session, nothing cut"),
    ("vim", "vim keys in the composer, on or off"),
    ("rewind", "go back to before an earlier message"),
    ("quit", "leave"),
];

pub fn on_key(app: &mut App, key: KeyEvent) {
    press(app, key);
    crate::modal::settle(app);
}

/// ctrl+b moves the command the turn waits on to the background; ctrl+enter, or ctrl+x ctrl+s
/// where the terminal cannot send it, sends the draft and everything queued to the turn now.
fn turn_key(app: &mut App, key: KeyEvent) -> bool {
    use agent_core::turn_keys::{Chord, Feed};
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let chord = match key.code {
        KeyCode::Enter if ctrl => Chord::CtrlEnter,
        KeyCode::Char('b') if ctrl => Chord::CtrlB,
        KeyCode::Char('s') if ctrl => Chord::CtrlS,
        KeyCode::Char('x') if ctrl => Chord::CtrlX,
        _ => Chord::Other,
    };
    match app.turn_keys.feed(chord) {
        Feed::Pass => return false,
        Feed::Eat => {}
        Feed::SendNow => {
            let text = app.take_draft();
            app.menu = None;
            app.send_now(text);
        }
        Feed::Background => app.background(),
    }
    true
}

/// The newest queued message back into the composer, to change or drop it.
pub fn take_queued(app: &mut App) -> bool {
    if !app.editor.is_empty() {
        return false;
    }
    let Some(q) = app.queue.pop() else {
        return false;
    };
    let q = app.pastes.collapse(&q);
    app.editor.set_text(&q);
    app.taken_back = true;
    true
}

fn press(app: &mut App, mut key: KeyEvent) {
    if key.kind == KeyEventKind::Release {
        return;
    }
    app.typed_at = Instant::now();
    if app.editor.is_empty() {
        app.taken_back = false;
    }
    if app.vim.enabled && key.code == KeyCode::Char('[') && key.modifiers == KeyModifiers::CONTROL {
        key = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    if !(ctrl && matches!(key.code, KeyCode::Char('c' | 'd'))) {
        app.quit_armed = None;
    }
    if std::mem::take(&mut app.status) && key.code == KeyCode::Esc {
        return;
    }
    if app.help {
        app.help = false;
        if key.code == KeyCode::Esc || key.code == KeyCode::Char('?') {
            return;
        }
    }
    if app.pending.is_some() && pending_key(app, key) {
        return;
    }
    if app.rewind.is_some() {
        rewind_key(app, key);
        return;
    }
    if app.menu.is_some() && menu_key(app, key) {
        return;
    }
    if app.stoppable() && turn_key(app, key) {
        return;
    }
    if crate::modal::key(app, key) {
        return;
    }
    // a wait for a model comes before the turn behind it, which has not begun
    if app.loading.is_some() && (key.code == KeyCode::Esc || ctrl && key.code == KeyCode::Char('c'))
    {
        app.loading = None;
        app.send(agent_core::Request::Cancel);
        return;
    }
    match key.code {
        KeyCode::Char('c') if ctrl => {
            // while a turn runs, ctrl+c stops it, first and whatever else is on screen
            if app.stoppable() {
                app.hard_stop();
            } else if !app.editor.is_empty() {
                // the draft goes into the history, where ↑ finds it
                let draft = app.editor.text().to_string();
                app.editor.history_push(&draft);
                app.editor.clear();
                app.menu = None;
            } else if app.quit_armed.is_some() {
                app.quit = true;
            } else {
                app.quit_armed = Some(Instant::now());
            }
            return;
        }
        KeyCode::Char('d') if ctrl && app.editor.is_empty() => {
            // with something to kill, it asks once, the way ctrl+c does
            if app.usage.background_tasks > 0 && app.quit_armed.is_none() {
                app.quit_armed = Some(Instant::now());
            } else {
                app.quit = true;
            }
            return;
        }
        KeyCode::Esc => {
            if app.stoppable() {
                app.interrupt();
            } else if app.signing_in {
                app.signing_in = false;
                app.send(agent_core::Request::Cancel);
            } else if app
                .esc_at
                .is_some_and(|t| t.elapsed() < Duration::from_millis(600))
            {
                app.esc_at = None;
                app.open_rewind();
            } else {
                app.esc_at = Some(Instant::now());
            }
            return;
        }
        KeyCode::Up if take_queued(app) => return,
        KeyCode::Char('o') if ctrl => return app.pop_out(),
        KeyCode::Char('f') if ctrl => return app.find(),
        KeyCode::Char('v') if ctrl => return app.effects.push(Effect::PasteImage),
        // what ctrl+w, ctrl+k or ctrl+u cut from this draft comes back; with nothing cut, the
        // last reply is copied
        KeyCode::Char('y') if ctrl && !app.editor.has_kill() => return app.copy_reply(),
        KeyCode::Char('g') if ctrl => {
            app.effects.push(Effect::EditDraft);
            return;
        }
        KeyCode::Char('l') if ctrl => {
            app.effects.push(Effect::Redraw);
            return;
        }
        KeyCode::Char('r') if ctrl => {
            let mut l = List::history(app.editor.history_entries());
            l.filter("");
            app.menu = Some(l);
            return;
        }
        KeyCode::Char('p') if alt => {
            app.menu = Some(List::models(&app.cfg));
            return;
        }
        KeyCode::BackTab => {
            app.cycle_mode();
            return;
        }
        KeyCode::Char('?') if app.editor.is_empty() && !ctrl && !alt => {
            app.help = true;
            return;
        }
        KeyCode::Enter if shift || alt => {
            app.editor.insert_newline();
            return;
        }
        KeyCode::Char('j') if ctrl => {
            app.editor.insert_newline();
            return;
        }
        KeyCode::Enter => {
            // a backslash at the end of the line is a newline, for terminals that send
            // shift+enter as plain enter
            let t = app.editor.text();
            let c = app.editor.cursor();
            if c == t.len() && t.ends_with('\\') {
                app.editor.backspace();
                app.editor.insert_newline();
                return;
            }
            let text = app.take_draft();
            app.menu = None;
            app.submit(text);
            return;
        }
        _ => {}
    }
    let (before, was) = (app.editor.text().to_string(), app.editor.cursor());
    match app.editor.apply_key(key) {
        KeyOutcome::AtTop => {
            app.editor.history_prev();
        }
        KeyOutcome::AtBottom => {
            app.editor.history_next();
        }
        _ => {}
    }
    // a paste's marker goes as one, and the cursor does not stop inside it
    let (text, at) = (app.editor.text(), app.editor.cursor());
    if let Some((text, at)) = app.pastes.cut_whole(&before, text, at) {
        app.editor.set_text(&text);
        app.editor.set_cursor(at);
    } else {
        let to = app.pastes.outside(text, was, at);
        if to != at {
            app.editor.set_cursor(to);
        }
    }
    refresh_menu(app);
}

/// Text arrived as a paste: it goes in as typed, newlines and all.
pub fn on_paste(app: &mut App, text: &str) {
    app.typed_at = Instant::now();
    if app.providers.paste(text.trim()) {
        app.pump_providers();
        return;
    }
    if app.pending.as_ref().is_some_and(|p| !p.note) {
        app.take_back();
    }
    app.help = false;
    let t = text.replace("\r\n", "\n").replace('\r', "\n");
    if let Some(image) = crate::paste::image_path(&t) {
        return attach(app, &image);
    }
    let (draft, at) = (app.editor.text(), app.editor.cursor());
    if let Some(start) = app.pastes.marker_before(draft, at, &t) {
        // the same again: the text itself, to edit
        let whole = format!("{}{t}{}", &draft[..start], &draft[at..]);
        app.editor.set_text(&whole);
        app.editor.set_cursor(start + t.len());
    } else {
        let t = app.pastes.add(&t);
        app.editor.paste(&t);
    }
    refresh_menu(app);
}

/// Files were found for an `@`. One that was picked before they were is picked now.
pub fn on_found(app: &mut App, found: crate::finder::Found) {
    let current = |m: &&mut List| m.kind == Kind::Files && m.query == found.query;
    let Some(m) = app.menu.as_mut().filter(current) else {
        return;
    };
    m.found(found);
    if let Some(enter) = m.pick.take_if(|_| !m.shown.is_empty() || m.complete) {
        if let Some(item) = m.selected().cloned() {
            app.menu = None;
            choose(app, Kind::Files, item, enter);
        } else if enter {
            // no such file: the Enter that was waiting sends the message
            app.menu = None;
            on_key(app, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        }
    }
}

/// An image goes into the draft as a marker.
pub fn attach(app: &mut App, image: &std::path::Path) {
    match app.pastes.add_image(image, &crate::paste::image_dir()) {
        Ok(marker) => app.editor.paste(&format!("{marker} ")),
        Err(e) => app.flash(format!("could not attach the image: {e}")),
    }
    refresh_menu(app);
}

/// Open, filter or close the `/` and `@` lists to match the draft.
pub fn refresh_menu(app: &mut App) {
    let text = app.editor.text().to_string();
    let cursor = app.editor.cursor();
    let keep_other = matches!(
        app.menu.as_ref().map(|m| m.kind),
        Some(
            Kind::Models
                | Kind::Sessions
                | Kind::History
                | Kind::Rewind
                | Kind::Providers
                | Kind::Field
                | Kind::Efforts
                | Kind::Modes
        )
    );
    if keep_other {
        return;
    }
    if let Some(rest) = text.strip_prefix('/') {
        // a path is not a command
        if !rest.contains(|c: char| c == '/' || c.is_whitespace()) && cursor == text.len() {
            let mut m = match app.menu.take() {
                Some(m) if m.kind == Kind::Slash => m,
                _ => List::slash(&app.commands, LOCAL),
            };
            m.filter(rest);
            app.menu = Some(m);
            return;
        }
    }
    if let Some((at, word)) = menu::at_token(&text, cursor) {
        let word = word.to_string();
        let open = app
            .menu
            .take()
            .filter(|m| m.kind == Kind::Files && m.anchor == at);
        // the tree changes under a session (the agent writes files, a checkout, another pane):
        // it is read again each time the list opens
        let ask = match &open {
            None => Some(Ask::Open(word.clone())),
            Some(m) if m.query != word => Some(Ask::Query(word.clone())),
            Some(_) => None,
        };
        let mut m = open.unwrap_or_else(|| List::files(at));
        if let Some(ask) = ask {
            // until the answer is here, nothing in the list is what was typed
            (m.query, m.loading, m.pick) = (word, true, None);
            if let Some(finder) = &app.finder {
                let _ = finder.send(ask);
            }
        }
        app.menu = Some(m);
        return;
    }
    app.menu = None;
}

fn menu_key(app: &mut App, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let Some(m) = app.menu.as_mut() else {
        return false;
    };
    let kind = m.kind;
    if matches!(kind, Kind::Providers | Kind::Field) {
        // the picker's own keys: the list is drawn from its screen
        app.providers.key(key);
        app.pump_providers();
        return true;
    }
    match key.code {
        KeyCode::Esc => {
            app.menu = None;
            true
        }
        KeyCode::Up => {
            m.up();
            true
        }
        KeyCode::Down => {
            m.down();
            true
        }
        // on a list that keeps its own query the cursor has nowhere to go but the ends
        KeyCode::Home if kind != Kind::Slash && kind != Kind::Files => {
            m.first();
            true
        }
        KeyCode::End if kind != Kind::Slash && kind != Kind::Files => {
            m.last();
            true
        }
        KeyCode::Char('p') if ctrl => {
            m.up();
            true
        }
        KeyCode::Char('n') if ctrl => {
            m.down();
            true
        }
        KeyCode::Char('r') if ctrl && kind == Kind::History => {
            m.down();
            true
        }
        KeyCode::Tab | KeyCode::Enter => {
            let enter = key.code == KeyCode::Enter;
            if kind == Kind::Files && (m.loading || m.shown.is_empty() && !m.complete) {
                // for what was typed, and that is not here yet
                m.pick = Some(enter);
                return true;
            }
            let Some(item) = m.selected().cloned() else {
                if m.loading {
                    // the list is on its way; Enter waits for it
                    return true;
                }
                app.menu = None;
                // nothing matched: Enter means what it always means
                return !enter || !matches!(kind, Kind::Slash | Kind::Files);
            };
            if enter && kind == Kind::Slash {
                use agent_core::commands::{menu_enter, MenuEnter};
                let moved = m.sel != 0;
                let typed = app.editor.text()[1..].to_string();
                let listed = m.all.iter().any(|i| i.value.eq_ignore_ascii_case(&typed));
                match menu_enter(&typed, &item.value, moved, listed) {
                    MenuEnter::Chosen => {}
                    MenuEnter::Typed => {
                        app.menu = None;
                        let text = app.take_draft();
                        app.submit(text);
                        return true;
                    }
                    MenuEnter::Complete => {
                        choose(app, kind, item, false);
                        return true;
                    }
                }
            }
            choose(app, kind, item, enter);
            true
        }
        // the history list has its own query: typing goes there, not into the draft
        KeyCode::Char(c) if kind == Kind::History && !ctrl => {
            let q = format!("{}{c}", m.query);
            m.filter(&q);
            true
        }
        KeyCode::Backspace if kind == Kind::History => {
            let mut q = m.query.clone();
            q.pop();
            m.filter(&q);
            true
        }
        KeyCode::Char(c)
            if matches!(
                kind,
                Kind::Models
                    | Kind::Sessions
                    | Kind::Rewind
                    | Kind::Providers
                    | Kind::Efforts
                    | Kind::Modes
            ) && !ctrl =>
        {
            let q = format!("{}{c}", m.query);
            m.filter(&q);
            true
        }
        KeyCode::Backspace
            if matches!(
                kind,
                Kind::Models
                    | Kind::Sessions
                    | Kind::Rewind
                    | Kind::Providers
                    | Kind::Efforts
                    | Kind::Modes
            ) =>
        {
            let mut q = m.query.clone();
            q.pop();
            m.filter(&q);
            true
        }
        _ => false,
    }
}

fn choose(app: &mut App, kind: Kind, item: menu::Item, enter: bool) {
    app.menu = None;
    match kind {
        Kind::Slash => {
            if item.takes_arg || !enter {
                app.editor.set_text(&format!("/{} ", item.value));
            } else {
                app.editor.clear();
                app.submit(format!("/{}", item.value));
            }
        }
        Kind::Files => {
            let text = app.editor.text().to_string();
            let cursor = app.editor.cursor();
            if let Some((at, _)) = menu::at_token(&text, cursor) {
                let path = &item.value;
                let fits = crate::finder::fits(path);
                let put = match path.ends_with('/') {
                    // into it, for what is there
                    true if fits => format!("@{path}"),
                    _ if fits => format!("@{path} "),
                    _ => format!("\"{path}\" "),
                };
                let t = format!("{}{put}{}", &text[..at], &text[cursor..]);
                app.editor.set_text(&t);
                app.editor.set_cursor(at + put.len());
                if !fits {
                    app.flash("wizard can't read @ paths with spaces: it gets the path");
                }
                refresh_menu(app);
            }
        }
        Kind::Models => {
            app.set(Setting::Model, &item.value);
        }
        Kind::Sessions => {
            if app.turn.is_some() || app.hold.is_some() {
                app.flash(match app.hold {
                    Some(_) => "the session is still loading",
                    None => "finish or stop the turn first (esc)",
                });
                return;
            }
            app.land_payout();
            app.hold = Some(crate::app::Hold::Switch);
            app.send(Request::LoadSession(item.value.clone()));
        }
        Kind::Efforts => app.set(Setting::Effort, &item.value),
        Kind::Modes => app.set(Setting::Mode, &item.value),
        Kind::History => {
            app.editor.set_text(&item.value);
        }
        // the picker takes its own keys before this
        Kind::Providers | Kind::Field => {}
        Kind::Rewind => {
            if let Ok(turn) = item.value.parse() {
                app.preview_rewind(turn);
            }
        }
    }
}

/// Keys while a rewind waits on its choice.
fn rewind_key(app: &mut App, key: KeyEvent) {
    let (files_ok, conv_ok, together, summarize) =
        match app.rewind.as_ref().and_then(|r| r.preview.as_ref()) {
            Some(p) => (
                p.can_rewind_files,
                p.can_rewind_conversation,
                p.together,
                p.can_summarize,
            ),
            None => (false, false, false, false),
        };
    // a backend that puts both back at once has only the one choice
    let (files_ok, conv_ok) = if together {
        (files_ok && conv_ok, files_ok && conv_ok)
    } else {
        (files_ok, conv_ok)
    };
    match key.code {
        KeyCode::Esc => app.rewind = None,
        KeyCode::Enter => app.do_rewind(conv_ok, files_ok),
        KeyCode::Char('c') if conv_ok && !together => app.do_rewind(true, false),
        KeyCode::Char('f') if files_ok && !together => app.do_rewind(false, true),
        KeyCode::Char('s') if summarize && conv_ok => app.do_summarize(),
        _ => {}
    }
}

/// Keys while the model waits on an answer. Returns false to let the key through to the
/// composer.
///
/// Nothing typed as text can answer: an answer is a digit, or Enter on the highlighted option,
/// and only with the composer empty and the question on screen for a moment ([`ARM`]). A
/// letter goes into the composer as the next message would. Tab makes the composer the
/// reason (or a typed answer), and Enter then sends that.
fn pending_key(app: &mut App, key: KeyEvent) -> bool {
    let bare = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if app.held() {
        // a message is being written, and every key is for it. Esc does not wait for a pause:
        // it goes to the question, and answers nothing
        let go = bare && key.code == KeyCode::Esc && app.menu.is_none();
        if go {
            app.set_aside();
        }
        return go || key.code == KeyCode::Tab && app.menu.is_none();
    }
    let Some(p) = app.pending.as_ref() else {
        return false;
    };
    if app.stash.is_some() && !p.note && bare {
        // typing on goes on with the message
        let asks = !questions(&p.req).is_empty();
        let back = match key.code {
            KeyCode::Char(c) => {
                !(p.armed() && (c.is_ascii_digit() && c != '0' || c == ' ' && asks))
            }
            KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Right => true,
            _ => false,
        };
        if back {
            app.take_back();
            return false;
        }
    }
    // a plan is read before it is answered: a key pressed while its text is scrolled away
    // goes back to it, and does nothing else
    let answers = match key.code {
        KeyCode::Enter | KeyCode::Tab | KeyCode::Esc | KeyCode::Up | KeyCode::Down => true,
        KeyCode::Char(c) => c.is_ascii_digit() && app.editor.is_empty(),
        _ => false,
    };
    if bare && answers && app.plan_away() {
        app.to_end = true;
        app.question_drawn(false);
        return true;
    }
    let qs = questions(&p.req);
    let draft_empty = app.editor.is_empty();
    let armed = p.armed();
    let note = p.note;
    let plain_key = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    let reviewing = !qs.is_empty() && p.question >= qs.len();
    let n_opts = match qs.get(p.question) {
        Some(q) => q.options.len(),
        None if reviewing => qs.len(),
        None => answer_options(&p.req).len(),
    };
    if note {
        match key.code {
            KeyCode::Enter if !draft_empty => {
                let text = app.take_draft();
                if qs.is_empty() {
                    answer(app, Answer::Deny, text);
                } else {
                    type_answer(app, text, &qs);
                }
                true
            }
            KeyCode::Enter if !qs.is_empty() => {
                // emptied: there is no typed answer any more
                if let Some(p) = app.pending.as_mut() {
                    p.note = false;
                    if let Some(t) = p.typed.get_mut(p.question) {
                        t.clear();
                    }
                }
                true
            }
            KeyCode::Esc => {
                if let Some(p) = app.pending.as_mut() {
                    p.note = false;
                }
                // not a message: it was a reason, and is not given
                app.editor.clear();
                true
            }
            KeyCode::Enter => true,
            _ => false,
        }
    } else {
        match key.code {
            KeyCode::Tab if plain_key && reviewing => true,
            KeyCode::Tab if plain_key => {
                if let Some(p) = app.pending.as_mut() {
                    p.note = true;
                    let typed = p.typed.get(p.question).filter(|t| !t.is_empty());
                    if let Some(t) = typed.filter(|_| draft_empty) {
                        app.editor.set_text(t);
                    }
                }
                true
            }
            KeyCode::Esc => {
                answer(app, Answer::Deny, String::new());
                true
            }
            _ if !draft_empty => false,
            KeyCode::Left | KeyCode::Right if plain_key && qs.len() > 1 => {
                let at = p.question;
                let to = match key.code {
                    KeyCode::Left => at.saturating_sub(1),
                    _ => (at + 1).min(qs.len()),
                };
                if to != at {
                    go_to(app, to);
                }
                true
            }
            KeyCode::Up => {
                if let Some(p) = app.pending.as_mut() {
                    p.sel = (p.sel + n_opts.max(1) - 1) % n_opts.max(1);
                }
                true
            }
            KeyCode::Down => {
                if let Some(p) = app.pending.as_mut() {
                    p.sel = (p.sel + 1) % n_opts.max(1);
                }
                true
            }
            // in the moment the question appears, Enter answers nothing and a digit is text
            KeyCode::Enter if !armed => true,
            KeyCode::Char(_) if !armed => false,
            KeyCode::Char(c) if plain_key && c.is_ascii_digit() && c != '0' => {
                let i = (c as u8 - b'1') as usize;
                if i < n_opts && reviewing {
                    go_to(app, i);
                } else if i < n_opts {
                    pick(app, i, &qs);
                }
                true
            }
            KeyCode::Char(' ') if reviewing => true,
            KeyCode::Enter if reviewing => {
                send_answers(app, &qs);
                true
            }
            KeyCode::Char(' ') if !qs.is_empty() => {
                let sel = app.pending.as_ref().map_or(0, |p| p.sel);
                pick(app, sel, &qs);
                true
            }
            KeyCode::Enter => {
                let sel = app.pending.as_ref().map_or(0, |p| p.sel);
                match qs.get(p.question) {
                    Some(q) if q.multi => {
                        if p.answer_to(p.question, q).is_empty() {
                            pick(app, sel, &qs);
                        }
                        next_question(app, &qs);
                    }
                    _ => pick(app, sel, &qs),
                }
                true
            }
            _ => false,
        }
    }
}

/// Option `i`: an answer to a permission or plan, a pick for a question.
fn pick(app: &mut App, i: usize, qs: &[crate::app::Question]) {
    let Some(p) = app.pending.as_mut() else {
        return;
    };
    if qs.is_empty() {
        let opts = answer_options(&p.req);
        if let Some(a) = opts.get(i).map(|o| o.0) {
            answer(app, a, String::new());
        }
        return;
    }
    let qi = p.question;
    let Some(q) = qs.get(qi).filter(|q| i < q.options.len()) else {
        return;
    };
    p.sel = i;
    if q.multi {
        if let Some(v) = p.picked.get_mut(qi).and_then(|v| v.get_mut(i)) {
            *v = !*v;
        }
        return;
    }
    // it takes one answer: this, and not what was typed
    p.chosen[qi] = Some(i);
    p.typed[qi].clear();
    next_question(app, qs);
}

/// A typed answer goes with the picks, or in place of the one there can be.
fn type_answer(app: &mut App, text: String, qs: &[crate::app::Question]) {
    let Some(p) = app.pending.as_mut() else {
        return;
    };
    let qi = p.question;
    let Some(q) = qs.get(qi) else {
        return;
    };
    p.typed[qi] = text;
    p.note = false;
    if !q.multi {
        p.chosen[qi] = None;
        next_question(app, qs);
    }
}

/// Show question `to`, or after the last the answers. It has not been seen yet, so no key
/// answers it for a moment.
fn go_to(app: &mut App, to: usize) {
    if let Some(p) = app.pending.as_mut() {
        p.question = to;
        p.sel = p.chosen.get(to).copied().flatten().unwrap_or(0);
        p.note = false;
        p.shown = None;
    }
}

/// On from a question that was answered. One alone needs no looking over.
fn next_question(app: &mut App, qs: &[crate::app::Question]) {
    match app.pending.as_ref().map(|p| p.question + 1) {
        Some(_) if qs.len() == 1 => send_answers(app, qs),
        Some(next) => go_to(app, next),
        None => {}
    }
}

/// The answers go to the model, and into the transcript. One left out is not sent.
fn send_answers(app: &mut App, qs: &[crate::app::Question]) {
    let Some(p) = app.pending.as_ref() else {
        return;
    };
    let all = qs.iter().enumerate();
    let all = all.map(|(i, q)| (q.question.clone(), p.answer_to(i, q)));
    let answers: Vec<(String, String)> = all.filter(|(_, a)| !a.is_empty()).collect();
    if answers.is_empty() {
        app.flash("nothing is answered yet · esc to dismiss");
        return;
    }
    let id = p.req.id.clone();
    for (q, a) in &answers {
        app.note_answer(answer_row("?", &crate::text::clean(q), a));
    }
    app.send(Request::Answer { id, answers });
    app.clear_pending();
    app.after_answer();
}

/// `? Which language… → Rust`, in the transcript after a question is answered.
pub(crate) fn answer_row(glyph: &str, what: &str, answer: &str) -> crate::text::Line {
    use crate::text::{plain, span};
    crate::text::Line::new(vec![
        plain(" ".repeat(crate::transcript::INDENT)),
        span(format!("{glyph} "), crate::style::dim()),
        span(what.to_string(), crate::style::dim()),
        span("  → ", crate::style::dim()),
        span(answer.to_string(), crate::style::bold()),
    ])
}

fn answer(app: &mut App, a: Answer, note: String) {
    let Some(p) = app.pending.as_ref() else {
        return;
    };
    let id = p.req.id.clone();
    let (allow, scope) = match a {
        Answer::Allow => (true, DecideScope::Once),
        Answer::Always => (true, DecideScope::Always),
        Answer::Deny => (false, DecideScope::Once),
    };
    let plan = crate::app::is_plan_request(&p.req);
    if !allow && !plan {
        app.denials += 1;
    }
    if plan {
        let said = if allow {
            "build it".to_string()
        } else if note.is_empty() {
            "keep planning".into()
        } else {
            format!("keep planning: {note}")
        };
        app.note_answer(answer_row("?", "build this plan?", &said));
    }
    app.send(Request::Decide {
        id,
        allow,
        scope,
        note,
    });
    app.clear_pending();
    app.after_answer();
}

impl App {
    /// What the user answered, as one quiet row in the transcript: the prompt was theirs.
    pub fn note_answer(&mut self, row: crate::text::Line) {
        self.gap(crate::app::Block::Notice);
        self.log.push(crate::app::LogEntry::Answer(row.clone()));
        let hang = crate::transcript::INDENT + 2;
        self.commits
            .push(crate::piece::Piece::Wrapped(vec![row], hang));
    }

    /// The question was answered: the turn goes on.
    pub fn after_answer(&mut self) {
        self.set_progress(crate::termcap::Progress::Busy);
    }

    /// Drop flashes and armed keys whose time is up. Called every frame.
    pub fn expire(&mut self) {
        if self.held() && self.typed_at.elapsed() >= crate::app::PAUSE {
            self.set_aside();
        }
        if self
            .flash
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed() > Duration::from_millis(2500))
        {
            self.flash = None;
        }
        if self
            .quit_armed
            .is_some_and(|t| t.elapsed() > Duration::from_secs(2))
        {
            self.quit_armed = None;
        }
        if let Some(p) = &self.payout {
            let ms = p.ended.elapsed().as_millis() as u64;
            let landed = ms >= crate::feel::payout_ms(p.landing == crate::feel::Landing::Jackpot)
                || self.caps.reduced_motion;
            // usage comes in just after the turn ends; wait a moment for the real count
            let waited = !p.usage_wait || p.ended.elapsed() > Duration::from_millis(1500);
            if landed && waited {
                self.land_payout();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::termcap::Caps;

    /// `ping @nobody` with the file list open over `@nobody`.
    fn asking() -> App {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(Caps::from_lookup(&|_| None), std::env::temp_dir(), tx);
        app.editor.set_text("ping @nobody");
        let mut list = List::files(5);
        list.query = "nobody".to_string();
        app.menu = Some(list);
        app
    }

    fn nothing() -> crate::finder::Found {
        crate::finder::Found {
            query: "nobody".to_string(),
            complete: true,
            ..Default::default()
        }
    }

    #[test]
    fn one_enter_sends_a_message_whose_at_word_matches_no_file() {
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        // the search is over
        let mut app = asking();
        on_found(&mut app, nothing());
        on_key(&mut app, enter);
        assert!(app.editor.is_empty(), "{}", app.editor.text());
        assert!(app.menu.is_none());
        // Enter comes first
        let mut app = asking();
        on_key(&mut app, enter);
        assert_eq!(app.editor.text(), "ping @nobody");
        on_found(&mut app, nothing());
        assert!(app.editor.is_empty(), "{}", app.editor.text());
        assert!(app.menu.is_none());
    }
}

//! What each key does. The composer is readline (tuikit's editor); what is here is everything
//! around it, in the order it is tried: a question waiting on the user, an open list, the
//! keys that work anywhere, then the editor.

use std::time::{Duration, Instant};

use agent_core::{DecideScope, Request};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tuikit::editor::KeyOutcome;

use crate::app::{questions, App, Effect};
use crate::menu::{self, Kind, List};

const LOCAL: &[(&str, &str)] = &[
    ("clear", "start a new session"),
    ("resume", "open an earlier session"),
    ("model", "switch model"),
    ("copy", "copy the last reply"),
    ("view", "the last tool output in full"),
    ("rewind", "go back to before an earlier message"),
    ("keys", "what the keys do"),
    ("quit", "leave"),
];

pub fn on_key(app: &mut App, key: KeyEvent) {
    if key.kind == KeyEventKind::Release {
        return;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    if !(ctrl && matches!(key.code, KeyCode::Char('c'))) {
        app.quit_armed = None;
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
    match key.code {
        KeyCode::Char('c') if ctrl => {
            if !app.editor.is_empty() {
                app.editor.clear();
                app.menu = None;
            } else if app.turn.is_some() {
                app.interrupt();
            } else if app.quit_armed.is_some() {
                app.quit = true;
            } else {
                app.quit_armed = Some(Instant::now());
            }
            return;
        }
        KeyCode::Char('d') if ctrl && app.editor.is_empty() => {
            app.quit = true;
            return;
        }
        KeyCode::Esc => {
            if app.turn.is_some() {
                app.interrupt();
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
        // the newest queued message back into the composer, to change or drop it
        KeyCode::Up if app.editor.is_empty() && !app.queue.is_empty() => {
            if let Some(q) = app.queue.pop() {
                app.editor.set_text(&q);
            }
            return;
        }
        KeyCode::Char('o') if ctrl => return app.pop_out(),
        KeyCode::Char('y') if ctrl => return app.copy_reply(),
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
            app.send(Request::Prompt("/plan".into()));
            app.plan = !app.plan;
            app.flash(if app.plan {
                "plan mode on"
            } else {
                "plan mode off"
            });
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
            let text = app.editor.submit();
            app.menu = None;
            app.submit(text);
            return;
        }
        _ => {}
    }
    match app.editor.apply_key(key) {
        KeyOutcome::AtTop => {
            app.editor.history_prev();
        }
        KeyOutcome::AtBottom => {
            app.editor.history_next();
        }
        _ => {}
    }
    refresh_menu(app);
}

/// Text arrived as a paste: it goes in as typed, newlines and all.
pub fn on_paste(app: &mut App, text: &str) {
    app.help = false;
    let t = text.replace("\r\n", "\n").replace('\r', "\n");
    app.editor.paste(&t);
    refresh_menu(app);
}

/// Open, filter or close the `/` and `@` lists to match the draft.
pub fn refresh_menu(app: &mut App) {
    let text = app.editor.text().to_string();
    let cursor = app.editor.cursor();
    let keep_other = matches!(
        app.menu.as_ref().map(|m| m.kind),
        Some(Kind::Models | Kind::Sessions | Kind::History | Kind::Rewind)
    );
    if keep_other {
        return;
    }
    if let Some(rest) = text.strip_prefix('/') {
        if !rest.contains(char::is_whitespace) && cursor == text.len() {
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
        if app.files.is_empty() {
            app.files = menu::list_files(&app.cwd);
        }
        let mut m = match app.menu.take() {
            Some(m) if m.kind == Kind::Files && m.anchor == at => m,
            _ => List::files(&app.files, at),
        };
        m.filter(word);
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
            let Some(item) = m.selected().cloned() else {
                app.menu = None;
                // nothing matched: Enter means what it always means
                return !enter || kind != Kind::Slash;
            };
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
            if matches!(kind, Kind::Models | Kind::Sessions | Kind::Rewind) && !ctrl =>
        {
            let q = format!("{}{c}", m.query);
            m.filter(&q);
            true
        }
        KeyCode::Backspace if matches!(kind, Kind::Models | Kind::Sessions | Kind::Rewind) => {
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
                let mut t = String::new();
                t.push_str(&text[..at]);
                t.push('@');
                t.push_str(&item.value);
                t.push(' ');
                let after = &text[cursor..];
                let at_end = t.len();
                t.push_str(after);
                app.editor.set_text(&t);
                app.editor.set_cursor(at_end);
            }
        }
        Kind::Models => {
            app.send(Request::SetModel(item.value.clone()));
            app.flash(format!("model · {}", item.label));
        }
        Kind::Sessions => {
            if app.turn.is_some() {
                app.flash("finish or stop the turn first (esc)");
                return;
            }
            app.land_payout();
            app.send(Request::LoadSession(item.value.clone()));
        }
        Kind::History => {
            app.editor.set_text(&item.value);
        }
        Kind::Rewind => {
            if let Ok(turn) = item.value.parse() {
                app.preview_rewind(turn);
            }
        }
    }
}

/// Keys while a rewind waits on its choice.
fn rewind_key(app: &mut App, key: KeyEvent) {
    let (files_ok, conv_ok) = match app.rewind.as_ref().and_then(|r| r.preview.as_ref()) {
        Some(p) => (p.can_rewind_files, p.can_rewind_conversation),
        None => (false, false),
    };
    match key.code {
        KeyCode::Esc => app.rewind = None,
        KeyCode::Enter => app.do_rewind(conv_ok, files_ok),
        KeyCode::Char('c') if conv_ok => app.do_rewind(true, false),
        KeyCode::Char('f') if files_ok => app.do_rewind(false, true),
        _ => {}
    }
}

/// Keys while the model waits on an answer. Returns false to let the key through to the
/// composer, which is where a note or a typed answer goes.
fn pending_key(app: &mut App, key: KeyEvent) -> bool {
    let Some(p) = app.pending.as_mut() else {
        return false;
    };
    let draft_empty = app.editor.is_empty();
    let id = p.req.id.clone();
    let qs = questions(&p.req);
    let plain_key = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if !qs.is_empty() {
        let qi = p.question.min(qs.len() - 1);
        let q = &qs[qi];
        match key.code {
            KeyCode::Char(c) if draft_empty && plain_key && c.is_ascii_digit() && c != '0' => {
                let i = (c as u8 - b'1') as usize;
                if i >= q.options.len() {
                    return true;
                }
                if q.multi {
                    if let Some(v) = p.picked.get_mut(qi).and_then(|v| v.get_mut(i)) {
                        *v = !*v;
                    }
                    return true;
                }
                p.answers.push((q.question.clone(), q.options[i].0.clone()));
            }
            KeyCode::Enter => {
                let answer = if !draft_empty {
                    app.editor.submit()
                } else if q.multi {
                    let picks: Vec<String> = q
                        .options
                        .iter()
                        .zip(p.picked.get(qi).cloned().unwrap_or_default())
                        .filter(|(_, on)| *on)
                        .map(|(o, _)| o.0.clone())
                        .collect();
                    if picks.is_empty() {
                        return true;
                    }
                    picks.join(", ")
                } else {
                    return true;
                };
                let p = app.pending.as_mut().expect("checked above");
                p.answers.push((q.question.clone(), answer));
            }
            KeyCode::Esc => {
                app.send(Request::Decide {
                    id,
                    allow: false,
                    scope: DecideScope::Once,
                    note: String::new(),
                });
                app.pending = None;
                app.after_answer();
                return true;
            }
            _ => return false,
        }
        let p = app.pending.as_mut().expect("checked above");
        p.question += 1;
        if p.question >= qs.len() {
            let answers = std::mem::take(&mut p.answers);
            app.send(Request::Answer { id, answers });
            app.pending = None;
            app.after_answer();
        }
        return true;
    }
    let decide = |app: &mut App, allow: bool, scope: DecideScope, note: String| {
        app.send(Request::Decide {
            id: id.clone(),
            allow,
            scope,
            note,
        });
        app.pending = None;
        app.after_answer();
    };
    match key.code {
        KeyCode::Char('y') if draft_empty && plain_key => {
            decide(app, true, DecideScope::Once, String::new())
        }
        KeyCode::Char('a')
            if draft_empty
                && plain_key
                && !app.pending.as_ref().is_some_and(|p| p.req.rule.is_empty()) =>
        {
            decide(app, true, DecideScope::Always, String::new())
        }
        KeyCode::Char('n') if draft_empty && plain_key => {
            decide(app, false, DecideScope::Once, String::new())
        }
        KeyCode::Esc => decide(app, false, DecideScope::Once, String::new()),
        KeyCode::Enter if draft_empty => decide(app, true, DecideScope::Once, String::new()),
        KeyCode::Enter => {
            let note = app.editor.submit();
            decide(app, false, DecideScope::Once, note)
        }
        _ => return false,
    }
    true
}

impl App {
    /// The question was answered: the turn goes on.
    pub fn after_answer(&mut self) {
        self.set_progress(crate::termcap::Progress::Busy);
    }

    /// Drop flashes and armed keys whose time is up. Called every frame.
    pub fn expire(&mut self) {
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
            let landed = p.ended.elapsed().as_millis() as u64 >= crate::feel::PAYOUT_MS
                || self.caps.reduced_motion;
            // usage comes in just after the turn ends; wait a moment for the real count
            let waited = !p.usage_wait || p.ended.elapsed() > Duration::from_millis(1500);
            if landed && waited {
                self.land_payout();
            }
        }
    }
}

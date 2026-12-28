//! ctrl+o: the whole session, nothing cut, in a view of its own.
//!
//! This is the one place the TUI takes the alternate screen, and only while it is open: the
//! scrollback keeps a few lines of each call, and this is where the rest is. It is live (a
//! call that finishes while it is open appears in it), it scrolls and searches with the keys
//! a pager has, and the loop keeps running underneath, so a question from the model is said
//! on its bottom row instead of waiting behind it. Closing it puts the terminal back exactly
//! as it was: the main screen and its scrollback were never touched.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::select::{Selector, Window};
use crate::style;
use crate::text::{encode, plain, span, Encoding, Line};

#[derive(Debug, Default)]
pub struct View {
    /// Rows scrolled up from the bottom. Zero follows the end as it grows.
    pub up: usize,
    /// A search being typed after `/`.
    pub typing: Option<String>,
    /// The last search, for `n` and `N`.
    pub query: String,
    /// Rows of the last render, kept for search.
    rows: Vec<String>,
    /// What the render is of, and its width.
    key: ((usize, usize, usize), usize),
    lines: Vec<Line>,
    pub note: String,
    pub select: Selector,
    window: Window,
    /// The session here, for the view in the TUI itself.
    session: crate::app::Rows,
}

/// Enter the alternate screen, with wheel scrolling sent as arrow keys (mode 1007) since the TUI
/// does not take the mouse.
pub const ENTER: &str = "\x1b[?1049h\x1b[?1007h\x1b[H\x1b[2J";
pub const LEAVE: &str = "\x1b[2J\x1b[?1007l\x1b[?1049l";

/// What the session is doing, for the last row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub waiting: bool,
    pub running: bool,
}

impl State {
    pub fn of(app: &App) -> State {
        State {
            waiting: app.pending.is_some(),
            running: app.turn.is_some(),
        }
    }
}

impl View {
    fn refresh(&mut self, app: &App) {
        let key = (app.transcript_stamp(), app.cols);
        if key != self.key || self.lines.is_empty() {
            let keep = self.session.update(app, app.cols);
            let rows = self.session.all[keep..].to_vec();
            self.set(keep, rows, key);
        }
    }

    /// New rows after the first `keep`, and what they all are of and their width.
    pub fn set(&mut self, keep: usize, lines: Vec<Line>, key: ((usize, usize, usize), usize)) {
        let (before, wide) = (self.lines.len(), self.key.1);
        self.lines.truncate(keep);
        self.rows.truncate(keep);
        self.rows
            .extend(lines.iter().map(|l| l.text().to_lowercase()));
        self.lines.extend(lines);
        self.key = key;
        if wide != key.1 {
            // its rows are not these rows any more
            self.select.clear();
        } else if self.up > 0 {
            // it grew below a reader who scrolled up: they stay where they are
            self.up = (self.up + self.lines.len()).saturating_sub(before);
        }
    }

    /// What the mouse did. The text to copy, when it selected some.
    pub fn mouse(&mut self, m: crossterm::event::MouseEvent) -> Option<String> {
        use crossterm::event::{MouseButton::Left, MouseEventKind as Kind};
        let (row, col) = (m.row as usize, m.column as usize);
        match m.kind {
            Kind::ScrollUp => self.up += 3,
            Kind::ScrollDown => self.up = self.up.saturating_sub(3),
            Kind::Down(Left) if row < self.window.rows => self.select.down(self.window, row, col),
            Kind::Drag(Left) => self.select.drag(self.window, row, col),
            Kind::Up(Left) if self.select.up() => {
                let text = self.selected();
                if !text.trim().is_empty() {
                    return Some(text);
                }
                // nothing shows as selected, so Esc must not go to dropping it
                self.select.clear();
            }
            _ => {}
        }
        None
    }

    /// The frame: the visible window of the transcript and one status row.
    pub fn frame(&mut self, app: &App, rows: usize) -> String {
        self.refresh(app);
        self.draw(app.cols, rows, app.caps.no_color, State::of(app))
    }

    /// The frame of the rows there are.
    pub fn draw(&mut self, cols: usize, rows: usize, no_color: bool, state: State) -> String {
        let body = rows.saturating_sub(1).max(1);
        let total = self.lines.len();
        let max_up = total.saturating_sub(body);
        self.up = self.up.min(max_up);
        let end = total - self.up;
        let start = end.saturating_sub(body);
        self.window = Window {
            top: start,
            rows: body,
            total,
        };
        let enc = Encoding {
            color: !no_color,
            links: true,
        };
        let mut out = String::from("\x1b[?2026h\x1b[?25l\x1b[H");
        for i in 0..body {
            out.push_str("\x1b[K");
            if let Some(l) = self.lines.get(start + i) {
                let l = self.highlight(l.clone(), start + i);
                let l = self.select.paint(start + i, l);
                out.push_str(&encode(&l.truncate(cols), enc));
            }
            out.push_str("\r\n");
        }
        out.push_str("\x1b[K");
        out.push_str(&encode(
            &self.status(state, start, end, total).truncate(cols),
            enc,
        ));
        out.push_str("\x1b[?2026l");
        out
    }

    pub fn window(&self) -> Window {
        self.window
    }

    /// The text that is selected.
    pub fn selected(&self) -> String {
        self.select.text(|i| self.lines.get(i))
    }

    /// A drag held on an edge goes on scrolling.
    pub fn edge_scroll(&mut self) {
        if self.select.edge != 0 {
            let w = self.window;
            let most = w.total.saturating_sub(w.rows);
            let up = self.up as isize + 2 * self.select.edge;
            self.up = up.clamp(0, most as isize) as usize;
            self.window.top = most - self.up;
            self.select.scrolled(self.window);
        }
    }

    fn highlight(&self, l: Line, idx: usize) -> Line {
        if self.query.is_empty() || !self.rows.get(idx).is_some_and(|r| r.contains(&self.query)) {
            return l;
        }
        let mut l = l;
        for s in &mut l.spans {
            s.style = s.style.add_modifier(ratatui::style::Modifier::REVERSED);
        }
        l
    }

    fn status(&self, state: State, start: usize, end: usize, total: usize) -> Line {
        let mut l = Line::new(vec![span(" transcript ", style::dim())]);
        if let Some(t) = &self.typing {
            l.push(span(format!("/{t}"), style::bold()));
            l.push(plain("▏"));
            return l;
        }
        let pos = if total == 0 {
            "empty".to_string()
        } else {
            format!("{}-{end} of {total}", start + 1)
        };
        l.push(span(pos, style::dim()));
        if state.waiting {
            l.push(span(
                "  · wizard is waiting for your answer · q",
                style::warn(),
            ));
        } else if state.running {
            l.push(span("  · running, live", style::dim()));
        }
        if !self.note.is_empty() {
            l.push(plain(format!("  · {}", self.note)));
        }
        l.push(span(
            "   q close · / search · n N · g G · space b",
            style::dim(),
        ));
        l
    }

    fn find(&mut self, forward: bool, body: usize) {
        if self.query.is_empty() {
            return;
        }
        let total = self.rows.len();
        // the row at the top of the window now
        let top = total.saturating_sub(self.up).saturating_sub(body);
        let hits: Vec<usize> = (0..total)
            .filter(|&i| self.rows[i].contains(&self.query))
            .collect();
        let next = if forward {
            hits.iter()
                .copied()
                .find(|&i| i > top)
                .or(hits.first().copied())
        } else {
            hits.iter()
                .rev()
                .copied()
                .find(|&i| i < top)
                .or(hits.last().copied())
        };
        match next {
            Some(i) => {
                // put the hit on the top row
                self.up = total
                    .saturating_sub(i + body)
                    .min(total.saturating_sub(body));
                let at = hits.iter().position(|&h| h == i).map_or(0, |n| n + 1);
                self.note = format!("match {at} of {}", hits.len());
            }
            None => self.note = "no match".into(),
        }
    }

    /// A key while the view is open. Returns false when it closes.
    pub fn key(&mut self, k: KeyEvent, rows: usize) -> bool {
        let body = rows.saturating_sub(1).max(1);
        if let Some(t) = self.typing.as_mut() {
            match k.code {
                KeyCode::Enter => {
                    self.query = t.to_lowercase();
                    self.typing = None;
                    self.find(true, body);
                }
                KeyCode::Esc => self.typing = None,
                KeyCode::Backspace => {
                    t.pop();
                }
                KeyCode::Char(c) => t.push(c),
                _ => {}
            }
            return true;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        self.note.clear();
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('o') if ctrl => return false,
            KeyCode::Char('c') if ctrl => return false,
            KeyCode::Up | KeyCode::Char('k') => self.up += 1,
            KeyCode::Down | KeyCode::Char('j') => self.up = self.up.saturating_sub(1),
            KeyCode::Char('u') if ctrl => self.up += body / 2,
            KeyCode::Char('d') if ctrl => self.up = self.up.saturating_sub(body / 2),
            KeyCode::PageUp | KeyCode::Char('b') => self.up += body,
            KeyCode::PageDown | KeyCode::Char(' ') | KeyCode::Char('f') => {
                self.up = self.up.saturating_sub(body)
            }
            KeyCode::Home | KeyCode::Char('g') => self.up = usize::MAX / 2,
            KeyCode::End | KeyCode::Char('G') => self.up = 0,
            KeyCode::Char('/') => self.typing = Some(String::new()),
            KeyCode::Char('n') => self.find(true, body),
            KeyCode::Char('N') => self.find(false, body),
            _ => {}
        }
        true
    }
}

/// A divider in the transcript.
pub fn divider(text: &str, cols: usize) -> Line {
    let lead = "── ";
    let w = crate::text::width(text) + 4;
    Line::new(vec![
        span(lead, style::dim()),
        span(text.to_string(), style::warn()),
        span(
            format!(" {}", "─".repeat(cols.saturating_sub(w).min(60))),
            style::dim(),
        ),
    ])
}

pub fn blank() -> Line {
    Line::new(vec![plain("")])
}

//! Selecting text with the mouse. Full screen has to take the mouse for the wheel, which takes
//! the terminal's own selection away, so this is all of it: drag, double-click for a word,
//! triple-click for a line, and a drag held at the top or bottom edge scrolls. What is copied
//! is the text as it was written: wrapped rows are joined back up and the margin is left out.

use std::time::{Duration, Instant};

use ratatui::style::Modifier;
use unicode_segmentation::UnicodeSegmentation;

use crate::text::{width, Line, Span};
use crate::transcript::INDENT;

/// A row of the conversation and a column.
pub type Pos = (usize, usize);

/// Clicks this close together, on one cell, are one double or triple click.
const CLICKS: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Unit {
    #[default]
    Cell,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug)]
struct Selection {
    from: Pos,
    to: Pos,
    unit: Unit,
}

/// The rows on screen: the first one's index, how many there are, and how many in all.
#[derive(Clone, Copy, Debug, Default)]
pub struct Window {
    pub top: usize,
    pub rows: usize,
    pub total: usize,
}

#[derive(Debug, Default)]
pub struct Selector {
    sel: Option<Selection>,
    /// The button is down.
    held: bool,
    /// The pointer is on the top (1) or bottom (-1) edge with the button down: rows to scroll
    /// back each tick.
    pub edge: isize,
    col: usize,
    last: Option<(Instant, Pos, u8)>,
}

impl Selector {
    /// The button went down on screen row `row` of the window.
    pub fn down(&mut self, w: Window, row: usize, col: usize) {
        let at = (w.top + row, col);
        let n = match self.last {
            Some((when, pos, n)) if pos == at && when.elapsed() < CLICKS => n % 3 + 1,
            _ => 1,
        };
        self.last = Some((Instant::now(), at, n));
        self.held = true;
        self.edge = 0;
        let unit = match n {
            1 => Unit::Cell,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        // one click selects nothing until it moves
        self.sel = (at.0 < w.total).then_some(Selection {
            from: at,
            to: at,
            unit,
        });
    }

    /// The pointer moved with the button down.
    pub fn drag(&mut self, w: Window, row: usize, col: usize) {
        if !self.held {
            return;
        }
        self.col = col;
        let from = self.sel.map_or(0, |s| s.from.0);
        self.edge = match row {
            // along the top row is not past it
            0 if from > w.top => 1,
            r if r >= w.rows => -1,
            _ => 0,
        };
        self.reach(w, row.min(w.rows.saturating_sub(1)));
    }

    /// The window scrolled under a pointer held on an edge.
    pub fn scrolled(&mut self, w: Window) {
        match self.edge {
            1.. => self.reach(w, 0),
            0 => {}
            _ => self.reach(w, w.rows.saturating_sub(1)),
        }
    }

    fn reach(&mut self, w: Window, row: usize) {
        if let Some(s) = &mut self.sel {
            s.to = ((w.top + row).min(w.total.saturating_sub(1)), self.col);
        }
    }

    /// The button came up. True when there is something to copy.
    pub fn up(&mut self) -> bool {
        self.edge = 0;
        let held = std::mem::take(&mut self.held);
        if !self.active() {
            self.sel = None;
        }
        held && self.sel.is_some()
    }

    pub fn held(&self) -> bool {
        self.held
    }

    /// Something is selected.
    pub fn active(&self) -> bool {
        self.sel
            .is_some_and(|s| s.unit != Unit::Cell || s.from != s.to)
    }

    /// Drop the selection. True when there was one.
    pub fn clear(&mut self) -> bool {
        let was = self.active();
        self.sel = None;
        self.held = false;
        self.edge = 0;
        was
    }

    /// The selected columns of row `i`, the second one past the end.
    fn cols(&self, i: usize, line: &Line) -> Option<(usize, usize)> {
        let s = self.sel.filter(|_| self.active())?;
        let (a, b) = if s.from <= s.to {
            (s.from, s.to)
        } else {
            (s.to, s.from)
        };
        if i < a.0 || i > b.0 {
            return None;
        }
        let end = line.width();
        let mut from = if i == a.0 { a.1 } else { 0 };
        let mut to = if i == b.0 { b.1 + 1 } else { end };
        match s.unit {
            Unit::Cell => {}
            Unit::Line => (from, to) = (0, end),
            Unit::Word => {
                if i == a.0 {
                    from = word(line, a.1).0;
                }
                if i == b.0 {
                    to = word(line, b.1).1;
                }
            }
        }
        Some((from.min(end), to.min(end)))
    }

    /// Row `i` as drawn, what is selected in reverse.
    pub fn paint(&self, i: usize, line: Line) -> Line {
        let Some((from, to)) = self.cols(i, &line).filter(|(a, b)| a < b) else {
            return line;
        };
        let mut out = line.clone();
        out.spans.clear();
        let mut at = 0;
        for s in &line.spans {
            for g in s.text.graphemes(true) {
                let w = width(g);
                // a wide character is selected whole
                let on = at < to && at + w.max(1) > from;
                let style = match on {
                    true => s.style.add_modifier(Modifier::REVERSED),
                    false => s.style,
                };
                match out.spans.last_mut() {
                    Some(p) if p.style == style && p.link == s.link => p.text.push_str(g),
                    _ => out.spans.push(Span {
                        text: g.to_string(),
                        style,
                        link: s.link.clone(),
                    }),
                }
                at += w;
            }
        }
        out
    }

    /// What is selected, as it was written. `line` gives a row of the conversation.
    pub fn text<'a>(&self, line: impl Fn(usize) -> Option<&'a Line>) -> String {
        let Some(s) = self.sel.filter(|_| self.active()) else {
            return String::new();
        };
        let first = s.from.0.min(s.to.0);
        let last = s.from.0.max(s.to.0);
        let mut out = String::new();
        for i in first..=last {
            let Some(l) = line(i) else { break };
            let (mut from, to) = self.cols(i, l).unwrap_or((0, 0));
            let join = l.join.as_ref().filter(|_| i > first);
            match join {
                Some(j) => {
                    out.push_str(&j.glue);
                    from = from.max(j.skip);
                }
                None => {
                    if i > first {
                        out.push('\n');
                    }
                    let margin = l.text().chars().take_while(|c| *c == ' ').count();
                    from = from.max(margin.min(l.join.as_ref().map_or(INDENT, |j| j.skip)));
                }
            }
            let row = slice(l, from, to);
            // the end of a row that was wrapped is the glue's business
            out.push_str(row.trim_end_matches(' '));
        }
        out
    }
}

/// Columns `from..to` of a line.
fn slice(line: &Line, from: usize, to: usize) -> String {
    let mut at = 0;
    let mut out = String::new();
    for g in line.text().graphemes(true) {
        let w = width(g);
        if at < to && at + w.max(1) > from {
            out.push_str(g);
        }
        at += w;
    }
    out
}

/// The columns of the word at `col`: a run of what paths, names and URLs are made of, or one
/// character of anything else.
fn word(line: &Line, col: usize) -> (usize, usize) {
    let part = |g: &str| {
        g.chars()
            .all(|c| c.is_alphanumeric() || "_-./~:@%+#?&=".contains(c))
    };
    let text = line.text();
    let mut run = (0, 0);
    let mut at = 0;
    let mut in_word = false;
    for g in text.graphemes(true) {
        let w = width(g);
        if !(in_word && part(g)) {
            if at > col {
                break;
            }
            run = (at, at);
        }
        in_word = part(g);
        at += w;
        run.1 = at;
    }
    // a sentence's full stop is not part of its last word
    let tail = slice(line, run.0, run.1);
    let kept = tail.trim_end_matches(['.', ':', '?']);
    if !kept.is_empty() && run.0 + width(kept) > col {
        run.1 = run.0 + width(kept);
    }
    if col >= at {
        return (at, at);
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{plain, wrap};

    fn all(lines: &[Line]) -> Window {
        Window {
            top: 0,
            rows: lines.len() + 5,
            total: lines.len(),
        }
    }

    /// What a drag between two cells copies.
    fn drag(lines: &[Line], from: Pos, to: Pos) -> String {
        let mut s = Selector::default();
        s.down(all(lines), from.0, from.1);
        s.drag(all(lines), to.0, to.1);
        assert!(s.up());
        s.text(|i| lines.get(i))
    }

    fn clicks(lines: &[Line], n: usize, at: Pos) -> String {
        let mut s = Selector::default();
        for _ in 0..n {
            s.down(all(lines), at.0, at.1);
            s.up();
        }
        s.text(|i| lines.get(i))
    }

    #[test]
    fn wrapped_text_is_copied_as_it_was_written() {
        let src = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
        for cols in [16, 20, 33] {
            let rows = crate::transcript::markdown(src, cols);
            assert!(rows.len() > 1);
            assert_eq!(drag(&rows, (0, 0), (rows.len() - 1, 99)), src, "{cols}");
        }
        // a list, a quote, code with its indent, and a word longer than a row
        let long = "x".repeat(50);
        let src = format!(
            "- one two three four five six seven\n- next\n\n```\nif a:\n    call({long})\n```"
        );
        let rows = crate::transcript::markdown(&src, 24);
        let got = drag(&rows, (0, 0), (rows.len() - 1, 99));
        assert!(got.contains("one two three four five six seven\n"), "{got}");
        assert!(got.contains(&format!("if a:\n    call({long})")), "{got}");
        let rows = crate::transcript::markdown("> quoted words that go on past the row", 20);
        let got = drag(&rows, (0, 4), (rows.len() - 1, 99));
        assert_eq!(got, "quoted words that go on past the row");
        // and the TUI's own wrapping
        let l = Line::new(vec![plain("  a  bb ccc dddd eeeee ffffff")]);
        let rows = wrap(&l, 12, 4);
        assert_eq!(
            drag(&rows, (0, 0), (rows.len() - 1, 99)),
            "a  bb ccc dddd eeeee ffffff"
        );
    }

    #[test]
    fn words_lines_and_directions() {
        let lines = [
            Line::new(vec![plain("  see src/app.rs:12. ok")]),
            Line::new(vec![plain("  日本語 text")]),
        ];
        assert_eq!(clicks(&lines, 2, (0, 8)), "src/app.rs:12");
        assert_eq!(clicks(&lines, 2, (0, 22)), "ok");
        assert_eq!(clicks(&lines, 3, (0, 8)), "see src/app.rs:12. ok");
        assert_eq!(clicks(&lines, 1, (0, 8)), "", "a click selects nothing");
        assert_eq!(drag(&lines, (1, 4), (0, 6)), "src/app.rs:12. ok\n日本");
        assert_eq!(clicks(&lines, 2, (0, 60)), "", "nothing past the end");
    }

    #[test]
    fn a_wide_character_is_painted_whole_and_text_is_unchanged() {
        let l = Line::new(vec![plain("a日本b")]);
        let mut s = Selector::default();
        let w = all(std::slice::from_ref(&l));
        s.down(w, 0, 2);
        s.drag(w, 0, 3);
        let painted = s.paint(0, l.clone());
        assert_eq!(painted.text(), l.text());
        let on = |s: &&Span| s.style.add_modifier.contains(Modifier::REVERSED);
        let on: String = painted.spans.iter().filter(on).map(|s| &*s.text).collect();
        assert_eq!(on, "日本");
        assert!(s.clear() && !s.clear());
    }
}

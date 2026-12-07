//! Selecting transcript text with the mouse, for the looks that lay the transcript out already
//! wrapped. A look that takes the mouse for the wheel loses the terminal's own selection, so a
//! drag is handled here: the cells go in reverse, and when the button comes up the text goes to
//! the clipboard ([`copy`]).
//!
//! Rows are wrapped by the time they are copied, so a row that went on from the one above it has
//! to be recognised when the text is put back together. A row goes on when the word it starts
//! with would not have fitted at the end of the row above.

use crate::width::display_width;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;

/// A row of the transcript and a display column.
pub type Pos = (usize, usize);

#[derive(Debug, Default)]
pub struct Selection {
    anchor: Option<Pos>,
    head: Pos,
    held: bool,
}

impl Selection {
    /// The button went down on `at`.
    pub fn down(&mut self, at: Pos) {
        self.anchor = Some(at);
        self.head = at;
        self.held = true;
    }

    /// The pointer moved with the button down.
    pub fn drag(&mut self, at: Pos) {
        if self.held {
            self.head = at;
        }
    }

    /// The button came up. True when a range is selected.
    pub fn up(&mut self) -> bool {
        std::mem::take(&mut self.held) && self.range().is_some()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The ends, first to last, when they differ.
    fn range(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor.filter(|a| *a != self.head)?;
        Some((a.min(self.head), a.max(self.head)))
    }

    /// The first selected row.
    pub fn first_row(&self) -> usize {
        self.range().map_or(0, |r| r.0 .0)
    }

    /// Put what is selected in reverse. `top` is the transcript row on screen row 0.
    pub fn paint(&self, buf: &mut Buffer, top: usize, rows: usize, width: u16) {
        let Some((a, b)) = self.range() else { return };
        for y in 0..rows.min(buf.area.height as usize) {
            let i = top + y;
            if i < a.0 || i > b.0 {
                continue;
            }
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == b.0 { b.1 + 1 } else { width as usize };
            for x in from..to.min(width as usize) {
                if let Some(c) = buf.cell_mut((x as u16, y as u16)) {
                    c.modifier.insert(Modifier::REVERSED);
                }
            }
        }
    }

    /// What is selected, as written: `rows` start at the first selected row, and a wrapped row
    /// is joined to the one above it. `limit` is the column a wrapped row ends at or before.
    pub fn text<S: AsRef<str>>(&self, rows: impl Iterator<Item = S>, limit: usize) -> String {
        let Some((a, b)) = self.range() else {
            return String::new();
        };
        let rows: Vec<String> = rows
            .take(b.0 - a.0 + 1)
            .map(|r| r.as_ref().trim_end().to_string())
            .collect();
        // the margin the transcript is padded with is not part of the text
        let margin = rows
            .iter()
            .filter(|r| !r.is_empty())
            .map(|r| indent(r))
            .min();
        let mut out = String::new();
        for (k, row) in rows.iter().enumerate() {
            let i = a.0 + k;
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == b.0 { b.1 + 1 } else { usize::MAX };
            let mut part = slice(row, from.max(margin.unwrap_or(0)), to);
            match k.checked_sub(1).and_then(|p| glue(&rows[p], row, limit)) {
                Some(g) => {
                    out.push_str(g);
                    part = part.trim_start().to_string();
                }
                None if k > 0 => out.push('\n'),
                None => {}
            }
            out.push_str(&part);
        }
        out
    }
}

/// The text of a styled line, for [`Selection::text`].
pub fn plain(l: &Line<'_>) -> String {
    l.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Put `text` on the system clipboard with OSC 52.
pub fn copy(text: &str) {
    use base64::Engine;
    use std::io::Write;
    if crate::term::leaving() {
        return;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
}

fn indent(row: &str) -> usize {
    row.len() - row.trim_start().len()
}

/// What the wrap dropped between `prev` and `row`, when `row` goes on with it.
fn glue(prev: &str, row: &str, limit: usize) -> Option<&'static str> {
    if prev.is_empty() || row.is_empty() || indent(row) < indent(prev) {
        return None;
    }
    let word = row.trim_start().split(' ').next().unwrap_or("");
    let end = display_width(prev);
    if end + 1 + display_width(word) <= limit {
        return None;
    }
    // one word filling a row was cut inside the word
    Some(if end >= limit && !prev.trim_start().contains(' ') {
        ""
    } else {
        " "
    })
}

/// Columns `from..to` of `row`; a wide character is in when any of its cells are.
fn slice(row: &str, from: usize, to: usize) -> String {
    let mut at = 0;
    let mut out = String::new();
    for g in row.graphemes(true) {
        let w = display_width(g);
        if at < to && at + w.max(1) > from {
            out.push_str(g);
        }
        at += w;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn rows(src: &[&str]) -> Vec<Line<'static>> {
        src.iter().map(|s| Line::from(s.to_string())).collect()
    }

    fn drag(lines: &[Line<'static>], a: Pos, b: Pos, limit: usize) -> String {
        let mut s = Selection::default();
        s.down(a);
        s.drag(b);
        assert!(s.up());
        s.text(lines[a.0.min(b.0)..].iter().map(plain), limit)
    }

    #[test]
    fn a_wrapped_paragraph_is_copied_as_one_line() {
        let src = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
        for w in [14, 20, 33] {
            let wrapped = crate::width::wrap(src, w);
            assert!(wrapped.len() > 1);
            let lines: Vec<Line<'static>> = wrapped
                .iter()
                .map(|r| Line::from(format!(" {r}")))
                .collect();
            let got = drag(&lines, (0, 0), (lines.len() - 1, 99), w + 1);
            assert_eq!(got, src, "{w}");
        }
    }

    #[test]
    fn hard_breaks_blank_rows_and_code_keep_their_newlines() {
        let lines = rows(&[
            "  first paragraph, short",
            "",
            "  second",
            "    if a:",
            "        call(b)",
            "  x",
        ]);
        assert_eq!(
            drag(&lines, (0, 0), (5, 99), 30),
            "first paragraph, short\n\nsecond\n  if a:\n      call(b)\nx"
        );
    }

    #[test]
    fn a_word_cut_inside_is_joined_without_a_space() {
        let url = "a".repeat(20);
        let lines = rows(&[&url, &url, "aaaa b"]);
        let want = format!("{}aaaa b", url.repeat(2));
        assert_eq!(drag(&lines, (0, 0), (2, 99), 20), want);
    }

    #[test]
    fn partial_first_and_last_rows_and_either_direction() {
        let lines = rows(&["hello world", "second row", "third row"]);
        assert_eq!(drag(&lines, (0, 6), (2, 4), 40), "world\nsecond row\nthird");
        assert_eq!(drag(&lines, (2, 4), (0, 6), 40), "world\nsecond row\nthird");
        assert_eq!(drag(&lines, (1, 2), (1, 5), 40), "cond");
        let mut s = Selection::default();
        s.down((0, 3));
        assert!(!s.up(), "a click selects nothing");
        assert_eq!(s.text(lines.iter().map(plain), 40), "");
    }

    #[test]
    fn wide_characters_are_copied_whole() {
        let lines = rows(&["a日本b"]);
        assert_eq!(drag(&lines, (0, 2), (0, 3), 40), "日本");
    }

    #[test]
    fn selected_cells_are_painted_in_reverse() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 3));
        let mut s = Selection::default();
        s.down((1, 4));
        s.drag((2, 1));
        s.paint(&mut buf, 0, 3, 6);
        let on = |x, y| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        assert!(!on(5, 0) && !on(3, 1) && on(4, 1) && on(5, 1));
        assert!(on(0, 2) && on(1, 2) && !on(2, 2));
        // scrolled by one, the same rows are one lower on screen
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 3));
        s.paint(&mut buf, 1, 3, 6);
        assert!(on_at(&buf, 4, 0) && on_at(&buf, 0, 1));
    }

    fn on_at(buf: &Buffer, x: u16, y: u16) -> bool {
        buf[(x, y)].modifier.contains(Modifier::REVERSED)
    }
}

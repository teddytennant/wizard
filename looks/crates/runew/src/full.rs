//! The full-screen renderer: the conversation fills the screen above, and what is still
//! moving (running calls, the status row) and the composer are pinned to the bottom.
//!
//! It draws on the alternate screen and keeps the whole transcript itself, so it can scroll
//! it (wheel, PgUp/PgDn) and reflow it on a resize. A frame rewrites only the rows that differ
//! from the last one, by absolute position, inside synchronized output.

use crate::text::{encode, wrap, Encoding, Line};

pub const ENTER: &str = "\x1b[?1049h\x1b[H\x1b[2J";
pub const LEAVE: &str = "\x1b[?1049l";

pub struct Full {
    cols: u16,
    rows: u16,
    prev: Vec<String>,
    enc: Encoding,
    /// The transcript, wrapped to `wrapped_at`.
    lines: Vec<Line>,
    /// The transcript as committed, before wrapping, to wrap again on a resize.
    source: Vec<Line>,
    wrapped_at: usize,
    /// Rows scrolled up from the bottom of the transcript.
    pub up: usize,
}

impl Full {
    pub fn new(cols: u16, rows: u16, enc: Encoding) -> Full {
        Full {
            cols: cols.max(1),
            rows: rows.max(1),
            prev: Vec::new(),
            enc,
            lines: Vec::new(),
            source: Vec::new(),
            wrapped_at: 0,
            up: 0,
        }
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn row_cols(&self) -> usize {
        (self.cols as usize).saturating_sub(1).max(1)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        // everything is drawn again at the new size
        self.prev.clear();
    }

    /// Draw everything again next frame (after something else drew on the screen).
    pub fn forget(&mut self) {
        self.prev.clear();
    }

    /// Append finished rows to the transcript. Marks for the terminal (OSC 133) have no row
    /// here: the alternate screen has no scrollback for them to mark.
    pub fn push(&mut self, commits: Vec<Line>) {
        let w = self.row_cols();
        for c in commits {
            if c.rowless {
                continue;
            }
            let mut c = c;
            c.raw.clear();
            if self.wrapped_at == w {
                let rows = wrap(&c, w, 0);
                // a reader scrolled up keeps their place as new rows arrive below
                if self.up > 0 {
                    self.up += rows.len();
                }
                self.lines.extend(rows);
            }
            self.source.push(c);
        }
    }

    fn rewrap(&mut self) {
        let w = self.row_cols();
        if self.wrapped_at != w {
            self.lines = self.source.iter().flat_map(|l| wrap(l, w, 0)).collect();
            self.wrapped_at = w;
        }
    }

    pub fn scroll(&mut self, by: isize, view: usize) {
        let max = self.lines.len().saturating_sub(view);
        let up = self.up as isize + by;
        self.up = up.clamp(0, max as isize) as usize;
    }

    /// Rows of the transcript area for a bottom of `bottom` rows.
    pub fn view_rows(&self, bottom: usize) -> usize {
        (self.rows as usize).saturating_sub(bottom).max(1)
    }

    /// Rows of transcript below the window, when scrolled up.
    pub fn below(&self) -> usize {
        self.up
    }

    /// One frame: the transcript in the space above `bottom`, `bottom` pinned to the last
    /// rows, the cursor at `cursor` within `bottom`.
    pub fn frame(&mut self, bottom: &[Line], cursor: Option<(usize, usize)>) -> String {
        self.rewrap();
        let rows = self.rows as usize;
        let w = self.row_cols();
        let bottom: Vec<&Line> = bottom
            .iter()
            .rev()
            .take(rows)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let view = rows - bottom.len();
        let max_up = self.lines.len().saturating_sub(view);
        self.up = self.up.min(max_up);
        let end = self.lines.len() - self.up;
        let start = end.saturating_sub(view);
        let mut screen: Vec<String> = Vec::with_capacity(rows);
        for i in 0..view {
            // a short transcript starts at the top, like a page
            match self.lines.get(start + i).filter(|_| start + i < end) {
                Some(l) => screen.push(encode(&l.clone().truncate(w), self.enc)),
                None => screen.push(String::new()),
            }
        }
        for l in &bottom {
            screen.push(encode(&(*l).clone().truncate(w), self.enc));
        }
        let mut out = String::from("\x1b[?2026h\x1b[?25l");
        for (i, row) in screen.iter().enumerate() {
            if self.prev.get(i) == Some(row) {
                continue;
            }
            out.push_str(&format!("\x1b[{};1H\x1b[2K", i + 1));
            out.push_str(row);
        }
        if let Some((r, c)) = cursor {
            let r = view + r.min(bottom.len().saturating_sub(1));
            out.push_str(&format!("\x1b[{};{}H\x1b[?25h", r + 1, c + 1));
        }
        out.push_str("\x1b[?2026l");
        self.prev = screen;
        out
    }

    /// The transcript as plain rows, for a test.
    pub fn transcript_text(&mut self) -> Vec<String> {
        self.rewrap();
        self.lines.iter().map(Line::text).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    fn l(s: &str) -> Line {
        Line::from_str(s, Style::default())
    }

    fn screen(bytes: &str, rows: u16, cols: u16) -> Vec<String> {
        let mut p = vt100::Parser::new(rows, cols, 0);
        p.process(bytes.as_bytes());
        p.screen()
            .rows(0, cols)
            .map(|r| r.trim_end().to_string())
            .collect()
    }

    #[test]
    fn a_short_transcript_starts_at_the_top_and_the_composer_is_at_the_bottom() {
        let mut f = Full::new(30, 8, Encoding::default());
        f.push(vec![l("header"), l("hello")]);
        let out = f.frame(&[l("────"), l("› draft"), l("footer")], Some((1, 7)));
        let s = screen(&out, 8, 30);
        assert_eq!(s[0], "header");
        assert_eq!(s[1], "hello");
        assert_eq!(s[5..], ["────", "› draft", "footer"]);
    }

    #[test]
    fn a_long_transcript_follows_its_end_and_scrolls_back() {
        // one emulator for every frame: a frame only rewrites the rows that changed
        let mut p = vt100::Parser::new(6, 30, 0);
        let mut shown = |bytes: String| -> Vec<String> {
            p.process(bytes.as_bytes());
            p.screen()
                .rows(0, 30)
                .map(|r| r.trim_end().to_string())
                .collect()
        };
        let mut f = Full::new(30, 6, Encoding::default());
        f.push((0..20).map(|i| l(&format!("row {i}"))).collect());
        let bottom = [l("› x")];
        let s = shown(f.frame(&bottom, None));
        assert_eq!(s[..5], ["row 15", "row 16", "row 17", "row 18", "row 19"]);
        f.scroll(5, 5);
        let s = shown(f.frame(&bottom, None));
        assert_eq!(s[0], "row 10");
        // new rows do not move a reader who scrolled up
        f.push(vec![l("row 20")]);
        let s = shown(f.frame(&bottom, None));
        assert_eq!(s[0], "row 10");
    }

    #[test]
    fn an_unchanged_frame_writes_only_the_cursor() {
        let mut f = Full::new(30, 6, Encoding::default());
        f.push(vec![l("a")]);
        let first = f.frame(&[l("› x")], Some((0, 3)));
        let second = f.frame(&[l("› x")], Some((0, 3)));
        assert!(second.len() < first.len() && !second.contains('a'));
    }

    #[test]
    fn a_resize_wraps_the_transcript_again() {
        let mut f = Full::new(40, 10, Encoding::default());
        f.push(vec![l("one two three four five six seven eight")]);
        f.resize(16, 10);
        f.frame(&[], None);
        assert!(f.transcript_text().len() > 1);
        assert!(f
            .transcript_text()
            .iter()
            .all(|r| crate::text::width(r) <= 15));
    }
}

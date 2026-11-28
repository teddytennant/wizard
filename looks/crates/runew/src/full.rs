//! The full-screen renderer: the conversation fills the screen above, and what is still
//! moving (running calls, the status row) and the composer are pinned to the bottom.
//!
//! It draws on the alternate screen and keeps the whole transcript itself, so it can scroll
//! it (wheel, PgUp/PgDn) and reflow it on a resize. A frame rewrites only the rows that differ
//! from the last one, by absolute position, inside synchronized output.

use crate::piece::{Ctx, Piece};
use crate::text::{encode, Encoding, Line};

pub const ENTER: &str = "\x1b[?1049h\x1b[H\x1b[2J";
pub const LEAVE: &str = "\x1b[?1049l";

pub struct Full {
    cols: u16,
    rows: u16,
    prev: Vec<String>,
    enc: Encoding,
    /// The transcript as it was committed, to lay out again at a new width.
    pieces: Vec<Piece>,
    /// The pieces laid out at `laid_at`, end to end.
    lines: Vec<Line>,
    laid_at: usize,
    /// Rows scrolled up from the bottom of the transcript.
    pub up: usize,
    /// Where the cursor was left, `None` when hidden.
    cursor_at: Option<(usize, usize)>,
}

impl Full {
    pub fn new(cols: u16, rows: u16, enc: Encoding) -> Full {
        Full {
            cols: cols.max(1),
            rows: rows.max(1),
            prev: Vec::new(),
            enc,
            pieces: Vec::new(),
            lines: Vec::new(),
            laid_at: 0,
            up: 0,
            cursor_at: None,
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
        self.forget();
    }

    /// Draw everything again next frame (after something else drew on the screen).
    pub fn forget(&mut self) {
        self.prev.clear();
        self.cursor_at = None;
    }

    fn lay(piece: &Piece, w: usize, ctx: &Ctx) -> Vec<Line> {
        // marks for the terminal have no row here: the alternate screen has no scrollback
        piece
            .render(w, ctx)
            .into_iter()
            .filter(|l| !l.rowless)
            .map(|mut l| {
                l.raw.clear();
                l
            })
            .collect()
    }

    /// Add finished pieces to the transcript.
    pub fn push(&mut self, pieces: Vec<Piece>, ctx: &Ctx) {
        let w = self.row_cols();
        for p in pieces {
            if self.laid_at == w {
                let rows = Self::lay(&p, w, ctx);
                // a reader scrolled up keeps their place as new rows arrive below
                if self.up > 0 {
                    self.up += rows.len();
                }
                self.lines.extend(rows);
            }
            self.pieces.push(p);
        }
    }

    /// At a new width every piece is laid out again from what it is, so text joins back up
    /// when the terminal grows as well as wraps when it shrinks.
    fn relay(&mut self, ctx: &Ctx) {
        let w = self.row_cols();
        if self.laid_at != w {
            self.lines = self
                .pieces
                .iter()
                .flat_map(|p| Self::lay(p, w, ctx))
                .collect();
            self.laid_at = w;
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

    /// One frame. The transcript and `live[..flow]` (what is still moving in the
    /// conversation) run on from the top of the screen, one after the other; `live[flow..]`
    /// (the status row, the composer, the footer) is pinned to the last rows. The cursor is at
    /// `cursor` within `live`.
    pub fn frame(
        &mut self,
        ctx: &Ctx,
        live: &[Line],
        flow: usize,
        cursor: Option<(usize, usize)>,
    ) -> String {
        self.relay(ctx);
        let rows = self.rows as usize;
        let w = self.row_cols();
        let flow = flow.min(live.len());
        let (moving, pinned) = live.split_at(flow);
        let pinned: Vec<&Line> = pinned
            .iter()
            .rev()
            .take(rows)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let view = rows - pinned.len();
        let content: Vec<&Line> = self.lines.iter().chain(moving.iter()).collect();
        let max_up = content.len().saturating_sub(view);
        self.up = self.up.min(max_up);
        let end = content.len() - self.up;
        let start = end.saturating_sub(view);
        let mut screen: Vec<String> = Vec::with_capacity(rows);
        for i in 0..view {
            // a short conversation starts at the top, like a page, with what is running
            // right under it
            match content.get(start + i).filter(|_| start + i < end) {
                Some(l) => screen.push(encode(&(*l).clone().truncate(w), self.enc)),
                None => screen.push(String::new()),
            }
        }
        for l in &pinned {
            screen.push(encode(&(*l).clone().truncate(w), self.enc));
        }
        let place = cursor
            .and_then(|(r, c)| r.checked_sub(flow).map(|r| (r, c)))
            .map(|(r, c)| (view + r.min(pinned.len().saturating_sub(1)), c));
        let changed: Vec<usize> = (0..screen.len())
            .filter(|&i| self.prev.get(i) != Some(&screen[i]))
            .collect();
        // a frame that changes nothing writes nothing
        if changed.is_empty() && place == self.cursor_at {
            return String::new();
        }
        let mut out = String::from("\x1b[?2026h\x1b[?25l");
        for i in changed {
            out.push_str(&format!("\x1b[{};1H\x1b[2K", i + 1));
            out.push_str(&screen[i]);
        }
        if let Some((r, c)) = place {
            out.push_str(&format!("\x1b[{};{}H\x1b[?25h", r + 1, c + 1));
        }
        out.push_str("\x1b[?2026l");
        self.prev = screen;
        self.cursor_at = place;
        out
    }

    /// The transcript as plain rows, for a test.
    pub fn transcript_text(&mut self, ctx: &Ctx) -> Vec<String> {
        self.relay(ctx);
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

    fn rows(v: &[&str]) -> Piece {
        Piece::Rows(v.iter().map(|s| l(s)).collect())
    }

    struct Env {
        caps: crate::termcap::Caps,
        cwd: std::path::PathBuf,
    }

    fn env() -> Env {
        Env {
            caps: crate::termcap::Caps::from_lookup(&|_| None),
            cwd: std::env::temp_dir(),
        }
    }

    fn ctx(e: &Env) -> Ctx<'_> {
        Ctx {
            caps: &e.caps,
            cwd: &e.cwd,
        }
    }

    /// One emulator for every frame: a frame only rewrites the rows that changed.
    struct Term(vt100::Parser, u16);

    impl Term {
        fn new(rows: u16, cols: u16) -> Term {
            Term(vt100::Parser::new(rows, cols, 0), cols)
        }
        fn show(&mut self, bytes: String) -> Vec<String> {
            self.0.process(bytes.as_bytes());
            self.0
                .screen()
                .rows(0, self.1)
                .map(|r| r.trim_end().to_string())
                .collect()
        }
    }

    #[test]
    fn a_short_conversation_starts_at_the_top_with_what_is_running_under_it() {
        let e = env();
        let mut t = Term::new(8, 30);
        let mut f = Full::new(30, 8, Encoding::default());
        f.push(vec![rows(&["header", "hello"])], &ctx(&e));
        let live = [l("◐ run  cargo test"), l("────"), l("› draft"), l("footer")];
        let s = t.show(f.frame(&ctx(&e), &live, 1, Some((2, 7))));
        assert_eq!(s[..3], ["header", "hello", "◐ run  cargo test"]);
        assert_eq!(s[5..], ["────", "› draft", "footer"]);
    }

    #[test]
    fn a_long_conversation_follows_its_end_and_scrolls_back() {
        let e = env();
        let mut t = Term::new(6, 30);
        let mut f = Full::new(30, 6, Encoding::default());
        let many: Vec<String> = (0..20).map(|i| format!("row {i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        f.push(vec![rows(&many)], &ctx(&e));
        let bottom = [l("› x")];
        let s = t.show(f.frame(&ctx(&e), &bottom, 0, None));
        assert_eq!(s[..5], ["row 15", "row 16", "row 17", "row 18", "row 19"]);
        f.scroll(5, 5);
        let s = t.show(f.frame(&ctx(&e), &bottom, 0, None));
        assert_eq!(s[0], "row 10");
        // new rows do not move a reader who scrolled up
        f.push(vec![rows(&["row 20"])], &ctx(&e));
        let s = t.show(f.frame(&ctx(&e), &bottom, 0, None));
        assert_eq!(s[0], "row 10");
    }

    #[test]
    fn an_unchanged_frame_writes_nothing() {
        let e = env();
        let mut f = Full::new(30, 6, Encoding::default());
        f.push(vec![rows(&["a"])], &ctx(&e));
        let first = f.frame(&ctx(&e), &[l("› x")], 0, Some((0, 3)));
        assert!(!first.is_empty());
        assert_eq!(f.frame(&ctx(&e), &[l("› x")], 0, Some((0, 3))), "");
        // a cursor that moved is a change
        assert!(!f.frame(&ctx(&e), &[l("› x")], 0, Some((0, 2))).is_empty());
    }

    #[test]
    fn text_joins_back_up_when_the_terminal_grows() {
        let e = env();
        let mut f = Full::new(80, 10, Encoding::default());
        let para = "one two three four five six seven eight nine ten eleven twelve";
        f.push(vec![Piece::Markdown(para.into())], &ctx(&e));
        f.resize(24, 10);
        let narrow = f.transcript_text(&ctx(&e));
        assert!(narrow.len() > 2 && narrow.iter().all(|r| crate::text::width(r) <= 23));
        // every wrapped row keeps the gutter
        assert!(
            narrow
                .iter()
                .filter(|r| !r.is_empty())
                .all(|r| r.starts_with("  ")),
            "{narrow:?}"
        );
        f.resize(80, 10);
        let wide = f.transcript_text(&ctx(&e));
        assert_eq!(wide.iter().filter(|r| !r.is_empty()).count(), 1, "{wide:?}");
    }
}

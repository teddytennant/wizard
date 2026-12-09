//! The full-screen renderer: the conversation fills the screen above, and what is still
//! moving (running calls, the status row) and the composer are pinned to the bottom.
//!
//! It draws on the alternate screen and keeps the whole transcript itself, so it can scroll
//! it (wheel, PgUp/PgDn) and reflow it on a resize. A frame rewrites only the rows that differ
//! from the last one, by absolute position, inside synchronized output.

use crate::piece::{Ctx, Piece};
use crate::select::{Selector, Window};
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
    /// Scrolled back: the row of the conversation at the top of the window, held there while
    /// anything below it grows. `None` follows the end.
    anchor: Option<usize>,
    /// Rows of the conversation and the window's height at the last frame, for scrolling.
    total: usize,
    view: usize,
    /// The window's first row at the last frame.
    top: usize,
    /// What was still moving at the last frame, which can be selected like the rest.
    moving: Vec<Line>,
    pub select: Selector,
    /// Rows drawn over the last ones of the conversation, which stays as it is under them.
    pub overlay: Vec<Line>,
    /// Rows below the window at the last frame.
    below: usize,
    /// Where the cursor was left, `None` when hidden.
    cursor_at: Option<(usize, usize)>,
    /// A picture for the empty space of a session that has said nothing yet, if there is room.
    pub splash: Option<std::sync::Arc<[Line]>>,
    /// Where its top left cell is on the screen, as of the last frame.
    splash_at: Option<(usize, usize)>,
    /// One line centered under the picture, when there is a row free for it.
    pub note: Option<Line>,
    /// Pictures laid out since the last frame, to send before it is drawn. Their rows are
    /// placeholders that show them once they are there.
    send: String,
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
            anchor: None,
            total: 0,
            view: 1,
            top: 0,
            moving: Vec::new(),
            select: Selector::default(),
            overlay: Vec::new(),
            below: 0,
            cursor_at: None,
            splash: None,
            splash_at: None,
            note: None,
            send: String::new(),
        }
    }

    /// Where the picture's top left cell is, column and row, if the last frame drew it.
    pub fn splash_at(&self) -> Option<(usize, usize)> {
        self.splash_at
    }

    /// How many pieces the transcript has.
    pub fn pieces(&self) -> usize {
        self.pieces.len()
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

    fn lay(piece: &Piece, w: usize, ctx: &Ctx, send: &mut String) -> Vec<Line> {
        // this view redraws, so a picture is placeholder cells for an image sent once
        if let Piece::Image(p) = piece {
            let (escape, rows) =
                crate::picture::placeholders(p, w, crate::picture::supported(ctx.caps));
            send.push_str(&escape);
            return rows;
        }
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
                // rows arrive below a reader who scrolled back: the anchor holds their place
                self.lines.extend(Self::lay(&p, w, ctx, &mut self.send));
            }
            self.pieces.push(p);
        }
    }

    /// At a new width every piece is laid out again from what it is, so text joins back up
    /// when the terminal grows as well as wraps when it shrinks.
    fn relay(&mut self, ctx: &Ctx) {
        let w = self.row_cols();
        if self.laid_at != w {
            let before = self.lines.len().max(1);
            self.lines = self
                .pieces
                .iter()
                .flat_map(|p| Self::lay(p, w, ctx, &mut self.send))
                .collect();
            // the same place, about, in the conversation laid out again
            self.anchor = self.anchor.map(|a| a * self.lines.len() / before);
            self.laid_at = w;
            // its rows are not these rows any more
            self.select.clear();
        }
    }

    /// The part of the conversation on screen, for the mouse.
    pub fn window(&self) -> Window {
        Window {
            top: self.top,
            rows: self.view,
            total: self.total,
        }
    }

    /// The text that is selected.
    pub fn selected(&self) -> String {
        let n = self.lines.len();
        self.select.text(|i| {
            self.lines
                .get(i)
                .or_else(|| self.moving.get(i.wrapping_sub(n)))
        })
    }

    /// The pointer moved with the button down. The window stays where it is meanwhile.
    pub fn drag(&mut self, row: usize, col: usize) {
        if self.select.held() && self.anchor.is_none() {
            self.anchor = Some(self.top);
        }
        self.select.drag(self.window(), row, col);
    }

    /// A drag held on an edge goes on scrolling.
    pub fn edge_scroll(&mut self) {
        if self.select.edge != 0 {
            self.scroll(2 * self.select.edge, self.view);
            self.top = self
                .anchor
                .unwrap_or_else(|| self.total.saturating_sub(self.view));
            self.select.scrolled(self.window());
        }
    }

    /// Scroll `by` rows back (negative: forward). Reaching the end follows it again.
    pub fn scroll(&mut self, by: isize, _view: usize) {
        let last_top = self.total.saturating_sub(self.view);
        let top = self.anchor.unwrap_or(last_top) as isize - by;
        let top = top.clamp(0, last_top as isize) as usize;
        self.anchor = (top < last_top).then_some(top);
    }

    /// Another conversation: nothing of this one is left to scroll to or select.
    pub fn start_over(&mut self) {
        self.pieces.clear();
        self.lines.clear();
        self.moving.clear();
        self.select.clear();
        self.anchor = None;
        (self.total, self.top, self.below) = (0, 0, 0);
    }

    /// Follow the end again.
    pub fn to_end(&mut self) {
        self.anchor = None;
    }

    /// Rows of the transcript area for a bottom of `bottom` rows.
    pub fn view_rows(&self, bottom: usize) -> usize {
        (self.rows as usize).saturating_sub(bottom).max(1)
    }

    /// Rows of transcript below the window, when scrolled up.
    pub fn below(&self) -> usize {
        self.below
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
        let last_top = content.len().saturating_sub(view);
        let start = match self.anchor {
            Some(a) if a < last_top || (self.select.held() && a == last_top) => a,
            _ => {
                self.anchor = None;
                last_top
            }
        };
        let end = (start + view).min(content.len());
        self.total = content.len();
        self.view = view;
        self.top = start;
        self.below = content.len() - end;
        let mut screen: Vec<String> = Vec::with_capacity(rows);
        for i in 0..view {
            // a short conversation starts at the top, like a page, with what is running
            // right under it
            match content.get(start + i).filter(|_| start + i < end) {
                Some(l) => {
                    let l = self.select.paint(start + i, (*l).clone());
                    screen.push(encode(&l.truncate(w), self.enc))
                }
                None => screen.push(String::new()),
            }
        }
        self.splash_at = None;
        if let Some(art) = self
            .splash
            .as_ref()
            .filter(|_| content.len() <= 1 && self.overlay.is_empty())
        {
            // in the free rows, a little above the middle, and across from the middle
            let free = view.saturating_sub(content.len());
            if free > art.len() + 1 && w >= crate::splash::W {
                let top = content.len() + (free - art.len()) * 2 / 5;
                let left = (w.saturating_sub(crate::splash::W)) / 2;
                self.splash_at = Some((left, top));
                for (i, l) in art.iter().enumerate() {
                    screen[top + i] = encode(&l.clone().indent(left).truncate(w), self.enc);
                }
                // a blank row under the hat, then the note
                if let Some(note) = self.note.as_ref().filter(|_| free > art.len() + 3) {
                    let left = w.saturating_sub(note.width()) / 2;
                    screen[top + art.len() + 1] =
                        encode(&note.clone().indent(left).truncate(w), self.enc);
                }
            }
        }
        let over = self.overlay.len().min(view);
        for (i, l) in self.overlay[self.overlay.len() - over..].iter().enumerate() {
            screen[view - over + i] = encode(&l.clone().truncate(w), self.enc);
        }
        for l in &pinned {
            screen.push(encode(&(*l).clone().truncate(w), self.enc));
        }
        self.moving = moving.to_vec();
        let place = cursor
            .and_then(|(r, c)| r.checked_sub(flow).map(|r| (r, c)))
            .map(|(r, c)| (view + r.min(pinned.len().saturating_sub(1)), c));
        let changed: Vec<usize> = (0..screen.len())
            .filter(|&i| self.prev.get(i) != Some(&screen[i]))
            .collect();
        // a frame that changes nothing writes nothing
        if changed.is_empty() && place == self.cursor_at && self.send.is_empty() {
            return String::new();
        }
        let mut out = String::from("\x1b[?2026h\x1b[?25l");
        out.push_str(&std::mem::take(&mut self.send));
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
    fn a_reader_scrolled_back_stays_put_while_the_turn_grows() {
        let e = env();
        let mut t = Term::new(6, 30);
        let mut f = Full::new(30, 6, Encoding::default());
        let many: Vec<String> = (0..20).map(|i| format!("row {i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        f.push(vec![rows(&many)], &ctx(&e));
        let mut live = vec![l("› x")];
        t.show(f.frame(&ctx(&e), &live, 0, None));
        f.scroll(5, 5);
        let s = t.show(f.frame(&ctx(&e), &live, 0, None));
        assert_eq!(s[0], "row 10");
        // the running part of the turn gains rows under the window
        for i in 0..4 {
            live.insert(0, l(&format!("streaming {i}")));
            let s = t.show(f.frame(&ctx(&e), &live, i + 1, None));
            assert_eq!(s[0], "row 10", "frame {i}");
        }
        assert!(f.below() > 0);
        // back to the end follows it again
        f.scroll(-1000, 5);
        let s = t.show(f.frame(&ctx(&e), &live, 4, None));
        assert_eq!(f.below(), 0);
        assert!(s[..5].iter().any(|r| r.starts_with("streaming")), "{s:?}");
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

    #[test]
    fn a_picture_fills_the_free_rows_of_an_empty_start_and_only_there() {
        let e = env();
        let art: std::sync::Arc<[Line]> = (0..4).map(|i| l(&format!("art {i}"))).collect();
        let live = [l("────"), l("› "), l("footer")];
        let mut f = Full::new(80, 20, Encoding::default());
        f.push(vec![rows(&["header"])], &ctx(&e));
        f.splash = Some(art.clone());
        let s = Term::new(20, 80).show(f.frame(&ctx(&e), &live, 0, None));
        let at = s.iter().position(|r| r.contains("art 0")).expect("drawn");
        assert!(at > 1 && s[at + 3].contains("art 3"), "{s:?}");
        assert!(s[at].starts_with(' '), "centered across: {:?}", s[at]);
        // a second row in the transcript, or no room, and it is not drawn
        f.push(vec![rows(&["a notice"])], &ctx(&e));
        let s = Term::new(20, 80).show(f.frame(&ctx(&e), &live, 0, None));
        assert!(!s.iter().any(|r| r.contains("art")), "{s:?}");
        let mut small = Full::new(80, 8, Encoding::default());
        small.push(vec![rows(&["header"])], &ctx(&e));
        small.splash = Some(art);
        let s = Term::new(8, 80).show(small.frame(&ctx(&e), &live, 0, None));
        assert!(!s.iter().any(|r| r.contains("art")), "{s:?}");
    }
}

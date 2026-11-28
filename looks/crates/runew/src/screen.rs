//! The inline screen: finished rows go into the terminal's scrollback, and only a small live
//! region at the bottom is redrawn.
//!
//! The conversation never goes to the alternate screen (only ctrl+o's view does, while it is
//! open). Everything the conversation produced is ordinary
//! terminal output, so the terminal's own scrollback, search, selection, reflow and
//! jump-to-prompt work on it, and it is still there after rune exits. The live region (the
//! streaming tail, running tools, the status line, the composer) sits right below the last
//! finished row and is the only part rewritten.
//!
//! A frame is built as one byte string inside synchronized output (mode 2026), so a terminal
//! that supports it never shows a half-drawn region. Rows are never written up to the last
//! column: a row that fills the line leaves the cursor in the pending-wrap state, where an
//! erase takes out the last character.

use crate::text::{encode, Encoding, Line};

pub struct Screen {
    cols: u16,
    rows: u16,
    /// What each live row was last drawn as, encoded.
    prev: Vec<String>,
    /// Display width of each of those rows, for working out a reflow.
    prev_widths: Vec<usize>,
    /// Where the cursor was left, relative to the top of the live region.
    at: (usize, usize),
    /// Set by a resize: the region has to be cleared from this many rows above the cursor and
    /// drawn again, because the terminal reflowed it.
    reflowed: Option<usize>,
    /// The cursor was left showing.
    cursor_shown: bool,
    enc: Encoding,
    sync: bool,
}

impl Screen {
    pub fn new(cols: u16, rows: u16, enc: Encoding) -> Screen {
        Screen {
            cols: cols.max(1),
            rows: rows.max(1),
            prev: Vec::new(),
            prev_widths: Vec::new(),
            at: (0, 0),
            reflowed: None,
            cursor_shown: false,
            enc,
            sync: true,
        }
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// The widest a row may be. One column short of the edge, see the module docs.
    pub fn row_cols(&self) -> usize {
        (self.cols as usize).saturating_sub(1).max(1)
    }

    /// The most live rows that can be redrawn. Anything taller would push its own top into the
    /// scrollback, where the cursor cannot reach it again.
    pub fn max_live(&self) -> usize {
        (self.rows as usize).saturating_sub(1).max(1)
    }

    /// The terminal changed size. It has already reflowed what was on screen: a row we wrote
    /// wider than the new width now takes several rows, so the old region is found by
    /// counting those.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        if cols != self.cols && !self.prev.is_empty() {
            let w = cols as usize;
            let rows_of = |width: usize| width.max(1).div_ceil(w);
            let (row, col) = self.at;
            let above: usize = self.prev_widths.iter().take(row).map(|&x| rows_of(x)).sum();
            let up = above + col / w;
            self.reflowed = Some(self.reflowed.map_or(up, |r| r.max(up)));
        }
        self.cols = cols;
        self.rows = rows.max(1);
    }

    /// Forget what is on screen and draw the whole region again next frame, starting where
    /// the cursor is now. After a suspend or an external program, the region is gone.
    pub fn forget(&mut self) {
        self.prev.clear();
        self.prev_widths.clear();
        self.at = (0, 0);
        self.reflowed = None;
    }

    /// Bytes that wipe the live region and leave the cursor at its top, where the next output
    /// (a shell prompt, another program) can start.
    pub fn clear(&mut self) -> String {
        let mut out = String::new();
        self.go_top(&mut out);
        out.push_str("\x1b[J");
        self.forget();
        out
    }

    fn go_top(&mut self, out: &mut String) {
        let up = match self.reflowed.take() {
            Some(n) => n,
            None => self.at.0,
        };
        out.push('\r');
        if up > 0 {
            out.push_str(&format!("\x1b[{up}A"));
        }
    }

    /// One frame. `commits` go into scrollback above the region, in order; `live` replaces the
    /// region; `cursor` is where the text cursor shows, as (row, column) within `live`, or
    /// `None` to hide it.
    pub fn frame(
        &mut self,
        commits: &[Line],
        live: &[Line],
        cursor: Option<(usize, usize)>,
    ) -> String {
        let max = self.max_live();
        let (live, cursor) = if live.len() > max {
            let cut = live.len() - max;
            let cursor = cursor.and_then(|(r, c)| r.checked_sub(cut).map(|r| (r, c)));
            (&live[cut..], cursor)
        } else {
            (live, cursor)
        };
        let rows: Vec<String> = live
            .iter()
            .map(|l| encode(&l.clone().truncate(self.row_cols()), self.enc))
            .collect();
        let full = !commits.is_empty() || self.reflowed.is_some();
        if !full && rows == self.prev && cursor.map_or((usize::MAX, 0), |c| c) == self.cursor_key()
        {
            return String::new();
        }
        let mut out = String::new();
        if self.sync {
            out.push_str("\x1b[?2026h");
        }
        out.push_str("\x1b[?25l");
        let mut r;
        if full {
            self.go_top(&mut out);
            out.push_str("\x1b[J");
            for c in commits {
                if c.rowless {
                    out.push_str(&c.raw);
                    continue;
                }
                for row in crate::text::wrap(c, self.row_cols(), 0) {
                    out.push_str(&encode(&row, self.enc));
                    out.push_str("\r\n");
                }
            }
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    out.push_str("\r\n");
                }
                out.push_str(row);
            }
            r = rows.len().saturating_sub(1);
        } else {
            // walk down from wherever the cursor was left, rewriting only rows that changed
            r = self.at.0;
            if r > 0 {
                out.push_str(&format!("\r\x1b[{r}A"));
                r = 0;
            }
            for (i, row) in rows.iter().enumerate() {
                if i > r {
                    out.push_str(&"\r\n".repeat(i - r));
                    r = i;
                }
                if self.prev.get(i) != Some(row) {
                    out.push_str("\r\x1b[K");
                    out.push_str(row);
                }
            }
            if rows.len() < self.prev.len() {
                // rows that were there last frame and are not now
                if rows.is_empty() {
                    out.push_str("\r\x1b[J");
                } else {
                    out.push_str("\x1b[B\r\x1b[J\x1b[A");
                }
            }
        }
        // the cursor: up to its row, then across
        let (cr, cc) = cursor.unwrap_or((r, 0));
        let cr = cr.min(rows.len().saturating_sub(1));
        if cr < r {
            out.push_str(&format!("\x1b[{}A", r - cr));
        }
        out.push('\r');
        if cc > 0 {
            out.push_str(&format!("\x1b[{cc}C"));
        }
        if cursor.is_some() {
            out.push_str("\x1b[?25h");
        }
        if self.sync {
            out.push_str("\x1b[?2026l");
        }
        self.at = (cr, cc);
        self.cursor_shown = cursor.is_some();
        self.prev_widths = live
            .iter()
            .map(|l| l.width().min(self.row_cols()))
            .collect();
        self.prev = rows;
        out
    }

    fn cursor_key(&self) -> (usize, usize) {
        if self.cursor_shown {
            self.at
        } else {
            (usize::MAX, 0)
        }
    }
}

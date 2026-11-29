//! What goes into the transcript, kept as what it is rather than as rows: a message, a block
//! of markdown, a finished call, a notice. Rows are made from a piece at whatever width the
//! screen has, so the full-screen view can lay the whole conversation out again when the
//! terminal changes size, and the inline view lays each piece out once on its way into the
//! scrollback.

use std::path::Path;
use std::time::Duration;

use agent_core::{NoticeLevel, ToolCall};

use crate::termcap::Caps;
use crate::text::{wrap, Line};
use crate::transcript;

#[derive(Clone, Debug)]
pub enum Piece {
    Blank,
    /// A mark for the terminal that takes no row (OSC 133).
    Mark(String),
    /// Rows that are laid out already and only get cut to the width: the header, a payout.
    Rows(Vec<Line>),
    /// The user's message.
    User(String),
    Markdown(String),
    Call(Box<CallPiece>),
    /// A `!` command, with its output, and how it ended.
    Shell(Box<CallPiece>, Option<i32>),
    /// Calls that only looked around, as one row.
    Fold(Vec<ToolCall>),
    Notice(NoticeLevel, String),
    /// Rows wrapped to the width, rows after the first indented by `hang`.
    Wrapped(Vec<Line>, usize),
}

#[derive(Clone, Debug)]
pub struct CallPiece {
    pub call: ToolCall,
    pub elapsed: Option<Duration>,
    pub children: usize,
    /// `stopped` or `denied`: the user ended it, it did not fail.
    pub quiet: Option<&'static str>,
}

pub struct Ctx<'a> {
    pub caps: &'a Caps,
    pub cwd: &'a Path,
}

impl Piece {
    pub fn render(&self, cols: usize, ctx: &Ctx) -> Vec<Line> {
        match self {
            Piece::Blank => vec![Line::blank()],
            Piece::Mark(raw) => vec![Line::mark(raw)],
            Piece::Rows(rows) => rows.iter().map(|l| l.clone().truncate(cols)).collect(),
            Piece::User(t) => transcript::user_short(t, cols, ctx.caps.semantic_prompts()),
            Piece::Markdown(src) => transcript::markdown(src, cols),
            Piece::Call(c) => {
                let mut head = transcript::tool_header(
                    &c.call, "●", c.elapsed, c.children, cols, ctx.caps, ctx.cwd,
                );
                if let Some(q) = c.quiet {
                    transcript::mark_quiet(&mut head, q, cols);
                }
                let mut rows = vec![head];
                // a refused call's output only says so again, and so does a stopped one's
                // when all it holds is the word for it; what a stopped run printed is kept
                let out = c
                    .call
                    .output
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let only_says_so = out.is_empty()
                    || out == "terminated by signal"
                    || out == agent_core::INTERRUPTED_OUTPUT;
                if c.quiet.is_none() || (c.quiet == Some("stopped") && !only_says_so) {
                    rows.extend(transcript::tool_body(&c.call, cols, false));
                }
                rows
            }
            Piece::Shell(c, code) => transcript::shell_rows(c, *code, cols),
            Piece::Fold(calls) => transcript::fold_row(calls, cols, ctx.cwd)
                .into_iter()
                .collect(),
            Piece::Notice(level, text) => transcript::notice(*level, text, cols),
            Piece::Wrapped(rows, hang) => rows.iter().flat_map(|l| wrap(l, cols, *hang)).collect(),
        }
    }
}

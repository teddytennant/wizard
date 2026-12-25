//! What goes into the transcript, kept as what it is rather than as rows: a message, a block
//! of markdown, a finished call, a notice. Rows are made from a piece at whatever width the
//! screen has, so the full-screen view can lay the whole conversation out again when the
//! terminal changes size, and the inline view lays each piece out once on its way into the
//! scrollback.

use std::path::Path;
use std::time::Duration;

use agent_core::{NoticeLevel, ToolCall};

use crate::style;
use crate::termcap::Caps;
use crate::text::{plain, span, wrap, Line};
use crate::transcript;

#[derive(Clone, Debug)]
pub enum Piece {
    Blank,
    /// A mark for the terminal that takes no row (OSC 133).
    Mark(String),
    /// The one row the TUI starts with: what is running and where. The model is on the status
    /// line, which can change; this row cannot.
    Header {
        version: String,
        dir: String,
    },
    /// Rows that are laid out already and only get cut to the width: a payout.
    Rows(Vec<Line>),
    /// The user's message.
    User(String),
    /// An image the user sent, drawn under their message.
    Image(std::path::PathBuf),
    Markdown(String),
    /// `git diff` output, drawn like an edit's diff.
    Diff(String),
    Call(Box<CallPiece>),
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
    /// `stopped`, `denied`, `not run` or `not offered`: it did not get to fail.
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
            Piece::Header { version, dir } => vec![header(version, dir, cols)],
            Piece::Rows(rows) => rows.iter().map(|l| l.clone().truncate(cols)).collect(),
            Piece::User(t) => transcript::user_short(t, cols, ctx.caps.semantic_prompts()),
            Piece::Image(p) => crate::picture::rows(p, cols, crate::picture::supported(ctx.caps)),
            Piece::Markdown(src) => transcript::markdown(src, cols),
            Piece::Diff(src) => transcript::unified_rows(src, cols),
            Piece::Call(c) => {
                let mut head =
                    transcript::tool_header(&c.call, "●", c.elapsed, c.children, cols, ctx.cwd);
                if let Some(q) = c.quiet {
                    transcript::mark_quiet(&mut head, q, cols);
                }
                let mut rows = vec![head];
                if c.quiet == Some("denied") {
                    let output = c.call.output.as_deref().unwrap_or("");
                    if let Some(reason) = agent_core::denial_reason(output) {
                        rows.extend(transcript::reason_rows(reason, cols));
                    }
                }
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
                    || out.ends_with("failed: cancelled")
                    || out == agent_core::INTERRUPTED_OUTPUT
                    || out == agent_core::STOPPED_BY_USER;
                if c.quiet.is_none() || (c.quiet == Some("stopped") && !only_says_so) {
                    rows.extend(transcript::tool_body(&c.call, cols, false));
                }
                rows
            }
            Piece::Fold(calls) => transcript::fold_row(calls, cols, ctx.cwd)
                .into_iter()
                .collect(),
            Piece::Notice(level, text) => transcript::notice(*level, text, cols),
            Piece::Wrapped(rows, hang) => rows.iter().flat_map(|l| wrap(l, cols, *hang)).collect(),
        }
    }
}

fn header(version: &str, dir: &str, cols: usize) -> Line {
    let mut l = Line::new(vec![plain("◆ "), span("wizard", style::bold())]);
    if !version.is_empty() {
        l.push(span(format!(" {version}"), style::dim()));
    }
    // the end of a path is the part that says which project this is
    let used: usize = l.spans.iter().map(|s| s.text.chars().count()).sum();
    let dir = keep_end(dir, cols.saturating_sub(used + 2));
    l.push(span(format!("  {dir}"), style::dim()));
    l.truncate(cols)
}

/// `path` in at most `cols` characters, cut at the front.
fn keep_end(path: &str, cols: usize) -> String {
    let len = path.chars().count();
    if len <= cols || cols < 2 {
        return path.to_string();
    }
    let tail: String = path.chars().skip(len + 1 - cols).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod keep_end_tests {
    #[test]
    fn a_long_path_keeps_its_end() {
        assert_eq!(super::keep_end("~/a/b", 10), "~/a/b");
        assert_eq!(super::keep_end("/very/long/way/to/proj", 10), "…y/to/proj");
    }
}

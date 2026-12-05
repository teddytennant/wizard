// OWNER: history-cells
//! Hyperlink-carrying lines. Codex marks web links with OSC 8 and keeps the destination apart
//! from the visible text so width maths never sees it. A `ratatui` cell has no room for a
//! destination, so a link span carries a tag in its `underline_color` (a 24 bit id into a small
//! interner). The tag survives wrapping, patching and the buffer diff, and the two writers
//! (`term::history_insert`, `term::inline`) turn it into `ESC ] 8 ; ; URL BEL` around the cells.
//! No writer ever emits the underline colour itself, so the tag never reaches the terminal as SGR.

use std::ops::Range;

use ratatui::style::Color;
use ratatui::text::{Line, Span};

use crate::width::display_width;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalHyperlink {
    pub columns: Range<usize>,
    pub destination: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HyperlinkLine {
    pub line: Line<'static>,
    pub hyperlinks: Vec<TerminalHyperlink>,
}

impl HyperlinkLine {
    pub fn new(line: Line<'static>) -> Self {
        Self {
            line,
            hyperlinks: Vec::new(),
        }
    }

    pub fn width(&self) -> usize {
        self.line
            .spans
            .iter()
            .map(|s| display_width(&s.content))
            .sum()
    }

    pub fn push_span(&mut self, mut span: Span<'static>, destination: Option<&str>) {
        let cwd = std::env::current_dir().unwrap_or_default();
        let honest = destination.and_then(|d| tuikit::link::markdown(&span.content, d, &cwd));
        if let Some(dest) = honest.filter(|d| !d.starts_with("file:")) {
            let start = self.width();
            self.hyperlinks.push(TerminalHyperlink {
                columns: start..start + display_width(&span.content),
                destination: dest.clone(),
            });
            span.style.underline_color = Some(tuikit::link::tag(&dest));
        }
        self.line.push_span(span);
    }

    pub fn style(mut self, style: ratatui::style::Style) -> Self {
        self.line = self.line.style(style);
        self
    }
}

pub fn visible_lines(lines: Vec<HyperlinkLine>) -> Vec<Line<'static>> {
    lines.into_iter().map(|l| l.line).collect()
}

pub fn plain_hyperlink_lines(lines: Vec<Line<'static>>) -> Vec<HyperlinkLine> {
    lines.into_iter().map(HyperlinkLine::new).collect()
}

/// Tag every web address and existing file in the line so it is written as a link (see
/// `tuikit::link`). Spans are split at the link edges; text without one comes back untouched.
pub fn annotate_links_in_line(line: Line<'static>) -> HyperlinkLine {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut out = HyperlinkLine::new(Line::default().style(line.style));
    out.line.alignment = line.alignment;
    let mut at_col = 0;
    for span in tuikit::link::tag_spans(line.spans, &cwd) {
        let w = display_width(&span.content);
        if let Some(url) = span.style.underline_color.and_then(tuikit::link::url_of) {
            out.hyperlinks.push(TerminalHyperlink {
                columns: at_col..at_col + w,
                destination: url,
            });
        }
        at_col += w;
        out.line.push_span(span);
    }
    out
}

/// The destination a tag stands for.
pub fn url_of(tag: Option<Color>) -> Option<String> {
    tuikit::link::url_of(tag?)
}

/// OSC 8 open (`Some`) or close (`None`), BEL-terminated like Codex's `terminal_hyperlinks.rs`.
pub fn osc8(url: Option<&str>) -> String {
    format!("\x1b]8;;{}\x07", url.unwrap_or(""))
}

pub fn remap_wrapped_line(
    _source: &HyperlinkLine,
    wrapped: Vec<Line<'static>>,
) -> Vec<HyperlinkLine> {
    plain_hyperlink_lines(wrapped)
}

/// `Some` for an http or https destination with a plain host (what OSC 8 may carry).
pub fn web_destination(destination: &str) -> Option<String> {
    tuikit::link::web(destination)
}

//! The block model: how one transcript entry occupies the screen.
//!
//! Gluing a marker to the front of each *logical* line and wrapping afterwards would
//! make a paragraph that soft-wraps lose its marker on every row but the first. So the
//! order is Codex's: wrap the content to the content width first, then decorate every
//! row that came out (`prefix_lines` after `word_wrap_lines` in
//! `codex-rs/tui/src/render/line_utils.rs`, Apache-2.0; see `docs/ui-skins.md`).
//!
//! ```text
//! │PL│         content          │PR│
//! │ 2│           flex           │ 1│
//! ```

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::tui::theme::{self, Token};

use super::blend::Tint;

/// What a block is, so each kind can be decorated differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// The user's echoed prompt.
    User,
    /// An assistant message.
    Assistant,
    /// Model reasoning.
    Thinking,
    /// A tool call and its output.
    Tool,
    /// A system notice.
    Notice,
}

/// The two-column marker that leads a block's content, applied *after*
/// wrapping so continuation rows keep their indent.
///
/// `head` leads the first row, `rest` every row below it. Both must be the
/// same display width or the content goes ragged at the wrap.
#[derive(Debug, Clone, Copy)]
pub struct Marker {
    pub head: &'static str,
    pub rest: &'static str,
    pub token: Token,
    pub bold: bool,
}

impl Marker {
    /// A hanging indent: a glyph, then blanks under it.
    pub const fn hanging(head: &'static str, token: Token, bold: bool) -> Marker {
        Marker {
            head,
            rest: "  ",
            token,
            bold,
        }
    }

    /// No marker at all: the content starts in column zero of its block.
    pub const fn none() -> Marker {
        Marker {
            head: "",
            rest: "",
            token: Token::Faint,
            bold: false,
        }
    }

    /// Display columns this marker occupies.
    pub fn width(&self) -> usize {
        self.head.width()
    }

    /// The style its glyph is painted in.
    pub fn style(&self) -> Style {
        let style = theme::style(self.token);
        if self.bold {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }
}

/// How a skin decorates one block.
#[derive(Debug, Clone, Copy)]
pub struct BlockStyle {
    /// Columns between the accent column and the content.
    pub pad_left: u16,
    /// Columns kept clear at the right, so a tinted slab does not run into
    /// the scrollbar and text does not touch the terminal edge.
    pub pad_right: u16,
    /// Blank rows inside the block, above and below its content. This is what
    /// gives a tinted slab its margin; with no tint it reads as spacing.
    pub pad_y: u16,
    /// A slab behind the block, blended against the terminal's own
    /// background. `None` for skins (and terminals) that have none.
    pub tint: Option<Tint>,
    /// Blank rows before this block when it follows a different kind.
    pub gap_before: u16,
    /// The marker leading the content.
    pub marker: Marker,
}

impl BlockStyle {
    /// The plain house block: a marker, no column, no pads, no slab.
    pub const fn plain(marker: Marker) -> BlockStyle {
        BlockStyle {
            pad_left: 0,
            pad_right: 0,
            pad_y: 0,
            tint: None,
            gap_before: 1,
            marker,
        }
    }

    /// Columns this block's chrome takes before the content starts.
    pub fn indent(&self) -> u16 {
        self.pad_left + self.marker.width() as u16
    }

    /// Content columns available inside `width`.
    pub fn content_width(&self, width: u16) -> u16 {
        width
            .saturating_sub(self.indent())
            .saturating_sub(self.pad_right)
            .max(1)
    }
}

/// Decorate one block's already-wrapped content rows.
///
/// `rows` are the content lines, wrapped to [`BlockStyle::content_width`].
/// What comes back is the block as it will be painted: vertical padding, the
/// marker on the first content row and its continuation on the rest, and the
/// slab carried to the full width so it is a rectangle rather than a ragged edge.
pub fn decorate(style: &BlockStyle, rows: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    let content_width = style.content_width(width);
    let bg = style.tint.and_then(Tint::resolve);
    let total = rows.len() as u16 + style.pad_y * 2;

    let mut out: Vec<Line<'static>> = Vec::with_capacity(total as usize);
    let mut push = |content: Vec<Span<'static>>, marker: Option<&Marker>, first: bool| {
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(content.len() + 4);
        if style.pad_left > 0 {
            spans.push(padding(style.pad_left as usize, bg));
        }
        if let Some(marker) = marker {
            let mark = if first { marker.head } else { marker.rest };
            if !mark.is_empty() {
                spans.push(Span::styled(mark, with_bg(marker.style(), bg)));
            }
        } else if marker_width(style) > 0 {
            spans.push(padding(marker_width(style), bg));
        }
        // Carry the slab to the block's right edge. Without this a tinted
        // block is the shape of its text, which reads as highlighting rather
        // than as a panel.
        let used: usize = content.iter().map(|span| span.content.width()).sum();
        let mut spans = {
            let mut all = spans;
            all.extend(content);
            all
        };
        if bg.is_some() {
            let fill = (content_width as usize).saturating_sub(used) + style.pad_right as usize;
            if fill > 0 {
                spans.push(padding(fill, bg));
            }
        }
        out.push(Line::from(spans));
    };

    for _ in 0..style.pad_y {
        push(Vec::new(), None, false);
    }
    for (index, line) in rows.into_iter().enumerate() {
        let first = index == 0;
        push(line.spans, Some(&style.marker), first);
    }
    for _ in 0..style.pad_y {
        push(Vec::new(), None, false);
    }
    out
}

/// The marker column's width, for the padding rows that have no marker.
fn marker_width(style: &BlockStyle) -> usize {
    style.marker.width()
}

/// A run of `n` blank columns carrying the block's background.
fn padding(n: usize, bg: Option<Color>) -> Span<'static> {
    Span::styled(" ".repeat(n), with_bg(Style::default(), bg))
}

/// `style` with the block's background applied, when there is one.
fn with_bg(style: Style, bg: Option<Color>) -> Style {
    match bg {
        Some(color) => style.bg(color),
        None => style,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> Line<'static> {
        Line::from(Span::raw(text.to_string()))
    }

    fn padded() -> BlockStyle {
        BlockStyle {
            pad_left: 1,
            pad_right: 1,
            pad_y: 1,
            tint: None,
            gap_before: 1,
            marker: Marker::none(),
        }
    }

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn padding_rows_surround_the_content() {
        let decorated = decorate(&padded(), vec![row("one"), row("two")], 20);
        assert_eq!(
            decorated.len(),
            4,
            "two content rows plus a pad row each end"
        );
        assert_eq!(text(&decorated[1]), " one");
    }

    #[test]
    fn a_marker_leads_the_first_row_and_indents_the_rest() {
        let style = BlockStyle::plain(Marker::hanging("⏺ ", Token::Accent, false));
        let decorated = decorate(&style, vec![row("first"), row("second")], 20);
        assert_eq!(text(&decorated[0]), "⏺ first");
        assert_eq!(
            text(&decorated[1]),
            "  second",
            "continuation keeps the column"
        );
    }

    #[test]
    fn content_width_leaves_room_for_every_piece_of_chrome() {
        let style = padded();
        // 1 left pad + 0 marker + 1 right pad = 2 columns of chrome.
        assert_eq!(style.content_width(20), 18);
        assert_eq!(style.indent(), 1);
        // A width narrower than the chrome still yields a usable column rather
        // than zero, so a one-column terminal renders something.
        assert_eq!(style.content_width(1), 1);
    }

    #[test]
    fn a_theme_that_declares_no_slab_paints_none() {
        // `minimal` gives both background tokens `reset`, which is the house
        // rule, this UI paints on the terminal's own background. A block that
        // asks for a tint under such a theme gets no slab, and therefore no
        // padding carrying one out to the edge.
        let _theme = crate::tui::theme::pin(crate::tui::theme::minimal());
        let mut style = padded();
        style.tint = Some(Tint::Raised);
        let plain = decorate(&style, vec![row("hi")], 20);
        let widths: Vec<usize> = plain.iter().map(|line| text(line).width()).collect();
        assert!(
            widths.iter().all(|w| *w < 20),
            "no declared slab means nothing is carried to the edge: {widths:?}"
        );
    }

    #[test]
    fn a_theme_that_declares_a_slab_carries_it_to_the_blocks_edge() {
        // And the other half: a skin's own theme names a slab, so the block
        // becomes a rectangle rather than the ragged shape of its text. This
        // is what makes Codex's user message read as a panel.
        let theme =
            std::sync::Arc::new(crate::tui::theme::load("codex").expect("codex theme loads"));
        let _theme = crate::tui::theme::pin(theme);
        let mut style = padded();
        style.tint = Some(Tint::Raised);
        let painted = decorate(&style, vec![row("hi")], 20);
        for line in &painted {
            assert_eq!(
                text(line).width(),
                20,
                "every row of a slabbed block reaches the edge: {:?}",
                text(line)
            );
        }
    }
}

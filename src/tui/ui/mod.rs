//! Ratatui rendering: pure functions from [`App`] state to widgets. The
//! frames are the codex and grok looks in [`looks`]; what is here is shared by
//! both: the transcript's blocks and tool cards, markdown, the pickers, the
//! overlays, a subagent pane and the session dashboard.
//!
//! Design rules (do not regress):
//! - **Tokens, never colors**: nothing here names a ratatui `Color`. It asks
//!   [`crate::tui::theme`] for a semantic token (`accent`, `muted`,
//!   `tool.failed`, `diff.add`) and the active theme decides, which is what
//!   makes the low-color fallback one mechanism.
//! - **Transparent**: never paint a background color; everything renders on
//!   the terminal's own background so it shows through. Selection reads
//!   through an accent marker + bold, not opaque slabs.
//! - **Meaning never rests on hue alone**: glyphs (✓/✗) and brightness say it
//!   first, so nothing is lost when the palette degrades to 16 colors or to
//!   none at all.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};

use pulldown_cmark::{
    Alignment as MdAlignment, CodeBlockKind, Event as MdEvent, Options, Parser, Tag, TagEnd,
};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use syntect::easy::ScopeRegionIterator;
use syntect::parsing::{ParseState, ScopeStack, SyntaxSet};
use syntect::util::LinesWithEndings;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::agent::ImageSource;
use crate::agent::images::ImageRef;
use crate::agent::session_registry::SessionState;
use crate::agent::transcript::{ToolItem, TranscriptItem};
use crate::config::Mode;
use crate::llm::usage::unix_now;
use crate::tui::app::{App, PaneStatus, Selection, SubagentPane, TranscriptView};
use crate::tui::image_view::{self, ImageBlock, ImageBox, ImageCache};
use crate::tui::skin::{self, BlockKind, ToolLabel};
// An ordinary import: the theme layer is declared once, as `pub mod theme;` in
// `src/lib.rs`. This line used to be `pub use crate::tui::theme;` as well, a
// re-export that kept the historical `crate::tui::ui::theme` path resolving while
// the module moved out of here; every one of those use sites now spells
// `crate::tui::theme`, so the alias is gone. Declaring the module a second time
// (`#[path = "theme.rs"] pub mod theme;`) would compile and build two unrelated
// copies of every type in it, including two of the process-wide active-theme
// slot, so it must never come back that way.
use crate::tui::theme::{self, Token};

mod diff;
mod looks;
pub(crate) mod motion;
mod overlay;
pub(crate) mod permission_prompt;
pub(crate) mod rows;
pub(crate) mod workflow_panel;

pub(crate) use motion::fmt_tokens;

/// The spinner frame for this tick, from the active skin. Skins turn
/// different wheels and the modulus comes from the table, not a constant.
pub(crate) fn spinner_frame(tick: u64) -> char {
    if reduced_motion() {
        return skin::glyphs::still();
    }
    let frames = skin::chrome().spinner;
    frames[(tick as usize) % frames.len()]
}

/// `WIZARD_REDUCED_MOTION=1` freezes the spinner. Read each frame so a test
/// (and a user who exports it mid-session) does not need a restart to matter,
/// and so nothing here queries the terminal.
fn reduced_motion() -> bool {
    matches!(
        std::env::var("WIZARD_REDUCED_MOTION").as_deref(),
        Ok("1") | Ok("true")
    )
}

/// Tallest the multi-line composer grows before it scrolls internally.
const MAX_INPUT_ROWS: u16 = 10;

/// Column an image block hangs in, the same two-space text column a tool
/// card's output and a notice use, so a tool's image lines up under its card.
const IMAGE_INDENT: u16 = 2;

// Style shorthands for the tokens this module reaches for constantly. Each one
// resolves against the *active* theme on every call, so `/theme` takes effect
// on the next frame with no cached styles to invalidate. Rarer tokens are
// spelled `theme::style(Token::…)` at the call site.

/// Dim chrome: rules, gutter marks, hints, list bullets.
pub(super) fn dim() -> Style {
    theme::style(Token::Faint)
}

/// The single accent used for chrome (prompt, gutters, names, markers).
pub(super) fn accent() -> Style {
    theme::style(Token::Accent)
}

/// Secondary text: tool output, the user's echoed prompt, details.
pub(super) fn muted() -> Style {
    theme::style(Token::Muted)
}

/// Inline code, rendered math, and whatever in a code block no scope colors.
fn code() -> Style {
    theme::style(Token::Code)
}

/// Something the user has to read: a failed tool, an error notice.
fn error() -> Style {
    theme::style(Token::Error)
}

/// Something is off but the turn continues.
pub(super) fn warning() -> Style {
    theme::style(Token::Warning)
}

/// Render one frame. The only entry point the main loop calls.
///
/// Each skin owns its *whole* frame, not just the glyphs inside it: Codex and
/// Grok Build lay the screen out differently enough, where the turn status
/// goes, whether there is a status bar at all, what the composer's border
/// carries, that sharing one layout and swapping markers cannot reach either
/// of them. The shared parts (the transcript blocks, the pickers, the diff
/// sidebar, a subagent pane) are helpers both call.
pub fn draw(frame: &mut Frame, app: &App) {
    app.text_origins.borrow_mut().clear();
    app.rows.borrow_mut().begin();
    match skin::active().frame() {
        skin::Skin::Grok => looks::grok::draw(frame, app),
        _ => looks::codex::draw(frame, app),
    }
    // A drag over an overlay copies the overlay, which has no gutter.
    if overlay_open(app) {
        app.text_origins.borrow_mut().clear();
    }
}

/// The panels that open over the transcript (`body`) in either frame: the
/// workflow panel, and the keys, history search, find and task overlays.
pub(super) fn draw_panels(frame: &mut Frame, app: &App, body: Rect) {
    if let Some(panel) = &app.workflow_panel {
        workflow_panel::draw(frame, panel, body);
    }
    if app.keys_help || app.task_view || app.history_search.is_some() || app.find.is_some() {
        overlay::draw(frame, app, body);
    }
}

/// Where an open Ctrl-F search puts a transcript of `total` laid out lines in
/// a view `height` rows tall: the line of the match it is on, and the first
/// line shown, which puts that match a third of the way down. Records the
/// count for the find bar. `None` with no search or no match.
pub(super) fn find_in(app: &App, lines: &[Line], height: usize) -> Option<(usize, usize)> {
    let query = app.find.as_deref().filter(|query| !query.is_empty())?;
    let query = query.to_lowercase();
    let hits: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            let text: String = line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            text.to_lowercase().contains(&query)
        })
        .map(|(index, _)| index)
        .collect();
    let last = hits.len().checked_sub(1);
    let found = last.map(|last| {
        let nth = app.overlay_index.min(last);
        let line = hits[last - nth];
        let max_scroll = lines.len().saturating_sub(height);
        let start = line.saturating_sub(height / 3).min(max_scroll);
        let found = crate::tui::app::Found {
            nth,
            total: hits.len(),
            scroll: start.min(u16::MAX as usize) as u16,
        };
        (line, start, found)
    });
    app.transcript.found.set(found.map(|(_, _, found)| found));
    found.map(|(line, start, _)| (line, start))
}

/// Mark every match of the open search in screen row `row`, as a selection is.
pub(super) fn paint_found(buf: &mut Buffer, row: Rect, app: &App) {
    let Some(query) = app.find.as_deref().filter(|query| !query.is_empty()) else {
        return;
    };
    let query = query.to_lowercase();
    let symbols: Vec<String> = (row.x..row.right())
        .map(|x| {
            buf.cell(Position::new(x, row.y))
                .map_or(String::new(), |cell| cell.symbol().to_lowercase())
        })
        .collect();
    let text = symbols.concat();
    for (at, _) in text.match_indices(&query) {
        let mut offset = 0;
        for (x, symbol) in (row.x..).zip(&symbols) {
            if (at..at + query.len()).contains(&offset)
                && let Some(cell) = buf.cell_mut(Position::new(x, row.y))
            {
                highlight_cell(cell);
            }
            offset += symbol.len();
        }
    }
}

/// Paint the drag-selection overlay onto a finished frame.
///
/// Codex cells are `Reset` on `Reset`: reverse video is the highlight, same
/// as the terminal's own. Grok (and any other skin that paints a page
/// background) leaves `Reset` fg on a concrete bg; reverse of that is
/// terminal-defined and often invisible over SSH. Swap the concrete colors
/// instead, filling a missing fg from `Token::Muted` so the selection is a
/// dark-on-light slab the user can actually see.
pub(super) fn paint_selection(
    buf: &mut Buffer,
    selection: &Selection,
    area: Rect,
    origins: &[(u16, u16, u16)],
) {
    for row in selected_rows(buf, selection, area, origins) {
        for x in row.start..row.end {
            if let Some(cell) = buf.cell_mut(Position::new(x, row.y)) {
                highlight_cell(cell);
            }
        }
    }
}

fn highlight_cell(cell: &mut ratatui::buffer::Cell) {
    let fg = cell.fg;
    let bg = cell.bg;
    let fg_reset = matches!(fg, Color::Reset);
    let bg_reset = matches!(bg, Color::Reset);
    if fg_reset && bg_reset {
        cell.modifier.insert(Modifier::REVERSED);
        return;
    }
    let new_fg = if bg_reset {
        theme::color(Token::BgBase)
    } else {
        bg
    };
    let new_bg = if fg_reset {
        theme::color(Token::Muted)
    } else {
        fg
    };
    if matches!(new_fg, Color::Reset) && matches!(new_bg, Color::Reset) {
        cell.modifier.insert(Modifier::REVERSED);
        return;
    }
    cell.set_fg(new_fg);
    cell.set_bg(new_bg);
}

/// Word under `(x, y)` on a finished frame. Double-click uses this so a copy
/// over SSH does not depend on drag events surviving the mux.
pub(super) fn word_selection(buf: &Buffer, x: u16, y: u16) -> Option<Selection> {
    let area = buf.area;
    if y >= area.height || x >= area.width {
        return None;
    }
    let wordish = |col: u16| buf.cell(Position::new(col, y)).is_some_and(cell_is_word);
    if !wordish(x) {
        return Some(Selection {
            anchor: (x, y),
            head: (x, y),
            dragging: false,
        });
    }
    let mut start = x;
    while start > 0 && wordish(start - 1) {
        start -= 1;
    }
    let mut end = x;
    while end + 1 < area.width && wordish(end + 1) {
        end += 1;
    }
    Some(Selection {
        anchor: (start, y),
        head: (end, y),
        dragging: false,
    })
}

fn cell_is_word(cell: &ratatui::buffer::Cell) -> bool {
    let s = cell.symbol();
    if s.is_empty() {
        return false;
    }
    s.chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Visible text of row `y`, gutter skipped via `origins`. Triple-click uses this.
pub(super) fn line_selection(
    buf: &Buffer,
    y: u16,
    origins: &[(u16, u16, u16)],
) -> Option<Selection> {
    let area = buf.area;
    if y >= area.height {
        return None;
    }
    let (start, right) = origins
        .iter()
        .find(|&&(row, _, _)| row == y)
        .map_or((0, area.width), |&(_, left, right)| {
            (left, right.min(area.width))
        });
    let start = start.min(area.width.saturating_sub(1));
    let mut end = right.saturating_sub(1).max(start);
    while end > start {
        let blank = buf
            .cell(Position::new(end, y))
            .is_none_or(|c| c.symbol().trim().is_empty());
        if !blank {
            break;
        }
        end -= 1;
    }
    Some(Selection {
        anchor: (start, y),
        head: (end, y),
        dragging: false,
    })
}

/// Per-row spans `(y, start_x, end_x_exclusive)` a selection covers over a grid
/// `width` × `height`. Reading-order flow: the first row runs from the start
/// column to the edge, full rows in between, the last row from the edge to the
/// head column (inclusive). Shared by the highlight overlay and the clipboard
/// extraction so what's shown is exactly what's copied.
pub(super) fn selection_rows(
    selection: &Selection,
    width: u16,
    height: u16,
) -> Vec<(u16, u16, u16)> {
    let ((start_x, start_y), (end_x, end_y)) = selection.ordered();
    let mut rows = Vec::new();
    let last_y = end_y.min(height.saturating_sub(1));
    for y in start_y..=last_y {
        let row_start = if y == start_y { start_x } else { 0 }.min(width);
        // Include the cell under the head: end column + 1, clamped to the edge.
        let row_end = if y == end_y {
            end_x.saturating_add(1)
        } else {
            width
        }
        .min(width);
        if row_start < row_end {
            rows.push((y, row_start, row_end));
        }
    }
    rows
}

/// One screen row of a selection: the cells `start..end` on row `y` are what a
/// copy takes from it and what the highlight covers, and `text` is the copy.
struct SelectedRow {
    y: u16,
    start: u16,
    end: u16,
    text: String,
}

/// The rows of `selection` as copied and as highlighted, which are the same
/// cells so that what is shown selected is exactly what lands on the clipboard.
///
/// `origins` is the frame's [`App::text_origins`](crate::tui::app::App): on a
/// transcript row, the cells left of the text are gutter (the side margin,
/// the `· `/`❯ `/`• ` marker, the grok rail) and the cells from the recorded
/// end on are the scrollbar. Neither is taken. Trailing blanks are dropped
/// per row, so the copy isn't padded out to the row width. Shared leading
/// spaces across the rows are then skipped too, which is what handles a code
/// block's inset and rows with no recorded origin.
fn selected_rows(
    buf: &Buffer,
    selection: &Selection,
    area: Rect,
    origins: &[(u16, u16, u16)],
) -> Vec<SelectedRow> {
    let mut rows: Vec<SelectedRow> = selection_rows(selection, area.width, area.height)
        .into_iter()
        .map(|(y, start, end)| {
            let (start, end) = origins
                .iter()
                .find(|&&(row, _, _)| row == y)
                .map_or((start, end), |&(_, left, right)| {
                    (start.max(left), end.min(right))
                });
            let mut text = String::new();
            let mut last = start;
            for x in start..end {
                if let Some(cell) = buf.cell(Position::new(x, y)) {
                    text.push_str(cell.symbol());
                    if !cell.symbol().trim().is_empty() {
                        last = x + cell.symbol().width().max(1) as u16;
                    }
                }
            }
            SelectedRow {
                y,
                start,
                end: last.min(end),
                text: text.trim_end().to_string(),
            }
        })
        .collect();
    let lines: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
    let starts: Vec<u16> = rows.iter().map(|row| row.start).collect();
    let skips = shared_indent_skips(&lines, &starts);
    for (row, skip) in rows.iter_mut().zip(skips) {
        row.text = row.text.chars().skip(skip).collect();
        row.start = (row.start + skip as u16).min(row.end);
    }
    rows
}

/// Extract the text under a selection from a rendered cell buffer, in reading
/// order, one `\n` per screen row. See [`selected_rows`] for what is left out.
pub fn selection_text(buf: &Buffer, selection: &Selection, origins: &[(u16, u16, u16)]) -> String {
    let rows = selected_rows(buf, selection, buf.area, origins);
    let out = rows
        .iter()
        .map(|row| row.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    // A selection of only blank cells trims to nothing; report it as empty so
    // the caller skips the copy.
    if out.trim().is_empty() {
        String::new()
    } else {
        out
    }
}

/// How many leading spaces to drop from each line: the run every non-blank
/// line shares.
///
/// A drag across a Wizard transcript almost always includes the gutter: the
/// body is inset one column from the terminal edge, assistant rows start
/// `· `, user rows `❯ `, grok rows a rail plus two pads. Those columns are
/// chrome. Relative indent inside the selection (code fences, nested lists)
/// is left alone because it is not shared.
///
/// `starts` is the screen column each line was read from. Stream selection
/// starts the first row at the click and the rows below at the left edge (or
/// their text origin), so indent is compared by the column the text lands
/// in, not by how many spaces each line happens to begin with. Comparing
/// space counts is how a copy used to grow a left margin after line one.
fn shared_indent_skips(lines: &[&str], starts: &[u16]) -> Vec<usize> {
    // A one-line drag of indented code has nothing to compare against, so the
    // indent is content. The gutter only becomes obvious across several rows.
    let leading = |line: &str| line.chars().take_while(|c| *c == ' ').count();
    let text_column = |index: usize, line: &str| starts[index] as usize + leading(line);
    let mut min = None;
    let mut count = 0usize;
    for (index, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let n = text_column(index, line);
        count += 1;
        min = Some(min.map_or(n, |m: usize| m.min(n)));
    }
    let Some(indent) = min.filter(|_| count >= 2) else {
        return vec![0; lines.len()];
    };
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            if line.is_empty() {
                0
            } else {
                indent.saturating_sub(starts[index] as usize)
            }
        })
        .collect()
}

/// Colored span for a mode name: genie is quiet, sovereign is a warning,
/// chat is an accent (it has none of the project tools, which is worth seeing).
pub(super) fn mode_span(mode: Mode) -> Span<'static> {
    match mode {
        Mode::Genie => Span::styled("genie", muted()),
        Mode::Sovereign => Span::styled("sovereign", warning().bold()),
        Mode::Chat => Span::styled("chat", accent().bold()),
    }
}

/// The status-bar model label. Loud (accent, bold) while `/fusion` or `/ultra`
/// is on, dim otherwise. Both cost several× the tokens of a plain turn, fusion
/// runs every turn through a panel of models, ultra fans the active one out over
/// N drafting candidates, and both are sticky, so neither is left running
/// unnoticed. Ultra also gets its own `ULTRA ×N` chip in
/// [`draw_status_bar`](self::draw_status_bar), because unlike fusion it does not
/// change the model string this label renders.
pub(super) fn model_span(app: &App) -> Span<'static> {
    if app.fusion_active || app.ultra.is_some() {
        Span::styled(app.status.model.clone(), accent().bold())
    } else {
        Span::styled(app.status.model.clone(), muted())
    }
}

/// Render model reasoning ("thinking") as plain dimmed-italic lines.
/// No markdown: reasoning is background noise, not the answer.
fn thinking_text(message: &str) -> Text<'static> {
    let style = dim().italic();
    let lines: Vec<Line<'static>> = message
        .lines()
        .map(|line| Line::from(Span::styled(line.to_string(), style)))
        .collect();
    Text::from(lines)
}

/// What a rendered transcript row belongs to. Rows are wrapped and sliced by
/// the scroll before anything is painted, so this is how a row on screen is
/// traced back to what put it there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowTag {
    /// Ordinary text.
    Text,
    /// The *header* line of the tool card at this transcript index, the
    /// click-to-toggle target.
    Card(usize),
    /// The one-line summary of a turn's work. The index is that turn's first
    /// tool. A click or Enter opens the cards; it is not itself a card.
    Group(usize),
    /// Row `row` of the image block at `slot` in its item's images. The row
    /// is left blank in the text and the pixels are painted into it afterwards
    /// (see [`paint_images`]), so an image scrolls and clips like any other
    /// content.
    Image { slot: usize, row: u16 },
}

/// The cells an image may take in a transcript body: the text column it hangs
/// in, capped so it stays a thumbnail, and never more than half the viewport,
/// one image cannot push the conversation off the screen.
pub(super) fn image_box(inner: Rect) -> ImageBox {
    ImageBox {
        cols: inner
            .width
            .saturating_sub(IMAGE_INDENT)
            .min(image_view::MAX_COLS),
        rows: (inner.height / 2).clamp(1, image_view::MAX_ROWS),
    }
}

/// Is a floating layer covering the transcript? Then a click belongs to the
/// overlay rather than a card underneath, and nothing of the transcript's own,
/// its images least of all, should paint through.
pub(super) fn overlay_open(app: &App) -> bool {
    app.picker.is_some()
        || app.plan_review.is_some()
        || app.interview.is_some()
        || app.show_dashboard
        || app.keys_help
        || app.task_view
        || app.find.is_some()
        || app.history_search.is_some()
}

/// The two lines that always accompany an image, whatever the terminal can
/// draw: what made it and how big it is, then the file itself. The path gets a
/// line to itself so it survives a drag-select as one string, it is how the
/// user opens the real thing.
fn image_caption(source: &ImageSource, image: &ImageRef) -> Vec<Line<'static>> {
    let from = match source.tool() {
        Some(tool) => format!("image from `{tool}`"),
        None => "image".to_string(),
    };
    // The caption hangs off the same marker the message that produced the
    // image does, so it lines up under whatever said it. Under the skins whose
    // marker is blanks this is the two-column indent it always was.
    let marker = skin::chrome().blocks.of(BlockKind::Assistant).marker;
    let mark = move || Span::styled(marker.rest, marker.style());
    vec![
        Line::from(vec![
            mark(),
            Span::styled(
                format!(
                    "{from} · {} · {} KB",
                    image.mime,
                    image.bytes.div_ceil(1024)
                ),
                dim().italic(),
            ),
        ]),
        Line::from(vec![
            mark(),
            Span::styled(image.path.display().to_string(), muted()),
        ]),
    ]
}

/// Lay a conversation out item by item, tagging each row with what it
/// belongs to and reserving the rows an image block will be painted into.
///
/// The rows come straight off [`crate::agent::transcript::TranscriptItem`]s, there
/// is no intermediate per-surface entry type any more, so a live turn and its
/// replay cannot be drawn from two different readings of the same events.
/// What the *view* contributes is which tool rows are folded
/// ([`TranscriptView::folded`]) and which items changed since the last frame
/// ([`TranscriptView::stamp`]): an item that did not is not laid out again.
///
/// Shared by the main transcript and by a subagent's pane, which is what makes
/// an attached pane render identically to the main chat, images included.
/// `width` is the body column tables may fill (see [`transcript_stack`]).
fn items_stack(
    view: &TranscriptView,
    app: &App,
    cache: &mut ImageCache,
    budget: ImageBox,
    width: usize,
) -> rows::Stack {
    let mut kept = app.rows.borrow_mut();
    let mut stack = rows::Stack::default();
    let mut prev_tool = false;
    let mut prev_notice = false;

    for (index, item) in view.shown() {
        // The compact view's one-line summary of a turn's work is made up
        // for this frame and shares its index with the turn's first tool.
        let summary = matches!(item, Cow::Owned(_));
        let item: &TranscriptItem = &item;
        // A turn boundary has no row of its own: the TUI shows a continuous
        // conversation, and `/rewind` is what turns are for.
        if matches!(item, TranscriptItem::TurnMarker { .. }) {
            continue;
        }
        // A model without native tool calling writes the call out as JSON, and
        // for a subagent that is its whole brief. The card below carries it.
        if matches!(item, TranscriptItem::Text(text) if is_subagent_call(text)) {
            continue;
        }
        let is_tool = matches!(item, TranscriptItem::Tool(_));
        let is_notice = matches!(item, TranscriptItem::Notice(_)) && !summary;
        let is_image = matches!(item, TranscriptItem::Images { .. });
        // Comfortable spacing between turns; runs of tool cards or notices
        // stay tight so they read as one group. An image is always tight: it
        // belongs to whatever produced it, so it hangs directly under that
        // message or card rather than floating between them.
        let tight = (is_tool && prev_tool) || (is_notice && prev_notice) || is_image;
        let gap = usize::from(!stack.is_empty() && !tight);
        prev_tool = is_tool;
        prev_notice = is_notice;

        // A running tool moves with the clock, and an image's rows depend on
        // what the terminal turned out to be able to draw.
        let live = summary
            || is_image
            || matches!(item, TranscriptItem::Tool(tool) if tool.output.is_none());
        let key = (!live).then(|| rows::Key {
            index,
            stamp: view.stamp(index),
            width: width as u16,
            folded: view.folded(index),
        });
        let frame = ItemFrame {
            view,
            tick: app.tick,
            budget,
            width,
        };
        let rows = kept.get(key, || item_rows(&frame, index, item, summary, cache));
        stack.push(gap, rows);
    }
    stack
}

/// What every item in one frame of the transcript is drawn against.
#[derive(Clone, Copy)]
struct ItemFrame<'a> {
    view: &'a TranscriptView,
    tick: u64,
    /// The cells an image may take.
    budget: ImageBox,
    width: usize,
}

/// One item's rows, decorated for its block. See [`items_stack`].
fn item_rows(
    frame: &ItemFrame,
    index: usize,
    item: &TranscriptItem,
    summary: bool,
    cache: &mut ImageCache,
) -> rows::ItemRows {
    let &ItemFrame {
        view,
        tick,
        budget,
        width,
    } = frame;
    let mut out = rows::ItemRows::default();
    // `(row, slot, rows)` for each image block reserved below.
    let mut image_rows: Vec<(usize, usize, u16)> = Vec::new();

    // Which block this is, and therefore how it is decorated. The content
    // below is built to fit *inside* that decoration and wrapped to it,
    // because the marker and the accent column go on afterwards, see
    // [`crate::tui::skin::layout`] for why that order is the whole point.
    let kind = match item {
        TranscriptItem::User { .. } => BlockKind::User,
        TranscriptItem::Thinking(_) => BlockKind::Thinking,
        TranscriptItem::Tool(_) => BlockKind::Tool,
        TranscriptItem::Notice(_) => BlockKind::Notice,
        _ => BlockKind::Assistant,
    };
    let style = skin::chrome().blocks.of(kind);
    let content_width = style.content_width(width as u16) as usize;
    let mut running = false;

    let content: Vec<Line<'static>> = match item {
        TranscriptItem::TurnMarker { .. } => Vec::new(),
        // The user's own attachments have no row, which is what the live
        // path does with them too (see `App::record_prompt`): drawing one
        // on replay would make a resumed conversation look unlike the one
        // it resumed.
        TranscriptItem::User { text, .. } => {
            let ink = muted();
            wrap_all(
                text.lines()
                    .map(|line| Line::from(Span::styled(line.to_string(), ink)))
                    .collect(),
                content_width,
            )
        }
        TranscriptItem::Text(message) => {
            wrap_lines(render_markdown_at(message, content_width), content_width)
        }
        TranscriptItem::Thinking(message) => wrap_lines(thinking_text(message), content_width),
        TranscriptItem::Tool(tool) => {
            running = tool.output.is_none();
            tool_card_lines(tool, view.folded(index), tick, content_width)
        }
        // Images are the one entry that is not decorated: its rows are
        // reserved for pixels painted straight into the cells afterwards,
        // and a slab or a marker in those columns would be overwritten
        // anyway. The caption below them carries the block's marker.
        TranscriptItem::Images { source, images } => {
            for image in images {
                // Reserve the block's rows as blank lines. They wrap to
                // themselves, scroll with the text, and are painted last,
                // which is what keeps the pixels inside their own rows
                // however the transcript moves. A terminal that can draw
                // nothing reserves nothing, and the caption below stands
                // alone.
                if let Some(block) = cache.layout(image, budget) {
                    image_rows.push((out.lines.len(), out.images.len(), block.rows));
                    out.lines
                        .extend(std::iter::repeat_n(Line::raw(""), block.rows as usize));
                    out.images.push(block);
                }
                out.lines.extend(image_caption(source, image));
            }
            Vec::new()
        }
        TranscriptItem::Notice(message) if summary => {
            let style = if view.focused_group() == Some(index) {
                accent().add_modifier(Modifier::BOLD)
            } else {
                dim()
            };
            vec![Line::from(Span::styled(message.clone(), style))]
        }
        TranscriptItem::Notice(message) => {
            // An error leads with the same glyph a failed tool gets, so
            // it reads as one under every color depth; the word is gone
            // because the glyph is the word.
            let (style, message) = match message.strip_prefix("error: ") {
                Some(rest) => (error().bold(), format!("✗ {rest}")),
                None if message.starts_with("error") => (error().bold(), message.clone()),
                None => (dim().italic(), message.clone()),
            };
            wrap_all(
                message
                    .lines()
                    .map(|line| Line::from(Span::styled(line.to_string(), style)))
                    .collect(),
                content_width,
            )
        }
    };
    out.indents.resize(out.lines.len(), 0);
    if !content.is_empty() {
        out.lines.extend(skin::layout::decorate(
            style,
            content,
            width as u16,
            tick,
            running,
        ));
    }
    out.indents.resize(out.lines.len(), style.indent());

    // A tool card's header line is clickable, an image block's rows are
    // paintable, everything else is text. The header is the block's first
    // *content* row, so it sits below whatever vertical padding the skin
    // asked for, click the slab's margin and nothing should fold.
    out.tags.resize(out.lines.len(), RowTag::Text);
    let header = style.pad_y as usize;
    if header < out.lines.len() {
        if summary {
            out.tags[header] = RowTag::Group(index);
        } else if matches!(item, TranscriptItem::Tool(_)) {
            out.tags[header] = RowTag::Card(index);
        }
    }
    for (at, slot, rows) in image_rows {
        for row in 0..rows {
            out.tags[at + row as usize] = RowTag::Image { slot, row };
        }
    }
    out
}

/// Whether `message` is nothing but a prompt-protocol `spawn_subagent` call.
fn is_subagent_call(message: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(message.trim())
        .is_ok_and(|call| call["tool"] == "spawn_subagent")
}

/// Human label + one-line summary for a tool call. `spawn_subagent` reads as
/// "subagent <name> · <task>" so the user can see which subagent is working
/// and on what; every other tool is its own name plus its JSON args. The
/// summary is returned untruncated, callers clip it to their width.
///
/// `grammar` is the active skin's ([`ToolLabel`]), and it moves the argument
/// summary around rather than changing it:
///
/// - `Plain` — `bash` + `{"command":"ls"}`, the house form.
/// - `Ran` — `Ran ls`, Codex's: a past-tense verb in the label, arguments
///   still in the summary.
///
/// All three prefer a *readable* argument to the JSON blob when the call has
/// one obvious subject, a command, a path, a pattern. `{"command":"ls -la"}`
/// says nothing `ls -la` does not, and it costs three quarters of the width to
/// say it.
fn tool_label(name: &str, args: &serde_json::Value, grammar: ToolLabel) -> (String, String) {
    if name == "spawn_subagent" {
        let who = args.get("subagent").and_then(|v| v.as_str()).unwrap_or("?");
        let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("");
        let summary = if task.is_empty() {
            who.to_string()
        } else {
            format!("{who} · {task}")
        };
        return (label_for("subagent", grammar), summary);
    }
    let summary = if args.is_null() {
        String::new()
    } else {
        match (args.get("command"), args.get("path")) {
            (Some(serde_json::Value::String(command)), _) => command.clone(),
            (None, Some(serde_json::Value::String(path))) => relative_to_root(path),
            _ => serde_json::to_string(args).unwrap_or_default(),
        }
    };
    (label_for(name, grammar), summary)
}

/// `path` with the project root cut off the front: the model sends absolute
/// paths, and `/home/me/project/src/x.rs` on every edit header is 20 columns
/// of what the `/diff` sidebar already says in six. The root is the process
/// working directory, read once.
fn relative_to_root(path: &str) -> String {
    static ROOT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let root = ROOT.get_or_init(|| {
        std::env::current_dir()
            .ok()
            .map(|dir| dir.display().to_string())
    });
    match root {
        Some(root) => path
            .strip_prefix(root.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(path)
            .to_string(),
        None => path.to_string(),
    }
}

/// The label half of [`tool_label`].
fn label_for(base: &str, grammar: ToolLabel) -> String {
    match grammar {
        ToolLabel::Plain => base.to_string(),
        ToolLabel::Ran => format!("Ran {base}"),
    }
}

/// Render one tool invocation as a compact single-line card: status glyph,
/// tool name in accent, truncated args in dim. Output expands below only
/// when relevant (short successful outputs, or Ctrl-T).
///
/// `running` is the call not having landed yet, which is *not* the same as
/// `output` being `None`: a foreground command streams its output into the card
/// while it runs (see [`crate::agent::transcript::ToolItem::progress`]), so a card can
/// have a body and still be waiting.
/// Returns the card's *content* rows, already wrapped to `width`, the block's
/// own decoration (accent column, pads, slab) goes on afterwards, in
/// [`crate::tui::skin::layout::decorate`].
fn tool_card_lines(
    tool: &ToolItem,
    collapsed: bool,
    tick: u64,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = card_lines(tool, collapsed, tick, width);
    lines.extend(background_hint(tool));
    lines
}

/// Claude Code's hint under a foreground command that has run long enough to want it.
pub(super) fn background_hint(tool: &ToolItem) -> Option<Line<'static>> {
    let waiting = matches!(tool.name.as_str(), "execute" | "bash" | "shell")
        && tool.output.is_none()
        && tool.args.get("run_in_background").and_then(|v| v.as_bool()) != Some(true)
        && tool
            .timing
            .elapsed()
            .is_some_and(|took| took >= std::time::Duration::from_secs(2));
    waiting.then(|| {
        let key = crate::tui::mux::rewrite("ctrl+b");
        Line::from(Span::styled(
            format!("  ({key} to run in background)"),
            dim(),
        ))
    })
}

fn card_lines(tool: &ToolItem, collapsed: bool, tick: u64, width: usize) -> Vec<Line<'static>> {
    const MAX_OUTPUT_LINES: usize = 200;
    // What a folded command or edit still shows: where its output starts, the
    // top of its diff. Any other folded card is its header alone.
    const PEEK_LINES: usize = 4;
    let mut lines: Vec<Line<'static>> = Vec::new();

    let (name, args) = (tool.name.as_str(), &tool.args);
    let result = tool.output.as_ref();
    // A call with no result yet is still running, but it may already have a
    // body, because a foreground command streams its output into the card while
    // it works (see [`crate::agent::transcript::ToolItem::progress`]). The spinner
    // keeps turning either way: a ✓ over a half-written prompt would be a lie.
    let running = result.is_none();
    // A refused call never ran. It reads `denied`, not as a failure, and an
    // edit that was refused is not drawn as a change.
    let denial = result.and_then(|result| result.denial());
    let is_error = result.is_some_and(|result| result.is_error) || denial.is_some();
    let output = match (result, &denial) {
        (_, Some(denial)) => Some(denial.as_str()),
        (Some(result), None) => Some(result.content.as_str()),
        (None, None) if !tool.progress.is_empty() => Some(tool.progress.as_str()),
        (None, None) => None,
    };
    // `execute` folds a non-zero exit into its last output line; the header
    // is where the reader looks for it, so it moves up there and the body
    // keeps only what the command printed. Humanizing happens after that
    // split, or the exit line would be painted twice.
    let (output, exit_code) = match output {
        Some(text) if is_error => split_exit_code(text),
        other => (other, None),
    };
    // The model still receives the harness sentences (how to poll a
    // background task, that a subagent will report back). The transcript
    // shows one human line instead of that boilerplate.
    let display = output.map(human_tool_text);
    let subagent = name == "spawn_subagent";
    let task = args
        .get("task")
        .and_then(|task| task.as_str())
        .filter(|task| subagent && !task.is_empty());
    let display = match (task, display) {
        (Some(task), Some(report)) => Some(format!("{task}\n\n{report}").into()),
        (Some(task), None) => Some(task.into()),
        (None, display) => display,
    };

    let chrome = skin::chrome();
    let glyph = match (running, is_error) {
        _ if denial.is_some() => Span::styled(chrome.tool_failed, muted()),
        (true, _) => Span::styled(
            spinner_frame(tick).to_string(),
            theme::style(Token::ToolRunning),
        ),
        (false, false) => Span::styled(chrome.tool_done, theme::style(Token::Success)),
        (false, true) => Span::styled(chrome.tool_failed, theme::style(Token::ToolFailed).bold()),
    };

    let (label, mut summary) = tool_label(name, args, chrome.tool_label);
    // An edit names its file once, here, with the line it landed on; the body
    // below is the change itself rather than a sentence about it.
    let edit = edit_diff_lines(name, args, output.filter(|_| !is_error));
    if edit.is_some()
        && let Some(line) = edited_line(output.unwrap_or(""))
    {
        summary = format!("{summary}:{line}");
    }
    let label_style = if subagent {
        theme::style(Token::Text)
    } else {
        accent()
    };
    let mut card = vec![glyph, Span::raw(" "), Span::styled(label, label_style)];
    if !summary.is_empty() {
        // `Call` has already folded the arguments into the label's parentheses;
        // pushing them again would print them twice.
        card.push(Span::styled(
            format!("  {}", truncate_width(&summary, 64)),
            dim(),
        ));
    }
    if let Some(edit) = &edit {
        if edit.added > 0 {
            card.push(Span::styled(
                format!(" +{}", edit.added),
                theme::style(Token::DiffAdd),
            ));
        }
        if edit.removed > 0 {
            card.push(Span::styled(
                format!(" \u{2212}{}", edit.removed),
                theme::style(Token::DiffDel),
            ));
        }
    }
    if let Some(code) = exit_code {
        card.push(Span::styled(format!("  exit {code}"), muted()));
    }
    if let Some(took) = tool.timing.elapsed().and_then(fmt_elapsed) {
        card.push(Span::styled(format!("  {took}"), dim()));
    }
    let hidden = match &edit {
        Some(edit) => edit.rows.len(),
        None => display
            .as_ref()
            .map(|text| text.lines().count())
            .unwrap_or(0),
    };
    let command = matches!(name, "execute" | "bash" | "shell");
    let cap = match (collapsed, &edit) {
        (false, _) => MAX_OUTPUT_LINES,
        (true, Some(_)) => 2 * PEEK_LINES,
        (true, None) if command => PEEK_LINES,
        (true, None) => 0,
    };
    if cap == 0 && hidden > 0 {
        card.push(Span::styled(format!("  +{hidden} lines"), dim().italic()));
    }
    // The header is one row by construction: it is a summary, and a summary
    // that wraps onto a second line has stopped being one.
    lines.push(truncate_line(Line::from(card), width));

    let (first_arm, rest_arm) = skin::chrome().tool_output;
    // The arm is drawn once, on the first body row, and replaced by blanks
    // of the same width below it, that is what makes Claude Code's `⎿`
    // and Codex's `└` read as one arm rather than a column of them. The
    // body is wrapped to what is left *after* the arm and prefixed
    // afterwards, so a long output line keeps the indent when it wraps.
    let body_width = width.saturating_sub(first_arm.width()).max(1);
    if cap == 0 {
        return lines;
    }
    if let Some(edit) = edit {
        let mut rows = edit.rows;
        // The same cap as text output: a 3000-line write_file is not read
        // in the transcript, and rewrapping it every frame is not free.
        let over = rows.len().saturating_sub(cap);
        if over > 0 {
            rows.truncate(cap);
            rows.push(Line::from(Span::styled(format!("… +{over} lines"), dim())));
        }
        lines.extend(prefix_rows(
            wrap_all(rows, body_width),
            first_arm,
            rest_arm,
            dim(),
        ));
        return lines;
    }
    if let Some(text) = display.as_deref() {
        if running && command {
            let elapsed = tool
                .timing
                .elapsed()
                .and_then(fmt_elapsed)
                .unwrap_or_default();
            if let Some(bar) = motion::command_line(&summary, text, &elapsed, body_width, tick) {
                lines.extend(prefix_rows(vec![bar], first_arm, rest_arm, dim()));
                return lines;
            }
        }
        let out_lines: Vec<&str> = text.lines().collect();
        let over = out_lines.len().saturating_sub(cap);
        // A finished result is read from the top. A running command is read
        // from the bottom, because the line it is waiting on is the last one,
        // and so is a failed one: the error is where it stopped.
        let tail = running || is_error;
        let shown: &[&str] = if tail {
            &out_lines[over..]
        } else {
            &out_lines[..out_lines.len() - over]
        };

        let mut body: Vec<Line<'static>> = Vec::new();
        if over > 0 && tail {
            body.push(Line::from(Span::styled(
                format!("… {over} earlier lines"),
                dim(),
            )));
        }
        body.extend(
            shown
                .iter()
                .map(|line| Line::from(Span::styled((*line).to_string(), muted()))),
        );
        if over > 0 && !tail {
            // Codex names the key that reveals the rest; Wizard's is Ctrl-T,
            // which toggles the last tool card, so the hint names that one.
            let hint = match chrome.tool_label {
                ToolLabel::Ran => format!("… +{over} lines (ctrl + t to expand)"),
                _ => format!("… +{over} lines"),
            };
            body.push(Line::from(Span::styled(hint, dim())));
        }
        lines.extend(prefix_rows(
            wrap_all(body, body_width),
            first_arm,
            rest_arm,
            dim(),
        ));
    }
    lines
}

/// The two harness sentences a person should never have to read: a
/// background `execute`, and a detached `spawn_subagent`. Anything else is
/// the tool's own output and stays as the tool wrote it.
fn human_tool_text(text: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = text.trim();
    let first = trimmed.lines().next().unwrap_or("");
    if first.starts_with("Background task #") && first.contains(" started:") {
        return std::borrow::Cow::Owned(crate::tui::mux::background_hint());
    }
    if let Some(rest) = trimmed.strip_prefix("Delegated to subagent '")
        && trimmed.contains("Running in the background")
        && let Some(who) = rest.split('\'').next()
        && !who.is_empty()
    {
        return std::borrow::Cow::Owned(format!("{who} · running"));
    }
    std::borrow::Cow::Borrowed(text)
}

/// Split the `exit code: N` line [`crate::tools::shell::render_command_result`]
/// appends off a failed command's output. The body that comes back may be
/// empty, which is a command that failed silently, and that is worth showing
/// as exactly that.
fn split_exit_code(text: &str) -> (Option<&str>, Option<i32>) {
    let (body, last) = text.rsplit_once('\n').unwrap_or(("", text));
    match last
        .strip_prefix("exit code: ")
        .and_then(|n| n.trim().parse().ok())
    {
        Some(code) => (Some(body).filter(|body| !body.is_empty()), Some(code)),
        None => (Some(text), None),
    }
}

/// The line number an `edit_file` confirmation names (`… (line 12)`).
fn edited_line(output: &str) -> Option<u32> {
    let (_, rest) = output.split_once("(line ")?;
    rest.split(')').next()?.trim().parse().ok()
}

/// An edit's body as the change itself: the removed lines with `-`, the added
/// lines with `+`, in the diff colors. An `edit_file` is shown as whole lines
/// of the file when it can be ([`diff::whole_lines`]), else as the text the
/// model sent.
/// `write_file` is all additions. `None` for any other tool, or for an edit
/// that failed, whose output is the error and stays as text.
fn edit_diff_lines(
    name: &str,
    args: &serde_json::Value,
    output: Option<&str>,
) -> Option<diff::Rendered> {
    let arg = |key: &str| args.get(key).and_then(serde_json::Value::as_str);
    let patch = (name == "apply_patch").then(|| crate::tools::patch::sides(args));
    let (old, new) = match name {
        "edit_file" => (arg("old_string")?, arg("new_string")?),
        "write_file" => ("", arg("content")?),
        "apply_patch" => {
            let (old, new) = patch.as_ref()?.as_ref()?;
            (old.as_str(), new.as_str())
        }
        _ => return None,
    };
    let origin = edited_line(output?).unwrap_or(1);
    let once = args.get("replace_all").and_then(serde_json::Value::as_bool) != Some(true);
    if let ("edit_file", true, Some(path)) = (name, once, arg("path"))
        && let Some((old, new, first)) = diff::whole_lines(path, old, new, origin)
    {
        return Some(diff::render(&old, &new, first));
    }
    Some(diff::render(old, new, origin))
}

/// `0.4s`, `12s`, `2m05s`: as much precision as the number has. `None`
/// under 100 ms, where the figure would round to `0.0s` and say nothing.
/// The running `/goal` loop, for a status line: how long the goal has been
/// active, then the critic while it is out, or else the round once there has
/// been more than one.
pub(super) fn goal_indicator(app: &App) -> Option<String> {
    app.active_goal.as_ref()?;
    let mut detail = Vec::new();
    if let Some(since) = app.goal_since {
        detail.push(crate::agent::mission::age_label(since, chrono::Utc::now()));
    }
    if app.goal_inflight {
        detail.push("critic reviewing".to_string());
    } else if app.goal_rounds > 1 {
        detail.push(format!("round {}", app.goal_rounds));
    }
    Some(if detail.is_empty() {
        "◎ /goal active".to_string()
    } else {
        format!("◎ /goal active ({})", detail.join(" · "))
    })
}

pub(super) fn fmt_elapsed(took: std::time::Duration) -> Option<String> {
    let secs = took.as_secs_f64();
    if secs < 0.1 {
        None
    } else if secs < 10.0 {
        Some(format!("{secs:.1}s"))
    } else if secs < 60.0 {
        Some(format!("{}s", secs as u64))
    } else {
        let whole = secs as u64;
        Some(format!("{}m{:02}s", whole / 60, whole % 60))
    }
}

/// Wrap every line to `width`, keeping them in order. The rows that come out
/// all fit, which is what lets [`crate::tui::skin::layout::decorate`] put chrome in
/// front of each one without anything reflowing afterwards.
pub(super) fn wrap_all(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        out.append(&mut wrap_lines(Text::from(vec![line]), width));
    }
    out
}

/// Prefix already-wrapped rows: `head` on the first, `rest` on the others.
///
/// The Rust of `prefix_lines` from `codex-rs/tui/src/render/line_utils.rs`
/// (openai/codex, Apache-2.0), which is where the wrap-then-prefix order comes
/// from. See `docs/ui-skins.md`.
pub(super) fn prefix_rows(
    rows: Vec<Line<'static>>,
    head: &'static str,
    rest: &'static str,
    style: Style,
) -> Vec<Line<'static>> {
    rows.into_iter()
        .enumerate()
        .map(|(index, line)| {
            let mark = if index == 0 { head } else { rest };
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            if !mark.is_empty() {
                spans.push(Span::styled(mark, style));
            }
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

/// Git diff sidebar (`/diff`): separated from the chat by a single dim
/// rule, with conventional green additions / red deletions (foreground
/// only). Lines wider than the sidebar are cut with a dim `…` instead of
/// clipping silently.
pub(super) fn draw_diff_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::new()
        .borders(Borders::LEFT)
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Border))
        // The keys are on the status line; the title is the name alone.
        .title(Span::styled(" git diff ", muted()));
    let inner = block.inner(area);
    // A titled block takes the top row for its title, so on a one-row sidebar
    // `inner` is an empty rect sitting one row *below* the frame. The overflow
    // hint further down builds a `height: 1` rect at `inner.y` and would then
    // index a cell that does not exist, a panic, mid-draw, from nothing worse
    // than `/diff` on a very short terminal.
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let inner_width = inner.width as usize;
    let inner_height = inner.height as usize;
    let Some(diff) = app.diff.as_ref() else {
        return;
    };
    let lines: Vec<Line<'static>> = highlight_diff(&diff.text)
        .lines
        .into_iter()
        .map(|line| truncate_line(line, inner_width))
        .collect();
    // Clamp the scroll to the content so PgDn can't strand the view past the
    // end; the key handler lets diff_scroll grow unbounded (mirroring the
    // transcript), and render is the single source of truth for the bound.
    let max_scroll = lines.len().saturating_sub(inner_height);
    let scroll = (diff.scroll as usize).min(max_scroll);
    // The row the hint below would sit on, measured before the move.
    let top_row_width = lines
        .get(scroll)
        .map(|line| line.width() as u16)
        .unwrap_or(0);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .scroll((scroll as u16, 0))
            .block(block),
        area,
    );
    // Quiet "↕ N more" hint in the top-right when the diff overflows, so it's
    // discoverable that there's more below (and that PgUp/PgDn page it).
    if max_scroll > 0 {
        let remaining = max_scroll - scroll;
        if remaining > 0 {
            let label = format!(" ↓ {remaining} more ");
            let label_width = label.width() as u16;
            // Only when the first visible diff line leaves room. This one did
            // not even `Clear` first — it painted a `Paragraph` straight over
            // row zero, so the top line of every overflowing diff was cut
            // mid-word: "could not read git diff: gi ↓ 105 more". A diff is
            // exactly the place where silently losing characters is worst.
            if inner.width > label_width && top_row_width + label_width <= inner.width {
                let hint = Rect {
                    x: inner.x + inner.width - label_width,
                    y: inner.y,
                    width: label_width,
                    height: 1,
                };
                frame.render_widget(Paragraph::new(Line::from(Span::styled(label, dim()))), hint);
            }
        }
    }
}

/// Bottom status line: model, mode, and turn state on the left; contextual
/// key hints on the right. One quiet line, no background fill.
/// An indeterminate, indicatif-style block bar: a lit window of `█` slides
/// across a dim `░` track, wrapping. Driven by `tick` so it animates frame to
/// frame without knowing a total (compaction is one opaque LLM call).
pub(super) fn indeterminate_bar(width: usize, tick: u64) -> Line<'static> {
    let width = width.max(4);
    let window = (width / 5).max(3);
    let offset = (tick as usize) % width;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_lit: Option<bool> = None;
    for i in 0..width {
        // Lit cells are the `window` columns starting at `offset`, wrapping.
        let lit = (i + width - offset) % width < window;
        if run_lit != Some(lit) {
            if let Some(prev) = run_lit {
                let style = if prev { accent() } else { dim() };
                spans.push(Span::styled(std::mem::take(&mut run), style));
            }
            run_lit = Some(lit);
        }
        run.push(if lit { '█' } else { '░' });
    }
    if let Some(prev) = run_lit {
        let style = if prev { accent() } else { dim() };
        spans.push(Span::styled(run, style));
    }
    Line::from(spans)
}

/// The composer buffer as chars for layout. In the inline provider-setup
/// prompt the API-key field is masked: each typed character renders as a
/// width-1 bullet (so the cursor math is unaffected) and the real key never
/// reaches the screen.
pub(super) fn composer_chars(app: &App) -> Vec<char> {
    if app.prompt_is_masked() {
        vec!['•'; app.input.chars().count()]
    } else {
        app.input.chars().collect()
    }
}

/// Soft-wrap the composer buffer at `budget` display columns. Each visual row
/// is the half-open char range `[start, end)`: the buffer splits on hard line
/// breaks (a '\n' belongs to no row), then each logical line packs greedily by
/// display width. Wide chars never split across rows, and every row keeps at
/// least one char so a pathological budget cannot loop.
pub(super) fn wrap_rows(chars: &[char], budget: usize) -> Vec<(usize, usize)> {
    let budget = budget.max(1);
    let breaks = chars
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c == '\n')
        .map(|(i, _)| i);
    let mut rows = Vec::new();
    let mut ls = 0usize;
    for le in breaks.chain(std::iter::once(chars.len())) {
        let mut rs = ls;
        let mut used = 0usize;
        for (i, c) in chars.iter().enumerate().take(le).skip(ls) {
            let w = c.width().unwrap_or(0);
            if i > rs && used + w > budget {
                rows.push((rs, i));
                rs = i;
                used = 0;
            }
            used += w;
        }
        rows.push((rs, le));
        ls = le + 1;
    }
    rows
}

/// Map a cursor (char offset) to its visual (row, column-in-chars) position
/// in `rows` from [`wrap_rows`]. A cursor exactly on a soft-wrap boundary
/// belongs to the start of the next visual row (that is where the next char
/// would land); at a hard break or end of text it stays at the end of its row.
pub(super) fn cursor_visual(rows: &[(usize, usize)], cursor: usize) -> (usize, usize) {
    for (ri, &(rs, re)) in rows.iter().enumerate() {
        // The next row continues this logical line iff it starts where this
        // row ends (a hard break consumes the '\n', leaving a gap of one).
        let continues = rows.get(ri + 1).is_some_and(|&(ns, _)| ns == re);
        if cursor < re || (cursor == re && !continues) {
            return (ri, cursor.saturating_sub(rs));
        }
    }
    (rows.len().saturating_sub(1), 0)
}

/// Centered modal for the model / mode / rewind / subagent picker, inside
/// `body`, the transcript: centred in the frame, a long list ran into the
/// composer below it.
pub(super) fn draw_picker(frame: &mut Frame, app: &App, body: Rect) {
    let Some(picker) = &app.picker else {
        return;
    };
    let frame_area = frame.area();
    let width = (body.width.saturating_sub(8)).clamp(24, 56);
    let visible: Vec<&crate::tui::app::PickerItem> =
        picker.visible_items().map(|(_, item)| item).collect();
    // Two rows for the border. One more so a full-height picker does not sit
    // flush against the transcript's edges.
    let max_rows = body.height.saturating_sub(3).max(1) as usize;
    let height = visible.len().min(max_rows).max(1) as u16 + 2;
    let area = Rect {
        x: body.x + (body.width.saturating_sub(width)) / 2,
        y: body.y + (body.height.saturating_sub(height)) / 2,
        width,
        height,
    }
    .intersection(frame_area);
    if area.height < 3 || area.width < 4 {
        return;
    }
    frame.render_widget(Clear, area);

    // Window the items so the selection stays visible when the list
    // overflows (selection pinned to the bottom edge while scrolling down).
    let rows = area.height.saturating_sub(2) as usize;
    let start = if picker.selected >= rows {
        picker.selected + 1 - rows
    } else {
        0
    };
    let inner_width = area.width.saturating_sub(2) as usize;

    let lines: Vec<Line<'static>> = visible
        .iter()
        .enumerate()
        .skip(start)
        .take(rows)
        .map(|(index, item)| {
            let selected = index == picker.selected;
            let marker = if selected { "❯ " } else { "  " };
            let value_style = if selected {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                muted()
            };
            // Ellipsize long model tags so the current marker stays visible.
            let suffix = if item.current { " ●".width() } else { 0 };
            let value_room = inner_width.saturating_sub(2 + suffix + 1);
            let value = truncate_width(&item.value, value_room);
            // Width consumed so far: marker (2) + value + the current-marker.
            let consumed = 2 + value.width() + suffix;
            let mut spans = vec![
                Span::styled(marker, accent()),
                Span::styled(value, value_style),
            ];
            if item.current {
                spans.push(Span::styled(" ●", accent()));
            }
            // Truncate the detail to the room left on the line (after a two-space
            // gap) so long descriptions never spill past the modal border.
            if !item.detail.is_empty() {
                let room = inner_width.saturating_sub(consumed + 2);
                if room > 0 {
                    let detail = truncate_width(&item.detail, room);
                    spans.push(Span::styled(format!("  {detail}"), dim()));
                }
            }
            Line::from(spans)
        })
        .collect();

    let title = if picker.filter.is_empty() {
        format!(" {} ", picker.title)
    } else {
        format!(" {} · {} ", picker.title.trim(), picker.filter)
    };
    let block = Block::bordered()
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Border))
        // Both bounded by the box. A `Block` title is clipped by ratatui with
        // no ellipsis, so at 50 columns the settings picker read
        // "╭  settings · ↑/↓ move · enter select · e╮" — "esc close" cut to a
        // lone "e" running into the corner glyph, which looks like a drawing
        // bug rather than a title too long for its box. Two columns for the
        // corners, two more so the title never touches them.
        .title(Line::from(vec![Span::styled(
            truncate_width(&title, area.width.saturating_sub(4) as usize),
            muted(),
        )]))
        .title_bottom(
            Line::from(Span::styled(
                truncate_width(picker.footer_hint(), area.width.saturating_sub(4) as usize),
                dim(),
            ))
            .centered(),
        );
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
}

/// A dim "· text" placeholder row for an empty modal section.
fn dash_bullet(text: &str, style: Style) -> Line<'static> {
    Line::from(Span::styled(format!("· {text}"), style))
}

/// Compact "how long ago" label: `12s`, `4m`, `2h`, `3d`.
fn fmt_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Machine-wide session manager (`/dashboard`): every live Wizard session on
/// the machine, grouped by state, refreshed from the registry while open.
/// Modal, ↑/↓ move the selection, Ctrl-X stops the selected session,
/// typing + Enter dispatches a background session, Esc clears the input or
/// closes. Attach arrives in a later milestone.
pub(super) fn draw_dashboard(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Clear, area);

    let count = app.sessions.len();
    let block = Block::bordered()
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Border))
        .title(Line::from(vec![
            Span::styled(
                " wizard sessions",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  ({count} live on this machine)"), dim()),
        ]))
        .title_bottom(
            Line::from(Span::styled(" ↑↓ select · ctrl-x stop · esc close ", dim())).centered(),
        );
    let outer = block.inner(area);
    frame.render_widget(block, area);
    if outer.width < 8 || outer.height < 5 {
        return;
    }
    // On a wide terminal, a peek panel of the selected session sits on the
    // right; the list and dispatch input take the left.
    let (body_area, peek_area) = if outer.width >= 80 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)])
                .areas(outer);
        (left, Some(right))
    } else {
        (outer, None)
    };
    if let Some(peek_area) = peek_area {
        draw_peek(frame, app, peek_area);
    }
    // Reserve the bottom rows for the dispatch input.
    let [inner, input_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(body_area);
    let width = inner.width as usize;

    let now = unix_now();

    let mut lines: Vec<Line<'static>> = Vec::new();
    if app.sessions.is_empty() {
        lines.push(dash_bullet("no running sessions", dim().italic()));
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "every running wizard registers here — start another to see it appear",
            dim().italic(),
        )));
    } else {
        // Sessions arrive pre-sorted by state then recency; emit a group header
        // whenever the state group changes.
        let mut current_group = "";
        for (i, session) in app.sessions.iter().enumerate() {
            let group = session.state.group();
            if group != current_group {
                if !lines.is_empty() {
                    lines.push(Line::raw(""));
                }
                lines.push(Line::from(Span::styled(
                    group.to_string(),
                    accent().add_modifier(Modifier::BOLD),
                )));
                current_group = group;
            }

            let selected = i == app.dashboard_selected;
            let marker = if selected { "❯ " } else { "  " };
            let (icon, icon_style) = match session.state {
                SessionState::Working => (
                    spinner_frame(app.tick).to_string(),
                    theme::style(Token::ToolRunning),
                ),
                SessionState::NeedsInput => ("?".to_string(), accent().bold()),
                SessionState::Idle => ("·".to_string(), dim()),
                SessionState::Completed => ("✓".to_string(), theme::style(Token::ToolDone)),
                SessionState::Failed => ("✗".to_string(), theme::style(Token::ToolFailed).bold()),
            };
            let name_style = if selected {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                muted()
            };
            // Mark this very session so the user can spot which row is them.
            let you = if session.id == app.session_id {
                " (this one)"
            } else {
                ""
            };
            let age = fmt_age(now.saturating_sub(session.updated_unix));
            lines.push(truncate_line(
                Line::from(vec![
                    Span::styled(marker, accent()),
                    Span::styled(format!("{icon} "), icon_style),
                    Span::styled(format!("{}{you}", session.name), name_style),
                    Span::styled(format!("  {}", session.activity), dim()),
                    Span::styled(format!("  · {} · {age}", session.mode), dim()),
                ]),
                width,
            ));
        }
    }

    let max = inner.height as usize;
    if lines.len() > max {
        lines.truncate(max);
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);

    // Dispatch input: type a task + Enter to spawn a background session.
    let prompt_line = truncate_line(
        Line::from(vec![
            Span::styled("› ", accent()),
            if app.dashboard_input.is_empty() {
                Span::styled("dispatch a task…", dim().italic())
            } else {
                Span::styled(app.dashboard_input.clone(), code())
            },
        ]),
        input_area.width as usize,
    );
    let hint = Line::from(Span::styled(
        "enter dispatch · type to compose",
        dim().italic(),
    ));
    frame.render_widget(
        Paragraph::new(Text::from(vec![prompt_line, hint])),
        input_area,
    );
}

/// The dashboard's peek panel: the selected session's recent transcript,
/// role-prefixed, pinned to the latest output. Read-only.
fn draw_peek(frame: &mut Frame, app: &App, area: Rect) {
    let title = app
        .sessions
        .get(app.dashboard_selected)
        .map(|session| format!(" peek · {} ", session.name))
        .unwrap_or_else(|| " peek ".to_string());
    let pblock = Block::new()
        .borders(Borders::LEFT)
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Border))
        .title(Line::from(Span::styled(title, accent())));
    let pinner = pblock.inner(area);
    frame.render_widget(pblock, area);
    if pinner.width < 2 || pinner.height < 1 {
        return;
    }
    let pwidth = pinner.width as usize;
    let height = pinner.height as usize;

    if app.peek_lines.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("(no transcript yet)", dim().italic())),
            pinner,
        );
        return;
    }

    // Build only the visible tail: walk messages newest-first, emit each
    // message's lines bottom-up, and stop once the panel is full. This keeps
    // rendering O(panel height) instead of O(whole transcript).
    let mut lines: Vec<Line<'static>> = Vec::new();
    'outer: for (role, text) in app.peek_lines.iter().rev() {
        let role_style = match role.as_str() {
            "user" => accent().add_modifier(Modifier::BOLD),
            "assistant" => muted().add_modifier(Modifier::BOLD),
            _ => dim().add_modifier(Modifier::BOLD),
        };
        let mut block: Vec<Line<'static>> =
            vec![Line::from(Span::styled(role.clone(), role_style))];
        for line in text.lines() {
            block.push(truncate_line(
                Line::from(Span::styled(line.to_string(), muted())),
                pwidth,
            ));
        }
        for line in block.into_iter().rev() {
            lines.push(line);
            if lines.len() >= height {
                break 'outer;
            }
        }
    }
    lines.reverse();
    frame.render_widget(Paragraph::new(Text::from(lines)), pinner);
}

/// Keys for the pane header. Short on a narrow terminal so the activity
/// still has a column; the way back is always the part that stays.
fn pane_hint(app: &App, pane: &SubagentPane, width: usize) -> &'static str {
    if width < 56 {
        "esc back"
    } else if !pane.transcript.follow {
        "esc back · ctrl-end follow"
    } else if app.panes.len() > 1 {
        "esc back · ↑↓ next"
    } else {
        "esc back"
    }
}

/// Activity on the left, the way back on the right. The hint is reserved
/// first: a long task must not push "esc back" off the row.
fn pane_second_line(activity: &str, hint: &str, width: usize) -> Line<'static> {
    if width == 0 {
        return Line::raw("");
    }
    let hint_w = hint.width();
    if width <= hint_w {
        return truncate_line(Line::from(Span::styled(hint.to_string(), dim())), width);
    }
    let activity_w = width.saturating_sub(hint_w + 1 + 3);
    let activity = if activity_w == 0 {
        String::new()
    } else {
        truncate_width(activity, activity_w)
    };
    let gap = width.saturating_sub(3 + activity.width() + hint_w);
    Line::from(vec![
        Span::raw(" ".repeat(3)),
        Span::styled(activity, dim().italic()),
        Span::raw(" ".repeat(gap)),
        Span::styled(hint.to_string(), dim()),
    ])
}

/// A subagent's pane: its own conversation, rendered with the same machinery as
/// the main chat, under a header naming the run. Esc goes back. Ctrl-End
/// follows the live tail again after scrolling up.
pub(super) fn draw_pane(frame: &mut Frame, app: &App, pane: &SubagentPane, area: Rect) {
    // The pane owns the screen, so no main-transcript card is clickable.
    app.card_hits.borrow_mut().clear();
    app.group_hits.borrow_mut().clear();

    let [header_area, body_area] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(area);

    let status = match pane.status {
        PaneStatus::Running => ("running", theme::style(Token::ToolRunning)),
        PaneStatus::Done => ("done", theme::style(Token::ToolDone)),
        // Bold for the same reason the rail dot is: the word has to carry
        // under a theme whose `tool.failed` is not a hue.
        PaneStatus::Failed => ("failed", theme::style(Token::ToolFailed).bold()),
    };
    let elapsed = pane.elapsed().as_secs();
    let width = area.width as usize;
    let mut header = vec![
        Span::styled(" ▌ ", accent()),
        Span::styled(pane.name.clone(), accent().bold()),
        Span::styled(" · ", dim()),
        Span::styled(status.0, status.1),
        Span::styled(format!(" · {}:{:02}", elapsed / 60, elapsed % 60), dim()),
    ];
    if pane.steps > 0 {
        let word = if pane.steps == 1 { "step" } else { "steps" };
        header.push(Span::styled(format!(" · {} {word}", pane.steps), dim()));
    }
    // Off the live tail. Ctrl-End (already the transcript's jump-to-tail)
    // follows again; the word is how you can tell the view has stopped.
    if !pane.transcript.follow {
        header.push(Span::styled(" · scrolled", dim().italic()));
    }
    if pane.bg.is_none() {
        // Worth flagging: the parent turn is blocked until this one reports.
        header.push(Span::styled(" · foreground", dim().italic()));
    }
    let hint = pane_hint(app, pane, width);
    let activity = pane
        .activity()
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    frame.render_widget(
        Paragraph::new(Text::from(vec![
            truncate_line(Line::from(header), width),
            pane_second_line(&activity, hint, width),
        ])),
        header_area,
    );

    let inner = body_area.inner(Margin {
        horizontal: 1,
        vertical: 0,
    });
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let inner_width = inner.width as usize;
    let inner_height = inner.height as usize;

    let mut cache = app.images.borrow_mut();
    // Already wrapped and decorated per block, exactly like the main
    // transcript, which is what keeps an attached pane looking like the chat
    // it came out of.
    let mut stack = items_stack(
        &pane.transcript,
        app,
        &mut cache,
        image_box(inner),
        inner_width,
    );
    let spinner = || spinner_frame(app.tick).to_string();
    if stack.is_empty() {
        stack.push_plain(
            0,
            vec![Line::from(vec![
                Span::styled(format!("{} ", spinner()), accent()),
                Span::styled("starting…", dim().italic()),
            ])],
        );
    } else if pane.status == PaneStatus::Running {
        // Same live tail as the main chat, so a running pane reads as alive.
        stack.push_plain(
            1,
            vec![Line::from(vec![
                Span::styled(format!("{} ", spinner()), accent()),
                Span::styled("working…", dim().italic()),
            ])],
        );
    }

    // Stick-to-bottom like the main transcript: follow the live tail by
    // default; once the user scrolls up, hold their top-anchored offset so
    // PageUp/Shift+↑ stay put while the run keeps writing.
    let total = stack.rows();
    let max_scroll = total.saturating_sub(inner_height);
    pane.transcript.measured(max_scroll, inner_height);
    let start = if pane.transcript.follow || max_scroll == 0 {
        max_scroll
    } else {
        (pane.transcript.scroll as usize).min(max_scroll)
    };
    let end = (start + inner_height).min(total);
    let shown = stack.window(start, end);
    app.text_origins.borrow_mut().extend(
        shown
            .indents
            .iter()
            .enumerate()
            .map(|(offset, indent)| (inner.y + offset as u16, inner.x + indent, inner.right())),
    );
    frame.render_widget(Paragraph::new(Text::from(shown.lines)), inner);
    // A subagent's images belong to its run, so they are drawn here, in its
    // pane, and nowhere else.
    if !overlay_open(app) {
        paint_images(frame, inner, &shown.tags, &shown.images, &mut cache);
    }
}

/// Plan-review modal (plan mode): the plan markdown with a verdict footer.
/// The turn is paused inside `exit_plan` until the user answers, so this
/// floats above everything else. While rejecting, a feedback line replaces
/// the bottom edge of the body.
pub(super) fn draw_plan_review(frame: &mut Frame, app: &App) {
    let Some(review) = &app.plan_review else {
        return;
    };

    let frame_area = frame.area();
    let width = frame_area.width.saturating_sub(6).clamp(24, 100);
    let height = frame_area.height.saturating_sub(2).max(5);
    let area = Rect {
        x: frame_area.x + (frame_area.width.saturating_sub(width)) / 2,
        y: frame_area.y + (frame_area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
    .intersection(frame_area);
    if area.height < 5 || area.width < 10 {
        return;
    }
    frame.render_widget(Clear, area);

    let hints = if review.feedback.is_some() {
        " feedback · enter reject · esc back "
    } else {
        " y approve · n reject · ↑↓ scroll "
    };
    let block = Block::bordered()
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Border))
        .title(Line::from(vec![Span::styled(" plan review ", muted())]))
        .title_bottom(Line::from(Span::styled(hints, dim())).centered());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Body: the plan, wrapped and scrolled; the bottom line is reserved for
    // the feedback input while rejecting.
    let body_area = if review.feedback.is_some() {
        Rect {
            height: inner.height.saturating_sub(1),
            ..inner
        }
    } else {
        inner
    };
    if body_area.height > 0 {
        let width = body_area.width as usize;
        // Plan markdown (incl. tables) lays out to the review body width so
        // tables don't soft-wrap mid-grid.
        let lines = wrap_lines(render_markdown_at(&review.plan, width), width);
        let max_scroll = lines.len().saturating_sub(body_area.height as usize);
        let scroll = (review.scroll as usize).min(max_scroll);
        let visible: Vec<Line<'static>> = lines
            .into_iter()
            .skip(scroll)
            .take(body_area.height as usize)
            .collect();
        frame.render_widget(Paragraph::new(Text::from(visible)), body_area);
    }

    if let Some(feedback) = &review.feedback {
        let feedback_area = Rect {
            y: inner.bottom().saturating_sub(1),
            height: 1,
            ..inner
        };
        let budget =
            (feedback_area.width as usize).saturating_sub("rejection feedback ❯  ".width());
        let shown: String = feedback
            .chars()
            .rev()
            .take(budget)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("rejection feedback ❯ ", accent().bold()),
                Span::raw(shown),
                Span::styled("▍", dim()),
            ])),
            feedback_area,
        );
    }
}

/// Centered modal for the plan-mode interview: the agent's clarifying
/// questions with their answer-so-far status, and a free-text input for the
/// current question. The turn is paused inside the `interview` tool until the
/// user answers every question or dismisses the modal.
pub(super) fn draw_interview(frame: &mut Frame, app: &App) {
    let Some(interview) = &app.interview else {
        return;
    };

    let frame_area = frame.area();
    let width = frame_area.width.saturating_sub(6).clamp(24, 92);
    let height = frame_area.height.saturating_sub(2).max(5);
    let area = Rect {
        x: frame_area.x + (frame_area.width.saturating_sub(width)) / 2,
        y: frame_area.y + (frame_area.height.saturating_sub(height)) / 2,
        width,
        height,
    }
    .intersection(frame_area);
    if area.height < 5 || area.width < 10 {
        return;
    }
    frame.render_widget(Clear, area);

    let total = interview.questions.len();
    let title = format!(
        " question {} of {total} ",
        (interview.current + 1).min(total)
    );
    let block = Block::bordered()
        .border_type(theme::border_type())
        .border_style(theme::style(Token::Border))
        .title(Line::from(vec![
            Span::styled(" interview ", muted()),
            Span::styled(title, dim()),
        ]))
        .title_bottom(
            Line::from(Span::styled(
                " 1-9 pick · type answer · enter next · esc skip ",
                dim(),
            ))
            .centered(),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 2 {
        return;
    }

    // Body: every question with its status; the current one gets its options
    // and the live answer input. The input occupies the bottom line.
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (i, q) in interview.questions.iter().enumerate() {
        if i < interview.current {
            // Answered: show the question dimmed with its answer.
            let answer = interview.answers.get(i).map(String::as_str).unwrap_or("");
            let answer = if answer.trim().is_empty() {
                "(skipped)".to_string()
            } else {
                answer.to_string()
            };
            lines.push(Line::from(vec![
                Span::styled("✓ ", theme::style(Token::Success)),
                Span::styled(q.question.clone(), dim()),
            ]));
            lines.push(Line::from(Span::styled(
                format!("    {answer}"),
                dim().italic(),
            )));
        } else if i == interview.current {
            lines.push(Line::from(vec![
                Span::styled("▶ ", accent().bold()),
                Span::styled(q.question.clone(), theme::style(Token::Heading).bold()),
            ]));
            for (n, option) in q.options.iter().enumerate() {
                lines.push(Line::from(vec![
                    Span::styled(format!("    {}) ", n + 1), accent()),
                    Span::raw(option.clone()),
                ]));
            }
        } else {
            lines.push(Line::from(Span::styled(format!("  {}", q.question), dim())));
        }
    }

    let body_area = Rect {
        height: inner.height.saturating_sub(2),
        ..inner
    };
    if body_area.height > 0 {
        let wrapped = wrap_lines(Text::from(lines), body_area.width as usize);
        let skip = wrapped.len().saturating_sub(body_area.height as usize);
        let visible: Vec<Line<'static>> = wrapped.into_iter().skip(skip).collect();
        frame.render_widget(Paragraph::new(Text::from(visible)), body_area);
    }

    // Answer input on the bottom line, scrolled to keep the tail visible.
    let input_area = Rect {
        y: inner.bottom().saturating_sub(1),
        height: 1,
        ..inner
    };
    let prompt = "answer ❯ ";
    let budget = (input_area.width as usize).saturating_sub(prompt.width() + 1);
    let shown: String = interview
        .input
        .chars()
        .rev()
        .take(budget)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(prompt, accent().bold()),
            Span::raw(shown),
            Span::styled("▍", dim()),
        ])),
        input_area,
    );
}

/// Paint the image blocks whose rows are on screen, into exactly those rows.
///
/// `tags` are the rows of `inner` that survived the scroll, in order, so a block
/// half-way off the top arrives here as the run of rows it has left, and
/// [`ImageCache::draw`] is told which row of the block that run starts at. Rows
/// the scroll took are never painted, which is the whole reason an image here
/// cannot smear across the screen.
pub(super) fn paint_images(
    frame: &mut Frame,
    inner: Rect,
    tags: &[RowTag],
    blocks: &[ImageBlock],
    cache: &mut ImageCache,
) {
    let mut row = 0usize;
    while row < tags.len() {
        let RowTag::Image { slot, row: top } = tags[row] else {
            row += 1;
            continue;
        };
        // The run of this block's rows that made it onto the screen.
        let mut height = 1u16;
        loop {
            match tags.get(row + height as usize) {
                Some(RowTag::Image {
                    slot: next,
                    row: at,
                }) if *next == slot && *at == top.saturating_add(height) => {
                    height += 1;
                }
                _ => break,
            }
        }
        if let Some(block) = blocks.get(slot) {
            let at = Rect {
                x: inner.x + IMAGE_INDENT,
                y: inner.y + row as u16,
                width: block.cols.min(inner.width.saturating_sub(IMAGE_INDENT)),
                height,
            };
            cache.draw(frame.buffer_mut(), at, block, top);
        }
        row += height as usize;
    }
}

/// Wrap styled lines at `width` display columns (wide CJK/emoji glyphs
/// count as two) so the transcript can be pinned exactly to its bottom.
/// Wrapping is word-aware: a line breaks at the last space that fits, and
/// only falls back to splitting mid-word when a single word exceeds the
/// content width. Continuation lines keep the hanging indent of their
/// source line (see [`hanging_indent`]), so gutter-indented content stays
/// aligned under its text column. A wide char that no longer fits wraps to
/// the next line first; zero-width chars (combining marks) always stay
/// with their base char.
pub(super) fn wrap_lines(text: Text<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut out: Vec<Line<'static>> = Vec::new();
    for line in text.lines {
        if line.width() <= width {
            out.push(line);
            continue;
        }
        let indent = hanging_indent(&line).min(width.saturating_sub(1));
        let mut wrapper = LineWrapper::new(width, indent, &line);
        for span in line.spans {
            let style = span.style;
            for ch in span.content.chars() {
                wrapper.feed(ch, style);
            }
        }
        out.append(&mut wrapper.finish());
    }
    out
}

/// Hanging indent (in display columns) for wrapped continuations of `line`:
/// its leading spaces plus one optional short gutter mark, at most two
/// columns of non-alphanumeric glyphs followed by a space, e.g. `❯ `, `· `,
/// `✓ `, `  • `, `▌ `. This is how [`gutter_block`], tool cards, notices,
/// and markdown bullets communicate their text column, so continuation
/// lines stay aligned under it. Lines without such a prefix wrap to
/// column 0.
fn hanging_indent(line: &Line) -> usize {
    let mut chars = line.spans.iter().flat_map(|span| span.content.chars());
    let mut indent = 0usize;
    let mut next = chars.next();
    while let Some(ch) = next {
        if ch != ' ' {
            break;
        }
        indent += 1;
        next = chars.next();
    }
    let mut mark = 0usize;
    while let Some(ch) = next {
        if ch == ' ' {
            // Mark plus its trailing space hang the rest of the message.
            return if mark > 0 { indent + mark + 1 } else { indent };
        }
        if ch.is_alphanumeric() || mark + ch.width().unwrap_or(0) > 2 {
            return indent;
        }
        mark += ch.width().unwrap_or(0);
        next = chars.next();
    }
    indent
}

/// Word-aware wrapping state for one source line. Characters are fed in
/// one at a time (with their span style); words are held back until a
/// space proves they are complete, then committed to the current output
/// line or wrapped whole onto the next. Styles are preserved across
/// breaks by carrying (text, style) runs rather than raw strings.
struct LineWrapper {
    width: usize,
    /// Columns every continuation line starts with (hanging indent).
    indent: usize,
    /// Column the current output line started at: 0 for the first line,
    /// `indent` afterwards.
    start: usize,
    /// Display columns used on the current output line.
    used: usize,
    current: Vec<(String, Style)>,
    /// Word being accumulated, not yet committed to `current`.
    word: Vec<(String, Style)>,
    word_cols: usize,
    /// Spaces seen since the last word, held back so a wrap can eat them.
    spaces: Vec<(String, Style)>,
    space_cols: usize,
    /// Line-level style/alignment of the source line, re-applied to every
    /// wrapped piece.
    line_style: Style,
    alignment: Option<Alignment>,
    done: Vec<Line<'static>>,
}

impl LineWrapper {
    fn new(width: usize, indent: usize, line: &Line<'static>) -> Self {
        Self {
            width,
            indent,
            start: 0,
            used: 0,
            current: Vec::new(),
            word: Vec::new(),
            word_cols: 0,
            spaces: Vec::new(),
            space_cols: 0,
            line_style: line.style,
            alignment: line.alignment,
            done: Vec::new(),
        }
    }

    /// Append one char to a run buffer, merging consecutive equal styles.
    fn push_run(buffer: &mut Vec<(String, Style)>, ch: char, style: Style) {
        match buffer.last_mut() {
            Some((text, last)) if *last == style => text.push(ch),
            _ => buffer.push((ch.to_string(), style)),
        }
    }

    /// Move every run in `from` onto the end of `to`, merging styles.
    fn append_runs(to: &mut Vec<(String, Style)>, from: &mut Vec<(String, Style)>) {
        for (text, style) in from.drain(..) {
            match to.last_mut() {
                Some((last_text, last)) if *last == style => last_text.push_str(&text),
                _ => to.push((text, style)),
            }
        }
    }

    fn feed(&mut self, ch: char, style: Style) {
        if ch == ' ' {
            self.commit_word();
            Self::push_run(&mut self.spaces, ch, style);
            self.space_cols += 1;
            return;
        }
        let ch_width = ch.width().unwrap_or(0);
        if ch_width == 0 && self.word.is_empty() && !self.spaces.is_empty() {
            // A combining mark right after a space stays with that space.
            Self::push_run(&mut self.spaces, ch, style);
            return;
        }
        Self::push_run(&mut self.word, ch, style);
        self.word_cols += ch_width;
    }

    /// Commit the buffered word: onto the current line when it fits after
    /// the held spaces, else onto a fresh continuation line (the break
    /// eats the spaces), hard-splitting only when the word alone exceeds
    /// the content width.
    fn commit_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        if self.used + self.space_cols + self.word_cols <= self.width {
            self.flush_spaces();
            self.flush_word();
            return;
        }
        if self.used > self.start {
            self.spaces.clear();
            self.space_cols = 0;
            self.newline();
        } else {
            // Line start: keep the source line's leading whitespace.
            self.flush_spaces();
        }
        if self.used + self.word_cols <= self.width {
            self.flush_word();
        } else {
            self.hard_split();
        }
    }

    fn flush_spaces(&mut self) {
        Self::append_runs(&mut self.current, &mut self.spaces);
        self.used += self.space_cols;
        self.space_cols = 0;
    }

    fn flush_word(&mut self) {
        Self::append_runs(&mut self.current, &mut self.word);
        self.used += self.word_cols;
        self.word_cols = 0;
    }

    /// Char-level fallback for a word wider than the content width. A wide
    /// char that no longer fits wraps first; zero-width chars (combining
    /// marks) never split from their base char.
    fn hard_split(&mut self) {
        for (text, style) in std::mem::take(&mut self.word) {
            for ch in text.chars() {
                let ch_width = ch.width().unwrap_or(0);
                if ch_width > 0 && self.used + ch_width > self.width && self.used > self.start {
                    self.newline();
                }
                Self::push_run(&mut self.current, ch, style);
                self.used += ch_width;
            }
        }
        self.word_cols = 0;
    }

    /// Emit the current line and open a continuation at the hanging indent.
    fn newline(&mut self) {
        self.emit();
        if self.indent > 0 {
            self.current
                .push((" ".repeat(self.indent), Style::default()));
        }
        self.used = self.indent;
        self.start = self.indent;
    }

    fn emit(&mut self) {
        let spans: Vec<Span<'static>> = std::mem::take(&mut self.current)
            .into_iter()
            .map(|(text, style)| Span::styled(text, style))
            .collect();
        let mut line = Line::from(spans);
        line.style = self.line_style;
        line.alignment = self.alignment;
        self.done.push(line);
    }

    fn finish(&mut self) -> Vec<Line<'static>> {
        self.commit_word();
        if self.used + self.space_cols <= self.width {
            // Trailing spaces that still fit are kept verbatim.
            self.flush_spaces();
        }
        self.emit();
        std::mem::take(&mut self.done)
    }
}

/// Longest prefix of `text` that fits in `max` display columns (zero-width
/// chars at the boundary stay attached).
fn take_width(text: &str, max: usize) -> &str {
    let mut used = 0usize;
    let mut end = 0usize;
    for (index, ch) in text.char_indices() {
        let ch_width = ch.width().unwrap_or(0);
        if used + ch_width > max {
            break;
        }
        used += ch_width;
        end = index + ch.len_utf8();
    }
    &text[..end]
}

/// Format the working directory for the status bar: abbreviate `$HOME` to
/// `~`, and when wider than `max` columns drop leading components (prefixing
/// `…/`) so the leaf directory, the part you actually care about, stays
/// visible instead of being clipped off the end.
/// The checked-out branch of `root`, read from `.git/HEAD` (following a
/// worktree's `gitdir:` pointer), or the short hash when detached. `None`
/// outside a repository. Re-read at most every two seconds: the file is tiny,
/// but the status line asks on every frame.
pub(super) fn git_branch(root: &std::path::Path) -> Option<String> {
    type Cached = (std::path::PathBuf, std::time::Instant, Option<String>);
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((path, at, branch)) = cache.as_ref()
        && path == root
        && at.elapsed() < std::time::Duration::from_secs(2)
    {
        return branch.clone();
    }
    let branch = read_git_head(root);
    *cache = Some((
        root.to_path_buf(),
        std::time::Instant::now(),
        branch.clone(),
    ));
    branch
}

fn read_git_head(root: &std::path::Path) -> Option<String> {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_file() {
        let pointer = std::fs::read_to_string(&dot_git).ok()?;
        let target = pointer.trim().strip_prefix("gitdir:")?.trim();
        let target = std::path::Path::new(target);
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            root.join(target)
        }
    } else {
        dot_git
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    Some(match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_string(),
        None => head.chars().take(7).collect(),
    })
}

pub(super) fn format_cwd(root: &std::path::Path, max: usize) -> String {
    format_cwd_from(root, dirs::home_dir().as_deref(), max)
}

fn format_cwd_from(root: &std::path::Path, home: Option<&std::path::Path>, max: usize) -> String {
    let full = root.display().to_string();
    let display = match home.map(|h| h.display().to_string()) {
        Some(home) if !home.is_empty() && full.starts_with(&home) => {
            format!("~{}", &full[home.len()..])
        }
        _ => full,
    };
    if display.width() <= max {
        return display;
    }
    let sep = std::path::MAIN_SEPARATOR.to_string();
    let mut parts: Vec<&str> = display.split(&sep).filter(|p| !p.is_empty()).collect();
    while parts.len() > 1 {
        parts.remove(0);
        let candidate = format!("…{sep}{}", parts.join(&sep));
        if candidate.width() <= max {
            return candidate;
        }
    }
    // A single leaf still too wide: keep its tail under a leading `…`.
    let leaf = parts.last().copied().unwrap_or(&display);
    let budget = max.saturating_sub(1);
    let tail: String = {
        let mut used = 0;
        let mut chars: Vec<char> = Vec::new();
        for ch in leaf.chars().rev() {
            let w = ch.width().unwrap_or(0);
            if used + w > budget {
                break;
            }
            used += w;
            chars.push(ch);
        }
        chars.into_iter().rev().collect()
    };
    format!("…{tail}")
}

/// Truncate to `max` display columns (not chars), appending `…` when cut.
pub(crate) fn truncate_width(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut out = take_width(text, max.saturating_sub(1)).to_string();
    out.push('…');
    out
}

/// Truncate a styled line to `max` display columns, appending a dim `…`
/// when cut so clipped content is visible as such (used by the diff
/// sidebar, where long lines would otherwise just stop mid-word).
pub(crate) fn truncate_line(mut line: Line<'static>, max: usize) -> Line<'static> {
    if line.width() <= max {
        return line;
    }
    let budget = max.saturating_sub(1);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for span in line.spans.drain(..) {
        let span_width = span.content.width();
        if used + span_width <= budget {
            used += span_width;
            spans.push(span);
            continue;
        }
        let kept = take_width(&span.content, budget - used);
        if !kept.is_empty() {
            spans.push(Span::styled(kept.to_string(), span.style));
        }
        break;
    }
    spans.push(Span::styled("…", dim()));
    line.spans = spans;
    line
}

// ---------------------------------------------------------------------------
// Syntax highlighting (syntect), foreground colors only, never backgrounds,
// so the terminal's own background always shows through.
// ---------------------------------------------------------------------------

/// Color a unified diff for the `/diff` sidebar: `diff.add` additions,
/// `diff.del` deletions, dim context. Prefix-based (not syntect) so the
/// meaning stays legible regardless of the code-highlight theme.
pub fn highlight_diff(diff: &str) -> Text<'static> {
    // Each file is named once. `diff --git`, `index`, `---` and `+++` say the
    // same name four times over, so they collapse into one row carrying the
    // `+++` side (or the `---` side when the file was deleted).
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut removed: Option<&str> = None;
    for line in diff.lines() {
        if line.starts_with("diff ") || line.starts_with("index ") {
            continue;
        }
        if let Some(name) = line.strip_prefix("--- ") {
            removed = Some(name);
            continue;
        }
        if let Some(name) = line.strip_prefix("+++ ") {
            let name = if name == "/dev/null" {
                removed.unwrap_or(name)
            } else {
                name
            };
            let name = name
                .strip_prefix("a/")
                .or_else(|| name.strip_prefix("b/"))
                .unwrap_or(name);
            lines.push(Line::from(Span::styled(
                name.to_string(),
                theme::style(Token::DiffMeta).add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        lines.push(Line::from(Span::styled(
            line.to_string(),
            diff_line_style(line),
        )));
    }
    Text::from(lines)
}

/// Style for one unified-diff line, after [`highlight_diff`] has folded the
/// file headers away.
fn diff_line_style(line: &str) -> Style {
    if line.starts_with('+') {
        theme::style(Token::DiffAdd)
    } else if line.starts_with('-') {
        theme::style(Token::DiffDel)
    } else if line.starts_with("@@") {
        theme::style(Token::DiffHunk)
    } else {
        dim()
    }
}

/// Highlight one fenced code block in the theme's own colors: keywords take
/// the accent, strings the success hue, comments go quiet. The palette is the
/// theme's, so `minimal` stays near monochrome and a 16-color terminal gets
/// 16-color code.
fn highlight_code_block(lang: &str, code: &str) -> Vec<Line<'static>> {
    highlight_with(lang, None, code, self::code())
}

/// Highlight a file body the way a Read card does, by its path. Text no
/// scope claims keeps `fallback`.
pub(super) fn highlight_source(path: &str, code: &str, fallback: Style) -> Vec<Line<'static>> {
    highlight_with("", Some(path), code, fallback)
}

/// Memoized: a finished block is drawn again every frame. The cached lines
/// are styled, so the theme and its color depth are part of the key, or a
/// `/theme` swap would leave old blocks in the palette they were drawn under.
fn highlight_with(
    lang: &str,
    path: Option<&str>,
    code: &str,
    fallback: Style,
) -> Vec<Line<'static>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Vec<Line<'static>>>>> = OnceLock::new();
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    let active = theme::active();
    let mut hasher = std::hash::DefaultHasher::new();
    lang.hash(&mut hasher);
    path.hash(&mut hasher);
    code.hash(&mut hasher);
    active.name.hash(&mut hasher);
    active.depth().hash(&mut hasher);
    // Two call sites, two fallbacks. Hashing the debug form keeps the cache
    // from serving a chat fence as a Read body.
    format!("{fallback:?}").hash(&mut hasher);
    let key = hasher.finish();
    if let Ok(guard) = cache.lock()
        && let Some(lines) = guard.get(&key)
    {
        return lines.clone();
    }

    let syntaxes = SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines);
    let from_path = path.and_then(|p| {
        let name = p.rsplit(['/', '\\']).next().unwrap_or(p);
        name.rsplit_once('.')
            .and_then(|(_, ext)| syntaxes.find_syntax_by_extension(ext))
            .or_else(|| syntaxes.find_syntax_by_token(name))
    });
    let syntax = from_path.or_else(|| {
        (!lang.is_empty())
            .then(|| syntaxes.find_syntax_by_token(lang))
            .flatten()
    });
    let lines: Vec<Line<'static>> = match syntax {
        Some(syntax) => highlight_scopes(syntax, syntaxes, code, fallback),
        None => code
            .lines()
            .map(|line| Line::from(Span::styled(line.to_string(), fallback)))
            .collect(),
    };

    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= 128 {
            guard.clear();
        }
        guard.insert(key, lines.clone());
    }
    lines
}

/// grok-build `R/src/syntax.rs` `highlight_line`, with syntect scopes mapped
/// onto theme tokens instead of RGB. Innermost matching TextMate prefix wins;
/// unmatched regions keep `fallback` so a Read body stays primary, not muted.
fn highlight_scopes(
    syntax: &syntect::parsing::SyntaxReference,
    syntaxes: &SyntaxSet,
    code: &str,
    fallback: Style,
) -> Vec<Line<'static>> {
    let mut parse_state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    LinesWithEndings::from(code)
        .map(|line| match parse_state.parse_line(line, syntaxes) {
            Ok(ops) => {
                let mut spans = Vec::new();
                for (text, op) in ScopeRegionIterator::new(&ops, line) {
                    let _ = stack.apply(op);
                    let text = text.trim_end_matches(['\r', '\n']);
                    if text.is_empty() {
                        continue;
                    }
                    let style = match token_for_scopes(&stack) {
                        Some(token) => theme::style(token),
                        None => fallback,
                    };
                    spans.push(Span::styled(text.to_string(), style));
                }
                Line::from(spans)
            }
            Err(_) => Line::from(Span::styled(
                line.trim_end_matches('\n').to_string(),
                fallback,
            )),
        })
        .collect()
}

fn token_for_scopes(stack: &ScopeStack) -> Option<Token> {
    for scope in stack.as_slice().iter().rev() {
        if let Some(token) = token_for_scope(&scope.build_string()) {
            return Some(token);
        }
    }
    None
}

fn token_for_scope(name: &str) -> Option<Token> {
    if name.starts_with("comment") {
        Some(Token::Muted)
    } else if name.starts_with("string") {
        Some(Token::Success)
    } else if name.starts_with("constant") {
        Some(Token::Warning)
    } else if name.starts_with("keyword") || name.starts_with("storage") {
        Some(Token::Accent)
    } else if name.starts_with("entity.name.function") || name.starts_with("support.function") {
        Some(Token::Heading)
    } else if name.starts_with("entity.name")
        || name.starts_with("support.class")
        || name.starts_with("support.type")
    {
        Some(Token::Link)
    } else if name.starts_with("invalid") {
        Some(Token::Error)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Markdown rendering (pulldown-cmark)
// ---------------------------------------------------------------------------

/// Render completed markdown to styled terminal text (fenced code blocks
/// syntax-highlighted, foreground colors only). Tables lay out into at most
/// `width` display columns: columns shrink proportionally and long cells wrap
/// inside their column so a narrow terminal keeps a coherent grid instead of
/// soft-wrapping mid-row.
pub fn render_markdown_at(source: &str, width: usize) -> Text<'static> {
    render_markdown_inner(source, true, width)
}

/// Render in-flight streaming markdown: identical, except code blocks stay
/// plain so per-frame rendering stays cheap.
fn render_markdown_streaming(source: &str, width: usize) -> Text<'static> {
    render_markdown_inner(source, false, width)
}

fn render_markdown_inner(source: &str, highlight: bool, width: usize) -> Text<'static> {
    let mut renderer = MarkdownRenderer {
        highlight,
        table_width: width,
        ..MarkdownRenderer::default()
    };
    let options = Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_TABLES
        // `$…$` / `$$…$$` emit InlineMath / DisplayMath so we can turn TeX
        // into Unicode instead of dumping raw backslash soup in the TUI.
        | Options::ENABLE_MATH;
    for event in Parser::new_ext(source, options) {
        renderer.event(event);
    }
    renderer.finish()
}

/// One table cell's styled inline spans.
type CellSpans = Vec<Span<'static>>;

struct MarkdownRenderer {
    lines: Vec<Line<'static>>,
    current: Vec<Span<'static>>,
    bold: usize,
    italic: usize,
    strike: usize,
    code_block: bool,
    /// Syntax-highlight completed code blocks via syntect.
    highlight: bool,
    /// Fenced language and buffered source of the open code block (only
    /// used when `highlight` is set).
    code_lang: String,
    code_buffer: String,
    heading: bool,
    /// One entry per open list; `Some(n)` carries the next ordered index.
    lists: Vec<Option<u64>>,
    quote_depth: usize,
    link: Option<String>,
    in_table: bool,
    /// Whether the open table closed a header row (always its first row).
    table_header: bool,
    table_aligns: Vec<MdAlignment>,
    table_rows: Vec<Vec<CellSpans>>,
    table_row: Vec<CellSpans>,
    /// Max display columns a finished table may occupy. `usize::MAX` means
    /// "size to content" (tests and callers without a viewport).
    table_width: usize,
}

impl Default for MarkdownRenderer {
    fn default() -> Self {
        Self {
            lines: Vec::new(),
            current: Vec::new(),
            bold: 0,
            italic: 0,
            strike: 0,
            code_block: false,
            highlight: false,
            code_lang: String::new(),
            code_buffer: String::new(),
            heading: false,
            lists: Vec::new(),
            quote_depth: 0,
            link: None,
            in_table: false,
            table_header: false,
            table_aligns: Vec::new(),
            table_rows: Vec::new(),
            table_row: Vec::new(),
            // Size to content unless the caller sets a viewport budget.
            table_width: usize::MAX,
        }
    }
}

impl MarkdownRenderer {
    fn style(&self) -> Style {
        // Body prose starts on the `text` token, which both built-in themes
        // leave at the terminal's own foreground; a theme *may* repaint it,
        // but neither shipped one does.
        let mut style = theme::style(Token::Text);
        if self.code_block {
            // In-flight (unhighlighted) block code: neutral, not loud.
            return muted();
        }
        if self.heading {
            style = theme::style(Token::Heading).add_modifier(Modifier::BOLD);
        }
        if self.bold > 0 {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.italic > 0 {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.strike > 0 {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if self.quote_depth > 0 {
            style = style.fg(theme::color(Token::Quote));
        }
        style
    }

    fn end_line(&mut self) {
        self.lines
            .push(Line::from(std::mem::take(&mut self.current)));
    }

    /// Flush the current spans only when non-empty (no spurious blank line).
    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.end_line();
        }
    }

    fn blank_line(&mut self) {
        if !matches!(self.lines.last(), Some(line) if line.spans.is_empty()) {
            self.lines.push(Line::raw(""));
        }
    }

    fn line_prefix(&mut self) {
        if self.quote_depth > 0 {
            self.current
                .push(Span::styled("▌ ".repeat(self.quote_depth), dim()));
        }
        if self.code_block {
            self.current.push(Span::raw("  "));
        }
    }

    fn push_text(&mut self, text: &str) {
        if self.code_block {
            if self.highlight {
                // Buffered for one syntect pass when the block closes.
                self.code_buffer.push_str(text);
                return;
            }
            // Streaming: code blocks carry embedded newlines, plain style.
            let style = self.style();
            let mut first = true;
            for part in text.split('\n') {
                if !first {
                    self.end_line();
                    self.line_prefix();
                }
                first = false;
                if !part.is_empty() {
                    self.current.push(Span::styled(part.to_string(), style));
                }
            }
        } else {
            self.current
                .push(Span::styled(text.to_string(), self.style()));
        }
    }

    fn event(&mut self, event: MdEvent) {
        match event {
            MdEvent::Start(tag) => self.start(tag),
            MdEvent::End(tag) => self.end(tag),
            MdEvent::Text(text) => self.push_text(&text),
            MdEvent::Code(code) => {
                // Weight, not a second hue: inline code has to read on a light
                // terminal, where a bright color would vanish into the page.
                self.current.push(Span::styled(
                    code.to_string(),
                    theme::style(Token::Code).add_modifier(Modifier::BOLD),
                ));
            }
            MdEvent::InlineMath(tex) => self.push_math(&tex, false),
            MdEvent::DisplayMath(tex) => self.push_math(&tex, true),
            // Table cells are single-line: fold breaks into a space.
            MdEvent::SoftBreak | MdEvent::HardBreak if self.in_table => self.push_text(" "),
            MdEvent::SoftBreak | MdEvent::HardBreak => {
                self.end_line();
                self.line_prefix();
            }
            MdEvent::Rule => {
                self.flush();
                self.lines
                    .push(Line::from(Span::styled("─".repeat(24), dim())));
                self.blank_line();
            }
            MdEvent::TaskListMarker(checked) => {
                let marker = if checked { "[x] " } else { "[ ] " };
                self.current.push(Span::styled(marker.to_string(), dim()));
            }
            MdEvent::Html(html) | MdEvent::InlineHtml(html) => self.push_text(&html),
            _ => {}
        }
    }

    /// Render TeX math as Unicode, italic so it reads as math rather than prose.
    /// Display math (`$$…$$`) gets its own indented line; inside a table cell
    /// both forms stay inline so the grid stays single-line per cell.
    fn push_math(&mut self, tex: &str, display: bool) {
        let rendered = latex_to_unicode(tex);
        let style = code().add_modifier(Modifier::ITALIC);
        if display && !self.in_table {
            self.flush();
            self.line_prefix();
            self.current.push(Span::raw("  "));
            self.current.push(Span::styled(rendered, style));
            self.end_line();
            self.blank_line();
        } else {
            self.current.push(Span::styled(rendered, style));
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                self.flush();
                self.line_prefix();
            }
            Tag::Heading { .. } => {
                self.flush();
                self.blank_line();
                self.heading = true;
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.code_lang.clear();
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    self.code_lang.push_str(&lang);
                    self.lines
                        .push(Line::from(Span::styled(format!("  {lang}"), dim())));
                }
                self.code_block = true;
                self.code_buffer.clear();
                if !self.highlight {
                    self.line_prefix();
                }
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                let indent = "  ".repeat(depth);
                let bullet = match self.lists.last_mut() {
                    Some(Some(index)) => {
                        let label = format!("{indent}{index}. ");
                        *index += 1;
                        label
                    }
                    _ => format!("{indent}• "),
                };
                self.current.push(Span::styled(bullet, dim()));
            }
            Tag::Table(aligns) => {
                self.flush();
                self.in_table = true;
                self.table_aligns = aligns;
            }
            Tag::TableHead => self.bold += 1,
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => self.link = Some(dest_url.to_string()),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph if self.in_table => {}
            TagEnd::Paragraph => {
                self.flush();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Heading(_) => {
                self.heading = false;
                self.flush();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                self.blank_line();
            }
            TagEnd::CodeBlock => {
                if self.highlight {
                    let code = std::mem::take(&mut self.code_buffer);
                    let lang = std::mem::take(&mut self.code_lang);
                    for mut line in highlight_code_block(&lang, &code) {
                        let mut spans = Vec::with_capacity(line.spans.len() + 1);
                        spans.push(Span::raw("  "));
                        spans.append(&mut line.spans);
                        self.lines.push(Line::from(spans));
                    }
                } else {
                    self.flush();
                }
                self.code_block = false;
                self.blank_line();
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Item => self.flush(),
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.current);
                self.table_row.push(cell);
            }
            TagEnd::TableHead => {
                self.bold = self.bold.saturating_sub(1);
                self.table_header = true;
                self.table_rows.push(std::mem::take(&mut self.table_row));
            }
            TagEnd::TableRow => self.table_rows.push(std::mem::take(&mut self.table_row)),
            TagEnd::Table => self.end_table(),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                if let Some(url) = self.link.take() {
                    self.current.push(Span::styled(
                        format!(" ({url})"),
                        theme::style(Token::Link).underlined(),
                    ));
                }
            }
            _ => {}
        }
    }

    /// Emit the buffered table as an aligned grid: cells padded to their
    /// column's display width, dim `│` rules between columns, a dim `─┼─`
    /// rule after the header. Rows may be ragged (mid-stream truncation);
    /// missing cells pad as empty.
    ///
    /// When [`Self::table_width`] is finite and smaller than the natural
    /// grid, columns shrink toward content (floor 1) and long cells wrap
    /// inside their column so the row stays a coherent multi-line block
    /// instead of soft-wrapping mid-`│`.
    fn end_table(&mut self) {
        self.in_table = false;
        let has_header = std::mem::take(&mut self.table_header);
        let aligns = std::mem::take(&mut self.table_aligns);
        let rows = std::mem::take(&mut self.table_rows);
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if cols == 0 {
            return;
        }
        let mut widths = vec![0usize; cols];
        for row in &rows {
            for (col, cell) in row.iter().enumerate() {
                widths[col] = widths[col].max(spans_width(cell));
            }
        }
        // Shrink columns to fit the available width. Separators cost
        // 3 columns each (` │ `); leave at least one column of content
        // per cell so the grid never collapses to pure rules.
        let sep = 3usize;
        let seps = cols.saturating_sub(1).saturating_mul(sep);
        if self.table_width < usize::MAX {
            let budget = self.table_width.saturating_sub(seps);
            let natural: usize = widths.iter().sum();
            if natural > budget {
                fit_column_widths(&mut widths, budget);
            }
        }
        for (index, mut row) in rows.into_iter().enumerate() {
            row.resize_with(cols, Vec::new);
            // Each cell may wrap into several lines; the row height is the
            // tallest cell. Empty cells contribute a single blank line.
            let wrapped: Vec<Vec<CellSpans>> = row
                .into_iter()
                .enumerate()
                .map(|(col, cell)| wrap_cell(cell, widths[col].max(1)))
                .collect();
            let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for line_idx in 0..height {
                let mut spans = Vec::new();
                for (col, cell_lines) in wrapped.iter().enumerate() {
                    if col > 0 {
                        spans.push(Span::styled(" │ ", dim()));
                    }
                    let cell = cell_lines.get(line_idx).cloned().unwrap_or_default();
                    let pad = widths[col].saturating_sub(spans_width(&cell));
                    // Align only the first wrapped line of a multi-line cell;
                    // continuation lines stay left so the text column reads
                    // as a hanging block rather than a re-centered mess.
                    let (left, right) = if line_idx == 0 {
                        match aligns.get(col) {
                            Some(MdAlignment::Right) => (pad, 0),
                            Some(MdAlignment::Center) => (pad / 2, pad - pad / 2),
                            _ => (0, pad),
                        }
                    } else {
                        (0, pad)
                    };
                    if left > 0 {
                        spans.push(Span::raw(" ".repeat(left)));
                    }
                    spans.extend(cell);
                    if right > 0 {
                        spans.push(Span::raw(" ".repeat(right)));
                    }
                }
                self.lines.push(Line::from(spans));
            }
            if index == 0 && has_header {
                let rule = widths
                    .iter()
                    .map(|width| "─".repeat(*width))
                    .collect::<Vec<_>>()
                    .join("─┼─");
                self.lines.push(Line::from(Span::styled(rule, dim())));
            }
        }
        self.blank_line();
    }

    fn finish(mut self) -> Text<'static> {
        self.flush();
        while matches!(self.lines.last(), Some(line) if line.spans.is_empty()) {
            self.lines.pop();
        }
        Text::from(self.lines)
    }
}

/// Convert a TeX math fragment to a readable Unicode string for the TUI.
///
/// Terminals can't run KaTeX. We strip font-selection wrappers (`\mathrm`,
/// `\mathbf`, …), map a few blackboard/script sets unicodeit misses when they
/// sit next to nested braces, then run `unicodeit` for the bulk of symbols,
/// super/subscripts, and operators. Anything still untranslatable is left
/// as-is so the formula stays copy-pastable.
fn latex_to_unicode(tex: &str) -> String {
    let trimmed = tex.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = trimmed.to_string();
    // Drop pure-style wrappers so their contents become ordinary text that
    // unicodeit can subscript (`z_{\mathrm{pos}}` → `z_{pos}` → `zₚₒₛ`).
    for cmd in [
        "mathrm",
        "mathbf",
        "boldsymbol",
        "mathit",
        "mathsf",
        "mathtt",
        "operatorname",
        "text",
        "textrm",
        "textit",
        "textbf",
        "textsf",
        "texttt",
        "bm",
        "mathbfit",
    ] {
        s = strip_latex_cmd(&s, cmd);
    }
    // Blackboard / fraktur / script single-letter sets unicodeit only maps as
    // whole commands when the argument is a bare letter, expand them first.
    s = expand_letter_set(&s, "mathbb", MATHBB);
    s = expand_letter_set(&s, "mathcal", MATHCAL);
    s = expand_letter_set(&s, "mathscr", MATHCAL);
    s = expand_letter_set(&s, "mathfrak", MATHFRAK);
    // Common aliases. Longest first so `\rightarrow` isn't half-eaten by `\to`.
    // Only replace when the match is a whole TeX control word (next char is not
    // an ASCII letter), otherwise `\in` would nibble `\infty`/`\int`/…
    let mut aliases = [
        ("\\Leftrightarrow", "⇔"),
        ("\\leftrightarrow", "↔"),
        ("\\Rightarrow", "⇒"),
        ("\\Leftarrow", "⇐"),
        ("\\rightarrow", "→"),
        ("\\leftarrow", "←"),
        ("\\subseteq", "⊆"),
        ("\\supseteq", "⊇"),
        ("\\subset", "⊂"),
        ("\\supset", "⊃"),
        ("\\emptyset", "∅"),
        ("\\partial", "∂"),
        ("\\nabla", "∇"),
        ("\\forall", "∀"),
        ("\\exists", "∃"),
        ("\\notin", "∉"),
        ("\\approx", "≈"),
        ("\\simeq", "≃"),
        ("\\equiv", "≡"),
        ("\\cong", "≅"),
        ("\\parallel", "∥"),
        ("\\perp", "⊥"),
        ("\\otimes", "⊗"),
        ("\\oplus", "⊕"),
        ("\\ominus", "⊖"),
        ("\\oslash", "⊘"),
        ("\\cdots", "⋯"),
        ("\\vdots", "⋮"),
        ("\\ddots", "⋱"),
        ("\\ldots", "…"),
        ("\\times", "×"),
        ("\\cdot", "·"),
        ("\\bullet", "•"),
        ("\\circ", "∘"),
        ("\\ast", "∗"),
        ("\\wedge", "∧"),
        ("\\vee", "∨"),
        ("\\mid", "∣"),
        ("\\sim", "∼"),
        ("\\neq", "≠"),
        ("\\leq", "≤"),
        ("\\geq", "≥"),
        ("\\ll", "≪"),
        ("\\gg", "≫"),
        ("\\in", "∈"),
        ("\\ni", "∋"),
        ("\\cup", "∪"),
        ("\\cap", "∩"),
        ("\\neg", "¬"),
        ("\\top", "⊤"),
        ("\\bot", "⊥"),
        ("\\infty", "∞"),
        ("\\pm", "±"),
        ("\\mp", "∓"),
        ("\\ne", "≠"),
        ("\\le", "≤"),
        ("\\ge", "≥"),
        ("\\to", "→"),
    ];
    aliases.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    for (from, to) in aliases {
        s = replace_tex_cmd(&s, from, to);
    }
    // `^\top` → superscript T (transpose) rather than a caret + ⊤.
    s = s.replace("^⊤", "ᵀ").replace("^{⊤}", "ᵀ");
    // \frac{a}{b} → (a)/(b)  (unicodeit leaves \frac alone)
    s = rewrite_frac(&s);
    // \sqrt{x} → √(x)
    s = rewrite_sqrt(&s);
    let out = unicodeit::replace(&s);
    // Collapse leftover empty braces and double spaces unicodeit can leave.
    // Flatten unconverted `_{word}` / `^{word}` to `_word` / `^word` so mixed
    // scripts (e.g. `zₚₒₛ` next to a non-subscriptable `neg`) stay readable.
    let out = flatten_unconverted_scripts(&out);
    let out = out.replace("{}", "").replace("  ", " ");
    out.trim().to_string()
}

/// Turn leftover `_{abc}` / `^{abc}` into `_abc` / `^abc` (braces only gone when
/// unicodeit couldn't map every character to a dedicated super/subscript).
fn flatten_unconverted_scripts(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if (ch == '_' || ch == '^')
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'{'
            && let Some((body, after)) = take_balanced(&input[i + 2..])
        {
            out.push(ch);
            out.push_str(body);
            // `after` is a suffix of `input`; advance `i` by the matched span.
            i = input.len() - after.len();
            continue;
        }
        // Copy one UTF-8 char.
        let next = input[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&input[i..i + next]);
        i += next;
    }
    out
}

/// Blackboard-bold capitals (`\mathbb{R}` → ℝ).
const MATHBB: &[(char, char)] = &[
    ('A', '𝔸'),
    ('B', '𝔹'),
    ('C', 'ℂ'),
    ('D', '𝔻'),
    ('E', '𝔼'),
    ('F', '𝔽'),
    ('G', '𝔾'),
    ('H', 'ℍ'),
    ('I', '𝕀'),
    ('J', '𝕁'),
    ('K', '𝕂'),
    ('L', '𝕃'),
    ('M', '𝕄'),
    ('N', 'ℕ'),
    ('O', '𝕆'),
    ('P', 'ℙ'),
    ('Q', 'ℚ'),
    ('R', 'ℝ'),
    ('S', '𝕊'),
    ('T', '𝕋'),
    ('U', '𝕌'),
    ('V', '𝕍'),
    ('W', '𝕎'),
    ('X', '𝕏'),
    ('Y', '𝕐'),
    ('Z', 'ℤ'),
];

/// Calligraphic / script capitals (`\mathcal{L}` → ℒ).
const MATHCAL: &[(char, char)] = &[
    ('A', '𝒜'),
    ('B', 'ℬ'),
    ('C', '𝒞'),
    ('D', '𝒟'),
    ('E', 'ℰ'),
    ('F', 'ℱ'),
    ('G', '𝒢'),
    ('H', 'ℋ'),
    ('I', 'ℐ'),
    ('J', '𝒥'),
    ('K', '𝒦'),
    ('L', 'ℒ'),
    ('M', 'ℳ'),
    ('N', '𝒩'),
    ('O', '𝒪'),
    ('P', '𝒫'),
    ('Q', '𝒬'),
    ('R', 'ℛ'),
    ('S', '𝒮'),
    ('T', '𝒯'),
    ('U', '𝒰'),
    ('V', '𝒱'),
    ('W', '𝒲'),
    ('X', '𝒳'),
    ('Y', '𝒴'),
    ('Z', '𝒵'),
];

/// Fraktur capitals (`\mathfrak{g}` keeps lowercase as-is via the map).
const MATHFRAK: &[(char, char)] = &[
    ('A', '𝔄'),
    ('B', '𝔅'),
    ('C', 'ℭ'),
    ('D', '𝔇'),
    ('E', '𝔈'),
    ('F', '𝔉'),
    ('G', '𝔊'),
    ('H', 'ℌ'),
    ('I', 'ℑ'),
    ('J', '𝔍'),
    ('K', '𝔎'),
    ('L', '𝔏'),
    ('M', '𝔐'),
    ('N', '𝔑'),
    ('O', '𝔒'),
    ('P', '𝔓'),
    ('Q', '𝔔'),
    ('R', 'ℜ'),
    ('S', '𝔖'),
    ('T', '𝔗'),
    ('U', '𝔘'),
    ('V', '𝔙'),
    ('W', '𝔚'),
    ('X', '𝔛'),
    ('Y', '𝔜'),
    ('Z', 'ℨ'),
];

/// Replace every `\cmd{…}` with its brace body (style wrappers only).
fn strip_latex_cmd(input: &str, cmd: &str) -> String {
    let needle = format!("\\{cmd}{{");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find(&needle) {
        out.push_str(&rest[..at]);
        rest = &rest[at + needle.len()..];
        match take_balanced(rest) {
            Some((body, after)) => {
                out.push_str(body);
                rest = after;
            }
            None => {
                // Unbalanced, keep the command literal and stop scanning.
                out.push_str(&needle);
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Replace `\cmd{X}` for single-letter `X` via `map`; multi-letter bodies stay.
fn expand_letter_set(input: &str, cmd: &str, map: &[(char, char)]) -> String {
    let needle = format!("\\{cmd}{{");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find(&needle) {
        out.push_str(&rest[..at]);
        rest = &rest[at + needle.len()..];
        match take_balanced(rest) {
            Some((body, after)) => {
                let mut chars = body.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if let Some((_, uni)) = map.iter().find(|(k, _)| *k == c) {
                        out.push(*uni);
                    } else {
                        out.push(c);
                    }
                } else {
                    // Multi-char body: keep original command so nothing is lost.
                    out.push_str(&needle);
                    out.push_str(body);
                    out.push('}');
                }
                rest = after;
            }
            None => {
                out.push_str(&needle);
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Rewrite `\frac{num}{den}` → `(num)/(den)`.
fn rewrite_frac(input: &str) -> String {
    let needle = "\\frac{";
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find(needle) {
        out.push_str(&rest[..at]);
        rest = &rest[at + needle.len()..];
        let Some((num, after_num)) = take_balanced(rest) else {
            out.push_str(needle);
            break;
        };
        rest = after_num;
        if !rest.starts_with('{') {
            out.push_str("\\frac{");
            out.push_str(num);
            out.push('}');
            continue;
        }
        rest = &rest[1..];
        let Some((den, after_den)) = take_balanced(rest) else {
            out.push_str("\\frac{");
            out.push_str(num);
            out.push_str("}{");
            break;
        };
        // Parenthesize only when the side has operators / multiple tokens.
        out.push_str(&paren_if_needed(num));
        out.push('/');
        out.push_str(&paren_if_needed(den));
        rest = after_den;
    }
    out.push_str(rest);
    out
}

/// Rewrite `\sqrt{x}` → `√(x)` and `\sqrt[n]{x}` → `ⁿ√(x)`.
fn rewrite_sqrt(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find("\\sqrt") {
        out.push_str(&rest[..at]);
        rest = &rest[at + "\\sqrt".len()..];
        let mut index = String::new();
        if rest.starts_with('[')
            && let Some(end) = rest.find(']')
        {
            index.push_str(&rest[1..end]);
            rest = &rest[end + 1..];
        }
        if rest.starts_with('{') {
            rest = &rest[1..];
            if let Some((body, after)) = take_balanced(rest) {
                if !index.is_empty() {
                    // Map simple digit indices to superscripts when possible.
                    for ch in index.chars() {
                        out.push(match ch {
                            '0' => '⁰',
                            '1' => '¹',
                            '2' => '²',
                            '3' => '³',
                            '4' => '⁴',
                            '5' => '⁵',
                            '6' => '⁶',
                            '7' => '⁷',
                            '8' => '⁸',
                            '9' => '⁹',
                            _ => ch,
                        });
                    }
                }
                out.push('√');
                out.push_str(&paren_if_needed(body));
                rest = after;
                continue;
            }
        }
        // Fallback: leave the command text.
        out.push_str("\\sqrt");
        if !index.is_empty() {
            out.push('[');
            out.push_str(&index);
            out.push(']');
        }
    }
    out.push_str(rest);
    out
}

fn paren_if_needed(body: &str) -> String {
    let t = body.trim();
    if t.is_empty() {
        return "()".to_string();
    }
    // Already parenthesized, or a single atom (letter/digit/symbol run).
    if (t.starts_with('(') && t.ends_with(')'))
        || t.chars().count() == 1
        || t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return t.to_string();
    }
    format!("({t})")
}

/// Replace every occurrence of a TeX control sequence `cmd` (e.g. `\in`) with
/// `with`, but only at a control-word boundary, the character after the match
/// must not be an ASCII letter. Stops `\in` from eating `\infty`/`\int`.
fn replace_tex_cmd(input: &str, cmd: &str, with: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find(cmd) {
        let after_cmd = &rest[at + cmd.len()..];
        let next_is_letter = after_cmd
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if next_is_letter {
            // Not a whole command, copy through the match and keep scanning.
            out.push_str(&rest[..at + cmd.len()]);
            rest = after_cmd;
            continue;
        }
        out.push_str(&rest[..at]);
        out.push_str(with);
        rest = after_cmd;
    }
    out.push_str(rest);
    out
}

/// Given input starting *after* an opening `{`, return `(body, rest_after_close)`.
fn take_balanced(input: &str) -> Option<(&str, &str)> {
    let mut depth = 1usize;
    for (i, ch) in input.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&input[..i], &input[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn spans_width(spans: &[Span]) -> usize {
    spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

/// Shrink `widths` in place so their sum is at most `budget`, never below 1
/// per column. Distributes the deficit by repeatedly taking one column from
/// the current widest, keeps relative importance, avoids starving a short
/// column while a long one still has room.
fn fit_column_widths(widths: &mut [usize], budget: usize) {
    if widths.is_empty() {
        return;
    }
    let floor = 1usize;
    let min_total = floor.saturating_mul(widths.len());
    let target = budget.max(min_total);
    // Cap anything already below floor first so the loop can't go negative.
    for w in widths.iter_mut() {
        *w = (*w).max(floor);
    }
    let mut total: usize = widths.iter().sum();
    while total > target {
        // Prefer trimming the current widest column that is still above floor.
        let Some((idx, _)) = widths
            .iter()
            .enumerate()
            .filter(|(_, w)| **w > floor)
            .max_by_key(|(_, w)| *w)
        else {
            break;
        };
        widths[idx] -= 1;
        total -= 1;
    }
}

/// Word-wrap a single table cell into lines of at most `width` display
/// columns, preserving span styles. Falls back to hard char splits only
/// when one word exceeds the budget. A thin adapter over [`LineWrapper`]
/// (the transcript word-wrap core) with no hanging indent.
fn wrap_cell(cell: CellSpans, width: usize) -> Vec<CellSpans> {
    let width = width.max(1);
    if spans_width(&cell) <= width {
        return vec![cell];
    }
    let mut wrapper = LineWrapper::new(width, 0, &Line::default());
    for span in &cell {
        for ch in span.content.chars() {
            wrapper.feed(ch, span.style);
        }
    }
    wrapper
        .finish()
        .into_iter()
        .map(|line| line.spans)
        .collect()
}

#[cfg(test)]
mod tests;

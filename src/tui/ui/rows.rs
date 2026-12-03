//! Transcript rows, kept per item between frames and cut to the viewport.
//!
//! Laying a message out (markdown, highlighting, wrapping) is the expensive
//! part of a frame, and a long session holds tens of thousands of rows of it,
//! while a frame only needs the total height and the rows on screen. So each
//! skin lays out one item at a time into [`ItemRows`], [`RowCache`] keeps
//! them until the item changes ([`TranscriptView::stamp`]), the width does, or
//! the skin or palette does, and [`Stack::window`] copies out only the rows
//! that will be painted. A keystroke under a long session lays out nothing.
//!
//! An item whose rows move with the clock (a running tool's spinner) or read
//! state from outside the item is laid out every frame and never kept.
//!
//! [`TranscriptView::stamp`]: crate::tui::app::TranscriptView::stamp

use std::collections::HashMap;
use std::sync::Arc;

use ratatui::text::Line;

use super::RowTag;
use crate::tui::image_view::ImageBlock;
use crate::tui::skin::Skin;
use crate::tui::theme::Theme;

/// One item laid out: its rows and, row for row, what each one is and how
/// many columns of block chrome come before its text.
#[derive(Debug, Default)]
pub(super) struct ItemRows {
    pub lines: Vec<Line<'static>>,
    pub tags: Vec<RowTag>,
    pub indents: Vec<u16>,
    /// What this item's [`RowTag::Image`] slots point at.
    pub images: Vec<ImageBlock>,
    /// Sits flush against a neighbour that also joins, with no blank row
    /// between. The grok skin packs runs of folded tool calls this way.
    pub joins: bool,
}

impl ItemRows {
    /// Rows that are text all the way across, with no chrome to skip.
    pub fn plain(lines: Vec<Line<'static>>) -> ItemRows {
        let rows = lines.len();
        ItemRows {
            lines,
            tags: vec![RowTag::Text; rows],
            indents: vec![0; rows],
            ..ItemRows::default()
        }
    }
}

/// What an item's rows were laid out from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Key {
    /// The item's index, which its card's [`RowTag`] carries.
    pub index: usize,
    /// [`TranscriptView::stamp`](crate::tui::app::TranscriptView::stamp).
    pub stamp: u64,
    pub width: u16,
    pub folded: bool,
}

/// Rows laid out by earlier frames.
#[derive(Debug, Default)]
pub struct RowCache {
    /// The skin and palette everything here was drawn under.
    look: Option<(Skin, Arc<Theme>)>,
    /// Each entry with the frame that last used it.
    kept: HashMap<Key, (Arc<ItemRows>, u64)>,
    frame: u64,
    /// Items laid out so far, kept or not.
    pub laid_out: u64,
}

impl RowCache {
    /// Start a frame: drop what the last frame did not use, and everything
    /// when the skin or palette changed since.
    pub(super) fn begin(&mut self) {
        let look = (crate::tui::skin::active(), crate::tui::theme::active());
        let same = self
            .look
            .as_ref()
            .is_some_and(|(skin, theme)| *skin == look.0 && Arc::ptr_eq(theme, &look.1));
        if !same {
            self.kept.clear();
            self.look = Some(look);
        }
        let last = self.frame;
        self.kept.retain(|_, (_, used)| *used == last);
        self.frame += 1;
    }

    /// The rows for `key`, laid out by `lay_out` only when no earlier frame
    /// kept them. With no key they are laid out and not kept.
    pub(super) fn get(
        &mut self,
        key: Option<Key>,
        lay_out: impl FnOnce() -> ItemRows,
    ) -> Arc<ItemRows> {
        let frame = self.frame;
        let Some(key) = key.filter(|key| key.stamp != 0) else {
            self.laid_out += 1;
            return Arc::new(lay_out());
        };
        if let Some((rows, used)) = self.kept.get_mut(&key) {
            *used = frame;
            return Arc::clone(rows);
        }
        self.laid_out += 1;
        let rows = Arc::new(lay_out());
        self.kept.insert(key, (Arc::clone(&rows), frame));
        rows
    }
}

/// A frame's items top to bottom, each with the blank rows above it.
#[derive(Debug, Default)]
pub(super) struct Stack {
    parts: Vec<(usize, Arc<ItemRows>)>,
    rows: usize,
}

/// Rows copied out of a [`Stack`].
#[derive(Debug, Default)]
pub(super) struct Window {
    pub lines: Vec<Line<'static>>,
    pub tags: Vec<RowTag>,
    pub indents: Vec<u16>,
    /// What the window's [`RowTag::Image`] slots point at.
    pub images: Vec<ImageBlock>,
}

impl Stack {
    pub fn push(&mut self, gap: usize, rows: Arc<ItemRows>) {
        self.rows += gap + rows.lines.len();
        self.parts.push((gap, rows));
    }

    pub fn push_plain(&mut self, gap: usize, lines: Vec<Line<'static>>) {
        self.push(gap, Arc::new(ItemRows::plain(lines)));
    }

    /// Every row, blank gaps included.
    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// The last item pushed.
    pub fn last(&self) -> Option<&ItemRows> {
        self.parts.last().map(|(_, rows)| &**rows)
    }

    /// Rows `start..end`, with image slots renumbered into the window's own
    /// list.
    pub fn window(&self, start: usize, end: usize) -> Window {
        let mut out = Window::default();
        let mut top = 0;
        for (gap, item) in &self.parts {
            let bottom = top + gap + item.lines.len();
            if top >= end {
                break;
            }
            if bottom > start {
                let blanks = (top..top + gap)
                    .filter(|row| (start..end).contains(row))
                    .count();
                out.lines.extend(std::iter::repeat_n(Line::raw(""), blanks));
                out.tags.extend(std::iter::repeat_n(RowTag::Text, blanks));
                out.indents.extend(std::iter::repeat_n(0, blanks));
                let first = top + gap;
                let from = start.saturating_sub(first);
                let to = end.min(bottom).saturating_sub(first);
                if from < to {
                    let base = out.images.len();
                    out.images.extend(item.images.iter().cloned());
                    out.lines.extend_from_slice(&item.lines[from..to]);
                    out.indents.extend_from_slice(&item.indents[from..to]);
                    out.tags
                        .extend(item.tags[from..to].iter().map(|tag| match *tag {
                            RowTag::Image { slot, row } => RowTag::Image {
                                slot: base + slot,
                                row,
                            },
                            tag => tag,
                        }));
                }
            }
            top = bottom;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(texts: &[&str]) -> Arc<ItemRows> {
        Arc::new(ItemRows::plain(
            texts
                .iter()
                .map(|text| Line::raw(text.to_string()))
                .collect(),
        ))
    }

    fn text(window: &Window) -> Vec<String> {
        window.lines.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn a_window_is_the_same_rows_as_the_whole_stack_sliced() {
        let mut stack = Stack::default();
        stack.push(0, rows(&["a1", "a2"]));
        stack.push(1, rows(&["b1"]));
        stack.push(2, rows(&["c1", "c2", "c3"]));
        let all = text(&stack.window(0, stack.rows()));
        assert_eq!(all, ["a1", "a2", "", "b1", "", "", "c1", "c2", "c3"]);
        for start in 0..all.len() {
            for end in start..=all.len() {
                let window = stack.window(start, end);
                assert_eq!(text(&window), all[start..end], "{start}..{end}");
                assert_eq!(window.tags.len(), end - start);
                assert_eq!(window.indents.len(), end - start);
            }
        }
    }

    #[test]
    fn image_slots_are_renumbered_into_the_window() {
        let image = |name: &str| ImageBlock {
            path: name.into(),
            cols: 4,
            rows: 1,
        };
        let pictured = |name: &str| {
            let mut item = ItemRows::plain(vec![Line::raw(""), Line::raw(name.to_string())]);
            item.tags[0] = RowTag::Image { slot: 0, row: 0 };
            item.images.push(image(name));
            Arc::new(item)
        };
        let mut stack = Stack::default();
        stack.push(0, pictured("one"));
        stack.push(1, pictured("two"));
        let window = stack.window(3, 5);
        assert_eq!(window.tags[0], RowTag::Image { slot: 0, row: 0 });
        assert_eq!(window.images[0].path, std::path::PathBuf::from("two"));
        let window = stack.window(0, 5);
        assert_eq!(window.tags[3], RowTag::Image { slot: 1, row: 0 });
        assert_eq!(window.images[1].path, std::path::PathBuf::from("two"));
    }

    #[test]
    fn kept_rows_are_reused_until_the_key_changes() {
        let mut cache = RowCache::default();
        let key = Key {
            index: 0,
            stamp: 7,
            width: 80,
            folded: false,
        };
        cache.begin();
        cache.get(Some(key), || ItemRows::plain(vec![Line::raw("x")]));
        cache.begin();
        cache.get(Some(key), || unreachable!("laid out twice"));
        assert_eq!(cache.laid_out, 1);
        cache.get(Some(Key { width: 79, ..key }), ItemRows::default);
        cache.get(Some(Key { stamp: 8, ..key }), ItemRows::default);
        cache.get(None, ItemRows::default);
        assert_eq!(cache.laid_out, 4);
    }

    #[test]
    fn rows_no_frame_used_are_dropped() {
        let mut cache = RowCache::default();
        let key = Key {
            index: 0,
            stamp: 7,
            width: 80,
            folded: false,
        };
        cache.begin();
        cache.get(Some(key), ItemRows::default);
        cache.begin();
        cache.begin();
        cache.get(Some(key), ItemRows::default);
        assert_eq!(cache.laid_out, 2);
    }
}

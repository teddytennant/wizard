//! Long pastes. A log pasted whole would push what was typed around it out of the composer, so
//! it stands there as one marker (`[pasted #1 · 60 lines]`) and goes out as the text. Pasting
//! the same again right after its marker puts the text in its place, to edit.
//!
//! A marker is whole or it is gone: half of one would be sent as it is, and the text lost.

use crate::text::width;

/// Pastes of at least this many lines, or this many characters, become markers. The composer
/// shows eight rows.
const LINES: usize = 6;
const CHARS: usize = 1200;

#[derive(Debug, Default)]
pub struct Pastes {
    /// Kept for the whole session: an earlier draft, with its markers, can come back.
    list: Vec<(String, String)>,
}

impl Pastes {
    /// What to put in the draft for a paste: its marker when it is long.
    pub fn add(&mut self, text: &str) -> String {
        let lines = text.trim_end_matches('\n').lines().count();
        let chars = text.chars().count();
        if lines < LINES && chars < CHARS {
            return text.to_string();
        }
        if let Some((m, _)) = self.list.iter().find(|(_, t)| t == text) {
            return m.clone();
        }
        let size = match lines {
            0 | 1 => format!("{} chars", crate::feel::compact(chars as u64)),
            n => format!("{n} lines"),
        };
        let marker = format!("[pasted #{} · {size}]", self.list.len() + 1);
        self.list.push((marker.clone(), text.to_string()));
        marker
    }

    /// Where the markers are in `draft`, in bytes, in order.
    fn spans(&self, draft: &str) -> Vec<(usize, usize, usize)> {
        let mut v: Vec<_> = (0..self.list.len())
            .flat_map(|n| {
                let m = &self.list[n].0;
                draft
                    .match_indices(m.as_str())
                    .map(move |(i, _)| (i, i + m.len(), n))
            })
            .collect();
        v.sort();
        v
    }

    /// The marker of `text` that ends at `cursor`: pasting it again opens it up.
    pub fn marker_before(&self, draft: &str, cursor: usize, text: &str) -> Option<usize> {
        let found = self.spans(draft).into_iter();
        found
            .filter(|(_, end, n)| *end == cursor && self.list[*n].1 == text)
            .map(|(start, ..)| start)
            .next()
    }

    /// The draft with every marker as the text it stands for. What was pasted is not looked
    /// at, so a marker inside it stays as it is.
    pub fn expand(&self, draft: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for (start, end, n) in self.spans(draft) {
            out.push_str(&draft[at..start]);
            out.push_str(&self.list[n].1);
            at = end;
        }
        out.push_str(&draft[at..]);
        out
    }

    /// Text that comes back to the composer, its pastes as markers again.
    pub fn collapse(&self, text: &str) -> String {
        let mut out = text.to_string();
        // the longest first, so that one inside another does not break it up
        let mut all: Vec<_> = self.list.iter().collect();
        all.sort_by_key(|(_, t)| std::cmp::Reverse(t.len()));
        for (marker, t) in all {
            out = out.replace(t.as_str(), marker);
            // what was sent lost the newline that ended it
            if let Some(start) = out.strip_suffix(t.trim_end()) {
                out = format!("{start}{marker}");
            }
        }
        out
    }

    /// `before` became `after`, with the cursor at `cursor`. When that cut into a marker, the
    /// draft with all of it gone, and where the cursor goes.
    pub fn cut_whole(&self, before: &str, after: &str, cursor: usize) -> Option<(String, usize)> {
        let gone = before.len().checked_sub(after.len()).filter(|n| *n > 0)?;
        // every way to delete leaves the cursor where the deleted text was
        let (from, to) = (cursor, cursor + gone);
        if before.get(..from)? != after.get(..from)? || before.get(to..)? != after.get(from..)? {
            return None;
        }
        let (mut start, mut end) = (from, to);
        for (a, b, _) in self.spans(before) {
            if a < to && b > from {
                start = start.min(a);
                end = end.max(b);
            }
        }
        (start < from || end > to)
            .then(|| (format!("{}{}", &before[..start], &before[end..]), start))
    }

    /// A place for a cursor at `at` that is not inside a marker: the side it was moving to.
    pub fn outside(&self, draft: &str, was: usize, at: usize) -> usize {
        match self
            .spans(draft)
            .into_iter()
            .find(|(a, b, _)| *a < at && at < *b)
        {
            Some((a, _, _)) if at < was => a,
            Some((_, b, _)) => b,
            None => at,
        }
    }
}

/// Whether a paste is the path of an image, as a terminal gives for a dropped file.
pub fn is_image_path(text: &str) -> bool {
    let t = text.trim().trim_matches(['\'', '"']);
    let t = t.strip_prefix("file://").unwrap_or(t).replace("\\ ", " ");
    let image = [".png", ".jpg", ".jpeg", ".gif", ".webp"]
        .iter()
        .any(|e| t.to_ascii_lowercase().ends_with(e));
    image && width(&t) < 1000 && !t.contains('\n') && std::path::Path::new(&t).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn long_pastes_are_markers_and_go_out_as_text() {
        let mut p = Pastes::default();
        assert_eq!(p.add("two\nlines"), "two\nlines");
        let (a, b) = (log(60), "x".repeat(2000));
        assert_eq!(p.add(&a), "[pasted #1 · 60 lines]");
        assert_eq!(p.add(&b), "[pasted #2 · 2k chars]");
        assert_eq!(p.add(&a), "[pasted #1 · 60 lines]", "the same is the same");
        let draft = "fix [pasted #1 · 60 lines] and [pasted #2 · 2k chars] [pasted #9 · 1 line]";
        let sent = format!("fix {a} and {b} [pasted #9 · 1 line]");
        assert_eq!(p.expand(draft), sent);
        assert_eq!(p.collapse(&sent), draft);
        // a paste that has a marker's words in it is sent as it was
        let odd = format!("[pasted #1 · 60 lines]\n{}", log(8));
        let m = p.add(&odd);
        assert_eq!(p.expand(&m), odd);
    }

    #[test]
    fn a_marker_is_whole_or_gone() {
        let mut p = Pastes::default();
        let m = p.add(&log(60));
        let before = format!("fix {m} thanks");
        let (a, b) = (4, 4 + m.len());
        // any cut that touches it, from either side or the middle, takes all of it
        for (from, to) in [
            (b - 1, b),
            (a, a + 1),
            (a + 3, a + 9),
            (b - 6, b),
            (2, a + 2),
        ] {
            let after = format!("{}{}", &before[..from], &before[to..]);
            let (text, cursor) = p.cut_whole(&before, &after, from).expect("cut into it");
            assert_eq!(
                text,
                format!("{} thanks", &before[..from.min(a)]),
                "{from}..{to}"
            );
            assert_eq!(cursor, from.min(a));
        }
        // one that does not, or that takes exactly it, is left alone
        for (from, to) in [(0, 1), (a, b), (b, b + 1), (0, b)] {
            let after = format!("{}{}", &before[..from], &before[to..]);
            assert_eq!(p.cut_whole(&before, &after, from), None, "{from}..{to}");
        }
        // the cursor goes past it, never into it
        assert_eq!(p.outside(&before, a, a + 1), b);
        assert_eq!(p.outside(&before, b, b - 1), a);
        assert_eq!(p.outside(&before, 0, 2), 2);
        assert_eq!(p.marker_before(&before, b, &log(60)), Some(a));
        assert_eq!(p.marker_before(&before, b, "other"), None);
    }
}

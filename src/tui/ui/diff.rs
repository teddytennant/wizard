//! A line diff of an edit: context, a gutter, and the words that moved.
//!
//! Unchanged lines stay dim. A run of them longer than the context window
//! folds to `┄ n unchanged lines`. Changed lines keep a `-` or `+` and, when
//! the edit is a minority of the line, a bold underline on that span. The
//! gutter is dim. Context and added lines take the new file's number;
//! a removed line takes the old file's. The sign still carries the
//! meaning when color is gone. A fold sits on the first column of code
//! in the lines it hides. Nothing is filled.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::tui::theme::{self, Token};

/// Unchanged lines kept on each side of a change before the rest fold.
const CONTEXT: usize = 2;

/// Above this fraction of the line, the change is the line. Skip the highlight.
const HIGHLIGHT_LIMIT_NUM: usize = 3;
const HIGHLIGHT_LIMIT_DEN: usize = 5;

/// One rendered edit: the rows, and how many lines were added and removed.
pub(super) struct Rendered {
    pub rows: Vec<Line<'static>>,
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Copy)]
enum Op<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

enum Row<'a> {
    Line {
        number: u32,
        sign: char,
        text: &'a str,
        other: Option<&'a str>,
        token: Token,
    },
    Fold {
        count: usize,
        indent: usize,
    },
}

/// The body of an edit, numbered from `origin` (the file line of the first
/// old line; `0` is treated as line 1).
pub(super) fn render(old: &str, new: &str, origin: u32) -> Rendered {
    let old_lines = split(old);
    let new_lines = split(new);
    let ops = diff(&old_lines, &new_lines);
    let added = ops.iter().filter(|op| matches!(op, Op::Insert(_))).count();
    let removed = ops.iter().filter(|op| matches!(op, Op::Delete(_))).count();
    let rows = layout(&ops, origin.max(1));
    Rendered {
        rows: paint(&rows),
        added,
        removed,
    }
}

/// Files larger than this are not read for a diff.
const READ_LIMIT: u64 = 4 << 20;

/// `path` as text, when it is a regular file small enough to diff. This runs
/// while drawing, so a FIFO or a device must not be opened.
pub(super) fn read_small(path: &Path) -> Option<String> {
    let meta = path.metadata().ok()?;
    (meta.is_file() && meta.len() <= READ_LIMIT)
        .then(|| std::fs::read_to_string(path).ok())
        .flatten()
}

/// The replacement an `edit_file` call made at `line`, widened to the whole
/// lines it touched with [`CONTEXT`] lines either side: `(old, new, first
/// line)`, read back from the file the edit landed in. The model sends the
/// replaced text, which is often part of a line, and half a line is not what
/// changed.
///
/// `None` when the file does not hold `new` at exactly one place on `line`:
/// it has changed since (a resumed session), or the place is ambiguous. The
/// card then shows the replaced text alone.
///
/// Remembered per edit, because the first frame after the edit is the one
/// moment the file is known to match it.
pub(super) fn whole_lines(
    path: &str,
    old: &str,
    new: &str,
    line: u32,
) -> Option<(String, String, u32)> {
    type Widened = Option<(String, String, u32)>;
    static SEEN: OnceLock<Mutex<HashMap<u64, Widened>>> = OnceLock::new();
    let mut hasher = std::hash::DefaultHasher::new();
    (path, old, new, line).hash(&mut hasher);
    let key = hasher.finish();
    let mut seen = SEEN.get_or_init(Mutex::default).lock().ok()?;
    if let Some(widened) = seen.get(&key) {
        return widened.clone();
    }
    let widened = read_small(Path::new(path)).and_then(|file| widen(&file, old, new, line));
    if seen.len() >= 512 {
        seen.clear();
    }
    seen.insert(key, widened.clone());
    widened
}

fn widen(file: &str, old: &str, new: &str, line: u32) -> Option<(String, String, u32)> {
    let first = (line as usize).checked_sub(1)?;
    let line_start: usize = file.split_inclusive('\n').take(first).map(str::len).sum();
    let rest = file.get(line_start..)?;
    let line_len = rest.find('\n').unwrap_or(rest.len());
    let mut starts = rest
        .match_indices(new)
        .map(|(at, _)| at)
        .take_while(|at| *at <= line_len);
    let (false, Some(at), None) = (new.is_empty(), starts.next(), starts.next()) else {
        return None;
    };
    let at = line_start + at;
    let before = format!("{}{old}{}", &file[..at], &file[at + new.len()..]);
    let from = first.saturating_sub(CONTEXT);
    let window = |text: &str, changed: &str| {
        let lines = first - from + changed.matches('\n').count() + 1 + CONTEXT;
        let window: Vec<&str> = text.lines().skip(from).take(lines).collect();
        window.join("\n")
    };
    Some((window(&before, old), window(file, new), from as u32 + 1))
}

fn split(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.lines().collect()
    }
}

/// Myers' shortest edit script on whole lines. O((N+M)D).
fn diff<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Op<'a>> {
    let n = old.len();
    let m = new.len();
    if n == 0 && m == 0 {
        return Vec::new();
    }
    let max = n + m;
    let offset = max as isize;
    let mut v = vec![0isize; 2 * max + 1];
    let mut trace: Vec<Vec<isize>> = Vec::with_capacity(max + 1);

    for d in 0..=max {
        trace.push(v.clone());
        for k in (-(d as isize)..=d as isize).step_by(2) {
            let index = (k + offset) as usize;
            let mut x = if k == -(d as isize)
                || (k != d as isize && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize])
            {
                v[(k + 1 + offset) as usize]
            } else {
                v[(k - 1 + offset) as usize] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && (y as usize) < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if (x as usize) >= n && (y as usize) >= m {
                return backtrack(&trace, old, new, offset);
            }
        }
    }
    // A path of length n+m always exists (delete everything, insert everything).
    backtrack(&trace, old, new, offset)
}

fn backtrack<'a>(
    trace: &[Vec<isize>],
    old: &[&'a str],
    new: &[&'a str],
    offset: isize,
) -> Vec<Op<'a>> {
    let mut x = old.len() as isize;
    let mut y = new.len() as isize;
    let mut ops = Vec::new();
    for d in (0..trace.len()).rev() {
        let v = &trace[d];
        let k = x - y;
        let d = d as isize;
        let prev_k =
            if k == -d || (k != d && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize]) {
                k + 1
            } else {
                k - 1
            };
        let prev_x = v[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(Op::Equal(old[x as usize]));
        }
        if d > 0 {
            if x == prev_x {
                y -= 1;
                ops.push(Op::Insert(new[y as usize]));
            } else {
                x -= 1;
                ops.push(Op::Delete(old[x as usize]));
            }
        }
    }
    ops.reverse();
    ops
}

/// Number the script, pair a deletion with the insertion beside it for the
/// word pass, and fold untouched runs.
fn layout<'a>(ops: &[Op<'a>], origin: u32) -> Vec<Row<'a>> {
    let annotated = pair(ops);
    let mut numbered = Vec::new();
    let mut old_no = origin;
    let mut new_no = origin;
    let mut saw_change = false;
    for (op, other) in &annotated {
        match *op {
            Op::Equal(text) => {
                // Context is where the line landed, so the gutter keeps
                // climbing after an insert instead of repeating the old number.
                numbered.push((
                    false,
                    Row::Line {
                        number: new_no,
                        sign: ' ',
                        text,
                        other: None,
                        token: Token::Faint,
                    },
                ));
                old_no = old_no.saturating_add(1);
                new_no = new_no.saturating_add(1);
            }
            Op::Delete(text) => {
                saw_change = true;
                numbered.push((
                    true,
                    Row::Line {
                        number: old_no,
                        sign: '-',
                        text,
                        other: *other,
                        token: Token::DiffDel,
                    },
                ));
                old_no = old_no.saturating_add(1);
            }
            Op::Insert(text) => {
                saw_change = true;
                numbered.push((
                    true,
                    Row::Line {
                        number: new_no,
                        sign: '+',
                        text,
                        other: *other,
                        token: Token::DiffAdd,
                    },
                ));
                new_no = new_no.saturating_add(1);
            }
        }
    }
    if !saw_change {
        return numbered.into_iter().map(|(_, row)| row).collect();
    }
    fold(&numbered)
}

fn pair<'a>(ops: &[Op<'a>]) -> Vec<(Op<'a>, Option<&'a str>)> {
    let mut out = Vec::with_capacity(ops.len());
    let mut index = 0;
    while index < ops.len() {
        if matches!(ops[index], Op::Equal(_)) {
            out.push((ops[index], None));
            index += 1;
            continue;
        }
        let start = index;
        while index < ops.len() && !matches!(ops[index], Op::Equal(_)) {
            index += 1;
        }
        let hunk = &ops[start..index];
        let deletes: Vec<&str> = hunk
            .iter()
            .filter_map(|op| match op {
                Op::Delete(text) => Some(*text),
                _ => None,
            })
            .collect();
        let inserts: Vec<&str> = hunk
            .iter()
            .filter_map(|op| match op {
                Op::Insert(text) => Some(*text),
                _ => None,
            })
            .collect();
        let mut deleted = 0;
        let mut inserted = 0;
        for op in hunk {
            let other = match op {
                Op::Delete(_) => {
                    let other = inserts.get(deleted).copied();
                    deleted += 1;
                    other
                }
                Op::Insert(_) => {
                    let other = deletes.get(inserted).copied();
                    inserted += 1;
                    other
                }
                Op::Equal(_) => None,
            };
            out.push((*op, other));
        }
    }
    out
}

/// `changed` marks a delete or insert. Equal runs fold once a change exists.
fn fold<'a>(rows: &[(bool, Row<'a>)]) -> Vec<Row<'a>> {
    let mut out = Vec::new();
    let mut index = 0;
    let last_change = rows.iter().rposition(|(changed, _)| *changed);
    while index < rows.len() {
        if rows[index].0 {
            out.push(copy_row(&rows[index].1));
            index += 1;
            continue;
        }
        let start = index;
        while index < rows.len() && !rows[index].0 {
            index += 1;
        }
        let count = index - start;
        let leading = start == 0;
        let trailing = last_change.is_none_or(|at| start > at);
        if leading {
            emit_ends(&mut out, rows, start, index, 0, CONTEXT.min(count));
        } else if trailing {
            emit_ends(&mut out, rows, start, index, CONTEXT.min(count), 0);
        } else {
            let hidden = count.saturating_sub(CONTEXT * 2);
            if hidden < 2 {
                push_range(&mut out, rows, start, index);
            } else {
                push_range(&mut out, rows, start, start + CONTEXT);
                let hidden_at = start + CONTEXT;
                out.push(Row::Fold {
                    count: hidden,
                    indent: fold_indent(rows, hidden_at, index - CONTEXT),
                });
                push_range(&mut out, rows, index - CONTEXT, index);
            }
        }
    }
    out
}

/// Keep `head` lines, fold the middle when at least two lines are hidden,
/// then keep `tail` lines.
fn emit_ends<'a>(
    out: &mut Vec<Row<'a>>,
    rows: &[(bool, Row<'a>)],
    start: usize,
    end: usize,
    head: usize,
    tail: usize,
) {
    let count = end - start;
    let hidden = count.saturating_sub(head + tail);
    if hidden < 2 {
        push_range(out, rows, start, end);
        return;
    }
    push_range(out, rows, start, start + head);
    out.push(Row::Fold {
        count: hidden,
        indent: fold_indent(rows, start + head, end - tail),
    });
    push_range(out, rows, end - tail, end);
}

/// Columns of leading whitespace on the shallowest hidden line. The fold
/// marker sits there, in the code column, rather than in the left margin.
fn fold_indent(rows: &[(bool, Row<'_>)], start: usize, end: usize) -> usize {
    rows[start..end]
        .iter()
        .filter_map(|(_, row)| match row {
            Row::Line { text, .. } => Some(leading_indent(text)),
            Row::Fold { .. } => None,
        })
        .min()
        .unwrap_or(0)
}

fn leading_indent(text: &str) -> usize {
    text.chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count()
}

fn push_range<'a>(out: &mut Vec<Row<'a>>, rows: &[(bool, Row<'a>)], start: usize, end: usize) {
    for row in &rows[start..end] {
        out.push(copy_row(&row.1));
    }
}

fn copy_row<'a>(row: &Row<'a>) -> Row<'a> {
    match *row {
        Row::Line {
            number,
            sign,
            text,
            other,
            token,
        } => Row::Line {
            number,
            sign,
            text,
            other,
            token,
        },
        Row::Fold { count, indent } => Row::Fold { count, indent },
    }
}

fn paint(rows: &[Row<'_>]) -> Vec<Line<'static>> {
    let width = rows
        .iter()
        .filter_map(|row| match row {
            Row::Line { number, .. } => Some(number.to_string().len()),
            Row::Fold { .. } => None,
        })
        .max()
        .unwrap_or(1);
    rows.iter()
        .map(|row| match row {
            Row::Fold { count: n, indent } => {
                let word = if *n == 1 { "line" } else { "lines" };
                let pad = " ".repeat(width + 3 + indent);
                Line::from(Span::styled(
                    format!("{pad}┄ {n} unchanged {word}"),
                    theme::style(Token::Faint),
                ))
            }
            Row::Line {
                number,
                sign,
                text,
                other,
                token,
            } => signed(*number, width, *sign, text, *other, *token),
        })
        .collect()
}

fn signed(
    number: u32,
    width: usize,
    sign: char,
    line: &str,
    other: Option<&str>,
    token: Token,
) -> Line<'static> {
    let gutter = theme::style(Token::Faint);
    let style = theme::style(token);
    let mut spans = vec![
        Span::styled(format!("{number:>width$} "), gutter),
        Span::styled(format!("{sign} "), style),
    ];
    if let Some((start, end)) = other.and_then(|other| changed_range(line, other)) {
        let (pre, mid, post) = split_chars(line, start, end);
        if !pre.is_empty() {
            spans.push(Span::styled(pre, style));
        }
        if !mid.is_empty() {
            spans.push(Span::styled(
                mid,
                style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            ));
        }
        if !post.is_empty() {
            spans.push(Span::styled(post, style));
        }
    } else {
        spans.push(Span::styled(line.to_string(), style));
    }
    Line::from(spans)
}

/// Character range of `line` that differs from `other`, when it is a minority
/// of the line. Indexes are in chars, and the ends sit on char boundaries.
fn changed_range(line: &str, other: &str) -> Option<(usize, usize)> {
    let a: Vec<char> = line.chars().collect();
    let b: Vec<char> = other.chars().collect();
    if a.is_empty() {
        return None;
    }
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - pre
        && suffix < b.len() - pre
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let end = a.len() - suffix;
    if end <= pre {
        return None;
    }
    let changed = end - pre;
    if changed * HIGHLIGHT_LIMIT_DEN > a.len() * HIGHLIGHT_LIMIT_NUM {
        return None;
    }
    Some((pre, end))
}

fn split_chars(line: &str, start: usize, end: usize) -> (String, String, String) {
    let chars: Vec<char> = line.chars().collect();
    let pre = chars.get(..start).unwrap_or(&[]).iter().collect();
    let mid = chars.get(start..end).unwrap_or(&[]).iter().collect();
    let post = chars.get(end..).unwrap_or(&[]).iter().collect();
    (pre, mid, post)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "fn main() {\n    println!(\"hi\");\n}\n";

    #[test]
    fn an_edit_inside_a_line_widens_to_the_line_and_its_neighbors() {
        let (old, new, first) = widen(FILE, "hello", "hi", 2).expect("the edit is there");
        assert_eq!(old, "fn main() {\n    println!(\"hello\");\n}");
        assert_eq!(new, "fn main() {\n    println!(\"hi\");\n}");
        assert_eq!(first, 1);
        let rows = text(&render(&old, &new, first).rows);
        assert_eq!(
            rows,
            [
                "1   fn main() {",
                "2 -     println!(\"hello\");",
                "2 +     println!(\"hi\");",
                "3   }",
            ]
        );
    }

    #[test]
    fn an_edit_across_lines_keeps_two_lines_of_context() {
        let file = "a\nb\nc\nONE\nTWO\nd\ne\nf\n";
        let (old, new, first) = widen(file, "c1\nc2\nc3", "ONE\nTWO", 4).unwrap();
        assert_eq!(old, "b\nc\nc1\nc2\nc3\nd\ne");
        assert_eq!(new, "b\nc\nONE\nTWO\nd\ne");
        assert_eq!(first, 2);
    }

    #[test]
    fn a_file_that_no_longer_matches_the_edit_is_not_widened() {
        // changed since, the wrong line, past the end, or nothing to find
        assert_eq!(widen("fn main() {}\n", "hello", "hi", 2), None);
        assert_eq!(widen(FILE, "hello", "hi", 1), None);
        assert_eq!(widen(FILE, "hello", "hi", 9), None);
        assert_eq!(widen(FILE, "hello", "", 2), None);
        // two places on the line it could have been: not guessed at
        assert_eq!(widen("x = hi; y = hi\n", "hello", "hi", 1), None);
    }

    fn text(rows: &[Line]) -> Vec<String> {
        rows.iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    fn replay(old: &str, new: &str) {
        let old_lines = split(old);
        let new_lines = split(new);
        let ops = diff(&old_lines, &new_lines);
        let mut got_old = Vec::new();
        let mut got_new = Vec::new();
        let mut edits = 0;
        for op in &ops {
            match *op {
                Op::Equal(line) => {
                    got_old.push(line);
                    got_new.push(line);
                }
                Op::Delete(line) => {
                    got_old.push(line);
                    edits += 1;
                }
                Op::Insert(line) => {
                    got_new.push(line);
                    edits += 1;
                }
            }
        }
        assert_eq!(got_old, old_lines);
        assert_eq!(got_new, new_lines);
        assert_eq!(edits, distance(&old_lines, &new_lines));
    }

    fn distance(a: &[&str], b: &[&str]) -> usize {
        let mut dp = vec![vec![0; b.len() + 1]; a.len() + 1];
        for (i, row) in dp.iter_mut().enumerate() {
            row[0] = i;
        }
        for (j, cell) in dp[0].iter_mut().enumerate() {
            *cell = j;
        }
        for i in 1..=a.len() {
            for j in 1..=b.len() {
                let mut best = dp[i - 1][j].min(dp[i][j - 1]) + 1;
                if a[i - 1] == b[j - 1] {
                    best = best.min(dp[i - 1][j - 1]);
                }
                dp[i][j] = best;
            }
        }
        dp[a.len()][b.len()]
    }

    #[test]
    fn the_script_reproduces_both_sides_in_the_minimum_of_edits() {
        replay("", "");
        replay("", "a\nb");
        replay("a\nb", "");
        replay("a\nb\nc", "a\nb\nc");
        replay("let a = 1;", "let a = 2;\nlet b = 3;");
        replay("a\nb\nc\nd", "a\nB\nc\nD");
        replay("only", "entirely different");
    }

    #[test]
    fn a_small_edit_is_underlined_and_a_rewritten_line_is_not() {
        let rendered = render("let a = 1;", "let a = 2;", 12);
        assert_eq!(rendered.added, 1);
        assert_eq!(rendered.removed, 1);
        let changed = rendered
            .rows
            .iter()
            .flat_map(|row| row.spans.iter())
            .find(|span| span.content.as_ref() == "1")
            .expect("the old digit");
        assert!(
            changed
                .style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        );
        assert!(matches!(
            changed.style.bg,
            Some(ratatui::style::Color::Reset) | None
        ));

        let rewritten = render("alpha beta", "entirely different", 1);
        assert!(
            rewritten.rows.iter().all(|row| {
                row.spans
                    .iter()
                    .all(|span| !span.style.add_modifier.contains(Modifier::UNDERLINED))
            }),
            "a line that is mostly new stays plain"
        );
    }

    #[test]
    fn unchanged_lines_are_context_and_a_long_run_folds() {
        let old = "\
pub fn fold() {\n\
    let mut tools = 0;\n\
    for item in turn.items() {\n\
        if let Item::Tool(t) = item {\n\
            tools += 1;\n\
        } else {\n\
            let _ = item;\n\
        }\n\
    }\n\
    format!(\"{tools}\")\n\
}";
        let new = old.replacen(
            "let mut tools = 0;",
            "let mut tools = 0;\n    let mut images = 0;",
            1,
        );
        let rendered = render(old, &new, 3);
        let rows = text(&rendered.rows);
        assert_eq!(rendered.added, 1);
        assert_eq!(rendered.removed, 0);
        assert!(
            rows.iter()
                .any(|row| row.contains("┄") && row.contains("unchanged")),
            "a long untouched run folds: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("+") && row.contains("images")),
            "the new line is marked: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("pub fn fold()")),
            "nearby context stays: {rows:?}"
        );
        // The gutter is a number, and a fold does not invent one.
        let fold = rows.iter().find(|row| row.contains('┄')).unwrap();
        assert!(
            !fold
                .trim_start()
                .starts_with(|ch: char| ch.is_ascii_digit()),
            "fold row: {fold}"
        );
    }

    /// The fold.rs edit from the house-frame shots: two inserts, then a
    /// replaced format line, with a run of unchanged branches between them.
    #[test]
    fn a_multi_hunk_diff_numbers_the_new_file_and_aligns_the_fold() {
        let old = [
            "pub fn fold_summary(turn: &Turn) -> String {",
            "    let mut tools = 0;",
            "    for item in turn.items() {",
            "        if let Item::Tool(t) = item {",
            "            tools += 1;",
            "        } else if let Item::Text(_) = item {",
            "            let _ = item;",
            "        } else if let Item::Image(_) = item {",
            "            let _ = item;",
            "        } else {",
            "            let _ = item;",
            "        }",
            "    }",
            "    format!(\"{tools} tools\")",
            "}",
        ]
        .join("\n");
        let new = [
            "pub fn fold_summary(turn: &Turn) -> String {",
            "    let mut tools = 0;",
            "    let mut images = 0;",
            "    for item in turn.items() {",
            "        if let Item::Tool(t) = item {",
            "            tools += 1;",
            "            images += t.output.images().count();",
            "        } else if let Item::Text(_) = item {",
            "            let _ = item;",
            "        } else if let Item::Image(_) = item {",
            "            let _ = item;",
            "        } else {",
            "            let _ = item;",
            "        }",
            "    }",
            "    format!(\"{tools} tools, {images} images\")",
            "}",
        ]
        .join("\n");
        let rows = text(&render(&old, &new, 3).rows);
        let fold_pad = " ".repeat(2 + 3 + 8);
        assert_eq!(
            rows,
            vec![
                " 3   pub fn fold_summary(turn: &Turn) -> String {".to_string(),
                " 4       let mut tools = 0;".to_string(),
                " 5 +     let mut images = 0;".to_string(),
                " 6       for item in turn.items() {".to_string(),
                " 7           if let Item::Tool(t) = item {".to_string(),
                " 8               tools += 1;".to_string(),
                " 9 +             images += t.output.images().count();".to_string(),
                "10           } else if let Item::Text(_) = item {".to_string(),
                "11               let _ = item;".to_string(),
                format!("{fold_pad}┄ 4 unchanged lines"),
                "16           }".to_string(),
                "17       }".to_string(),
                "16 -     format!(\"{tools} tools\")".to_string(),
                "18 +     format!(\"{tools} tools, {images} images\")".to_string(),
                "19   }".to_string(),
            ]
        );
        let fold = rows.iter().find(|row| row.contains('┄')).unwrap();
        let brace = rows
            .iter()
            .find(|row| row.ends_with("        }"))
            .expect("the shallowest hidden neighbour");
        assert_eq!(
            fold.find('┄'),
            brace.find('}'),
            "the fold starts in the code column\nfold: {fold}\ncode: {brace}"
        );
    }
}

//! Styled text and its ANSI encoding.
//!
//! Lines are built as spans and written straight to the terminal: there is no cell buffer,
//! because most of what the TUI draws goes into the terminal's own scrollback and never comes back.
//! Colors are palette indices or `Reset`, so the user's terminal theme decides how they look.

use std::sync::Arc;

use ratatui::style::{Color, Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    /// An OSC 8 target, for paths and URLs.
    pub link: Option<Arc<str>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub spans: Vec<Span>,
    /// Escape sequences written before the row's text, such as an OSC 133 mark. They take no
    /// cells.
    pub raw: String,
    /// Only `raw` is written: no row, no newline.
    pub rowless: bool,
    /// This row goes on with the line of the row above it, which was too long for one.
    pub join: Option<Join>,
}

/// How a wrapped row goes back on the row above it when both are copied.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Join {
    /// What the wrap dropped between them.
    pub glue: String,
    /// Cells before the row's own text.
    pub skip: usize,
}

pub fn span(text: impl Into<String>, style: Style) -> Span {
    Span {
        text: text.into(),
        style,
        link: None,
    }
}

pub fn plain(text: impl Into<String>) -> Span {
    span(text, Style::default())
}

impl Span {
    pub fn link(mut self, url: impl Into<Arc<str>>) -> Span {
        self.link = Some(url.into());
        self
    }

    pub fn width(&self) -> usize {
        width(&self.text)
    }
}

impl Line {
    pub fn new(spans: Vec<Span>) -> Line {
        Line {
            spans,
            raw: String::new(),
            rowless: false,
            join: None,
        }
    }

    /// A mark for the terminal that takes no row.
    pub fn mark(raw: &str) -> Line {
        Line {
            spans: Vec::new(),
            raw: raw.to_string(),
            rowless: true,
            join: None,
        }
    }

    pub fn blank() -> Line {
        Line::default()
    }

    pub fn from_str(text: &str, style: Style) -> Line {
        Line::new(vec![span(text, style)])
    }

    pub fn push(&mut self, s: Span) -> &mut Self {
        if !s.text.is_empty() {
            self.spans.push(s);
        }
        self
    }

    pub fn with(mut self, s: Span) -> Line {
        self.push(s);
        self
    }

    pub fn with_raw(mut self, raw: &str) -> Line {
        self.raw.push_str(raw);
        self
    }

    pub fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }

    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }

    /// Cut to `cols` columns, ending in `…` when anything was dropped.
    pub fn truncate(mut self, cols: usize) -> Line {
        if self.width() <= cols {
            return self;
        }
        if cols == 0 {
            self.spans.clear();
            return self;
        }
        let mut left = cols - 1;
        let mut out = Vec::new();
        for mut s in std::mem::take(&mut self.spans) {
            let w = s.width();
            if w <= left {
                left -= w;
                out.push(s);
                continue;
            }
            s.text = take_cols(&s.text, left);
            let style = s.style;
            if !s.text.is_empty() {
                out.push(s);
            }
            out.push(span("…", style));
            break;
        }
        self.spans = out;
        self
    }

    /// Pad with spaces (unstyled) to `cols`.
    pub fn pad_to(mut self, cols: usize) -> Line {
        let w = self.width();
        if w < cols {
            self.spans.push(plain(" ".repeat(cols - w)));
        }
        self
    }

    /// Prefix every span with `indent` columns of plain space.
    pub fn indent(mut self, n: usize) -> Line {
        if n > 0 {
            self.spans.insert(0, plain(" ".repeat(n)));
            if let Some(j) = &mut self.join {
                j.skip += n;
            }
        }
        self
    }
}

/// Display columns of `s`. Control characters count as nothing; they are stripped before
/// anything is written.
pub fn width(s: &str) -> usize {
    s.graphemes(true).map(grapheme_width).sum()
}

/// As everything else here measures it, and as the terminal draws it (`match_widths`).
fn grapheme_width(g: &str) -> usize {
    tuikit::width::grapheme_width(g)
}

/// Terminals draw it at different widths. That includes flags, which are two letters that some
/// draw at two columns each.
fn is_ambiguous(g: &str) -> bool {
    use tuikit::width::grapheme_width_in;
    let flag = |c: char| ('\u{1f1e6}'..='\u{1f1ff}').contains(&c);
    let differs = || grapheme_width_in(g, true) != grapheme_width_in(g, false);
    !g.is_ascii() && (g.chars().any(flag) || differs())
}

/// The longest prefix of `s` that fits in `cols`.
pub fn take_cols(s: &str, cols: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for g in s.graphemes(true) {
        let w = grapheme_width(g);
        if used + w > cols {
            break;
        }
        used += w;
        out.push_str(g);
    }
    out
}

/// Text with every control character and escape sequence removed, tabs as spaces. What a tool
/// printed must never be able to move the cursor or change a mode.
pub fn clean(s: &str) -> String {
    let stripped = tuikit::ansi::strip(s);
    let mut out = String::with_capacity(stripped.len());
    for c in stripped.chars() {
        match c {
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Greedy word wrap of a styled line into rows of at most `cols`. A word wider than a row is
/// broken. `hang` columns of space lead every row after the first.
pub fn wrap(line: &Line, cols: usize, hang: usize) -> Vec<Line> {
    let line = &linkify(line);
    let cols = cols.max(1);
    if line.width() <= cols {
        return vec![line.clone()];
    }
    // tokens: runs of non-space or runs of space, each with its style
    let mut tokens: Vec<(String, Style, Option<Arc<str>>, bool)> = Vec::new();
    for s in &line.spans {
        let mut cur = String::new();
        let mut cur_space = None;
        for g in s.text.graphemes(true) {
            let sp = g == " ";
            if cur_space.is_some_and(|c| c != sp) {
                tokens.push((
                    std::mem::take(&mut cur),
                    s.style,
                    s.link.clone(),
                    cur_space == Some(true),
                ));
            }
            cur_space = Some(sp);
            cur.push_str(g);
        }
        if !cur.is_empty() {
            tokens.push((cur, s.style, s.link.clone(), cur_space == Some(true)));
        }
    }
    let mut rows: Vec<Line> = Vec::new();
    let mut row = Line {
        spans: Vec::new(),
        raw: line.raw.clone(),
        rowless: false,
        join: None,
    };
    let mut used = 0;
    let room = |rows: &Vec<Line>| {
        if rows.is_empty() {
            cols
        } else {
            cols.saturating_sub(hang).max(1)
        }
    };
    for (text, style, link, is_space) in tokens {
        let w = width(&text);
        if is_space {
            // a row's own indent is kept: on the first row it is the line's (a gutter, the
            // program's indentation); a wrapped row gets the hang instead, so a space that
            // would start it, or end the row before it, is dropped
            let keep = if rows.is_empty() {
                used + w <= room(&rows)
            } else {
                used > 0 && used + w <= room(&rows)
            };
            if keep {
                row.spans.push(Span { text, style, link });
                used += w;
            }
            continue;
        }
        if used + w <= room(&rows) {
            row.spans.push(Span { text, style, link });
            used += w;
            continue;
        }
        // a word too long for any row starts filling this one; a shorter one moves down
        let next_room = cols.saturating_sub(hang).max(1);
        if used > 0 && w <= next_room {
            trim_trailing_space(&mut row);
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        // break a word that does not fit on an empty row
        let mut rest = text.as_str();
        loop {
            let fit = room(&rows).saturating_sub(used);
            let piece = take_cols(rest, fit.max(1));
            let piece = if piece.is_empty() {
                rest.graphemes(true).next().unwrap_or("").to_string()
            } else {
                piece
            };
            rest = &rest[piece.len()..];
            let pw = width(&piece);
            row.spans.push(Span {
                text: piece,
                style,
                link: link.clone(),
            });
            used += pw;
            if rest.is_empty() {
                break;
            }
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
    }
    trim_trailing_space(&mut row);
    rows.push(row);
    let texts: Vec<String> = rows.iter().map(Line::text).collect();
    let glue = tuikit::markdown::wrap_glue(&line.text(), &texts);
    for (r, glue) in rows.iter_mut().zip(glue).skip(1) {
        r.join = Some(Join { glue, skip: hang });
        if hang > 0 {
            r.spans.insert(0, plain(" ".repeat(hang)));
        }
    }
    rows
}

fn trim_trailing_space(row: &mut Line) {
    while let Some(last) = row.spans.last_mut() {
        let t = last.text.trim_end_matches(' ');
        if t.is_empty() {
            row.spans.pop();
            continue;
        }
        let n = t.len();
        last.text.truncate(n);
        break;
    }
}

/// A ratatui line from tuikit's renderers, as ours.
pub fn from_ratatui(line: &ratatui::text::Line<'_>) -> Line {
    let base = line.style;
    Line::new(
        line.spans
            .iter()
            .map(|s| {
                let mut style = base.patch(s.style);
                let url = style.underline_color.take().and_then(tuikit::link::url_of);
                let s = span(s.content.to_string(), style);
                match url {
                    Some(url) => s.link(url),
                    None => s,
                }
            })
            .collect(),
    )
}

/// `line` with the web addresses and files in its text linked (see `tuikit::link`).
fn linkify(line: &Line) -> Line {
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut out = line.clone();
    out.spans.clear();
    for s in &line.spans {
        let found = match s.link {
            Some(_) => Vec::new(),
            None => tuikit::link::find(&s.text, &cwd),
        };
        let mut at = 0;
        for (r, url) in found {
            if r.start > at {
                out.spans.push(Span {
                    text: s.text[at..r.start].to_string(),
                    ..s.clone()
                });
            }
            out.spans.push(Span {
                text: s.text[r.clone()].to_string(),
                link: Some(url.into()),
                ..s.clone()
            });
            at = r.end;
        }
        if at < s.text.len() {
            out.spans.push(Span {
                text: s.text[at..].to_string(),
                ..s.clone()
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// encoding
// ---------------------------------------------------------------------------

fn color_code(c: Color, bg: bool) -> Option<String> {
    let base = if bg { 40 } else { 30 };
    let named = |n: u8| Some(format!("{}", base + n));
    let bright = |n: u8| Some(format!("{}", base + 60 + n));
    match c {
        Color::Reset => None,
        Color::Black => named(0),
        Color::Red => named(1),
        Color::Green => named(2),
        Color::Yellow => named(3),
        Color::Blue => named(4),
        Color::Magenta => named(5),
        Color::Cyan => named(6),
        Color::Gray => named(7),
        Color::DarkGray => bright(0),
        Color::LightRed => bright(1),
        Color::LightGreen => bright(2),
        Color::LightYellow => bright(3),
        Color::LightBlue => bright(4),
        Color::LightMagenta => bright(5),
        Color::LightCyan => bright(6),
        Color::White => bright(7),
        Color::Indexed(n) if n < 8 => named(n),
        Color::Indexed(n) if n < 16 => bright(n - 8),
        Color::Indexed(n) => Some(format!("{};5;{n}", base + 8)),
        Color::Rgb(r, g, b) => Some(format!("{};2;{r};{g};{b}", base + 8)),
    }
}

/// The SGR that sets `style` from a reset state; empty for the default style.
pub fn sgr(style: Style, color: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    let m = style.add_modifier;
    for (flag, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if m.contains(flag) {
            parts.push(code.into());
        }
    }
    if color {
        let style = Style {
            fg: style.fg.and_then(crate::tint::resolve),
            bg: style.bg.and_then(crate::tint::resolve),
            ..style
        };
        if let Some(fg) = style.fg.and_then(|c| color_code(c, false)) {
            parts.push(fg);
        }
        if let Some(bg) = style.bg.and_then(|c| color_code(c, true)) {
            parts.push(bg);
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", parts.join(";"))
    }
}

/// How rows are encoded: whether color goes out at all (`NO_COLOR`) and whether hyperlinks do.
#[derive(Clone, Copy, Debug)]
pub struct Encoding {
    pub color: bool,
    pub links: bool,
}

impl Default for Encoding {
    fn default() -> Self {
        Encoding {
            color: true,
            links: true,
        }
    }
}

/// One row as bytes. Ends with every attribute and link closed, so nothing leaks into the next
/// row or into the shell after the TUI exits.
pub fn encode(line: &Line, enc: Encoding) -> String {
    let mut out = String::new();
    out.push_str(&line.raw);
    let mut cur_style = Style::default();
    let mut cur_link: Option<&Arc<str>> = None;
    // what follows one that can be drawn wider or narrower is put at its column, so that the
    // row is as it was laid out either way. A row begins at the first one
    let (mut col, mut place) = (0, false);
    for s in &line.spans {
        if s.text.is_empty() {
            continue;
        }
        if enc.links && s.link.as_ref() != cur_link {
            match &s.link {
                Some(url) => out.push_str(&tuikit::link::open(&sanitize_url(url))),
                None => out.push_str("\x1b]8;;\x1b\\"),
            }
            cur_link = s.link.as_ref();
        }
        if s.style != cur_style {
            if cur_style != Style::default() {
                out.push_str("\x1b[0m");
            }
            out.push_str(&sgr(s.style, enc.color));
            cur_style = s.style;
        }
        for g in s.text.graphemes(true) {
            if std::mem::take(&mut place) {
                out.push_str(&format!("\x1b[{}G", col + 1));
            }
            out.extend(g.chars().filter(|c| !c.is_control()));
            col += grapheme_width(g);
            place = is_ambiguous(g);
        }
    }
    if cur_style != Style::default() {
        out.push_str("\x1b[0m");
    }
    if enc.links && cur_link.is_some() {
        out.push_str("\x1b]8;;\x1b\\");
    }
    out
}

/// A URL that cannot end the OSC 8 sequence it sits in.
fn sanitize_url(url: &str) -> String {
    url.chars()
        .filter(|c| !c.is_control() && *c != '\x1b')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_web_address_is_one_link_on_every_row_it_wraps_to() {
        let url = format!("https://example.com/{}", "x".repeat(30));
        let rows = wrap(&Line::new(vec![plain(format!("see {url} ok"))]), 20, 0);
        assert!(rows.len() > 2);
        let linked: String = rows
            .iter()
            .flat_map(|r| &r.spans)
            .filter(|s| s.link.as_deref() == Some(url.as_str()))
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(linked, url);
    }

    fn texts(rows: &[Line]) -> Vec<String> {
        rows.iter().map(Line::text).collect()
    }

    #[test]
    fn wrap_breaks_at_spaces_and_hangs() {
        let l = Line::from_str("the quick brown fox jumps", Style::default());
        assert_eq!(
            texts(&wrap(&l, 10, 2)),
            ["the quick", "  brown", "  fox", "  jumps"]
        );
    }

    #[test]
    fn wrap_keeps_the_lines_own_indent() {
        let l = Line::new(vec![
            plain("    "),
            plain("  File \"x.py\", line 3, in main and more"),
        ]);
        let rows = texts(&wrap(&l, 24, 6));
        assert!(rows[0].starts_with("      File"), "{rows:?}");
        assert!(
            rows[1..]
                .iter()
                .all(|r| r.starts_with("      ") && !r.starts_with("       ")),
            "{rows:?}"
        );
    }

    #[test]
    fn a_word_longer_than_any_row_starts_on_the_row_it_follows() {
        let l = Line::new(vec![plain("   ╰ "), plain("x".repeat(30))]);
        let rows = texts(&wrap(&l, 12, 5));
        assert!(rows[0].starts_with("   ╰ xxxxxxx"), "{rows:?}");
    }

    #[test]
    fn wrap_breaks_a_word_too_long_for_a_row() {
        let l = Line::from_str("abcdefghijkl", Style::default());
        assert_eq!(texts(&wrap(&l, 5, 0)), ["abcde", "fghij", "kl"]);
    }

    #[test]
    fn wide_characters_count_two_columns() {
        assert_eq!(width("日本"), 4);
        let l = Line::from_str("日本語です", Style::default());
        assert!(wrap(&l, 4, 0).iter().all(|r| r.width() <= 4));
    }

    #[test]
    fn truncate_ends_in_an_ellipsis() {
        let l = Line::from_str("abcdefgh", Style::default());
        assert_eq!(l.truncate(5).text(), "abcd…");
    }

    #[test]
    fn encode_closes_what_it_opens() {
        let l = Line::new(vec![
            span(
                "a",
                Style::default()
                    .fg(Color::Indexed(5))
                    .add_modifier(Modifier::BOLD),
            ),
            plain("b").link("file:///x"),
        ]);
        let e = encode(&l, Encoding::default());
        let open = tuikit::link::open("file:///x");
        assert_eq!(e, format!("\x1b[1;35ma{open}\x1b[0mb\x1b]8;;\x1b\\"));
    }

    #[test]
    fn no_color_keeps_bold_and_drops_hue() {
        let l = Line::new(vec![span(
            "a",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )]);
        let e = encode(
            &l,
            Encoding {
                color: false,
                links: true,
            },
        );
        assert_eq!(e, "\x1b[1ma\x1b[0m");
    }

    #[test]
    fn control_bytes_never_reach_the_terminal() {
        let l = Line::new(vec![plain("a\x1b[2Jb\x07")]);
        assert_eq!(encode(&l, Encoding::default()), "a[2Jb");
        assert_eq!(clean("x\x1b[31mred\x1b[0m\ty"), "xred    y");
    }

    #[test]
    fn a_row_is_as_it_was_laid_out_however_wide_a_character_is_drawn() {
        let enc = Encoding {
            color: false,
            links: false,
        };
        let row = |t: &str| encode(&Line::new(vec![plain(t)]), enc);
        assert_eq!(
            row("plain 日本 text"),
            "plain 日本 text",
            "nothing to place"
        );
        let flag = "\u{1f1fa}\u{1f1f8}";
        let at = width("│ ") + width(flag) + 1;
        assert_eq!(
            row(&format!("│ {flag} x │")),
            format!("│ {flag}\x1b[{at}G x │")
        );
        // also when what follows is in another style, and not when nothing does
        let line = Line::new(vec![plain(flag), span("x", Style::default())]);
        assert!(encode(&line, enc).ends_with("Gx"));
        assert_eq!(row(flag), flag);
    }
}

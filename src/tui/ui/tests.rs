use super::*;

/// Flatten a line's spans into one comparable string.
fn flat(line: &Line) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

fn flats(lines: &[Line]) -> Vec<String> {
    lines.iter().map(flat).collect()
}

fn sel(anchor: (u16, u16), head: (u16, u16)) -> Selection {
    Selection {
        anchor,
        head,
        dragging: false,
    }
}

/// A 6×3 buffer holding three rows of text, for selection extraction tests.
fn sample_buffer() -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, 6, 3));
    buf.set_string(0, 0, "abcdef", Style::default());
    buf.set_string(0, 1, "ghi", Style::default()); // trailing blanks
    buf.set_string(0, 2, "jklmno", Style::default());
    buf
}

#[test]
fn selection_on_one_row_includes_the_head_cell() {
    // Drag from column 1 to column 3 on row 0 → "bcd" (head inclusive).
    let rows = selection_rows(&sel((1, 0), (3, 0)), 6, 3);
    assert_eq!(rows, vec![(0, 1, 4)]);
    assert_eq!(
        selection_text(&sample_buffer(), &sel((1, 0), (3, 0)), &[]),
        "bcd"
    );
}

#[test]
fn selection_orders_endpoints_regardless_of_drag_direction() {
    // Dragging up-and-left yields the same span as down-and-right.
    let forward = selection_text(&sample_buffer(), &sel((1, 0), (2, 2)), &[]);
    let backward = selection_text(&sample_buffer(), &sel((2, 2), (1, 0)), &[]);
    assert_eq!(forward, backward);
    assert_eq!(forward, "bcdef\nghi\njkl");
}

#[test]
fn selection_trims_trailing_blanks_per_row() {
    // Middle row "ghi" padded to width 6; the blanks must not be copied.
    let text = selection_text(&sample_buffer(), &sel((0, 1), (5, 1)), &[]);
    assert_eq!(text, "ghi");
}

#[test]
fn selection_strips_the_gutter_indent_shared_by_every_row() {
    // What a drag across a Wizard transcript actually copies: the body is
    // inset from the terminal edge, so every row begins with the same
    // spaces. Those are chrome. Nested indent inside the selection is not
    // shared, so it stays.
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
    buf.set_string(0, 0, "  hello", Style::default());
    buf.set_string(0, 1, "  world", Style::default());
    buf.set_string(0, 2, "    nest", Style::default());
    assert_eq!(
        selection_text(&buf, &sel((0, 0), (9, 2)), &[]),
        "hello\nworld\n  nest"
    );
}

#[test]
fn selection_keeps_indent_that_is_not_shared() {
    // A drag that starts on the text, not the gutter, has no shared
    // leading spaces and must not eat indent that belongs to the content.
    let mut buf = Buffer::empty(Rect::new(0, 0, 8, 2));
    buf.set_string(0, 0, "hello", Style::default());
    buf.set_string(0, 1, "  world", Style::default());
    assert_eq!(
        selection_text(&buf, &sel((0, 0), (7, 1)), &[]),
        "hello\n  world"
    );
}

#[test]
fn a_one_line_selection_keeps_its_own_indent() {
    // Nothing to compare against, so the spaces might be code. Leave them.
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
    buf.set_string(0, 0, "    foo()", Style::default());
    assert_eq!(selection_text(&buf, &sel((0, 0), (9, 0)), &[]), "    foo()");
}

#[test]
fn selection_does_not_grow_a_gutter_on_continuation_rows() {
    // Drag starts on the text, not column 0. Stream selection still
    // covers column 0 on every row below; that must not paste as a
    // left margin the first line does not have.
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 2));
    buf.set_string(0, 0, "  hello", Style::default());
    buf.set_string(0, 1, "  world", Style::default());
    assert_eq!(
        selection_text(&buf, &sel((2, 0), (9, 1)), &[]),
        "hello\nworld"
    );
}

#[test]
fn selection_clamps_to_buffer_bounds() {
    // Head past the right/bottom edge stays within the grid.
    let rows = selection_rows(&sel((0, 0), (99, 99)), 6, 3);
    assert_eq!(rows, vec![(0, 0, 6), (1, 0, 6), (2, 0, 6)]);
}

#[test]
fn word_selection_covers_the_identifier_under_the_cursor() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 16, 1));
    buf.set_string(0, 0, "  copy_to_clip x", Style::default());
    let sel = word_selection(&buf, 4, 0).expect("word");
    assert_eq!(selection_text(&buf, &sel, &[]), "copy_to_clip");
    let punct = word_selection(&buf, 0, 0).expect("space");
    assert_eq!(punct.anchor, punct.head);
}

#[test]
fn line_selection_skips_the_gutter_and_trailing_blanks() {
    let mut buf = Buffer::empty(Rect::new(0, 0, 12, 1));
    buf.set_string(0, 0, "  hello   ", Style::default());
    let sel = line_selection(&buf, 0, &[(0, 2, 12)]).expect("line");
    assert_eq!(selection_text(&buf, &sel, &[(0, 2, 12)]), "hello");
}

#[test]
fn a_drag_copy_leaves_the_scrollbar_column_behind() {
    // The thumb sits in the last column. A blank row between two paragraphs
    // must not copy as the whole width of spaces and then the thumb.
    let mut buf = Buffer::empty(Rect::new(0, 0, 12, 3));
    buf.set_string(2, 0, "hello", Style::default());
    buf.set_string(11, 0, "▐", Style::default());
    buf.set_string(11, 1, "▐", Style::default());
    buf.set_string(2, 2, "world", Style::default());
    let origins = [(0, 2, 10), (1, 2, 10), (2, 2, 10)];
    assert_eq!(
        selection_text(&buf, &sel((0, 0), (11, 2)), &origins),
        "hello\n\nworld"
    );
    let line = line_selection(&buf, 1, &origins).expect("line");
    assert_eq!(selection_text(&buf, &line, &origins), "");
}

#[test]
fn selection_highlight_uses_reverse_on_house_cells() {
    let _pinned = theme::pin(theme::minimal());
    let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
    buf.set_string(0, 0, "abcd", Style::default());
    paint_selection(&mut buf, &sel((0, 0), (2, 0)), Rect::new(0, 0, 4, 1), &[]);
    assert!(
        buf.cell(Position::new(1, 0))
            .unwrap()
            .modifier
            .contains(Modifier::REVERSED),
        "house Reset-on-Reset still uses reverse video"
    );
    assert!(
        !buf.cell(Position::new(3, 0))
            .unwrap()
            .modifier
            .contains(Modifier::REVERSED),
        "cells outside the selection stay put"
    );
}

#[test]
fn the_highlight_covers_exactly_the_cells_a_copy_takes() {
    // Margin and marker on the left, a scrollbar thumb on the right, blanks
    // after the text. None of them is copied, so none of them is lit.
    let _pinned = theme::pin(theme::minimal());
    let mut buf = Buffer::empty(Rect::new(0, 0, 14, 2));
    buf.set_string(0, 0, "  hello      ▐", Style::default());
    buf.set_string(0, 1, "  world      ▐", Style::default());
    let origins = [(0, 2, 13), (1, 2, 13)];
    let selection = sel((0, 0), (13, 1));
    let area = buf.area;
    paint_selection(&mut buf, &selection, area, &origins);
    let lit = |x: u16, y: u16| {
        buf.cell(Position::new(x, y))
            .unwrap()
            .modifier
            .contains(Modifier::REVERSED)
    };
    for y in 0..2 {
        let row: String = (0..14).map(|x| if lit(x, y) { '#' } else { '.' }).collect();
        assert_eq!(row, "..#####.......", "row {y}");
    }
    assert_eq!(selection_text(&buf, &selection, &origins), "hello\nworld");
}

#[test]
fn selection_highlight_swaps_painted_backgrounds() {
    // A themed slab paints a background and leaves fg Reset. Reverse of
    // that is terminal-defined and often invisible over SSH.
    let _pinned = theme::pin(theme::load("codex").expect("codex theme").into());
    let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
    buf.set_string(
        0,
        0,
        "abcd",
        Style::default().bg(theme::color(Token::BgRaised)),
    );
    paint_selection(&mut buf, &sel((0, 0), (2, 0)), Rect::new(0, 0, 4, 1), &[]);
    let cell = buf.cell(Position::new(1, 0)).unwrap();
    assert_eq!(cell.fg, theme::color(Token::BgRaised));
    assert_eq!(cell.bg, theme::color(Token::Muted));
    assert!(
        !cell.modifier.contains(Modifier::REVERSED),
        "painted cells swap colors instead of reversing"
    );
}

#[test]
fn indeterminate_bar_fills_width_and_animates() {
    let a = flat(&indeterminate_bar(20, 0));
    let b = flat(&indeterminate_bar(20, 7));
    assert_eq!(a.chars().count(), 20, "bar spans the full width");
    assert!(a.contains('█') && a.contains('░'), "has lit and dim cells");
    assert_ne!(a, b, "the lit window moves with the tick");
}

#[test]
fn highlight_diff_uses_red_and_green() {
    // /diff must paint conventional red deletions / green additions so
    // the sidebar is readable at a glance (not grayscale monochrome).
    // The theme is pinned to this thread so the assertion is about the
    // default palette rather than about whatever `WIZARD_THEME` says on
    // the machine running the suite.
    let _pinned = theme::pin(theme::minimal());
    let text = highlight_diff(
        "diff --git a/a.txt b/a.txt\n\
         --- a/a.txt\n\
         +++ b/a.txt\n\
         @@ -1,2 +1,2 @@\n\
          context\n\
         -old\n\
         +new\n",
    );
    let styles: Vec<(String, Style)> = text
        .lines
        .iter()
        .map(|line| {
            let content = line
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>();
            let style = line.spans.first().map(|s| s.style).unwrap_or_default();
            (content, style)
        })
        .collect();

    assert_eq!(
        styles.iter().find(|(c, _)| c == "-old").map(|(_, s)| *s),
        Some(Style::default().fg(Color::Red)),
        "deletions are red"
    );
    assert_eq!(
        styles.iter().find(|(c, _)| c == "+new").map(|(_, s)| *s),
        Some(Style::default().fg(Color::Green)),
        "additions are green"
    );
    // ...and red/green are what the *theme* said, not a literal in the
    // renderer: swapping the theme swaps the sidebar.
    assert_eq!(
        theme::minimal().color(Token::DiffDel),
        Color::Red,
        "the default theme owns the deletion color"
    );
    assert_eq!(theme::minimal().color(Token::DiffAdd), Color::Green);
    // The four header rows collapse into the file's name, once.
    let meta = theme::style(Token::DiffMeta).add_modifier(Modifier::BOLD);
    assert_eq!(
        styles.iter().find(|(c, _)| c == "a.txt").map(|(_, s)| *s),
        Some(meta),
    );
    assert!(
        !styles.iter().any(|(c, _)| {
            c.starts_with("--- ") || c.starts_with("+++ ") || c.starts_with("diff ")
        }),
        "{styles:?}"
    );
    assert_eq!(
        styles
            .iter()
            .find(|(c, _)| c.starts_with("@@"))
            .map(|(_, s)| *s),
        Some(theme::style(Token::DiffHunk)),
    );
}

#[test]
fn cwd_keeps_short_path_intact() {
    let p = std::path::Path::new("/srv/app");
    assert_eq!(format_cwd_from(p, None, 32), "/srv/app");
}

#[test]
fn cwd_drops_leading_components_keeping_leaf() {
    let p = std::path::Path::new("/home/user/projects/ai/wizard");
    // Narrow budget forces dropping leading parts but keeps the leaf.
    let out = format_cwd_from(p, None, 14);
    assert!(out.starts_with('…'), "expected ellipsis prefix, got {out}");
    assert!(out.ends_with("wizard"), "expected leaf kept, got {out}");
    assert!(out.width() <= 14, "expected within budget, got {out}");
}

#[test]
fn cwd_abbreviates_home() {
    let home = std::path::Path::new("/home/user");
    let p = std::path::Path::new("/home/user/projects/ai");
    assert_eq!(format_cwd_from(p, Some(home), 32), "~/projects/ai");
}

#[test]
fn wrap_breaks_at_word_boundaries() {
    let lines = wrap_lines(Text::from(Line::raw("the quick brown fox")), 10);
    assert_eq!(flats(&lines), ["the quick", "brown fox"]);
}

#[test]
fn wrap_moves_whole_word_instead_of_splitting() {
    // The recorded defect: "one occurrence" split as "on / e occurrence".
    let lines = wrap_lines(Text::from(Line::raw("one occurrence")), 12);
    assert_eq!(flats(&lines), ["one", "occurrence"]);
}

#[test]
fn wrap_hard_splits_word_longer_than_width() {
    let lines = wrap_lines(Text::from(Line::raw("abcdefghijkl")), 5);
    assert_eq!(flats(&lines), ["abcde", "fghij", "kl"]);
}

#[test]
fn wrap_continuations_keep_hanging_indent() {
    // Pinned: other tests swap the process-wide theme between the two
    // `accent()` calls below.
    let _pins = pin_codex();
    let line = Line::from(vec![
        Span::styled("· ", accent()),
        Span::raw("alpha beta gamma"),
    ]);
    let lines = wrap_lines(Text::from(line), 9);
    assert_eq!(flats(&lines), ["· alpha", "  beta", "  gamma"]);
    // The marker keeps its accent style; continuations stay raw.
    assert_eq!(lines[0].spans[0].style, accent());
}

#[test]
fn wrap_keeps_styles_across_span_boundary_in_one_word() {
    // Deliberately literal colors, not tokens: the claim under test is
    // that the wrapper preserves *whatever* styles it was handed, so two
    // arbitrary and obviously different ones make a sharper assertion
    // than any pair the theme could supply.
    let red = Style::default().fg(Color::Red);
    let blue = Style::default().fg(Color::Blue);
    // "main.py" is one word spanning two styled spans: it must move to
    // the next line whole, with both styles intact.
    let line = Line::from(vec![
        Span::styled("run ma", red),
        Span::styled("in.py", blue),
    ]);
    let lines = wrap_lines(Text::from(line), 7);
    assert_eq!(flats(&lines), ["run", "main.py"]);
    assert_eq!(lines[1].spans[0].content.as_ref(), "ma");
    assert_eq!(lines[1].spans[0].style, red);
    assert_eq!(lines[1].spans[1].content.as_ref(), "in.py");
    assert_eq!(lines[1].spans[1].style, blue);
}

#[test]
fn wrap_wide_chars_never_exceed_width() {
    let lines = wrap_lines(Text::from(Line::raw("日本語のテスト")), 5);
    assert_eq!(flats(&lines), ["日本", "語の", "テス", "ト"]);
    for line in &lines {
        assert!(line.width() <= 5);
    }
}

#[test]
fn wrap_keeps_combining_marks_with_base_char() {
    let lines = wrap_lines(Text::from(Line::raw("e\u{301}".repeat(5))), 3);
    assert_eq!(flats(&lines), ["e\u{301}".repeat(3), "e\u{301}".repeat(2)]);
}

#[test]
fn wrap_leaves_short_lines_untouched() {
    let line = Line::from(vec![Span::styled("❯ ", dim()), Span::raw("hi")]);
    let lines = wrap_lines(Text::from(line.clone()), 10);
    assert_eq!(lines, vec![line]);
}

#[test]
fn hanging_indent_detects_gutter_marks() {
    assert_eq!(hanging_indent(&Line::raw("❯ hello")), 2);
    assert_eq!(hanging_indent(&Line::raw("· hello")), 2);
    assert_eq!(hanging_indent(&Line::raw("✓ tool")), 2);
    assert_eq!(hanging_indent(&Line::raw("  • item")), 4);
    assert_eq!(hanging_indent(&Line::raw("  plain")), 2);
    assert_eq!(hanging_indent(&Line::raw("plain text")), 0);
    // A dim rule is not a mark (wider than two columns of glyphs).
    assert_eq!(hanging_indent(&Line::raw("────────")), 0);
}

#[test]
fn truncate_line_cuts_with_dim_ellipsis() {
    // Literal, for the same reason as the wrap tests above: this asserts
    // that a span's own style survives truncation, whatever it is.
    let red = Style::default().fg(Color::Red);
    let line = Line::from(vec![Span::raw("abc"), Span::styled("defgh", red)]);
    let out = truncate_line(line, 5);
    assert_eq!(flat(&out), "abcd…");
    assert_eq!(out.spans[1].style, red);
    assert_eq!(out.spans.last().unwrap().content.as_ref(), "…");
    assert_eq!(out.spans.last().unwrap().style, dim());
    assert!(out.width() <= 5);
}

#[test]
fn truncate_line_leaves_fitting_lines_alone() {
    let line = Line::raw("short");
    assert_eq!(truncate_line(line.clone(), 10), line);
}

const TABLE: &str = "| Field | Value |\n|---|---:|\n\
                     | **Capital** | N'Djamena |\n| Population | ~19-20 million |\n";

fn span_style(line: &Line, content: &str) -> Style {
    line.spans
        .iter()
        .find(|span| span.content.as_ref() == content)
        .unwrap_or_else(|| panic!("no span {content:?} in {:?}", flat(line)))
        .style
}

#[test]
fn markdown_table_renders_as_aligned_grid() {
    let text = render_markdown_at(TABLE, usize::MAX);
    assert_eq!(
        flats(&text.lines),
        vec![
            "Field      │          Value",
            "───────────┼───────────────",
            "Capital    │      N'Djamena",
            "Population │ ~19-20 million",
        ]
    );
}

#[test]
fn markdown_single_newlines_stay_line_breaks() {
    let text = render_markdown_at("a\nb\n\n- c\nd\n\n> q\nr", 80);
    let rows: Vec<String> = flats(&text.lines)
        .iter()
        .map(|r| r.trim().to_string())
        .collect();
    assert_eq!(rows, ["a", "b", "", "• c", "d", "", "▌ q", "▌ r"]);
}

#[test]
fn markdown_table_right_aligns_column_by_padding_left() {
    let text = render_markdown_at("| a | num |\n|---|--:|\n| b | 7 |\n", usize::MAX);
    assert_eq!(flats(&text.lines), vec!["a │ num", "──┼────", "b │   7"]);
}

#[test]
fn markdown_table_preserves_inline_styling() {
    let text = render_markdown_at(TABLE, usize::MAX);
    let header = span_style(&text.lines[0], "Field");
    assert!(header.add_modifier.contains(Modifier::BOLD));
    let strong = span_style(&text.lines[2], "Capital");
    assert!(strong.add_modifier.contains(Modifier::BOLD));
    let plain = span_style(&text.lines[2], "N'Djamena");
    assert!(!plain.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn markdown_table_pads_ragged_rows_as_empty_cells() {
    let text = render_markdown_at("| a | b | c |\n|---|---|---|\n| long-cell |\n", usize::MAX);
    let widths: Vec<usize> = flats(&text.lines)
        .iter()
        .map(|line| UnicodeWidthStr::width(line.as_str()))
        .collect();
    assert_eq!(widths, vec![17, 17, 17]);
}

#[test]
fn markdown_table_fits_narrow_width_without_soft_wrap_mid_grid() {
    // Natural width of this table is well over 40 columns. Laid out into 40,
    // every row (and the header rule) must fit, and every data row still
    // carries a `│` separator, soft-wrapping the whole line would drop
    // columns off the right edge or split mid-cell without a rule.
    let md = "\
| Stage | What people actually do | What it buys |
|---|---|---|
| Pretraining (from scratch with latents) | Almost nobody at scale | Deep internalization |
| Fine-tune a pretrained LM | Standard path (Coconut, ICoT) | Reuse English fluency |
";
    let text = render_markdown_at(md, 40);
    let flats = flats(&text.lines);
    assert!(!flats.is_empty());
    for line in &flats {
        assert!(
            UnicodeWidthStr::width(line.as_str()) <= 40,
            "row exceeds budget: {line:?} (width {})",
            UnicodeWidthStr::width(line.as_str())
        );
    }
    // Header rule still present and within budget.
    assert!(
        flats.iter().any(|line| line.contains('┼')),
        "expected a header rule, got {flats:?}"
    );
    // At least one body line still has a column separator, the grid
    // survived the shrink, it wasn't flattened into free text.
    let body: Vec<_> = flats.iter().filter(|line| line.contains('│')).collect();
    assert!(
        body.len() >= 2,
        "expected header + body with separators, got {flats:?}"
    );
}

#[test]
fn markdown_table_wraps_long_cells_inside_columns() {
    // A two-column table forced into a tight budget: the long left cell
    // must wrap onto a second line under its own column, not push past │.
    let md = "| left | right |\n|---|---|\n| wordy phrase here | ok |\n";
    let text = render_markdown_at(md, 20);
    let flats = flats(&text.lines);
    // Natural single-line would be ~"wordy phrase here │ ok" (~22+); under
    // 20 the first body row wraps.
    let body: Vec<_> = flats
        .iter()
        .filter(|line| line.contains('│') && !line.contains("left"))
        .cloned()
        .collect();
    assert!(
        body.len() >= 2,
        "expected multi-line wrapped body, got {flats:?}"
    );
    for line in &body {
        assert!(
            UnicodeWidthStr::width(line.as_str()) <= 20,
            "wrapped body line too wide: {line:?}"
        );
    }
}

#[test]
fn fit_column_widths_never_goes_below_one() {
    let mut widths = vec![10, 10, 10];
    fit_column_widths(&mut widths, 2);
    assert_eq!(widths, vec![1, 1, 1]);
    assert_eq!(widths.iter().sum::<usize>(), 3);
}

#[test]
fn fit_column_widths_trims_the_widest_first() {
    let mut widths = vec![20, 5, 5];
    fit_column_widths(&mut widths, 20);
    assert_eq!(widths.iter().sum::<usize>(), 20);
    assert!(widths[0] >= widths[1] && widths[0] >= widths[2]);
    assert!(widths.iter().all(|&w| w >= 1));
}

#[test]
fn latex_to_unicode_maps_greek_and_scripts() {
    assert_eq!(latex_to_unicode(r"\alpha + \beta = \gamma"), "α + β = γ");
    assert_eq!(latex_to_unicode(r"x^2 + y_1"), "x² + y₁");
    assert_eq!(latex_to_unicode(r"\mathbb{E}[X]"), "𝔼[X]");
    assert_eq!(latex_to_unicode(r"\mathbb{R}"), "ℝ");
    // \frac becomes a slash form, readable in one terminal row.
    assert_eq!(latex_to_unicode(r"\frac{1}{2}"), "1/2");
    assert_eq!(latex_to_unicode(r"\sqrt{x}"), "√x");
    // Whole-command matching: `\in` must not nibble `\infty`.
    assert_eq!(latex_to_unicode(r"x \in \mathbb{R}"), "x ∈ ℝ");
    assert_eq!(latex_to_unicode(r"\infty"), "∞");
    assert_eq!(latex_to_unicode(r"A^\top"), "Aᵀ");
}

#[test]
fn latex_to_unicode_strips_font_wrappers() {
    // The screenshot case: nested \mathrm/\mathbf/\boldsymbol + blackboard E.
    let tex = r"\mathrm{Cov}(\mathbf{z}_{\mathrm{pos}}, \mathbf{z}_{\mathrm{neg}}) = \mathbb{E}[(\mathbf{z}_{\mathrm{pos}} - \boldsymbol{\mu}_{\mathrm{pos}})(\mathbf{z}_{\mathrm{neg}} - \boldsymbol{\mu}_{\mathrm{neg}})^\top]";
    let out = latex_to_unicode(tex);
    // No raw TeX commands or `$` left.
    assert!(!out.contains('\\'), "still has backslash: {out}");
    assert!(!out.contains("mathrm"), "{out}");
    assert!(!out.contains("mathbf"), "{out}");
    assert!(out.contains('𝔼'), "expected 𝔼 in {out}");
    assert!(
        out.contains('μ') || out.contains("mu"),
        "expected mu in {out}"
    );
    // Transpose: superscript T preferred over caret+⊤.
    assert!(
        out.contains('ᵀ') || out.contains('⊤') || out.contains("^T"),
        "expected transpose in {out}"
    );
    // pos fully maps to subscripts; neg has no subscript-g so falls back flat.
    assert!(
        out.contains("ₚₒₛ") || out.contains("_pos"),
        "expected pos subscript form in {out}"
    );
    assert!(
        out.contains("Cov"),
        "expected Cov operator name kept, got {out}"
    );
}

#[test]
fn markdown_inline_math_renders_as_unicode() {
    let text = render_markdown_at(r"See $\alpha + \beta$ for details.", usize::MAX);
    let joined = flats(&text.lines).join("\n");
    assert!(
        joined.contains("α + β"),
        "expected unicode math, got {joined:?}"
    );
    assert!(
        !joined.contains('$') && !joined.contains('\\'),
        "raw delimiters leaked: {joined:?}"
    );
}

#[test]
fn markdown_display_math_is_indented_on_own_line() {
    let text = render_markdown_at("before\n\n$$\\sum_{i=1}^{n} x_i$$\n\nafter\n", usize::MAX);
    let flats = flats(&text.lines);
    // Display math is its own indented line, not jammed into prose.
    assert!(
        flats
            .iter()
            .any(|line| line.contains('∑') && line.starts_with("  ")),
        "expected indented display math, got {flats:?}"
    );
    assert!(
        flats.iter().any(|line| line.contains("before")),
        "{flats:?}"
    );
    assert!(flats.iter().any(|line| line.contains("after")), "{flats:?}");
}

fn cs(text: &str) -> Vec<char> {
    text.chars().collect()
}

#[test]
fn composer_wrap_keeps_short_lines_whole() {
    assert_eq!(wrap_rows(&cs("hello"), 10), vec![(0, 5)]);
    assert_eq!(wrap_rows(&cs(""), 10), vec![(0, 0)]);
}

#[test]
fn composer_wrap_splits_long_lines_at_the_budget() {
    // "abcdef" at 3 columns: two full rows; at 4: 4 + 2.
    assert_eq!(wrap_rows(&cs("abcdef"), 3), vec![(0, 3), (3, 6)]);
    assert_eq!(wrap_rows(&cs("abcdef"), 4), vec![(0, 4), (4, 6)]);
}

#[test]
fn composer_wrap_respects_hard_breaks_and_trailing_newline() {
    // The '\n' belongs to no row; a trailing one yields an empty last row.
    assert_eq!(wrap_rows(&cs("ab\ncd"), 10), vec![(0, 2), (3, 5)]);
    assert_eq!(wrap_rows(&cs("ab\n"), 10), vec![(0, 2), (3, 3)]);
    assert_eq!(wrap_rows(&cs("a\n\nb"), 10), vec![(0, 1), (2, 2), (3, 4)]);
}

#[test]
fn composer_wrap_never_splits_a_wide_char() {
    // '你' is 2 columns; at budget 3 it doesn't fit after "ab" and moves
    // whole to the next row.
    assert_eq!(wrap_rows(&cs("ab你c"), 3), vec![(0, 2), (2, 4)]);
}

#[test]
fn composer_cursor_maps_through_soft_wraps() {
    let rows = wrap_rows(&cs("abcdef"), 3); // (0,3) (3,6)
    assert_eq!(cursor_visual(&rows, 2), (0, 2));
    // Exactly on the wrap boundary: start of the next visual row.
    assert_eq!(cursor_visual(&rows, 3), (1, 0));
    // End of text: end of the last row.
    assert_eq!(cursor_visual(&rows, 6), (1, 3));
}

#[test]
fn composer_cursor_stays_on_its_row_at_hard_breaks() {
    let rows = wrap_rows(&cs("ab\ncd"), 10); // (0,2) (3,5)
    // On the '\n' itself: end of the row before it.
    assert_eq!(cursor_visual(&rows, 2), (0, 2));
    assert_eq!(cursor_visual(&rows, 3), (1, 0));
    assert_eq!(cursor_visual(&rows, 5), (1, 2));
}

#[test]
fn composer_cursor_on_empty_input_is_origin() {
    let rows = wrap_rows(&cs(""), 10);
    assert_eq!(cursor_visual(&rows, 0), (0, 0));
}

/// Render `app` at 80x24 and return the screen as one string per row.
fn render(app: &App) -> Vec<String> {
    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..24)
        .map(|y| {
            (0..80)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

fn app_with_run() -> App {
    let mut app = App::new(crate::config::Config::default());
    app.handle_agent_event(crate::agent::AgentEvent::SubagentRunStarted {
        run: 1,
        bg: Some(1),
        name: "researcher".to_string(),
        task: "map the auth flow".to_string(),
    });
    app
}

/// Adversarial: the `/diff` sidebar and the dashboard peek panel took
/// `Token::Border`'s color but not the theme's border *glyphs*, so under a
/// theme with heavier chrome every floating layer drew with ═ while these
/// two rules stayed ┃. Rendered rather than asserted structurally, so it
/// is the buffer that decides.
#[test]
fn the_diff_rule_uses_the_themes_border_glyphs() {
    let mut app = App::new(crate::config::Config::default());
    app.diff = Some(crate::tui::app::DiffPane {
        text: "diff --git a/a.txt b/a.txt\n+new line\n".to_string(),
        scroll: 0,
    });

    // Built here rather than loaded by name: the property under test is
    // that the rule takes its glyph from the theme, and every palette that
    // ships draws either rounded or plain borders, both of which are `│`
    // down the side, so a shipped one could not tell the two apart. A
    // theme declaring a border style nothing else uses can.
    let thick = theme::Theme::parse(
        "thick-for-this-test",
        "border = \"thick\"\n",
        &theme::minimal(),
    )
    .expect("a one-key theme over the defaults");
    // Pinned *after* construction: `App::new` installs a theme, which is
    // exactly the interaction the pin is there to survive.
    let _pinned = theme::pin(std::sync::Arc::new(thick));
    let screen = render(&app).join("\n");
    assert!(
        screen.contains('┃'),
        "the sidebar rule must use the theme's border glyph: {screen}"
    );

    // Control: under the default theme the same rule is the plain one, so
    // the assertion above is about the theme and not about the glyph
    // happening to be there.
    let _pinned = theme::pin(theme::minimal());
    let screen = render(&app).join("\n");
    assert!(!screen.contains('║'), "{screen}");
    assert!(screen.contains('│'), "{screen}");
}

/// Every themed border takes the theme's glyphs as well as its color.
/// Two of the eight sites took only the color, and a rendering test can
/// only reach the layers a test can open, so the property is pinned
/// against this file's own source as well.
///
/// Per *block*, not per file: counting the two calls over the whole module
/// and comparing the totals is a check that eight equals eight, which two
/// `.border_type()` calls on one block and none on another satisfy just as
/// well as the property does.
#[test]
fn every_themed_border_also_takes_the_themes_border_type() {
    const SOURCE: &str = include_str!("mod.rs");
    let production = SOURCE
        .split("#[cfg(test)]")
        .next()
        .expect("split always yields a first part");

    // Each site is one builder chain, `Block::…()` through the `;` that
    // ends the statement, so splitting on the constructor and cutting at
    // the first semicolon yields exactly one block per chunk. A chain that
    // ever contains a statement of its own (a closure with a body) would
    // need a real parse; the assertion on the count below is what notices
    // that the scan stopped matching this file.
    let blocks: Vec<&str> = production
        .split("Block::")
        .skip(1)
        .map(|chunk| chunk.split(';').next().unwrap_or(chunk))
        .collect();
    let themed: Vec<&&str> = blocks
        .iter()
        .filter(|block| block.contains(".border_style(theme::style(Token::Border))"))
        .collect();
    assert!(
        themed.len() >= 3,
        "the scan found only {} themed borders in {} blocks; it has stopped \
         matching this file",
        themed.len(),
        blocks.len()
    );
    for block in themed {
        assert!(
            block.contains(".border_type(theme::border_type())"),
            "this border takes the theme's color but not its glyphs; add \
             .border_type(theme::border_type()):\nBlock::{block}"
        );
    }
}

/// Adversarial: the code-block cache holds *styled* lines, and nothing
/// exercised its key. Drop the depth from it and a terminal that just
/// reported 16 colors is served the truecolor render that is already in
/// the map, which is 24-bit escapes printed as literal text.
#[test]
fn the_code_block_cache_is_keyed_by_the_depth_it_was_highlighted_under() {
    // Unique to this test so no other cached block can answer for it.
    let code = "fn code_block_cache_key_probe() -> u8 { 7 }\n";
    let at = |depth| {
        // The shipped palettes name no 24-bit color to degrade, so this one does.
        let rgb = "[tokens]\nsuccess = \"#5f8f6f\"\naccent = \"#7a6fc0\"\nmuted = \"#8a8a8a\"\n";
        let theme = theme::Theme::parse("rgb", rgb, &theme::minimal()).expect("parses");
        let _pin = theme::pin(std::sync::Arc::new(theme.with_depth(depth)));
        highlight_code_block("rust", code)
    };

    let truecolor = at(theme::ColorDepth::TrueColor);
    let degraded = at(theme::ColorDepth::Ansi16);
    let widened = at(theme::ColorDepth::TrueColor);

    let colors = |lines: &[Line<'static>]| -> Vec<Color> {
        lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .filter_map(|span| span.style.fg)
            .collect()
    };
    assert!(
        colors(&truecolor)
            .iter()
            .any(|color| matches!(color, Color::Rgb(..))),
        "the highlighter should emit 24-bit color at full depth"
    );
    for color in colors(&degraded) {
        assert!(
            theme::is_ansi16(color),
            "a cached truecolor render reached a 16-color terminal: {color:?}"
        );
    }
    // And back: the cache must not have been poisoned by the narrow pass.
    assert_eq!(colors(&widened), colors(&truecolor));
}

/// A fenced block is colored from the theme: every token one gray was the
/// one thing every other harness did better on a page of code.
#[test]
fn a_code_block_takes_the_themes_colors() {
    let wizard = std::sync::Arc::new(theme::load("codex").expect("codex loads"));
    let _pin = theme::pin(wizard.clone());
    let lines = highlight_code_block("rust", "fn probe() { let s = \"hi\"; } // note\n");
    let color_of = |needle: &str| {
        lines[0]
            .spans
            .iter()
            .find(|span| span.content.contains(needle))
            .and_then(|span| span.style.fg)
    };
    assert_eq!(color_of("fn"), Some(wizard.color(Token::Accent)));
    assert_eq!(color_of("hi"), Some(wizard.color(Token::Success)));
    assert_eq!(color_of("note"), Some(wizard.color(Token::Muted)));
    assert_ne!(color_of("fn"), color_of("hi"));
}

#[test]
fn attaching_replaces_the_chat_with_the_subagents_own_transcript() {
    let mut app = app_with_run();
    app.transcript
        .user("main conversation".to_string(), Vec::new());
    app.handle_agent_event(crate::agent::AgentEvent::SubagentRunText {
        run: 1,
        text: "the auth flow starts in login.rs".to_string(),
    });
    app.attach_pane(0);

    let rows = render(&app);
    let screen = rows.join("\n");
    // The pane took over: its header names the run, its message is on
    // screen, and the main conversation is not.
    assert!(screen.contains("researcher"), "{screen}");
    assert!(screen.contains("running"), "{screen}");
    assert!(
        screen.contains("the auth flow starts in login.rs"),
        "{screen}"
    );
    assert!(!screen.contains("main conversation"), "{screen}");
    // And there is a way back.
    assert!(screen.contains("esc back"), "{screen}");
}

#[test]
fn a_masked_api_key_never_reaches_the_screen() {
    let mut app = App::new(crate::config::Config::default());
    app.web_key_backend = Some("brave".to_string());
    app.input = "sk-supersecret".to_string();
    app.cursor = app.input.chars().count();
    let rows = render(&app);
    let screen = rows.join("\n");
    assert!(!screen.contains("sk-supersecret"), "{screen}");
    assert!(!screen.contains("supersecret"), "{screen}");
    assert!(
        screen.contains(&"•".repeat("sk-supersecret".len())),
        "each typed char shows as a bullet: {screen}"
    );
}
/// Text that has, in one renderer or another, been the thing that turned
/// a frame into a crash: characters two columns wide, characters zero
/// columns wide, grapheme clusters that are neither, escape sequences the
/// terminal would have eaten, a token with nowhere to wrap, and nothing at
/// all.
fn adversarial_strings() -> Vec<String> {
    vec![
        String::new(),
        " ".to_string(),
        "\n\n\n".to_string(),
        // Two columns per char: any renderer that budgets in `chars()` and
        // slices in columns (or the reverse) misaligns here first.
        "宽字符测试".repeat(8),
        // One grapheme, four scalars, several joiners.
        "👨‍👩‍👧‍👦 family".to_string(),
        // Combining marks stack onto the previous cell and are zero-width.
        "e\u{301}\u{301}\u{301}\u{327} combining".to_string(),
        // A zero-width space and a BOM in the middle of a line.
        "before\u{200b}\u{feff}after".to_string(),
        // Raw ANSI, including a clear-screen, arriving as tool output.
        "\x1b[31mred\x1b[0m \x1b[2J \x1b[1;1H done".to_string(),
        // Control characters and a lone carriage return.
        "bell\u{7}nul\u{0}\rcarriage".to_string(),
        // No whitespace to wrap at, longer than any terminal.
        "x".repeat(500),
        // Tabs, which occupy a variable number of columns.
        "a\tb\tc\td".to_string(),
        // Right-to-left text.
        "مرحبا بالعالم".to_string(),
        // Markdown the transcript highlights rather than prints.
        "```rust\nfn main() { let x: Vec<u8> = vec![]; }\n```".to_string(),
        // Inline maths, which goes through the LaTeX substitutions.
        "$\\sqrt{x^{2}} + \\mathbb{R}$".to_string(),
    ]
}

/// An `App` carrying every surface the main frame can draw at once:
/// conversation, folded and still-running tool cards, a subagent pane on
/// the rail, a todo band, the diff sidebar, and a composer with a cursor
/// somewhere in the middle of it.
fn adversarial_app() -> App {
    use crate::agent::AgentEvent;
    use crate::tools::ToolOutput;
    use crate::tools::todo::{TodoItem, TodoStatus};

    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    let nasty = adversarial_strings();

    for (index, text) in nasty.iter().enumerate() {
        app.handle_agent_event(AgentEvent::TextDelta(text.clone()));
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: serde_json::json!({ "command": text }),
        });
        // Alternate finished and still-running tools: a finished one takes
        // the head/tail elision path, a running one the tail-only path.
        if index % 2 == 0 {
            app.handle_agent_event(AgentEvent::ToolFinished {
                name: "execute".to_string(),
                output: ToolOutput::ok(text),
            });
        }
        app.handle_agent_event(AgentEvent::Notice(text.clone()));
    }
    app.handle_agent_event(AgentEvent::SubagentRunStarted {
        run: 1,
        bg: Some(1),
        name: nasty[3].clone(),
        task: nasty[9].clone(),
    });
    app.handle_agent_event(AgentEvent::TodoUpdated(vec![
        TodoItem {
            content: nasty[4].clone(),
            status: TodoStatus::InProgress,
            active_form: None,
        },
        TodoItem {
            content: nasty[9].clone(),
            status: TodoStatus::Pending,
            active_form: None,
        },
    ]));
    app.diff = Some(crate::tui::app::DiffPane {
        text: nasty.join("\n"),
        scroll: 3,
    });
    app.input = nasty.join(" ");
    app.cursor = app.input.chars().count() / 2;
    app
}

/// Every skin, drawn at every shape a terminal can be, over content chosen
/// to break a width calculation.
///
/// A panic inside a renderer is not a glitched frame. It unwinds the draw,
/// runs the process-wide panic hook, which tears the terminal down, and
/// then either ends the process or leaves a live TUI painting into a
/// terminal that is no longer in raw mode. Either way what the user reports
/// is that Wizard died on its own. The widths below are the ones that
/// actually bite: one column, the widths where a two-column glyph straddles
/// the right edge, the widths where the chrome wants more columns than
/// exist, and one wider than any content.
#[test]
fn no_skin_panics_at_any_terminal_size_on_hostile_content() {
    let app = adversarial_app();
    {
        let skin = crate::tui::skin::Skin::Codex;
        // Thread-local, so this does not race the other render tests.
        for width in [1u16, 2, 3, 4, 5, 6, 7, 8, 12, 20, 40, 79, 80, 81, 200] {
            for height in [1u16, 2, 3, 4, 5, 8, 24, 60] {
                let backend = ratatui::backend::TestBackend::new(width, height);
                let mut terminal = ratatui::Terminal::new(backend).expect("test backend");
                terminal
                    .draw(|frame| draw(frame, &app))
                    .unwrap_or_else(|err| panic!("{width}x{height} under {skin:?}: {err}"));
            }
        }
    }
}

/// The same sweep on an untouched session, where every collection the
/// renderers index into is empty and the welcome card is what gets drawn.
#[test]
fn no_skin_panics_on_an_empty_session_at_any_terminal_size() {
    {
        let skin = crate::tui::skin::Skin::Codex;
        for width in [1u16, 2, 3, 5, 8, 20, 80, 200] {
            for height in [1u16, 2, 3, 5, 24, 60] {
                let app = App::new(crate::config::Config::default());
                let backend = ratatui::backend::TestBackend::new(width, height);
                let mut terminal = ratatui::Terminal::new(backend).expect("test backend");
                terminal
                    .draw(|frame| draw(frame, &app))
                    .unwrap_or_else(|err| panic!("{width}x{height} under {skin:?}: {err}"));
            }
        }
    }
}
/// The same sweep with each modal surface open in turn.
///
/// Overlays are the code most likely to build a fixed-size rect out of thin
/// air, a centred box, a one-row footer hint, a bordered card, and the
/// least likely to have been looked at on a terminal that cannot hold them.
/// They are also the worst place to crash: a plan review or an interview is
/// a turn parked on a `oneshot` waiting for an answer, so a panic there
/// loses the turn as well as the session.
#[test]
fn no_overlay_panics_at_any_terminal_size() {
    use crate::agent::{AgentEvent, ConsoleGate, InterviewGate, InterviewQuestion, PlanGate};

    let nasty = adversarial_strings();
    // Each entry rebuilds the app, because the gates below are one-shot.
    /// Opens one modal on a freshly built app.
    type OpenOverlay = fn(&mut App, &[String]);

    let overlays: Vec<(&str, OpenOverlay)> = vec![
        ("picker", |app, nasty| {
            app.picker = Some(crate::tui::app::Picker {
                kind: crate::tui::app::PickerKind::Mode,
                title: nasty[3].clone(),
                items: nasty
                    .iter()
                    .map(|text| crate::tui::app::PickerItem {
                        value: text.clone(),
                        detail: text.clone(),
                        current: false,
                    })
                    .collect(),
                selected: 0,
                filter: String::new(),
            });
        }),
        ("plan review", |app, nasty| {
            let (gate, wait) = PlanGate::open();
            std::mem::forget(wait);
            app.handle_agent_event(AgentEvent::PlanReady {
                plan: nasty.join("\n"),
                gate,
            });
        }),
        ("interview", |app, nasty| {
            let (gate, wait) = InterviewGate::open();
            std::mem::forget(wait);
            app.handle_agent_event(AgentEvent::Interview {
                questions: nasty
                    .iter()
                    .map(|text| InterviewQuestion {
                        question: text.clone(),
                        options: nasty.to_vec(),
                    })
                    .collect(),
                gate,
            });
        }),
        ("dashboard", |app, nasty| {
            app.show_dashboard = true;
            app.sessions = vec![crate::agent::session_registry::SessionRecord {
                id: nasty[3].clone(),
                name: nasty[4].clone(),
                cwd: nasty[9].clone(),
                model: nasty[7].clone(),
                mode: "sovereign".to_string(),
                state: crate::agent::session_registry::SessionState::Working,
                activity: nasty[12].clone(),
                pid: 1,
                started_unix: 0,
                updated_unix: 0,
            }];
            app.peek_lines = nasty
                .iter()
                .map(|text| ("user".to_string(), text.clone()))
                .collect();
        }),
        ("console", |app, nasty| {
            let (gate, host) = ConsoleGate::open();
            std::mem::forget(host);
            app.handle_agent_event(AgentEvent::ConsoleOpened {
                command: nasty[9].clone(),
                gate,
            });
        }),
    ];

    for (label, open) in overlays {
        {
            let skin = crate::tui::skin::Skin::Codex;
            for width in [1u16, 2, 4, 8, 12, 20, 40, 80, 200] {
                for height in [1u16, 2, 3, 5, 10, 24, 60] {
                    let mut app = adversarial_app();
                    open(&mut app, &nasty);
                    let backend = ratatui::backend::TestBackend::new(width, height);
                    let mut terminal = ratatui::Terminal::new(backend).expect("test backend");
                    terminal
                        .draw(|frame| draw(frame, &app))
                        .unwrap_or_else(|err| {
                            panic!("{label} at {width}x{height} under {skin:?}: {err}")
                        });
                }
            }
        }
    }
}

#[test]
fn elapsed_time_keeps_only_the_precision_it_has() {
    use std::time::Duration;
    assert_eq!(
        fmt_elapsed(Duration::from_millis(420)).as_deref(),
        Some("0.4s")
    );
    assert_eq!(fmt_elapsed(Duration::from_secs(12)).as_deref(), Some("12s"));
    assert_eq!(
        fmt_elapsed(Duration::from_secs(125)).as_deref(),
        Some("2m05s")
    );
    // A figure that would round to 0.0s is left off.
    assert_eq!(fmt_elapsed(Duration::from_millis(40)), None);
}

#[test]
fn selection_skips_the_gutter_left_of_each_rows_text_origin() {
    // An assistant block: a `· ` marker on the first row, two blank columns
    // under it, all behind a one-column margin. Counting spaces saw a shared
    // indent of one, so every row after the first pasted two spaces in.
    let mut buf = Buffer::empty(Rect::new(0, 0, 12, 3));
    buf.set_string(0, 0, " · hello", Style::default());
    buf.set_string(0, 1, "   world", Style::default());
    buf.set_string(0, 2, "     code", Style::default());
    let origins = [(0, 3, 12), (1, 3, 12), (2, 3, 12)];
    assert_eq!(
        selection_text(&buf, &sel((0, 0), (11, 2)), &origins),
        "hello\nworld\n  code"
    );
    // One row dragged from the edge loses its gutter too.
    assert_eq!(
        selection_text(&buf, &sel((0, 1), (11, 1)), &origins),
        "world"
    );
}

/// Every row of one 100x60 frame, joined, for asserting on what was drawn.
fn frame_text(app: &App) -> String {
    let (width, height) = (100, 60);
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A long tool output is never drawn open, not even for the one frame between
/// the event that made it long and the event that would have folded it.
///
/// The frame is drawn after every single event, which is what the event loop
/// does. `execute` streams its output into the card while it runs, and the
/// card must not stay open until the result lands, or a fast command draws its
/// whole output and then snaps shut.
#[test]
fn a_long_tool_output_is_folded_from_the_first_frame_it_is_in() {
    use crate::agent::{AgentEvent, ConsoleGate};
    use crate::tools::ToolOutput;

    let long: String = (1..=40).map(|n| format!("out-{n:02}\n")).collect();
    {
        let skin = crate::tui::skin::Skin::Codex;
        let mut app = App::new(crate::config::Config::default());
        app.transcript.set_compact(false);
        app.welcome_dismissed = true;
        let (gate, _host) = ConsoleGate::open();

        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: serde_json::json!({ "command": "seq 40" }),
        });
        // Short so far: a running command's first lines stay in view.
        app.handle_agent_event(AgentEvent::ConsoleOutput {
            gate,
            chunk: "out-01\nout-02\n".to_string(),
        });
        let frame = frame_text(&app);
        assert!(
            frame.contains("out-02"),
            "{skin:?} short output shows\n{frame}"
        );

        // The chunk that makes it long folds it in the same frame.
        app.handle_agent_event(AgentEvent::ConsoleOutput {
            gate,
            chunk: long["out-01\nout-02\n".len()..].to_string(),
        });
        // A command's card keeps a few lines of it, never the page.
        let frame = frame_text(&app);
        assert!(
            frame.matches("out-").count() <= 4,
            "{skin:?} drew streamed output that is long\n{frame}"
        );

        app.handle_agent_event(AgentEvent::ToolFinished {
            name: "execute".to_string(),
            output: ToolOutput::ok(long.clone()),
        });
        let frame = frame_text(&app);
        assert!(
            frame.matches("out-").count() <= 4,
            "{skin:?} drew the result as it landed\n{frame}"
        );

        // A tool that does not stream: folded as the result arrives.
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "read_file".to_string(),
            args: serde_json::json!({ "path": "big.txt" }),
        });
        app.handle_agent_event(AgentEvent::ToolFinished {
            name: "read_file".to_string(),
            output: ToolOutput::ok(long.replace("out-", "read-")),
        });
        let frame = frame_text(&app);
        assert!(
            !frame.contains("read-"),
            "{skin:?} drew a long read as it landed\n{frame}"
        );
    }
}

/// A turn with everything compact view hides and everything it keeps.
fn a_busy_turn() -> App {
    use crate::agent::AgentEvent;
    use crate::tools::ToolOutput;

    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    app.transcript
        .user("fix the parser".to_string(), Vec::new());
    app.handle_agent_event(AgentEvent::ThinkingDelta("mulling-it-over".to_string()));
    app.handle_agent_event(AgentEvent::TextDelta("Looking at it now.".to_string()));
    app.handle_agent_event(AgentEvent::ToolStarted {
        name: "read_file".to_string(),
        args: serde_json::json!({ "path": "parser.rs" }),
    });
    app.handle_agent_event(AgentEvent::ToolFinished {
        name: "read_file".to_string(),
        output: ToolOutput::ok("fn parse-body() {}"),
    });
    app.handle_agent_event(AgentEvent::ToolStarted {
        name: "edit_file".to_string(),
        args: serde_json::json!({
            "path": "parser.rs",
            "old_string": "old-diff-line",
            "new_string": "new-diff-line",
        }),
    });
    app.handle_agent_event(AgentEvent::ToolFinished {
        name: "edit_file".to_string(),
        output: ToolOutput::ok("Edited parser.rs"),
    });
    app.handle_agent_event(AgentEvent::ToolStarted {
        name: "execute".to_string(),
        args: serde_json::json!({ "command": "cargo test" }),
    });
    app.handle_agent_event(AgentEvent::ToolFinished {
        name: "execute".to_string(),
        output: ToolOutput::error("test-output-failed\nexit code: 101"),
    });
    app.handle_agent_event(AgentEvent::TextDelta("Fixed it.".to_string()));
    app.handle_agent_event(AgentEvent::Error("provider-said-no".to_string()));
    app
}

#[test]
fn a_refused_call_reads_as_denied_not_failed() {
    use crate::agent::AgentEvent;
    use crate::tools::ToolOutput;

    {
        let skin = crate::tui::skin::Skin::Codex;
        let mut app = App::new(crate::config::Config::default());
        app.welcome_dismissed = true;
        app.transcript
            .user("please do write".to_string(), Vec::new());
        for (name, args, said) in [
            (
                "write_file",
                serde_json::json!({"path": "w.txt", "content": "1\n"}),
                None,
            ),
            (
                "execute",
                serde_json::json!({"command": "rm -rf build"}),
                Some("use git clean"),
            ),
        ] {
            app.handle_agent_event(AgentEvent::ToolStarted {
                name: name.to_string(),
                args: args.clone(),
            });
            app.handle_agent_event(AgentEvent::ToolDenied {
                name: name.to_string(),
                args,
            });
            app.handle_agent_event(AgentEvent::ToolFinished {
                name: name.to_string(),
                output: ToolOutput::error(crate::agent::permissions::rejection(said)),
            });
        }
        app.handle_agent_event(AgentEvent::TextDelta("done".to_string()));

        // Both views draw the two refused calls as cards.
        for compact in [true, false] {
            app.transcript.set_compact(compact);
            let frame = frame_text(&app);
            assert!(frame.contains("denied: use git clean"), "{skin:?}\n{frame}");
            for wrong in [
                "doesn't want to proceed",
                "Ran rm",
                "Added w.txt",
                "✗ write",
                "failed",
                "ran 1",
                "edited 1",
            ] {
                assert!(!frame.contains(wrong), "{skin:?}: {wrong} in\n{frame}");
            }
        }
    }
}

/// A refused call that compact view folds is counted as denied, not failed.
#[test]
fn a_folded_refusal_is_counted_as_denied() {
    use crate::agent::AgentEvent;
    use crate::tools::ToolOutput;

    let _pins = pin_codex();
    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    app.transcript.user("fetch it".to_string(), Vec::new());
    let args = serde_json::json!({"url": "https://example.com"});
    app.handle_agent_event(AgentEvent::ToolStarted {
        name: "web_fetch".to_string(),
        args: args.clone(),
    });
    app.handle_agent_event(AgentEvent::ToolDenied {
        name: "web_fetch".to_string(),
        args,
    });
    app.handle_agent_event(AgentEvent::ToolFinished {
        name: "web_fetch".to_string(),
        output: ToolOutput::error(crate::agent::permissions::rejection(None)),
    });
    let frame = frame_text(&app);
    assert!(frame.contains("▸ denied 1 call"), "{frame}");
    assert!(!frame.contains("failed"), "{frame}");
}

#[test]
fn compact_view_keeps_the_conversation_and_what_was_done() {
    {
        let skin = crate::tui::skin::Skin::Codex;
        let mut app = a_busy_turn();
        app.transcript.set_compact(false);

        let full = frame_text(&app);
        for shown in ["fix the parser", "Looking at it now.", "test-output-failed"] {
            assert!(
                full.contains(shown),
                "{skin:?} full view lost {shown}\n{full}"
            );
        }

        app.transcript.set_compact(true);
        let compact = frame_text(&app);
        // The command, its output and the edit's card stay on screen; the
        // read folds into the summary line.
        for kept in [
            "fix the parser",
            "Looking at it now.",
            "Fixed it.",
            "provider-said-no",
            "▸ read 1 file",
            "cargo test",
            "test-output-failed",
            "parser.rs",
        ] {
            assert!(
                compact.contains(kept),
                "{skin:?} compact lost {kept}\n{compact}"
            );
        }
        for hidden in ["parse-body", "mulling-it-over", "ran 1 command", "edited"] {
            assert!(
                !compact.contains(hidden),
                "{skin:?} compact drew {hidden}\n{compact}"
            );
        }
    }
}

#[test]
fn compact_view_names_the_tool_that_is_running() {
    use crate::agent::AgentEvent;
    {
        let skin = crate::tui::skin::Skin::Codex;
        let mut app = a_busy_turn();
        app.transcript.set_compact(true);
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: serde_json::json!({ "command": "make" }),
        });
        // A running command is its own card.
        let frame = frame_text(&app);
        assert!(frame.contains("make"), "{skin:?}\n{frame}");
        assert!(!frame.contains("running make"), "{skin:?}\n{frame}");
        app.handle_agent_event(AgentEvent::ToolFinished {
            name: "execute".to_string(),
            output: crate::tools::ToolOutput::ok("built"),
        });
        // A running call that is folded is named on the summary line.
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "read_file".to_string(),
            args: serde_json::json!({ "path": "src/lexer.rs" }),
        });
        let frame = frame_text(&app);
        assert!(frame.contains("▸ running lexer.rs"), "{skin:?}\n{frame}");
    }
}

/// A long run of commands stays a tail: the latest few as cards under one
/// line that counts the rest.
#[test]
fn compact_view_keeps_the_latest_commands_of_a_long_run() {
    use crate::agent::AgentEvent;
    let _pins = pin_codex();
    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    app.transcript.user("run the loop".to_string(), Vec::new());
    for step in 1..=53 {
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: serde_json::json!({ "command": format!("echo step-{step}.") }),
        });
        if step < 53 {
            app.handle_agent_event(AgentEvent::ToolFinished {
                name: "execute".to_string(),
                output: crate::tools::ToolOutput::ok(format!("out-{step}.")),
            });
        }
    }
    let frame = frame_text(&app);
    assert!(frame.contains("▸ ran 48 commands"), "{frame}");
    // The running command is named, with the four before it and their output.
    for shown in ["echo step-53.", "echo step-49.", "out-52."] {
        assert!(frame.contains(shown), "lost {shown}\n{frame}");
    }
    for folded in ["step-48.", "out-48.", "step-1."] {
        assert!(!frame.contains(folded), "drew {folded}\n{frame}");
    }
}

#[test]
fn the_full_view_folds_a_long_run_of_finished_commands() {
    use crate::agent::AgentEvent;
    let _pins = pin_codex();
    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    app.transcript.set_compact(false);
    app.transcript.user("run the loop".to_string(), Vec::new());
    for step in 1..=300 {
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: serde_json::json!({ "command": format!("echo step-{step}.") }),
        });
        app.handle_agent_event(AgentEvent::ToolFinished {
            name: "execute".to_string(),
            output: crate::tools::ToolOutput::ok(format!("out-{step}.")),
        });
    }
    let frame = frame_text(&app);
    assert!(frame.contains("▸ ran 300 commands"), "{frame}");
    assert!(!frame.contains("step-150."), "{frame}");
    // A short run keeps its cards.
    let mut short = App::new(crate::config::Config::default());
    short.welcome_dismissed = true;
    short.transcript.set_compact(false);
    short.transcript.user("run two".to_string(), Vec::new());
    for step in 1..=2 {
        short.handle_agent_event(AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: serde_json::json!({ "command": format!("echo step-{step}.") }),
        });
        short.handle_agent_event(AgentEvent::ToolFinished {
            name: "execute".to_string(),
            output: crate::tools::ToolOutput::ok(format!("out-{step}.")),
        });
    }
    let frame = frame_text(&short);
    assert!(
        frame.contains("step-1.") && !frame.contains("ran 2 commands"),
        "{frame}"
    );
}

/// An edit that failed changed nothing, so the summary never calls it one.
#[test]
fn a_failed_edit_is_not_reported_as_edited() {
    use crate::agent::AgentEvent;
    let _pins = pin_codex();
    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    app.transcript.user("change it".to_string(), Vec::new());
    for step in 0..=5 {
        let failed = step == 0;
        app.handle_agent_event(AgentEvent::ToolStarted {
            name: "edit_file".to_string(),
            args: serde_json::json!({
                "path": format!("file-{step}.rs"), "old_string": "a", "new_string": "b",
            }),
        });
        app.handle_agent_event(AgentEvent::ToolFinished {
            name: "edit_file".to_string(),
            output: match failed {
                true => crate::tools::ToolOutput::error("old_string not found in file-0.rs."),
                false => crate::tools::ToolOutput::ok("Edited"),
            },
        });
    }
    // The failed edit is the one call old enough to be folded.
    let frame = frame_text(&app);
    assert!(frame.contains("▸ 1 failed"), "{frame}");
    assert!(!frame.contains("edited"), "{frame}");
}

#[test]
fn compact_in_the_config_starts_the_session_compact() {
    let mut config = crate::config::Config::default();
    config.ui.compact = true;
    assert!(App::new(config).transcript.compact());
}

fn pin_codex() -> theme::Pinned {
    theme::pin(std::sync::Arc::new(
        theme::load("codex")
            .expect("codex theme")
            .with_depth(theme::ColorDepth::TrueColor),
    ))
}

fn screen_at(app: &App, width: u16, height: u16) -> (Vec<String>, ratatui::buffer::Buffer) {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let rows = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect();
    (rows, buffer)
}

fn buffer_colors(buffer: &ratatui::buffer::Buffer) -> Vec<Color> {
    let area = buffer.area;
    let mut colors = Vec::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buffer[(x, y)];
            colors.push(cell.fg);
            colors.push(cell.bg);
        }
    }
    colors
}

/// Without truecolor the frame uses the degraded palette: no 24-bit cells.
#[test]
fn the_frame_degrades_without_truecolor() {
    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    app.transcript.user("color".to_string(), Vec::new());
    app.handle_agent_event(crate::agent::AgentEvent::TextDelta(
        "a short reply".to_string(),
    ));
    app.handle_agent_event(crate::agent::AgentEvent::ToolStarted {
        name: "execute".to_string(),
        args: serde_json::json!({ "command": "true" }),
    });

    for depth in [theme::ColorDepth::Ansi16, theme::ColorDepth::Mono] {
        // The shipped palettes name no 24-bit color to degrade, so this one does.
        let rgb = "[tokens]\nsuccess = \"#5f8f6f\"\naccent = \"#7a6fc0\"\nmuted = \"#8a8a8a\"\n";
        let theme = theme::Theme::parse("rgb", rgb, &theme::minimal()).expect("parses");
        let _pin = theme::pin(std::sync::Arc::new(theme.with_depth(depth)));
        let (_, buffer) = screen_at(&app, 80, 24);
        for color in buffer_colors(&buffer) {
            assert!(
                !matches!(color, Color::Rgb(..)),
                "{depth:?} painted truecolor {color:?}"
            );
            if depth == theme::ColorDepth::Mono {
                assert!(
                    matches!(color, Color::Reset),
                    "mono should be reset, got {color:?}"
                );
            }
        }
    }
}

fn work_turn() -> App {
    let mut app = a_busy_turn();
    app.transcript.set_compact(true);
    app
}

#[test]
fn markdown_renders_a_heading_a_list_and_inline_code() {
    let _pins = pin_codex();
    let rendered = render_markdown_at("# Title\n\n- one item\n\nuse `parse` here\n", 60);
    let text = rendered
        .lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Title"), "{text}");
    assert!(text.contains("one item"), "{text}");
    assert!(text.contains("parse"), "{text}");
    let code = rendered
        .lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .find(|span| span.content.contains("parse"));
    let code = code.expect("inline code");
    assert!(
        code.style
            .add_modifier
            .contains(ratatui::style::Modifier::BOLD)
    );
}

#[test]
fn a_summary_fits_a_narrow_terminal_and_a_wider_one() {
    let _pins = pin_codex();
    let app = work_turn();
    for width in [40u16, 100] {
        let (rows, buffer) = screen_at(&app, width, 20);
        let screen = rows.join("\n");
        assert!(screen.contains("▸ read 1 file"), "{width}: {screen}");
        assert!(
            rows.iter().all(|row| row.width() <= width as usize),
            "{width}: {screen}"
        );
        assert_eq!(buffer.area.width, width);
    }
}

/// A resize is a new frame of the same conversation: the summary survives,
/// and the buffer's size is the size it was given.
#[test]
fn a_resize_redraws_the_compact_frame_at_the_new_size() {
    let _pins = pin_codex();
    let app = work_turn();
    let (wide, wide_buf) = screen_at(&app, 100, 30);
    let (narrow, narrow_buf) = screen_at(&app, 44, 16);
    assert_eq!((wide_buf.area.width, wide_buf.area.height), (100, 30));
    assert_eq!((narrow_buf.area.width, narrow_buf.area.height), (44, 16));
    assert_ne!(wide, narrow, "the resize painted the same frame");
    for (label, rows, width) in [("wide", &wide, 100usize), ("narrow", &narrow, 44)] {
        let screen = rows.join("\n");
        assert!(screen.contains("▸ read 1 file"), "{label}: {screen}");
        assert!(
            rows.iter().all(|row| row.width() <= width),
            "{label} overflowed {width}: {screen}"
        );
    }
}

/// White ink disappears on a light terminal. The house palette does not use it.
#[test]
fn the_house_palette_reads_on_a_light_terminal() {
    let theme = theme::load("minimal").expect("minimal");
    for token in theme::Token::ALL {
        assert_ne!(
            theme.declared(token),
            Color::White,
            "{} is white",
            token.key()
        );
    }
    let _pin = theme::pin(std::sync::Arc::new(theme));
    let (_, buffer) = screen_at(&work_turn(), 80, 24);
    for color in buffer_colors(&buffer) {
        assert_ne!(color, Color::White, "a cell painted white");
    }
}

/// A small word change is bold and underlined, and the row itself is not filled.
#[test]
fn a_diff_marks_the_changed_word_without_a_fill() {
    use crate::agent::transcript::{ToolItem, ToolItemOutput, ToolTiming};
    use ratatui::style::Modifier;
    let tool = ToolItem {
        name: "edit_file".to_string(),
        args: serde_json::json!({
            "path": "src/x.rs",
            "old_string": "let a = 1;",
            "new_string": "let a = 2;",
        }),
        call_id: String::new(),
        output: Some(ToolItemOutput {
            content: "Edited src/x.rs (line 1)".to_string(),
            is_error: false,
        }),
        progress: String::new(),
        timing: ToolTiming::default(),
    };
    let lines = tool_card_lines(&tool, false, 0, 80);
    let marked = lines.iter().any(|line| {
        line.spans.iter().any(|span| {
            span.style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
                && matches!(span.style.bg, Some(Color::Reset) | None)
        })
    });
    assert!(marked, "the changed digit should be underlined: {lines:?}");
}

#[test]
fn the_shortcuts_panel_cuts_nothing_at_any_width() {
    let app = App::new(crate::config::Config::default());
    for width in [30, 60, 80, 100, 120] {
        let lines = flats(&overlay::keys_lines(&app, width));
        let text = lines.join("\n");
        for key in [
            "ctrl + c to interrupt, twice to quit",
            "ctrl + f to search the transcript",
        ] {
            assert!(text.contains(key), "{key} cut at {width}:\n{text}");
        }
        assert!(
            lines
                .iter()
                .all(|l| l.trim_end().chars().count() <= width.max(40)),
            "{width}: {lines:?}"
        );
    }
}

#[test]
fn the_shortcuts_panel_is_three_columns_and_shows_a_rebound_key() {
    let mut app = App::new(crate::config::Config::default());
    let lines = flats(&overlay::keys_lines(&app, 120));
    assert_eq!(lines.len(), 5);
    assert!(lines[0].starts_with("  / for commands"), "{lines:?}");
    // three columns: two more entries start further right on the same row
    let col = |row: &str| row.match_indices("  ").count();
    assert!(lines.iter().all(|l| col(l) >= 2), "{lines:?}");
    assert!(lines[4].contains("ctrl + p to switch model"));
    app.keymap.add_json(
        r#"{"bindings":[{"context":"Chat","bindings":{"alt+m":"chat:modelPicker"}}]}"#,
        "test",
    );
    let lines = flats(&overlay::keys_lines(&app, 120));
    assert!(lines[4].contains("alt + m to switch model"), "{lines:?}");
}

/// Thirty finished turns: a 300-line answer, an open tool card and a
/// folded one each, about 10,000 rows.
fn long_session() -> App {
    use crate::agent::AgentEvent;
    use crate::tools::ToolOutput;

    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    let count: String = (1..=300).map(|i| format!("line {i}\n")).collect();
    let long: String = (1..=80).map(|i| format!("out {i}\n")).collect();
    for turn in 0..30 {
        app.transcript
            .user(format!("give me count {turn}"), Vec::new());
        app.handle_agent_event(AgentEvent::TextDelta(count.clone()));
        for output in ["ok", long.as_str()] {
            app.handle_agent_event(AgentEvent::ToolStarted {
                name: "execute".to_string(),
                args: serde_json::json!({ "command": "ls" }),
            });
            app.handle_agent_event(AgentEvent::ToolFinished {
                name: "execute".to_string(),
                output: ToolOutput::ok(output),
            });
        }
        app.handle_agent_event(AgentEvent::TextDelta(format!("done {turn}")));
        app.transcript.commit();
    }
    app
}

fn laid_out(app: &App) -> u64 {
    app.rows.borrow().laid_out
}

/// A frame lays out only items that changed, so a keystroke under a long
/// session does not cost time in proportion to its length: a second frame of
/// the same session lays out nothing, scrolled or not, under every skin, and
/// draws exactly what a cold cache draws.
#[test]
fn a_frame_lays_out_only_what_changed() {
    use crate::tui::skin::Skin;
    {
        let skin = Skin::Codex;
        let _theme = theme::pin(theme::minimal());
        let fresh = || {
            let mut app = long_session();
            app.transcript.set_compact(false);
            app
        };
        let mut app = fresh();
        let first = render(&app);
        let all = laid_out(&app);
        assert!(all >= 120, "{skin:?}: {all} items laid out");
        assert_eq!(render(&app), first, "{skin:?}");
        assert_eq!(laid_out(&app), all, "{skin:?}: a still frame laid rows out");

        app.transcript.scroll_pages(40);
        let scrolled = render(&app);
        assert_ne!(scrolled, first, "{skin:?}");
        assert_eq!(laid_out(&app), all, "{skin:?}: scrolling laid rows out");
        let mut cold = fresh();
        render(&cold);
        cold.transcript.scroll_pages(40);
        assert_eq!(
            render(&cold),
            scrolled,
            "{skin:?}: cached rows drew differently"
        );

        // One new item is one item laid out.
        app.transcript.scroll_to_bottom();
        app.notice("one more");
        let last = render(&app);
        assert_eq!(laid_out(&app), all + 1, "{skin:?}");
        assert!(last.iter().any(|row| row.contains("one more")), "{skin:?}");

        // A fold changes that card alone; a new width changes everything.
        let card = app
            .card_hits
            .borrow()
            .first()
            .map(|(_, index)| *index)
            .expect("a card on screen");
        app.transcript.toggle(card);
        render(&app);
        assert_eq!(laid_out(&app), all + 2, "{skin:?}");
    }
}

#[test]
fn both_frames_draw_the_keys_panel() {
    // Only the house frame drew the overlays, so `?` in codex or grok opened
    // a panel nobody could see.
    {
        let skin = crate::tui::skin::Skin::Codex;
        let _pinned = theme::pin(theme::minimal());
        let mut app = App::new(crate::config::Config::default());
        app.welcome_dismissed = true;
        app.keys_help = true;
        let (rows, _) = screen_at(&app, 100, 30);
        assert!(
            rows.iter().any(|row| row.contains("for background output")),
            "{}: {rows:#?}",
            skin.key()
        );
    }
}

#[test]
fn search_scrolls_to_the_match_and_steps_between_matches() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let _pinned = theme::pin(theme::minimal());
    let mut app = App::new(crate::config::Config::default());
    app.welcome_dismissed = true;
    let long: Vec<String> = (1..=60)
        .map(|i| format!("Paragraph {i} of a long answer."))
        .collect();
    app.transcript.assistant(long.join("\n\n"));
    app.transcript.assistant(long.join("\n\n"));
    let key = |app: &mut App, code: KeyCode, modifiers: KeyModifiers| {
        app.handle_key(KeyEvent::new(code, modifiers))
            .expect("key handled");
    };
    let shown = |app: &App| {
        let (rows, buffer) = screen_at(app, 100, 30);
        let row = rows.iter().position(|row| row.contains("Paragraph 7 "));
        (rows, buffer, row)
    };
    assert_eq!(shown(&app).2, None, "the view starts at the tail");

    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    for c in "paragraph 7 ".chars() {
        key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    let (rows, buffer, row) = shown(&app);
    let row = row.expect("the newest match is on screen");
    assert!(rows.iter().any(|row| row.contains("1 of 2")), "{rows:#?}");
    let col = rows[row].find("Paragraph 7 ").expect("match") as u16;
    let lit = |x: u16| {
        buffer
            .cell(Position::new(x, row as u16))
            .unwrap()
            .modifier
            .contains(Modifier::REVERSED)
    };
    assert!(
        (col..col + 12).all(lit),
        "the match is marked: {}",
        rows[row]
    );
    assert!(!lit(col + 12), "and only the match");

    key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    let (rows, _, older) = shown(&app);
    assert!(rows.iter().any(|row| row.contains("2 of 2")), "{rows:#?}");
    assert!(older.is_some(), "the older match is on screen");
    key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert!(shown(&app).0.iter().any(|row| row.contains("2 of 2")));

    // Esc goes back to where the search started; Enter stays at the match.
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(shown(&app).2, None);
    key(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    for c in "Paragraph 7 ".chars() {
        key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    shown(&app);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.find.is_none());
    assert!(shown(&app).2.is_some(), "Enter keeps the match in view");
}

#[test]
fn markdown_links_show_short_and_skip_a_repeated_address() {
    let long = "https://docs.example.com/guide/install/linux/nixos/flakes/home-manager.html";
    let text = render_markdown_at(&format!("[docs]({long})"), 80);
    assert_eq!(
        flats(&text.lines)[0],
        "docs (docs.example.com/guide/install/…/home-manager.html)"
    );
    let text = render_markdown_at("<https://example.com/a>", 80);
    assert_eq!(flats(&text.lines)[0], "https://example.com/a");
    let bare =
        "https://example.com/some_long_path_with_underscores/and/more/parts/here_too?x=1&y=2";
    let text = render_markdown_at(&format!("see {bare} now"), 200);
    assert_eq!(flats(&text.lines)[0], "see example.com/…/here_too… now");
}

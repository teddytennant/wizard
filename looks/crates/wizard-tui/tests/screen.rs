//! The inline screen through a real terminal emulator: what lands in the scrollback, what the
//! live region redraws, and that nothing is left behind when it shrinks.

use ratatui::style::Style;
use wizard_tui::screen::Screen;
use wizard_tui::text::{Encoding, Line};

fn line(s: &str) -> Line {
    Line::from_str(s, Style::default())
}

fn lines(v: &[&str]) -> Vec<Line> {
    v.iter().map(|s| line(s)).collect()
}

/// Every row of the emulator, scrollback first, trailing blanks trimmed. vt100 can only show a
/// scrollback offset up to the screen height, so the history is read a screenful at a time.
fn all_rows(p: &mut vt100::Parser) -> Vec<String> {
    let (rows, _) = p.screen().size();
    let rows = rows as usize;
    p.set_scrollback(100_000);
    let back = p.screen().scrollback();
    let mut out = Vec::new();
    // walk the history from its oldest row: an offset of `k` shows the `k` newest history
    // rows at the top, so the oldest ones are only reachable when `back <= rows`
    assert!(
        back <= rows,
        "test screen too short to read {back} rows of history"
    );
    if back > 0 {
        p.set_scrollback(back);
        out.extend(p.screen().rows(0, 200).take(back));
    }
    p.set_scrollback(0);
    out.extend(p.screen().rows(0, 200).take(rows));
    while out.last().is_some_and(|r| r.trim().is_empty()) {
        out.pop();
    }
    out.into_iter().map(|r| r.trim_end().to_string()).collect()
}

#[test]
fn commits_go_above_the_live_region_and_stay() {
    let mut p = vt100::Parser::new(10, 40, 100);
    let mut s = Screen::new(40, 10, Encoding::default());
    p.process(
        s.frame(&[], &lines(&["status", "> draft"]), Some((1, 7)))
            .as_bytes(),
    );
    p.process(
        s.frame(
            &lines(&["one", "two"]),
            &lines(&["status", "> draft"]),
            Some((1, 7)),
        )
        .as_bytes(),
    );
    p.process(
        s.frame(
            &lines(&["three"]),
            &lines(&["status 2", "> draft"]),
            Some((1, 7)),
        )
        .as_bytes(),
    );
    assert_eq!(
        all_rows(&mut p),
        ["one", "two", "three", "status 2", "> draft"]
    );
    assert_eq!(p.screen().cursor_position(), (4, 7));
}

#[test]
fn a_shrinking_live_region_leaves_nothing_behind() {
    let mut p = vt100::Parser::new(10, 40, 100);
    let mut s = Screen::new(40, 10, Encoding::default());
    p.process(
        s.frame(&[], &lines(&["a", "b", "c", "d", "> x"]), Some((4, 3)))
            .as_bytes(),
    );
    p.process(s.frame(&[], &lines(&["a", "> x"]), Some((1, 3))).as_bytes());
    assert_eq!(all_rows(&mut p), ["a", "> x"]);
}

#[test]
fn an_unchanged_frame_writes_nothing() {
    let mut s = Screen::new(40, 10, Encoding::default());
    let live = lines(&["status", "> x"]);
    assert!(!s.frame(&[], &live, Some((1, 3))).is_empty());
    assert!(s.frame(&[], &live, Some((1, 3))).is_empty());
}

#[test]
fn many_commits_scroll_into_the_history() {
    let mut p = vt100::Parser::new(30, 30, 500);
    let mut s = Screen::new(30, 30, Encoding::default());
    for i in 0..50 {
        let c = vec![line(&format!("row {i}"))];
        p.process(
            s.frame(&c, &lines(&["status", "> x"]), Some((1, 3)))
                .as_bytes(),
        );
    }
    let rows = all_rows(&mut p);
    let want: Vec<String> = (0..50)
        .map(|i| format!("row {i}"))
        .chain(["status".into(), "> x".into()])
        .collect();
    assert_eq!(rows, want);
}

#[test]
fn a_live_region_taller_than_the_screen_keeps_its_bottom() {
    let mut p = vt100::Parser::new(5, 30, 100);
    let mut s = Screen::new(30, 5, Encoding::default());
    let live: Vec<Line> = (0..9).map(|i| line(&format!("live {i}"))).collect();
    p.process(s.frame(&[], &live, Some((8, 0))).as_bytes());
    p.process(s.frame(&[], &live, Some((8, 0))).as_bytes());
    let screen: Vec<String> = p
        .screen()
        .rows(0, 30)
        .map(|r| r.trim_end().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    assert_eq!(screen.last().map(String::as_str), Some("live 8"));
    // redrawing twice did not stack copies of the region into the history
    let rows = all_rows(&mut p);
    assert_eq!(
        rows.iter().filter(|r| r.as_str() == "live 8").count(),
        1,
        "{rows:?}"
    );
}

#[test]
fn rows_never_touch_the_last_column() {
    let mut s = Screen::new(10, 5, Encoding::default());
    let mut p = vt100::Parser::new(5, 10, 10);
    p.process(s.frame(&[], &lines(&["0123456789abc"]), None).as_bytes());
    let row = p.screen().rows(0, 10).next().unwrap();
    assert_eq!(row.trim_end(), "01234567…");
}

#[test]
fn clearing_leaves_the_cursor_where_the_region_began() {
    let mut p = vt100::Parser::new(10, 40, 100);
    let mut s = Screen::new(40, 10, Encoding::default());
    p.process(
        s.frame(&lines(&["kept"]), &lines(&["status", "> x"]), Some((1, 3)))
            .as_bytes(),
    );
    p.process(s.clear().as_bytes());
    p.process(b"$ ");
    assert_eq!(all_rows(&mut p), ["kept", "$"]);
}

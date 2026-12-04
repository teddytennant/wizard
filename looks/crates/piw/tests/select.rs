//! Selecting transcript text with the mouse.

mod common;

use common::Harness;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use piw::app::Deferred;
use ratatui::style::Modifier;

fn mouse(h: &mut Harness, kind: MouseEventKind, x: u16, y: u16) {
    h.app.on_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
}

fn drag(h: &mut Harness, from: (u16, u16), to: (u16, u16)) {
    mouse(h, MouseEventKind::Down(MouseButton::Left), from.0, from.1);
    mouse(h, MouseEventKind::Drag(MouseButton::Left), to.0, to.1);
    mouse(h, MouseEventKind::Up(MouseButton::Left), to.0, to.1);
}

fn copied(h: &mut Harness) -> Option<String> {
    h.app.pending.drain(..).find_map(|d| match d {
        Deferred::Copy(t) => Some(t),
        _ => None,
    })
}

const ANSWER: &str = "The quick brown fox jumps over the lazy dog while the five boxing wizards \
jump quickly and pack my box with five dozen liquor jugs.";

#[test]
fn a_drag_over_a_wrapped_answer_copies_it_as_written() {
    let mut h = Harness::new(40, 24);
    h.turn("go", ANSWER);
    let screen = h.render().plain();
    let rows: Vec<&str> = screen.lines().collect();
    let first = rows.iter().position(|l| l.contains("The quick")).unwrap();
    let last = rows
        .iter()
        .position(|l| l.contains("liquor jugs."))
        .unwrap();
    assert!(last > first + 1, "the answer wraps:\n{screen}");
    drag(&mut h, (0, first as u16), (39, last as u16));
    assert_eq!(copied(&mut h).as_deref(), Some(ANSWER));
    // the selection is drawn, and a key drops it
    let t = h.render();
    assert!(t.buffer()[(5, first as u16)]
        .modifier
        .contains(Modifier::REVERSED));
    h.press(crossterm::event::KeyCode::Char('x'));
    assert!(!h.render().buffer()[(5, first as u16)]
        .modifier
        .contains(Modifier::REVERSED));
}

#[test]
fn a_click_selects_nothing_and_the_wheel_still_scrolls() {
    let mut h = Harness::new(40, 12);
    h.turn("go", &ANSWER.repeat(6));
    h.render();
    let before = h.app.scroll.top();
    assert!(before > 0);
    mouse(&mut h, MouseEventKind::ScrollUp, 3, 3);
    assert!(h.app.scroll.top() < before);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), 3, 3);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), 3, 3);
    assert_eq!(copied(&mut h), None);
}

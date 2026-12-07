//! Selecting transcript text with the mouse.

mod common;

use agent_core::{Event, StopReason};
use common::Harness;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

fn mouse(h: &mut Harness, kind: MouseEventKind, x: u16, y: u16) -> Option<String> {
    h.app.on_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

const ANSWER: &str = "The quick brown fox jumps over the lazy dog while the five boxing wizards \
jump quickly and pack my box with five dozen liquor jugs.";

fn answered(w: u16, h: u16, text: &str) -> Harness {
    let mut hn = Harness::new("static-120x40.jsonl", w, h);
    hn.app.size = (w, h);
    hn.event(Event::TurnStart);
    hn.event(Event::TextDelta(text.into()));
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    hn
}

#[test]
fn a_drag_over_a_wrapped_answer_copies_it_as_written() {
    let mut h = answered(40, 30, ANSWER);
    let screen = h.render().plain();
    let rows: Vec<&str> = screen.lines().collect();
    let first = rows.iter().position(|l| l.contains("The quick")).unwrap();
    let last = rows
        .iter()
        .position(|l| l.contains("liquor jugs."))
        .unwrap();
    assert!(last > first + 1, "the answer wraps:\n{screen}");
    mouse(
        &mut h,
        MouseEventKind::Down(MouseButton::Left),
        2,
        first as u16,
    );
    mouse(
        &mut h,
        MouseEventKind::Drag(MouseButton::Left),
        39,
        last as u16,
    );
    let got = mouse(
        &mut h,
        MouseEventKind::Up(MouseButton::Left),
        39,
        last as u16,
    );
    assert_eq!(got.as_deref(), Some(ANSWER));
    let t = h.render();
    assert!(t.buffer()[(10, first as u16)]
        .modifier
        .contains(ratatui::style::Modifier::REVERSED));
    // a key drops it
    h.press(crossterm::event::KeyCode::Char('x'));
    assert!(!h.render().buffer()[(10, first as u16)]
        .modifier
        .contains(ratatui::style::Modifier::REVERSED));
}

#[test]
fn a_click_selects_nothing_and_the_wheel_still_scrolls() {
    let mut h = answered(40, 12, &ANSWER.repeat(6));
    h.render();
    mouse(&mut h, MouseEventKind::ScrollUp, 3, 3);
    assert!(h.app.scroll > 0);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), 3, 3);
    assert_eq!(
        mouse(&mut h, MouseEventKind::Up(MouseButton::Left), 3, 3),
        None
    );
}

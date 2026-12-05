//! A command's reply that arrives during a turn: a panel over the composer, not a transcript row.

mod common;

use agent_core::{DuringTurn, Event, NoticeLevel, Request, SlashCommand, StopReason};
use common::Harness;
use crossterm::event::KeyCode;

const USAGE: &str = "plan limits\n5h window 12%\nweek 40%";

fn with_usage(h: &mut Harness) {
    h.event(Event::Commands(vec![SlashCommand {
        name: "usage".into(),
        during_turn: DuringTurn::Now,
        ..Default::default()
    }]));
}

fn usage_beside_a_turn(h: &mut Harness) {
    with_usage(h);
    h.app.send_prompt("go".into());
    h.event(Event::TurnStart);
    h.event(Event::TextDelta("streaming".into()));
    h.sent();
    h.type_str("/usage");
    h.press(KeyCode::Enter);
    assert!(matches!(h.sent().as_slice(), [Request::Prompt(p)] if p == "/usage"));
    h.event(Event::Notice {
        level: NoticeLevel::Info,
        text: USAGE.into(),
    });
}

#[test]
fn a_reply_that_comes_during_a_turn_opens_a_panel() {
    let mut h = Harness::new(120, 36);
    usage_beside_a_turn(&mut h);
    h.event(Event::TextDelta(" and more".into()));
    let t = h.text();
    assert!(
        t.contains("5h window 12%") && t.contains("Esc to close"),
        "{t}"
    );
}

#[test]
fn escape_closes_the_panel_and_the_turn_goes_on() {
    let mut h = Harness::new(120, 36);
    usage_beside_a_turn(&mut h);
    h.press(KeyCode::Esc);
    assert!(!h.text().contains("5h window"));
    assert!(h.sent().is_empty(), "esc sends nothing");
    assert!(h.app.busy());
}

#[test]
fn typing_or_the_turn_ending_closes_the_panel() {
    let mut h = Harness::new(120, 36);
    usage_beside_a_turn(&mut h);
    h.type_str("x");
    assert!(!h.text().contains("5h window"));
    let mut h = Harness::new(120, 36);
    usage_beside_a_turn(&mut h);
    h.event(Event::TurnEnd(StopReason::EndTurn));
    assert!(!h.text().contains("5h window"));
}

#[test]
fn outside_a_turn_the_reply_goes_in_the_transcript() {
    let mut h = Harness::new(120, 36);
    with_usage(&mut h);
    h.type_str("/usage");
    h.press(KeyCode::Enter);
    h.event(Event::Notice {
        level: NoticeLevel::Info,
        text: USAGE.into(),
    });
    let t = h.text();
    assert!(
        t.contains("5h window 12%") && !t.contains("Esc to close"),
        "{t}"
    );
}

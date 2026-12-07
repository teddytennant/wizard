//! Wizard's permission request. grok has no dialog for one, so it is one line over the foot of the transcript.

mod common;

use agent_core::ask::Asks;
use agent_core::quiet::Quiet;
use agent_core::{Event, PermissionRequest, Request, StopReason};
use common::*;
use crossterm::event::KeyCode;

const LINE: &str = "? run rm -rf build && echo removed  y/1 allow · n/2 deny";

fn rm_rf() -> Event {
    Event::Permission(PermissionRequest {
        id: "ask-1".into(),
        tool: "execute".into(),
        title: "rm -rf build && echo removed".into(),
        ..Default::default()
    })
}

fn refusals(h: &mut Harness) -> usize {
    let no = |r: &Request| matches!(r, Request::Decide { id, allow: false, .. } if id == "ask-1");
    h.sent().iter().filter(|r| no(r)).count()
}

#[test]
fn a_destructive_command_asks_and_a_no_goes_back_to_wizard() {
    let mut h = Harness::new(100, 30);
    h.app.asks = Asks::new(Quiet::new(std::time::Duration::ZERO));
    h.event(Event::TurnStart);
    h.event(rm_rf());
    let text = h.text();
    assert!(text.contains(LINE), "{text}");

    // what is typed or pasted at the prompt answers it or goes nowhere
    h.press(KeyCode::Char('x'));
    h.press(KeyCode::Enter);
    h.app.on_paste("pasted-words");
    assert!(h.sent().is_empty());
    assert!(!h.text().contains("pasted-words"));

    h.press(KeyCode::Char('n'));
    assert_eq!(refusals(&mut h), 1);
    let text = h.text();
    assert!(!text.contains("? run rm -rf"), "{text}");
}

#[test]
fn a_key_that_arrives_with_the_prompt_does_not_answer_it() {
    let mut h = Harness::new(100, 30);
    h.event(Event::TurnStart);
    h.event(rm_rf());
    h.press(KeyCode::Char('y'));
    assert!(h.sent().is_empty(), "typed through the prompt as it opened");
    assert!(h.text().contains(LINE));
    h.press(KeyCode::Esc);
    assert_eq!(refusals(&mut h), 1, "esc refuses at once");
}

#[test]
fn the_end_of_the_turn_takes_the_prompt_down() {
    let mut h = Harness::new(100, 30);
    h.event(Event::TurnStart);
    h.event(rm_rf());
    h.event(Event::TurnEnd(StopReason::Cancelled));
    assert!(!h.text().contains("? run rm -rf"));
    assert!(!h.app.asks.open());
}

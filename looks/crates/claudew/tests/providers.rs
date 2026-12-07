//! `/provider` opens a picker: switch, add and remove by keyboard.

mod common;

use agent_core::{Event, NoticeLevel, Request, StopReason};
use common::Harness;
use crossterm::event::KeyCode;

const LIST: &str = "configured providers:\n- xai (xaioauth) grok-4.7 @ https://api.x.ai/v1 \u{b7} signed out: wizard --login xai\n- claude (anthropic) sonnet @ https://api.anthropic.com \u{b7} ready (current)\n";
const MENU: &str = "providers to add:\n- openai \u{b7} OpenAI \u{b7} key\n- url \u{b7} OpenAI-compatible server \u{b7} url\n";

fn prompt(text: &str) -> Vec<Request> {
    vec![Request::Prompt(text.into())]
}

/// What wizard does with a command: one notice, then the turn ends.
fn answer(h: &mut Harness, text: &str) {
    h.event(Event::TurnStart);
    h.event(Event::Notice {
        level: NoticeLevel::Info,
        text: text.into(),
    });
    h.event(Event::TurnEnd(StopReason::EndTurn));
}

#[test]
fn the_provider_picker_switches_adds_and_removes_by_keyboard() {
    let mut h = Harness::new("static-120x40.jsonl", 120, 40);
    h.type_str("/provider");
    h.press(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider"));
    answer(&mut h, LIST);
    let t = h.render().plain();
    assert!(
        t.contains("claude") && t.contains("+ add a provider"),
        "{t}"
    );

    h.press(KeyCode::Up);
    h.press(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider use xai"));
    answer(&mut h, "switched to xai");
    assert!(!h.app.providers.showing());

    h.type_str("/providers");
    h.press(KeyCode::Enter);
    h.sent();
    answer(&mut h, LIST);
    h.press(KeyCode::Down);
    h.press(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider add"));
    answer(&mut h, MENU);
    h.press(KeyCode::Enter);
    h.type_str("sk-test");
    assert!(
        !h.render().plain().contains("sk-test"),
        "a key shows as dots"
    );
    h.press(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider add openai sk-test"));
    answer(&mut h, "added openai");
    // no model list yet: enter keeps the default
    h.press(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider"));
    answer(&mut h, LIST);

    h.press(KeyCode::Up);
    h.press(KeyCode::Delete);
    assert!(h.sent().is_empty());
    h.press(KeyCode::Delete);
    assert_eq!(h.sent(), prompt("/provider remove xai"));
    answer(&mut h, "removed xai");
    h.press(KeyCode::Esc);
    assert!(!h.app.providers.showing());
}

#[test]
fn provider_commands_with_arguments_still_go_to_wizard() {
    let mut h = Harness::new("static-120x40.jsonl", 120, 40);
    h.type_str("/provider use xai");
    h.press(KeyCode::Enter);
    assert!(!h.app.providers.showing());
    assert_eq!(h.sent(), prompt("/provider use xai"));
}

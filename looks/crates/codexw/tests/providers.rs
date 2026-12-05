//! `/provider` opens a picker in the bottom pane: switch, add and remove by keyboard.

use agent_core::{Config, Event, NoticeLevel, Request, StopReason};
use codexw::testing::{Harness, harness};
use crossterm::event::KeyCode;

const LIST: &str = "configured providers:\n- xai (xaioauth) grok-4.7 @ https://api.x.ai/v1 \u{b7} signed out: wizard --login xai\n- claude (anthropic) sonnet @ https://api.anthropic.com \u{b7} ready (current)\n";
const MENU: &str = "providers to add:\n- openai \u{b7} OpenAI \u{b7} key\n- url \u{b7} OpenAI-compatible server \u{b7} url\n";

fn prompt(text: &str) -> Vec<Request> {
    vec![Request::Prompt(text.into())]
}

fn started() -> Harness {
    let mut h = harness(100, 30, 7);
    h.app.on_backend(Event::Ready {
        session_id: "s1".into(),
        config: Config::default(),
    });
    h.draw();
    h.sent();
    h
}

/// What wizard does with a command: one notice, then the turn ends.
fn answer(h: &mut Harness, text: &str) {
    h.app.on_backend(Event::TurnStart);
    h.app.on_backend(Event::Notice {
        level: NoticeLevel::Info,
        text: text.into(),
    });
    h.app.on_backend(Event::TurnEnd(StopReason::EndTurn));
    h.draw();
}

fn open(h: &mut Harness) {
    h.type_str("/provider");
    h.key(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider"));
    answer(h, LIST);
}

#[test]
fn the_provider_picker_switches_adds_and_removes_by_keyboard() {
    let mut h = started();
    open(&mut h);
    let shown = h.screen.text();
    assert!(
        shown.contains("claude") && shown.contains("+ add a provider"),
        "{shown}"
    );

    h.key(KeyCode::Up);
    h.key(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider use xai"));
    answer(&mut h, "switched to xai");
    assert!(h.app.pane.view.is_none(), "the picker closed");

    open(&mut h);
    h.key(KeyCode::Down);
    h.key(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider add"));
    answer(&mut h, MENU);
    h.key(KeyCode::Enter);
    h.type_str("sk-test");
    h.draw();
    assert!(!h.screen.text().contains("sk-test"), "a key shows as dots");
    h.key(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider add openai sk-test"));
    answer(&mut h, "added openai");
    // no model list yet: enter keeps the default
    h.key(KeyCode::Enter);
    assert_eq!(h.sent(), prompt("/provider"));
    answer(&mut h, LIST);

    h.key(KeyCode::Up);
    h.key(KeyCode::Delete);
    assert!(h.sent().is_empty());
    h.key(KeyCode::Delete);
    assert_eq!(h.sent(), prompt("/provider remove xai"));
    answer(&mut h, "removed xai");
    h.key(KeyCode::Esc);
    assert!(h.app.pane.view.is_none());
}

#[test]
fn provider_commands_with_arguments_still_go_to_wizard() {
    let mut h = started();
    h.type_str("/provider use xai");
    h.key(KeyCode::Enter);
    assert!(h.app.pane.view.is_none());
    assert_eq!(h.sent(), prompt("/provider use xai"));
}

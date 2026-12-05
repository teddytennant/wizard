//! Keys and commands while a turn runs: Ctrl+B, send now, and what a command does beside it.

use agent_core::{DuringTurn, Event, Request, SlashCommand};
use codexw::testing::{Harness, harness};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn running(h: &mut Harness) {
    h.app.submit_prompt("go fake:slow".into());
    h.app.on_backend(Event::TurnStart);
    h.draw();
    h.sent();
}

fn ctrl(h: &mut Harness, code: KeyCode) {
    h.app.on_key(KeyEvent::new(code, KeyModifiers::CONTROL));
}

#[test]
fn ctrl_b_backgrounds_the_running_command_only_during_a_turn() {
    let mut h = harness(100, 30, 0);
    h.sent();
    ctrl(&mut h, KeyCode::Char('b'));
    assert!(h.sent().is_empty(), "idle: ctrl+b is the composer's");
    running(&mut h);
    ctrl(&mut h, KeyCode::Char('b'));
    assert_eq!(h.sent(), vec![Request::Background]);
    h.draw();
    assert!(
        h.screen
            .text()
            .contains("Moving the running command to the background.")
    );
}

#[test]
fn ctrl_enter_steers_the_draft_and_backgrounds_the_command() {
    let mut h = harness(100, 30, 0);
    running(&mut h);
    h.type_str("use the other flag");
    ctrl(&mut h, KeyCode::Enter);
    assert_eq!(
        h.sent(),
        vec![
            Request::Steer("use the other flag".into()),
            Request::Background
        ]
    );
}

#[test]
fn send_now_with_an_empty_draft_steers_the_queued_messages_and_leaves_commands() {
    let mut h = harness(100, 30, 0);
    h.app.on_backend(Event::Commands(vec![SlashCommand {
        name: "compact".into(),
        ..Default::default()
    }]));
    running(&mut h);
    for text in ["first", "/compact", "second"] {
        h.type_str(text);
        h.key(KeyCode::Tab);
    }
    ctrl(&mut h, KeyCode::Char('x'));
    ctrl(&mut h, KeyCode::Char('s'));
    assert_eq!(
        h.sent(),
        vec![
            Request::Steer("first\n\nsecond".into()),
            Request::Background
        ]
    );
    assert_eq!(h.app.pane.queued, ["/compact"]);
}

#[test]
fn a_command_runs_beside_the_turn_when_wizard_says_so_and_waits_when_it_does_not() {
    let mut h = harness(100, 30, 0);
    h.app.on_backend(Event::Commands(vec![
        SlashCommand {
            name: "usage".into(),
            during_turn: DuringTurn::Now,
            ..Default::default()
        },
        SlashCommand {
            name: "compact".into(),
            ..Default::default()
        },
    ]));
    running(&mut h);
    h.type_str("/usage");
    h.key(KeyCode::Enter);
    assert_eq!(h.sent(), vec![Request::Prompt("/usage".into())]);
    h.type_str("/compact");
    h.key(KeyCode::Enter);
    assert!(h.sent().is_empty());
    assert_eq!(h.app.pane.queued, ["/compact"]);
    // when the turn ends the queued command goes
    h.app
        .on_backend(Event::TurnEnd(agent_core::StopReason::EndTurn));
    assert_eq!(h.sent(), vec![Request::Prompt("/compact".into())]);
}

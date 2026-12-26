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

/// Ten lines of a command whose call returned while it went on, as the backend hands it over.
fn moved_command() -> agent_core::ToolCall {
    let lines: String = (1..=10).map(|i| format!("compiled crate {i}\n")).collect();
    let note = "[still running after 3s; moved to background task #1. Output above is what it \
                had produced by then. task_kill(1) stops it.]";
    agent_core::ToolCall {
        id: "moved".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "make".into(),
        input: serde_json::json!({"command": "make"}),
        status: agent_core::ToolStatus::Completed,
        output: Some(agent_core::command_said(&format!("{lines}{note}"))),
        diff: None,
        parent_id: None,
    }
}

#[test]
fn a_moved_command_is_not_said_to_have_run() {
    let mut h = harness(100, 40, 0);
    running(&mut h);
    h.app.on_backend(Event::Tool(agent_core::ToolCall {
        status: agent_core::ToolStatus::Running,
        output: None,
        ..moved_command()
    }));
    h.app.on_backend(Event::Tool(moved_command()));
    h.app
        .on_backend(Event::TurnEnd(agent_core::StopReason::EndTurn));
    h.draw();
    let screen = h.screen.text();
    assert!(screen.contains("In background as task 1: make"), "{screen}");
    assert!(!screen.contains("Ran make"), "{screen}");
}

/// The message after `wizard acp` died was shown as sent, and nothing came of it.
#[test]
fn after_wizard_dies_a_message_stays_in_the_composer() {
    let mut h = harness(100, 30, 0);
    running(&mut h);
    h.type_str("queued");
    h.key(KeyCode::Tab);
    h.app
        .on_backend(Event::Fatal("wizard acp exited (exit status: 1)".into()));
    h.draw();
    let screen = h.screen.text();
    assert!(screen.contains("wizard is not running"), "{screen}");
    h.sent();
    h.key(KeyCode::Enter);
    h.draw();
    assert!(h.sent().is_empty());
    let screen = h.screen.text();
    assert!(screen.contains("› queued"), "{screen}");
    assert_eq!(
        screen.matches("wizard is not running").count(),
        2,
        "{screen}"
    );
}

#[test]
fn quitting_over_a_background_command_warns_first() {
    let mut h = harness(100, 30, 0);
    h.app.on_backend(Event::Usage(agent_core::Usage {
        background_tasks: 1,
        ..Default::default()
    }));
    ctrl(&mut h, KeyCode::Char('d'));
    assert!(!h.app.should_exit);
    ctrl(&mut h, KeyCode::Char('d'));
    assert!(h.app.should_exit);
}

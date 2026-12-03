//! The composer's readline keys, pastes, Ctrl-C on a draft and `!` commands.

use super::*;

const ALT: KeyModifiers = KeyModifiers::ALT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;

/// An app holding `text` with the caret at its end.
fn typed(text: &str) -> App {
    let mut app = app();
    type_str(&mut app, text);
    app
}

#[test]
fn alt_b_and_alt_f_move_by_word() {
    let mut app = typed("alpha beta gamma");
    press_mod(&mut app, KeyCode::Char('b'), ALT);
    type_str(&mut app, "Z");
    assert_eq!(app.input, "alpha beta Zgamma");
    press_mod(&mut app, KeyCode::Char('b'), ALT);
    press_mod(&mut app, KeyCode::Char('b'), ALT);
    press_mod(&mut app, KeyCode::Char('f'), ALT);
    type_str(&mut app, "!");
    assert_eq!(app.input, "alpha beta! Zgamma");
}

#[test]
fn ctrl_and_alt_arrows_move_by_word() {
    let mut app = typed("alpha beta");
    press_mod(&mut app, KeyCode::Left, CTRL);
    assert_eq!(app.cursor, 6);
    press_mod(&mut app, KeyCode::Left, ALT);
    assert_eq!(app.cursor, 0);
    press_mod(&mut app, KeyCode::Right, CTRL);
    assert_eq!(app.cursor, 5);
    press_mod(&mut app, KeyCode::Right, ALT);
    assert_eq!(app.cursor, 10);
}

#[test]
fn alt_d_and_alt_backspace_kill_a_word() {
    let mut app = typed("one two-three");
    press_mod(&mut app, KeyCode::Backspace, ALT);
    assert_eq!(app.input, "one two-");
    press_ctrl(&mut app, 'a');
    press_mod(&mut app, KeyCode::Char('d'), ALT);
    assert_eq!(app.input, " two-");
    assert_eq!(app.cursor, 0);
}

#[test]
fn ctrl_y_yanks_what_the_last_kill_took() {
    let mut app = typed("alpha beta gamma");
    press_mod(&mut app, KeyCode::Char('b'), ALT);
    press_ctrl(&mut app, 'k');
    assert_eq!(app.input, "alpha beta ");
    press_ctrl(&mut app, 'a');
    press_ctrl(&mut app, 'y');
    press_ctrl(&mut app, 'y');
    assert_eq!(app.input, "gammagammaalpha beta ");
    press_ctrl(&mut app, 'e');
    press_ctrl(&mut app, 'w');
    press_ctrl(&mut app, 'u');
    assert_eq!(app.input, "");
    press_ctrl(&mut app, 'y');
    assert_eq!(
        app.input, "gammagammaalpha ",
        "Ctrl-U's kill replaced Ctrl-W's"
    );
}

#[test]
fn a_masked_field_is_not_kept_for_yank() {
    let mut app = app();
    app.web_key_backend = Some("brave".into());
    type_str(&mut app, "sk-secret");
    press_ctrl(&mut app, 'u');
    assert!(app.killed.is_empty());
}

#[test]
fn ctrl_j_and_backslash_enter_break_the_line() {
    let mut app = typed("l1");
    assert!(press_ctrl(&mut app, 'j').is_none());
    type_str(&mut app, "l2\\");
    assert!(press(&mut app, KeyCode::Enter).is_none());
    type_str(&mut app, "l3");
    assert_eq!(app.input, "l1\nl2\nl3");
}

#[test]
fn ctrl_c_clears_a_draft_before_it_arms_exit() {
    let mut app = typed("half a thought");
    press_ctrl(&mut app, 'c');
    assert!(app.input.is_empty());
    assert!(!app.ctrl_c_armed && !app.should_quit);
    press_ctrl(&mut app, 'c');
    assert!(app.ctrl_c_armed && !app.should_quit);
    press(&mut app, KeyCode::Up);
    assert_eq!(
        app.input, "half a thought",
        "the cleared draft is in history"
    );
}

#[test]
fn ctrl_c_while_busy_interrupts_before_it_clears() {
    let mut app = typed("next question");
    app.status.busy = true;
    assert!(matches!(
        press_ctrl(&mut app, 'c'),
        Some(AppAction::Interrupt)
    ));
    assert_eq!(app.input, "next question");
    press_ctrl(&mut app, 'c');
    assert!(app.input.is_empty());
    assert!(!app.should_quit);
}

#[test]
fn a_pasted_cr_is_a_line_break() {
    let mut app = app();
    app.handle_paste("first line\rsecond line\r\nthird");
    assert_eq!(app.input, "first line\nsecond line\nthird");
}

#[test]
fn a_long_paste_folds_and_is_sent_whole() {
    let pasted: String = (1..=60).map(|i| format!("row {i}\n")).collect();
    let mut app = typed("look: ");
    app.handle_paste(&pasted);
    assert_eq!(app.input, "look: [Pasted text #1 +60 lines]");
    type_str(&mut app, " thanks");
    let Some(AppAction::Submit(prepared)) = press(&mut app, KeyCode::Enter) else {
        panic!("a prompt is submitted");
    };
    assert_eq!(prepared.text, format!("look: {pasted} thanks"));
    assert!(app.pending_pastes.is_empty());
}

#[test]
fn a_folded_paste_deletes_as_one() {
    let pasted = "x".repeat(3_000);
    let mut app = app();
    app.handle_paste(&pasted);
    assert_eq!(app.input, "[Pasted text #1]");
    press(&mut app, KeyCode::Backspace);
    assert!(app.input.is_empty());
}

#[test]
fn a_bang_runs_a_shell_command_not_a_prompt() {
    let mut app = typed("!ls -a");
    let Some(AppAction::Submit(prepared)) = press(&mut app, KeyCode::Enter) else {
        panic!("the command is submitted");
    };
    assert!(prepared.shell);
    assert_eq!(prepared.text, "ls -a");
    // A bang alone is just a message.
    let mut app = typed("!");
    let Some(AppAction::Submit(prepared)) = press(&mut app, KeyCode::Enter) else {
        panic!("submitted");
    };
    assert!(!prepared.shell);
}

#[test]
fn a_bang_during_a_turn_waits_its_turn() {
    let mut app = typed("!git status");
    app.status.busy = true;
    assert!(press(&mut app, KeyCode::Enter).is_none());
    let queued = app.message_queue.front().expect("queued");
    assert!(queued.shell && queued.text == "git status");
}

#[test]
fn a_bang_command_shows_its_output_in_the_compact_view() {
    let mut app = app();
    app.transcript.set_compact(true);
    app.transcript.user("!ls".to_string(), Vec::new());
    app.handle_agent_event(AgentEvent::ToolStarted {
        name: "execute".to_string(),
        args: serde_json::json!({ "command": "ls" }),
    });
    app.handle_agent_event(AgentEvent::ToolFinished {
        name: "execute".to_string(),
        output: crate::tools::ToolOutput::ok("main.rs"),
    });
    let shown = app.transcript.shown();
    assert!(
        shown
            .iter()
            .any(|(_, item)| matches!(item.as_ref(), TranscriptItem::Tool(_))),
        "the card is drawn, not folded into a summary"
    );
}

#[test]
fn a_resumed_bang_command_reads_as_it_did_live() {
    let mut app = app();
    let record = "<bash-input>ls</bash-input>\n<bash-output>main.rs</bash-output>";
    replay(&mut app, vec![crate::llm::ChatMessage::user(record)]);
    let items: Vec<_> = app.transcript.iter().collect();
    assert!(
        matches!(items.as_slice(), [TranscriptItem::User { text, .. }, TranscriptItem::Tool(tool)]
            if text == "!ls" && tool.output.as_ref().is_some_and(|o| o.content == "main.rs")),
        "{items:?}"
    );
}

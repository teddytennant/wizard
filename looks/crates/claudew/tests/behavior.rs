//! Keys and backend events that change state rather than pixels.

mod common;

use agent_core::{Event, NoticeLevel, Request, StopReason};
use claudew::app::{Block, Dialog};
use common::Harness;
use crossterm::event::KeyCode;

/// The Claude data replay with wizard's own two modes in place of the permission modes it
/// carries, for the tests of the mode steps themselves. The permission cycle has its own test.
fn harness() -> Harness {
    let mut hn = Harness::new("static-120x40.jsonl", 120, 40);
    hn.app.cfg.modes = vec!["manual".into(), "accept edits".into()];
    hn.app.cfg.permission_mode.clear();
    hn.app.cfg.permission_modes.clear();
    hn
}

fn plan_answer(hn: &mut common::Harness, text: &str) {
    for ev in [
        Event::TurnStart,
        Event::Notice {
            level: NoticeLevel::Info,
            text: text.into(),
        },
        Event::TurnEnd(StopReason::EndTurn),
    ] {
        hn.event(ev);
    }
}

fn mode_confirmed(hn: &mut common::Harness, mode: &str) {
    let mut cfg = hn.app.cfg.clone();
    cfg.mode = mode.into();
    hn.event(Event::ConfigChanged(cfg));
}

#[test]
fn shift_tab_walks_the_modes_then_plan_and_leaves_no_trace() {
    let mut hn = harness();
    hn.press(KeyCode::BackTab);
    assert_eq!(hn.sent(), [Request::SetMode("accept edits".into())]);
    hn.press(KeyCode::BackTab);
    assert!(
        hn.sent().is_empty(),
        "the second step waits for wizard's answer"
    );
    assert_eq!(
        hn.app.mode_index(),
        Some(0),
        "the footer waits for wizard to confirm"
    );
    mode_confirmed(&mut hn, "accept edits");
    assert_eq!(hn.sent(), [Request::Prompt("/plan".into())]);
    plan_answer(&mut hn, "plan mode on");
    assert!(hn.app.plan);
    assert!(hn.app.blocks.is_empty(), "{:?}", hn.app.blocks);
    assert!(hn.app.busy.is_none());
    hn.press(KeyCode::BackTab);
    assert_eq!(hn.sent(), [Request::Prompt("/plan".into())]);
    plan_answer(&mut hn, "plan mode off");
    assert_eq!(hn.sent(), [Request::SetMode("manual".into())]);
    mode_confirmed(&mut hn, "manual");
    assert_eq!(hn.app.mode_index(), Some(0));
    assert!(hn.app.blocks.is_empty(), "{:?}", hn.app.blocks);
}

#[test]
fn a_refused_mode_change_is_retried_once_the_turn_ends() {
    let mut hn = harness();
    hn.press(KeyCode::BackTab);
    assert_eq!(hn.sent(), [Request::SetMode("accept edits".into())]);
    hn.event(Event::Notice {
        level: NoticeLevel::Info,
        text: "Options can only be changed between turns.".into(),
    });
    assert!(hn.app.blocks.is_empty(), "wizard's refusal is not printed");
    hn.event(Event::TurnStart);
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(hn.sent(), [Request::SetMode("accept edits".into())]);
    assert_eq!(hn.app.mode_index(), Some(0));
    mode_confirmed(&mut hn, "accept edits");
    assert_eq!(hn.app.mode_index(), Some(1));
}

#[test]
fn a_prompt_queued_behind_a_mode_change_waits_for_it() {
    let mut hn = harness();
    hn.type_str("first");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.press(KeyCode::BackTab);
    hn.type_str("second");
    hn.press(KeyCode::Enter);
    hn.sent();
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(
        hn.sent(),
        [Request::SetMode("accept edits".into())],
        "the mode change goes first, and the prompt waits"
    );
    mode_confirmed(&mut hn, "accept edits");
    assert_eq!(hn.sent(), [Request::Prompt("second".into())]);
}

#[test]
fn plan_mode_is_never_entered_on_chat() {
    let mut hn = harness();
    hn.app.cfg.modes = vec!["genie".into(), "sovereign".into(), "chat".into()];
    hn.app.cfg.mode = "chat".into();
    hn.press(KeyCode::BackTab);
    assert_eq!(hn.sent(), [Request::SetMode("genie".into())]);
    mode_confirmed(&mut hn, "genie");
    assert_eq!(hn.sent(), [Request::Prompt("/plan".into())]);
}

#[test]
fn up_steps_through_history_past_slash_entries() {
    let mut hn = harness();
    for p in ["line one", "/help"] {
        hn.app.submit(p.to_string());
        hn.app.dialog = None;
        hn.event(Event::TurnEnd(StopReason::EndTurn));
    }
    hn.press(KeyCode::Up);
    assert_eq!(hn.app.editor.text(), "/help");
    hn.press(KeyCode::Up);
    assert_eq!(hn.app.editor.text(), "line one");
}

#[test]
fn ctrl_c_clears_then_exits_and_the_window_closes() {
    let mut hn = harness();
    hn.type_str("draft");
    hn.ctrl('c');
    assert!(hn.app.editor.is_empty() && !hn.app.quit);
    hn.advance(900);
    hn.ctrl('c');
    assert!(!hn.app.quit, "the first press's window had closed");
    hn.advance(300);
    hn.ctrl('c');
    assert!(hn.app.quit);
}

#[test]
fn escape_twice_quickly_clears_the_prompt() {
    let mut hn = harness();
    hn.type_str("abc");
    hn.press(KeyCode::Esc);
    hn.advance(900);
    hn.press(KeyCode::Esc);
    assert_eq!(
        hn.app.editor.text(),
        "abc",
        "too slow to count as a double press"
    );
    hn.advance(300);
    hn.press(KeyCode::Esc);
    assert!(hn.app.editor.is_empty());
}

#[test]
fn enter_in_the_slash_menu_runs_the_selection() {
    let mut hn = harness();
    hn.type_str("/mo");
    hn.press(KeyCode::Enter);
    assert!(matches!(hn.app.dialog, Some(Dialog::Model { .. })));
    hn.press(KeyCode::Esc);
    assert!(matches!(
        hn.app.blocks.last(),
        Some(Block::Output { text, .. }) if text == "Kept model as Haiku 5.5"
    ));
}

#[test]
fn a_backend_command_goes_out_and_its_answer_hangs_under_it() {
    let mut hn = harness();
    hn.type_str("/compact");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.sent(), [Request::Prompt("/compact".into())]);
    hn.event(Event::TurnStart);
    hn.event(Event::Notice {
        level: NoticeLevel::Info,
        text: "Compacted (ctrl+o to see full summary)".into(),
    });
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    assert!(matches!(
        &hn.app.blocks[..],
        [Block::User { .. }, Block::Output { dim: true, .. }]
    ));
}

#[test]
fn switching_to_another_look_quits_this_one() {
    let mut hn = harness();
    hn.event(Event::Notice {
        level: NoticeLevel::Info,
        text: "saved [ui] skin = \"grok\". Quit this look to switch now.".into(),
    });
    assert!(hn.app.quit);
}

#[test]
fn a_permission_answer_goes_back_with_its_id() {
    let mut hn = Harness::new("turn-120x40.jsonl", 120, 40);
    hn.type_str("go");
    hn.press(KeyCode::Enter);
    hn.play();
    hn.sent();
    hn.type_str("edit it");
    hn.press(KeyCode::Enter);
    hn.play();
    assert!(matches!(hn.app.dialog, Some(Dialog::Permission { .. })));
    hn.press(KeyCode::Char('3'));
    let sent = hn.sent();
    assert!(
        sent.iter()
            .any(|r| matches!(r, Request::Decide { id, allow: false, .. } if id == "p1")),
        "{sent:?}"
    );
}

#[test]
fn the_commands_the_look_answers_are_listed_before_the_backend_is_up() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (mtx, _mrx) = tokio::sync::mpsc::unbounded_channel();
    let app = claudew::app::App::new(Default::default(), tx, mtx);
    let names: Vec<&str> = app.commands.iter().map(|c| c.name.as_str()).collect();
    for name in ["clear", "exit", "help", "model", "quit", "resume"] {
        assert!(names.contains(&name), "{names:?}");
    }
}

/// The menu is wizard's commands in its order, then the shared ones it did not list, and
/// nothing of Claude Code's own.
#[test]
fn the_menu_is_wizards_commands_and_the_shared_set() {
    let mut hn = harness();
    hn.app.commands.retain(|c| !hn.app.custom.contains(&c.name));
    hn.app.custom = vec!["deploy".into()];
    hn.app.commands.push(agent_core::SlashCommand {
        name: "deploy".into(),
        description: "Deploy the project".into(),
        input_hint: String::new(),
        ..Default::default()
    });
    let advertised = ["model", "compact", "status", "btw"].map(|name| agent_core::SlashCommand {
        name: name.into(),
        description: format!("wizard's {name}"),
        input_hint: String::new(),
        ..Default::default()
    });
    hn.event(Event::Commands(advertised.to_vec()));
    let names: Vec<&str> = hn.app.commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "model", "compact", "status", "btw", "deploy", "clear", "exit", "export", "help",
            "quit", "resume", "settings", "config"
        ]
    );
    assert!(
        hn.app.custom.contains(&"deploy".to_string()),
        "the user's own command stays"
    );
    assert_eq!(hn.app.commands[0].description, "wizard's model");
}

/// Names the look used to answer itself, or to alias, now go to wizard as typed.
#[test]
fn claude_codes_own_commands_go_to_wizard() {
    for typed in ["/status", "/new", "/reset", "/continue"] {
        let mut hn = harness();
        hn.app.submit(typed.into());
        assert_eq!(hn.sent(), [Request::Prompt(typed.into())], "{typed}");
        assert_eq!(hn.app.dialog, None, "{typed}");
    }
}

#[test]
fn help_opens_the_help_panel_listing_the_menu() {
    let mut hn = harness();
    hn.event(Event::Commands(vec![agent_core::SlashCommand {
        name: "compact".into(),
        description: "summarize the conversation".into(),
        input_hint: String::new(),
        ..Default::default()
    }]));
    hn.app.submit("/help".into());
    assert!(hn.sent().is_empty());
    assert!(matches!(hn.app.dialog, Some(Dialog::Help { .. })));
    hn.press(KeyCode::Tab);
    let screen = hn.render().plain();
    for name in ["/clear", "/compact", "/quit", "/resume"] {
        assert!(screen.contains(name), "{screen}");
    }
    assert!(!screen.contains("/add-dir"), "{screen}");
}

/// A permission prompt can open under the user's hands. What they were typing must not answer
/// it: its keys count only once it has been on screen for a quiet moment. Esc refuses at once.
#[test]
fn keys_typed_as_a_permission_prompt_opens_do_not_answer_it() {
    let mut hn = Harness::new("turn2-120x40.jsonl", 120, 40);
    hn.app.quiet = agent_core::quiet::Quiet::new(std::time::Duration::from_secs(60));
    hn.type_str("md");
    hn.press(KeyCode::Enter);
    hn.play();
    hn.type_str("git");
    hn.press(KeyCode::Enter);
    hn.play();
    assert!(matches!(hn.app.dialog, Some(Dialog::Permission { .. })));
    hn.sent();
    for code in [KeyCode::Char('1'), KeyCode::Char('2'), KeyCode::Enter] {
        hn.press(code);
    }
    hn.app.on_paste("1\n");
    assert!(
        hn.sent().is_empty(),
        "nothing typed in that moment is an answer"
    );
    assert!(matches!(hn.app.dialog, Some(Dialog::Permission { .. })));

    hn.press(KeyCode::Esc);
    let sent = hn.sent();
    assert!(
        matches!(sent.first(), Some(Request::Decide { allow: false, .. })),
        "{sent:?}"
    );
}

#[test]
fn esc_on_a_permission_prompt_turns_it_down_and_stops_the_turn() {
    let mut hn = Harness::new("turn2-120x40.jsonl", 120, 40);
    hn.type_str("md");
    hn.press(KeyCode::Enter);
    hn.play();
    hn.type_str("git");
    hn.press(KeyCode::Enter);
    hn.play();
    assert!(matches!(hn.app.dialog, Some(Dialog::Permission { .. })));
    hn.sent();
    hn.press(KeyCode::Esc);
    let sent = hn.sent();
    assert!(
        matches!(sent.first(), Some(Request::Decide { allow: false, .. })),
        "{sent:?}"
    );
    assert_eq!(sent.last(), Some(&Request::Cancel));
    hn.event(Event::TurnEnd(StopReason::Cancelled));
    let n = hn.app.blocks.len();
    assert!(matches!(
        &hn.app.blocks[n - 2],
        Block::Output { muted: true, text, .. } if text.starts_with("Interrupted")
    ));
    assert!(matches!(hn.app.blocks[n - 1], Block::TurnEnd { .. }));
}

#[test]
fn tab_on_a_permission_prompt_sends_a_note_with_the_answer() {
    let mut hn = Harness::new("turn2-120x40.jsonl", 120, 40);
    hn.type_str("md");
    hn.press(KeyCode::Enter);
    hn.play();
    hn.type_str("git");
    hn.press(KeyCode::Enter);
    hn.play();
    hn.sent();
    hn.press(KeyCode::Tab);
    hn.type_str("use -b main");
    hn.press(KeyCode::Enter);
    let sent = hn.sent();
    assert!(
        matches!(sent.first(), Some(Request::Decide { allow: true, note, .. }) if note == "use -b main"),
        "{sent:?}"
    );
}

#[test]
fn the_effort_notice_goes_after_ten_seconds_and_a_closed_picker_brings_it_back() {
    let mut hn = harness();
    assert!(hn
        .app
        .notice
        .as_deref()
        .is_some_and(|n| n.contains("/effort")));
    hn.advance(11_000);
    assert_eq!(hn.app.notice, None);
    hn.type_str("hi");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.app.notice, None, "a turn does not bring it back");
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    hn.type_str("/help");
    hn.press(KeyCode::Enter);
    hn.press(KeyCode::Esc);
    assert!(hn.app.notice.is_some(), "closing a panel does");
    hn.advance(11_000);
    assert_eq!(hn.app.notice, None);
}

#[test]
fn the_header_shows_wizards_version() {
    let mut hn = harness();
    let v = common::replay_version();
    assert_eq!(hn.app.wizard_version(), v);
    let screen = hn.render().plain();
    assert!(screen.contains(&format!("Wizard v{v}")), "{screen}");
}

#[test]
fn before_wizard_answers_the_header_names_no_version() {
    let mut hn = harness();
    hn.app.cfg.backend.clear();
    assert_eq!(hn.app.wizard_version(), "");
    let screen = hn.render().plain();
    assert!(
        !screen.contains(&format!("v{}", claudew::app::VERSION)),
        "{screen}"
    );
}

#[test]
fn ctrl_r_finds_an_earlier_prompt() {
    let mut hn = harness();
    for p in ["alpha one", "beta two"] {
        hn.app.submit(p.to_string());
        hn.event(Event::TurnEnd(StopReason::EndTurn));
    }
    hn.ctrl('r');
    hn.type_str("alp");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.app.editor.text(), "alpha one");
}

#[test]
fn completing_a_command_shows_what_it_takes() {
    let mut hn = Harness::new("wizard-120x40.jsonl", 120, 40);
    hn.type_str("/model");
    hn.press(KeyCode::Tab);
    assert_eq!(hn.app.editor.text(), "/model ");
    let screen = hn.render().plain();
    assert!(screen.contains("❯\u{a0}/model  [tag]"), "{screen}");
}

#[test]
fn page_up_shows_the_way_back_down() {
    let mut hn = harness();
    for n in 0..30 {
        hn.app.submit(format!("prompt {n}"));
        hn.event(Event::TurnEnd(StopReason::EndTurn));
    }
    hn.render();
    hn.press(KeyCode::PageUp);
    assert!(hn.render().plain().contains("Jump to bottom (ctrl+End) ↓"));
    hn.key(KeyCode::End, crossterm::event::KeyModifiers::CONTROL);
    assert!(!hn.render().plain().contains("Jump to bottom"));
}

#[test]
fn after_a_fatal_error_nothing_looks_busy_and_the_exits_work() {
    let mut hn = harness();
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.sent();
    hn.event(Event::Fatal("wizard exited".into()));
    assert!(hn.app.busy.is_none());
    let notices: Vec<_> = hn
        .app
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(
        notices.iter().any(|t| t.contains("wizard --resume")),
        "{notices:?}"
    );
    hn.type_str("again");
    hn.press(KeyCode::Enter);
    assert!(hn.sent().is_empty(), "nothing goes to a dead backend");
    assert!(hn.app.busy.is_none());
    hn.type_str("/exit");
    hn.press(KeyCode::Enter);
    assert!(hn.app.quit);
}

#[test]
fn ctrl_c_during_a_turn_stops_it_and_a_second_press_exits() {
    let mut hn = harness();
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.sent();
    hn.ctrl('c');
    assert_eq!(hn.sent(), [Request::Cancel]);
    hn.advance(200);
    hn.ctrl('c');
    assert!(hn.app.quit);
}

#[test]
fn exit_is_not_queued_behind_a_turn() {
    let mut hn = harness();
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.type_str("/exit");
    hn.press(KeyCode::Enter);
    assert!(hn.app.quit);
}

/// What wizard says runs beside a turn is sent at once and owns no turn; a command that changes
/// the conversation waits in the queue like a message.
#[test]
fn a_command_wizard_runs_beside_a_turn_is_not_queued() {
    let mut hn = harness();
    for (name, during) in [
        ("usage", agent_core::DuringTurn::Now),
        ("compact", agent_core::DuringTurn::Wait),
    ] {
        hn.app.commands.push(agent_core::SlashCommand {
            name: name.into(),
            during_turn: during,
            ..Default::default()
        });
    }
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.sent();
    hn.type_str("/usage");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.sent(), [Request::Prompt("/usage".into())]);
    assert!(hn.app.queued.is_empty());
    assert!(hn.app.busy.is_some(), "the turn is still the turn");
    hn.type_str("/compact");
    hn.press(KeyCode::Enter);
    assert!(hn.sent().is_empty());
    assert_eq!(hn.app.queued, ["/compact"]);
}

/// Ctrl+Enter reaches the running turn at its next step and moves its command to the background,
/// where it used to stop the turn and send the queue after.
#[test]
fn send_now_steers_the_turn_instead_of_stopping_it() {
    let mut hn = harness();
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.sent();
    wizard_command(&mut hn, "compact");
    hn.type_str("/compact");
    hn.press(KeyCode::Enter);
    hn.type_str("also this");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.app.queued, ["/compact", "also this"]);
    hn.key(KeyCode::Enter, crossterm::event::KeyModifiers::CONTROL);
    assert_eq!(
        hn.sent(),
        [Request::Steer("also this".into()), Request::Background]
    );
    assert_eq!(
        hn.app.queued,
        ["/compact"],
        "a command is not for the model to read"
    );
}

#[test]
fn an_interrupt_without_tools_leaves_no_done_line() {
    let mut hn = harness();
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.event(Event::TextDelta("partial".into()));
    hn.press(KeyCode::Esc);
    hn.event(Event::TurnEnd(StopReason::Cancelled));
    assert!(
        !hn.app
            .blocks
            .iter()
            .any(|b| matches!(b, Block::TurnEnd { .. })),
        "{:?}",
        hn.app.blocks
    );
}

#[test]
fn a_queued_prompt_shows_survives_esc_and_comes_back_on_up() {
    let mut hn = harness();
    hn.type_str("first");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.type_str("queued one");
    hn.press(KeyCode::Enter);
    let screen = hn.render().plain();
    assert!(screen.contains("❯ queued one"), "{screen}");
    assert!(screen.contains("ctrl+enter to send now"), "{screen}");
    assert!(
        screen.contains("Press up to edit queued messages"),
        "{screen}"
    );
    hn.press(KeyCode::Up);
    assert_eq!(hn.app.editor.text(), "queued one");
    assert!(hn.app.queued.is_empty());
    hn.press(KeyCode::Enter);
    hn.sent();
    hn.press(KeyCode::Esc);
    assert_eq!(hn.sent(), [Request::Cancel]);
    hn.event(Event::TurnEnd(StopReason::Cancelled));
    assert_eq!(hn.sent(), [Request::Prompt("queued one".into())]);
}

#[test]
fn effort_arrows_only_preview_until_the_pick_is_confirmed() {
    let mut hn = harness();
    hn.app.cfg.efforts = vec!["low".into(), "medium".into(), "high".into()];
    hn.app.cfg.effort = "medium".into();
    hn.type_str("/model");
    hn.press(KeyCode::Enter);
    hn.sent();
    hn.press(KeyCode::Right);
    assert!(hn.sent().is_empty());
    assert_eq!(hn.app.cfg.effort, "medium");
    hn.press(KeyCode::Esc);
    assert_eq!(hn.app.cfg.effort, "medium");
    hn.type_str("/model");
    hn.press(KeyCode::Enter);
    hn.press(KeyCode::Right);
    hn.press(KeyCode::Enter);
    assert!(hn.sent().contains(&Request::SetEffort("high".into())));
    let screen = hn.render().plain();
    assert!(
        screen.contains("with high effort and saved as your default"),
        "{screen}"
    );
}

#[test]
fn a_finished_plan_asks_and_the_answer_goes_back() {
    let mut hn = harness();
    hn.app.plan = true;
    hn.event(Event::TurnStart);
    hn.event(Event::Permission(agent_core::PermissionRequest {
        id: "9".into(),
        tool: "exit_plan".into(),
        kind: agent_core::ToolKind::Other,
        title: "Ready to code?".into(),
        input: serde_json::json!({ "plan": "1. Add `// entry point` to main.rs." }),
        diff: None,
        rule: String::new(),
        kept: String::new(),
    }));
    let screen = hn.render().plain();
    assert!(screen.contains("Ready to code?"), "{screen}");
    assert!(screen.contains("// entry point"), "{screen}");
    assert!(
        screen.contains("❯ 1. Yes, manually approve edits"),
        "{screen}"
    );
    assert!(screen.contains("2. Tell Wizard what to change"), "{screen}");
    assert!(
        screen.contains("ctrl+g to edit in Nvim \u{b7} .wizard/plan.md"),
        "{screen}"
    );
    hn.sent();
    hn.press(KeyCode::Enter);
    assert!(matches!(
        hn.sent().as_slice(),
        [Request::Decide { id, allow: true, .. }] if id == "9"
    ));
    assert!(!hn.app.plan, "an approved plan leaves plan mode");
}

fn ask_about_plan(hn: &mut Harness) {
    hn.app.plan = true;
    hn.event(Event::TurnStart);
    hn.event(Event::Permission(agent_core::PermissionRequest {
        id: "9".into(),
        tool: "exit_plan".into(),
        kind: agent_core::ToolKind::Other,
        title: "Ready to code?".into(),
        input: serde_json::json!({ "plan": "1. Add the comment.", "plan_file": ".wizard/plan.md" }),
        diff: None,
        rule: String::new(),
        kept: String::new(),
    }));
    hn.sent();
}

/// The third way out of a plan is a line of text: typed there, Enter sends it back as the
/// reason the plan was turned down, and plan mode stays on.
#[test]
fn a_plan_is_turned_down_with_what_the_user_typed() {
    let mut hn = harness();
    ask_about_plan(&mut hn);
    // typing on the first answer does nothing
    hn.type_str("x");
    assert!(hn.app.feedback.is_empty(), "nothing is typed yet");
    hn.press(KeyCode::Down);
    hn.type_str("use tabs");
    let screen = hn.render().plain();
    assert!(screen.contains("\u{276f} 2. use tabs"), "{screen}");
    assert!(
        screen.contains("shift+tab to approve with this feedback"),
        "{screen}"
    );
    hn.press(KeyCode::Enter);
    assert!(matches!(
        hn.sent().as_slice(),
        [Request::Decide { id, allow: false, note, .. }] if id == "9" && note == "use tabs"
    ));
    assert!(hn.app.plan, "a plan turned down stays in plan mode");
}

/// A digit picks its answer; the feedback line takes digits as text once it is picked.
#[test]
fn digits_pick_a_plan_answer_and_the_feedback_line_takes_them_as_text() {
    let mut hn = harness();
    ask_about_plan(&mut hn);
    hn.type_str("2");
    assert!(hn
        .render()
        .plain()
        .contains("\u{276f} 2. Tell Wizard what to change"));
    hn.type_str("1 ab");
    assert!(hn.render().plain().contains("2. 1 ab"));
    // up and back down puts the cursor at the start of what is typed
    hn.press(KeyCode::Up);
    hn.press(KeyCode::Down);
    hn.type_str("Z");
    assert!(hn.render().plain().contains("2. Z1 ab"));
    hn.press(KeyCode::Backspace);
    hn.press(KeyCode::Enter);
    assert!(matches!(
        hn.sent().as_slice(),
        [Request::Decide { allow: false, note, .. }] if note == "1 ab"
    ));
}

/// shift+tab approves, and what is typed goes along with the approval.
#[test]
fn shift_tab_approves_a_plan_with_the_feedback() {
    let mut hn = harness();
    ask_about_plan(&mut hn);
    hn.press(KeyCode::Down);
    hn.type_str("mind the tests");
    hn.press(KeyCode::BackTab);
    assert!(matches!(
        hn.sent().as_slice(),
        [Request::Decide { allow: true, note, .. }] if note == "mind the tests"
    ));
    assert!(!hn.app.plan);
}

/// The model picker lists (height - 17) / 2 models and scrolls the rest; a description wraps
/// under its own column, three columns short of the edge.
#[test]
fn the_model_picker_wraps_descriptions_and_scrolls_by_height() {
    let mut hn = Harness::new("static-80x24.jsonl", 80, 24);
    let model = |id: &str, name: &str, about: &str| agent_core::ModelOption {
        id: id.into(),
        name: name.into(),
        provider: about.into(),
    };
    let mut cfg = hn.app.cfg.clone();
    cfg.models = vec![
        model(
            "d",
            "Default (recommended)",
            "Use the default model (currently Opus 5.5) \u{b7} $4/$20 per Mtok",
        ),
        model("o", "Opus", "Opus 5.5 \u{b7} Best for everyday, complex tasks \u{b7} $4/$20 per Mtok"),
        model(
            "f",
            "Fable",
            "Fable 5.1 \u{b7} Most capable for your hardest and longest-running tasks \u{b7} $10/$50 per Mtok",
        ),
        model("s", "Sonnet", "Sonnet 5.5 \u{b7} Efficient for routine tasks \u{b7} $2/$10 per Mtok"),
        model(
            "h",
            "Haiku",
            "Haiku 5.5 \u{b7} Fastest for quick answers \u{b7} $0.10/$0.50 per Mtok ($0.50/$2.50 for prompts over 100k)",
        ),
    ];
    cfg.model = "h".into();
    hn.event(Event::ConfigChanged(cfg));
    hn.type_str("/model");
    hn.press(KeyCode::Enter);
    let plain = hn.render().plain();
    let rows: Vec<&str> = plain.lines().collect();
    assert!(plain.contains("\u{2191} 3. Fable"), "{plain}");
    let at = rows
        .iter()
        .position(|r| r.contains("Fable 5.1"))
        .expect("Fable's description");
    assert!(
        rows[at + 1].starts_with(&" ".repeat(31)) && rows[at + 1].contains("longest-running"),
        "{plain}"
    );
    assert!(
        rows.iter()
            .skip_while(|r| !r.contains("Select model"))
            .all(|r| r.chars().count() <= 77),
        "descriptions stop three columns short of the edge:\n{plain}"
    );
    // from the last model, Down wraps to the first and says how many are below
    hn.press(KeyCode::Down);
    let plain = hn.render().plain();
    assert!(plain.contains("\u{276f} 1. Default"), "{plain}");
    assert!(plain.contains("\u{2026} +2 models"), "{plain}");
}

#[test]
fn streaming_text_hides_the_spinner() {
    let mut hn = harness();
    hn.type_str("count");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    assert!(
        hn.render().plain().contains("…"),
        "the spinner shows before any text"
    );
    hn.event(Event::TextDelta("1\n2\n3".into()));
    let screen = hn.render().plain();
    assert!(
        !screen.contains("esc to interrupt)") && !screen.contains("…"),
        "{screen}"
    );
}

#[test]
fn an_edit_snippet_is_placed_in_its_file() {
    let dir = std::env::temp_dir().join(format!("claudew-place-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    let placed = agent_core::place_diff(
        &dir,
        agent_core::FileDiff {
            path: "main.rs".into(),
            old: Some("hello".into()),
            new: "hi".into(),
        },
    );
    assert_eq!(
        placed.old.as_deref(),
        Some("fn main() {\n    println!(\"hello\");\n}\n")
    );
    assert_eq!(placed.new, "fn main() {\n    println!(\"hi\");\n}\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rewind_asks_to_confirm_and_esc_goes_back_to_the_list() {
    let mut hn = harness();
    for p in ["first prompt", "second prompt"] {
        hn.app.submit(p.to_string());
        hn.event(Event::TurnStart);
        hn.event(Event::TurnEnd(StopReason::EndTurn));
    }
    hn.app.dialog = Some(Dialog::Rewind { sel: 1 });
    hn.press(KeyCode::Enter);
    let screen = hn.render().plain();
    assert!(
        screen.contains("Confirm you want to restore to the point before you sent this message:"),
        "{screen}"
    );
    assert!(screen.contains("│ second prompt"), "{screen}");
    assert!(screen.contains("❯ 1. Restore conversation"), "{screen}");
    assert!(screen.contains("2. Never mind"), "{screen}");
    hn.press(KeyCode::Esc);
    assert!(matches!(hn.app.dialog, Some(Dialog::Rewind { sel: 1 })));
}

#[test]
fn a_local_command_takes_the_placeholder_away() {
    let mut hn = harness();
    assert!(
        hn.render().plain().contains("Try "),
        "a fresh prompt has a placeholder"
    );
    hn.type_str("/help");
    hn.press(KeyCode::Enter);
    hn.press(KeyCode::Esc);
    assert!(!hn.render().plain().contains("Try "));
}

#[test]
fn a_queued_prompt_joins_history_when_it_is_sent() {
    let mut hn = harness();
    hn.type_str("first");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.type_str("queued then taken back");
    hn.press(KeyCode::Enter);
    assert!(!hn.app.prompts.iter().any(|p| p == "queued then taken back"));
    hn.press(KeyCode::Up);
    hn.app.editor.set_text("");
    assert!(!hn.app.prompts.iter().any(|p| p == "queued then taken back"));
}

#[test]
fn typing_during_a_turn_drops_the_interrupt_hint() {
    let mut hn = harness();
    hn.type_str("go");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    assert!(hn.render().plain().contains("esc to interrupt"));
    hn.type_str("next");
    assert!(!hn.render().plain().contains("esc to interrupt"));
}

#[test]
fn a_prompt_sent_right_after_shift_tab_waits_for_the_mode() {
    let mut hn = harness();
    hn.press(KeyCode::BackTab);
    hn.type_str("please write");
    hn.press(KeyCode::Enter);
    assert_eq!(
        hn.sent(),
        [Request::SetMode("accept edits".into())],
        "only the mode change goes out"
    );
    assert!(
        hn.render().plain().contains("accept edits on"),
        "the footer shows the pressed mode"
    );
    mode_confirmed(&mut hn, "accept edits");
    assert_eq!(hn.sent(), [Request::Prompt("please write".into())]);
}

#[test]
fn a_mode_change_wizard_refuses_does_not_wedge_the_queue() {
    let mut hn = harness();
    hn.press(KeyCode::BackTab);
    hn.type_str("please write");
    hn.press(KeyCode::Enter);
    hn.sent();
    // an unrelated config update is not the answer
    let cfg = hn.app.cfg.clone();
    hn.event(Event::ConfigChanged(cfg));
    assert!(hn.app.modes_pending());
    hn.event(Event::Notice {
        level: NoticeLevel::Error,
        text: "Could not change the setting: no such mode".into(),
    });
    assert!(!hn.app.modes_pending());
    assert!(
        hn.sent().is_empty(),
        "the held prompt is not sent in the old mode"
    );
    assert_eq!(
        hn.app.editor.text(),
        "please write",
        "it comes back to the input"
    );
}

#[test]
fn btw_answers_in_a_panel_and_leaves_the_transcript_alone() {
    let mut hn = harness();
    let before = hn.app.blocks.len();
    hn.type_str("/btw what is 2+2");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.sent(), [Request::Prompt("/btw what is 2+2".into())]);
    hn.event(Event::TurnStart);
    hn.event(Event::Notice {
        level: NoticeLevel::Info,
        text: "2 + 2 = 4.".into(),
    });
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    let screen = hn.render().plain();
    assert!(screen.contains("/btw what is 2+2"), "{screen}");
    assert!(screen.contains("2 + 2 = 4."), "{screen}");
    assert!(screen.contains("↑/↓ to scroll · Esc to close"), "{screen}");
    hn.press(KeyCode::Esc);
    assert_eq!(hn.app.blocks.len(), before, "{:?}", hn.app.blocks);
}

#[test]
fn plan_command_enables_plan_mode_through_the_mode_steps() {
    let mut hn = harness();
    hn.app.cfg.modes = vec!["genie".into(), "sovereign".into(), "chat".into()];
    hn.app.cfg.mode = "chat".into();
    hn.app.submit("/plan".into());
    assert_eq!(hn.sent(), [Request::SetMode("genie".into())]);
    assert!(hn.render().plain().contains("Enabled plan mode"));
}

#[test]
fn esc_on_a_plan_keeps_the_effort_notice() {
    let mut hn = harness();
    hn.app.submit("please plan".into());
    hn.event(Event::TurnStart);
    hn.event(Event::Permission(agent_core::PermissionRequest {
        id: "1".into(),
        tool: "exit_plan".into(),
        kind: agent_core::ToolKind::Other,
        title: "Ready to code?".into(),
        input: serde_json::json!({ "plan": "1. x" }),
        diff: None,
        rule: String::new(),
        kept: String::new(),
    }));
    hn.press(KeyCode::Esc);
    hn.event(Event::TurnEnd(StopReason::Cancelled));
    assert!(hn.app.notice.is_some(), "{:?}", hn.app.notice);
}

#[test]
fn a_resumed_prompt_and_its_tool_keep_their_gap() {
    let mut hn = harness();
    hn.event(Event::History {
        session_id: "s".into(),
        items: vec![
            agent_core::HistoryItem::User("edit it".into()),
            agent_core::HistoryItem::Tool(agent_core::ToolCall {
                id: "t".into(),
                name: "edit_file".into(),
                kind: agent_core::ToolKind::Edit,
                title: "main.rs".into(),
                input: serde_json::json!({ "path": "main.rs" }),
                status: agent_core::ToolStatus::Failed,
                output: Some("Error: not found".into()),
                diff: None,
                parent_id: None,
            }),
        ],
    });
    let screen = hn.render().plain();
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.starts_with("❯ edit it"))
        .expect("prompt");
    assert_eq!(lines[at + 1].trim(), "", "{screen}");
}

#[test]
fn ui_tab_completes_the_looks() {
    let mut hn = harness();
    hn.app.editor.set_text("/ui op");
    hn.press(KeyCode::Tab);
    assert_eq!(hn.app.editor.text(), "/ui opencode");
    hn.press(KeyCode::Tab);
    assert_eq!(hn.app.editor.text(), "/ui pi");
}

/// The effort it is on may have come from `--effort`: picking it is what makes it the default.
#[test]
fn picking_the_effort_it_is_on_still_saves_it() {
    let mut hn = harness();
    hn.app.cfg.efforts = vec!["low".into(), "high".into()];
    hn.app.cfg.effort = "high".into();
    hn.app.submit("/effort high".into());
    assert_eq!(hn.sent(), [Request::SetEffort("high".into())]);
    let cfg = hn.app.cfg.clone();
    hn.event(Event::ConfigChanged(cfg));
    hn.app.submit("hello".into());
    assert_eq!(hn.sent(), [Request::Prompt("hello".into())]);
}

/// Wizard opens a loaded or rewound session on its config's defaults: the look puts the picked
/// model and plan mode back, and a prompt sent meanwhile waits for both.
#[test]
fn a_reloaded_session_gets_its_model_and_plan_back_before_a_prompt() {
    let mut hn = harness();
    let defaults = hn.app.cfg.clone();
    let picked = hn.app.cfg.models[1].id.clone();
    hn.app.cfg.model = picked.clone();
    hn.app.plan = true;
    hn.type_str("/resume some-session");
    hn.press(KeyCode::Enter);
    assert_eq!(hn.sent(), [Request::LoadSession("some-session".into())]);
    hn.type_str("please write");
    hn.press(KeyCode::Enter);
    assert!(hn.sent().is_empty(), "the prompt waits for the session");
    hn.event(Event::Ready {
        session_id: "some-session".into(),
        config: defaults,
    });
    assert_eq!(hn.sent(), [Request::UseModel(picked.clone())]);
    assert!(
        hn.render().plain().contains("plan mode on"),
        "the footer keeps plan mode"
    );
    let mut cfg = hn.app.cfg.clone();
    cfg.model = picked;
    hn.event(Event::ConfigChanged(cfg));
    assert_eq!(hn.sent(), [Request::Prompt("/plan".into())]);
    plan_answer(&mut hn, "plan mode on");
    assert_eq!(hn.sent(), [Request::Prompt("please write".into())]);
}

/// The side question's turn is not the user's: it starts no spinner, and a prompt sent during
/// it waits for it instead of having its own turn ended by the side question's.
#[test]
fn a_prompt_sent_during_btw_waits_and_keeps_its_turn() {
    let mut hn = harness();
    hn.type_str("/btw what is 2+2");
    hn.press(KeyCode::Enter);
    hn.sent();
    hn.event(Event::TurnStart);
    assert!(hn.app.busy.is_none(), "no spinner for a side question");
    hn.press(KeyCode::Esc);
    hn.type_str("please write");
    hn.press(KeyCode::Enter);
    assert!(hn.sent().is_empty(), "held behind the side question");
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(hn.sent(), [Request::Prompt("please write".into())]);
    hn.event(Event::TurnStart);
    assert!(hn.app.busy.is_some(), "the prompt's own turn is running");
}

/// shift+tab before the session exists counts, and a prompt sent then waits for it.
#[test]
fn a_prompt_sent_before_the_session_waits_for_early_presses() {
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (mtx, _msgs) = tokio::sync::mpsc::unbounded_channel();
    let mut app = claudew::app::App::new(Default::default(), tx, mtx);
    app.on_key(crossterm::event::KeyEvent::from(KeyCode::BackTab));
    app.submit("early write".into());
    let mut sent = Vec::new();
    while let Ok(r) = requests.try_recv() {
        sent.push(r);
    }
    assert!(
        !sent.iter().any(|r| matches!(r, Request::Prompt(_))),
        "{sent:?}"
    );
    let config = agent_core::Config {
        mode: "genie".into(),
        modes: vec!["genie".into(), "sovereign".into(), "chat".into()],
        ..Default::default()
    };
    app.on_event(Event::Ready {
        session_id: "s".into(),
        config,
    });
    let first = requests.try_recv().ok();
    assert_eq!(first, Some(Request::SetMode("sovereign".into())));
    assert!(requests.try_recv().is_err(), "the prompt still waits");
}

/// Bypass has no stop of its own, so the first press from it must ask, not step over asking.
#[test]
fn shift_tab_from_bypass_asks_first() {
    let mut hn = Harness::new("static-120x40.jsonl", 120, 40);
    assert!(hn.app.permissions());
    hn.sent();
    let mut c = hn.app.cfg.clone();
    c.permission_mode = "bypassPermissions".into();
    hn.event(Event::ConfigChanged(c));
    hn.press(KeyCode::BackTab);
    assert!(hn
        .sent()
        .contains(&Request::SetPermissionMode("default".into())));
}

/// With permissions on, shift+tab steps through the permission modes as Claude Code does:
/// accept edits, plan, auto, manual. Auto mode is explained once it has been rested on, and
/// only the first time.
#[test]
fn shift_tab_cycles_the_permission_modes_with_plan_after_accept_edits() {
    let state = std::env::temp_dir().join(format!("claudew-auto-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    std::env::set_var("CLAUDEW_STATE_DIR", &state);
    let mut hn = Harness::new("static-120x40.jsonl", 120, 40);
    assert!(hn.app.permissions());
    hn.sent();
    let base = hn.app.cfg.clone();
    let config = |mode: &str| {
        let mut c = base.clone();
        c.permission_mode = mode.into();
        c
    };
    let mut steps = Vec::new();
    let mut plan_on = false;
    let mut notes = Vec::new();
    for _ in 0..4 {
        hn.press(KeyCode::BackTab);
        // each step waits for wizard's answer before the next goes out
        for r in hn.sent() {
            match &r {
                Request::SetPermissionMode(m) => {
                    let c = config(m);
                    steps.push(r.clone());
                    hn.event(Event::ConfigChanged(c));
                }
                Request::Prompt(p) if p == "/plan" => {
                    plan_on = !plan_on;
                    steps.push(r.clone());
                    plan_answer(
                        &mut hn,
                        &format!("plan mode {}", if plan_on { "on" } else { "off" }),
                    );
                }
                _ => steps.push(r.clone()),
            }
        }
        for r in hn.sent() {
            if let Request::SetPermissionMode(m) = &r {
                let c = config(m);
                steps.push(r.clone());
                hn.event(Event::ConfigChanged(c));
            }
        }
        hn.advance(1_000);
        notes.push(
            hn.app
                .blocks
                .iter()
                .filter(|b| matches!(b, claudew::app::Block::Note(_)))
                .count(),
        );
    }
    let sets: Vec<&Request> = steps
        .iter()
        .filter(|r| matches!(r, Request::SetPermissionMode(_)))
        .collect();
    assert_eq!(
        sets,
        [
            &Request::SetPermissionMode("acceptEdits".into()),
            &Request::SetPermissionMode("auto".into()),
            &Request::SetPermissionMode("default".into()),
        ],
        "{steps:?}"
    );
    assert!(
        steps.contains(&Request::Prompt("/plan".into())),
        "{steps:?}"
    );
    // after accept edits, plan, auto, manual: the explanation came with auto, once
    assert_eq!(notes, [0, 0, 1, 1]);
    assert!(state.join("auto-mode-explained").exists());
    let _ = std::fs::remove_dir_all(&state);
}

/// `/plan <text>` turns plan mode on and sends the text once wizard is in it.
#[test]
fn plan_with_text_sends_the_text_in_plan_mode() {
    let mut hn = harness();
    hn.app.submit("/plan refine the approach".into());
    assert_eq!(hn.sent(), [Request::Prompt("/plan".into())]);
    plan_answer(&mut hn, "plan mode on");
    assert_eq!(hn.sent(), [Request::Prompt("refine the approach".into())]);
}

fn wizard_command(hn: &mut Harness, name: &str) {
    hn.app.commands.push(agent_core::SlashCommand {
        name: name.into(),
        description: String::new(),
        input_hint: String::new(),
        ..Default::default()
    });
}

/// A typed `/omakase` is a turn of its own, and its answer is the only sign of the state it
/// put wizard in: it is shown. Only the plan-off line after an approved plan is left out.
#[test]
fn omakase_answers_are_shown_and_the_plan_off_line_is_not() {
    let mut hn = harness();
    wizard_command(&mut hn, "omakase");
    hn.app.submit("/omakase".into());
    assert_eq!(hn.sent(), [Request::Prompt("/omakase".into())]);
    plan_answer(&mut hn, "omakase on — chef's choice");
    assert!(
        hn.render().plain().contains("omakase on"),
        "the answer is shown"
    );
    assert!(hn.app.plan && hn.app.omakase);
    hn.app.submit("please plan".into());
    hn.event(Event::TurnStart);
    hn.event(Event::Notice {
        level: NoticeLevel::Info,
        text: "plan mode off".into(),
    });
    assert!(!hn.render().plain().contains("plan mode off"));
    assert!(!hn.app.plan && !hn.app.omakase);
}

/// A new session gets omakase back, not plain plan mode, so its plan is not put to a review.
#[test]
fn omakase_is_carried_into_a_new_session() {
    let mut hn = harness();
    wizard_command(&mut hn, "omakase");
    hn.app.submit("/omakase".into());
    hn.sent();
    plan_answer(&mut hn, "omakase on — chef's choice");
    let defaults = hn.app.cfg.clone();
    hn.app.submit("/clear".into());
    assert_eq!(hn.sent(), [Request::NewSession]);
    hn.event(Event::Ready {
        session_id: "new".into(),
        config: defaults,
    });
    assert_eq!(hn.sent(), [Request::Prompt("/omakase".into())]);
    plan_answer(&mut hn, "omakase on — chef's choice");
    assert!(hn.app.plan && hn.app.omakase);
}

/// The look does not judge a `/name` it does not run: wizard knows its own commands, the
/// user's, and which are paths, and answers an unknown one itself.
#[test]
fn a_slash_command_the_look_does_not_run_goes_to_wizard() {
    let mut hn = harness();
    hn.app.submit("/zzzfoo".into());
    assert_eq!(hn.sent(), [Request::Prompt("/zzzfoo".into())]);
}

/// A queued command the look answers itself starts no turn, so the queue moves on past it,
/// and a typed effort waits for wizard like a mode change does.
#[test]
fn the_queue_moves_past_a_local_command() {
    let mut hn = harness();
    hn.app.cfg.efforts = vec!["low".into(), "high".into()];
    hn.app.cfg.effort = "high".into();
    hn.app.submit("please wait".into());
    hn.sent();
    hn.event(Event::TurnStart);
    hn.app.submit("/effort low".into());
    hn.app.submit("fourth prompt".into());
    assert!(hn.sent().is_empty());
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(hn.sent(), [Request::SetEffort("low".into())]);
    let mut cfg = hn.app.cfg.clone();
    cfg.effort = "low".into();
    hn.event(Event::ConfigChanged(cfg));
    assert_eq!(hn.sent(), [Request::Prompt("fourth prompt".into())]);
    assert!(hn.app.queued.is_empty());
}

/// A typed `/model <name>` is echoed as typed.
#[test]
fn a_typed_model_is_echoed_as_typed() {
    let mut hn = harness();
    let name = hn.app.cfg.models[1].name.clone();
    hn.app.submit(format!("/model {name}"));
    assert!(hn.render().plain().contains(&format!("/model {name}")));
}

/// A queued `/model` opens the picker; the prompt queued after it waits for the answer
/// instead of going out on the old model behind it.
#[test]
fn the_queue_waits_for_a_picker_a_queued_command_opened() {
    let mut hn = harness();
    hn.app.submit("please wait".into());
    hn.sent();
    hn.event(Event::TurnStart);
    hn.app.submit("/model".into());
    hn.app.submit("say hi after model".into());
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    assert!(matches!(hn.app.dialog, Some(Dialog::Model { .. })));
    assert!(hn.sent().is_empty(), "nothing goes out behind the picker");
    hn.press(KeyCode::Esc);
    assert_eq!(hn.sent(), [Request::Prompt("say hi after model".into())]);
}

/// A session switch wizard refuses releases what was held for it, with the reason shown.
#[test]
fn a_refused_session_switch_releases_the_queue() {
    let mut hn = harness();
    hn.app.submit("/clear".into());
    assert_eq!(hn.sent(), [Request::NewSession]);
    hn.app.submit("hello again".into());
    assert!(hn.sent().is_empty(), "held for the new session");
    hn.event(Event::Notice {
        level: NoticeLevel::Warn,
        text: "Finish or cancel the running turn before switching sessions.".into(),
    });
    assert_eq!(hn.sent(), [Request::Prompt("hello again".into())]);
    assert!(hn.render().plain().contains("Finish or cancel"));
}

#[test]
fn export_writes_the_conversation_and_settings_answers_here() {
    let mut hn = harness();
    hn.app.submit("hi".into());
    hn.event(Event::TurnStart);
    hn.event(Event::TextDelta("hello".into()));
    hn.event(Event::TurnEnd(StopReason::EndTurn));
    hn.sent();
    let out = std::env::temp_dir().join(format!("claudew-export-{}.md", std::process::id()));
    hn.app.submit(format!("/export {}", out.display()));
    assert!(hn.sent().is_empty());
    let md = std::fs::read_to_string(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    assert!(
        md.ends_with("## You\n\nhi\n\n## Wizard\n\nhello\n\n"),
        "{md}"
    );
    hn.app.submit("/settings".into());
    assert!(hn.sent().is_empty());
    assert!(matches!(
        hn.app.blocks.last(),
        Some(Block::Output { text, .. }) if *text == agent_core::commands::no_settings()
    ));
}

#[test]
fn config_is_answered_here_like_settings() {
    let mut hn = harness();
    hn.app.submit("/config".into());
    assert!(hn.sent().is_empty());
    assert!(hn.render().plain().contains("no settings view"));
}

/// Each subagent run has a live row above the prompt: its name, what it is doing and for how
/// long, then how it ended. The rows go when the runs do.
#[test]
fn subagents_have_live_rows_above_the_prompt() {
    let mut hn = Harness::new("turn-120x40.jsonl", 120, 40);
    hn.event(Event::Subagents(agent_core::subagents::sample()));
    let text = hn.render().plain();
    for row in agent_core::subagents::SAMPLE_ROWS {
        assert!(text.contains(row), "{row} is missing from:\n{text}");
    }
    hn.event(Event::Subagents(Vec::new()));
    assert!(!hn.render().plain().contains("worker ·"));
}

/// A reply that comes during a turn is a block like any other: what the turn writes next goes
/// under it, so it is buried and Esc, which has no panel to close, still interrupts.
#[test]
fn a_reply_during_a_turn_is_buried_by_what_follows() {
    let mut hn = harness();
    hn.app.commands.push(agent_core::SlashCommand {
        name: "usage".into(),
        during_turn: agent_core::DuringTurn::Now,
        ..Default::default()
    });
    hn.type_str("hello");
    hn.press(KeyCode::Enter);
    hn.event(Event::TurnStart);
    hn.event(Event::TextDelta("streaming".into()));
    hn.type_str("/usage");
    hn.press(KeyCode::Enter);
    hn.event(Event::Notice {
        level: NoticeLevel::Info,
        text: "plan limits\nweek 40%".into(),
    });
    hn.event(Event::TextDelta("and more".into()));
    let at = |hn: &Harness, f: fn(&Block) -> bool| hn.app.blocks.iter().rposition(f).unwrap();
    let reply = at(
        &hn,
        |b| matches!(b, Block::Output { text, .. } if text.contains("week 40%")),
    );
    let after = at(
        &hn,
        |b| matches!(b, Block::Assistant { text, .. } if text == "and more"),
    );
    assert!(reply < after);
    hn.sent();
    hn.press(KeyCode::Esc);
    assert!(hn.sent().contains(&Request::Cancel));
}

/// A command typed in full runs on the first Enter, with or without an optional argument.
#[test]
fn a_command_typed_in_full_runs_on_the_first_enter() {
    for text in ["/cost", "/deploy", "/login", "/provider"] {
        let mut h = harness();
        h.event(Event::Commands(
            [("cost", ""), ("provider", "[name]"), ("deploy", "[where]")]
                .map(|(name, hint)| agent_core::SlashCommand {
                    name: name.into(),
                    input_hint: hint.into(),
                    ..Default::default()
                })
                .to_vec(),
        ));
        h.type_str(text);
        h.press(KeyCode::Enter);
        assert_eq!(h.app.editor.text(), "", "{text}");
        if matches!(text, "/cost" | "/deploy") {
            let sent = h.sent();
            assert!(
                sent.contains(&Request::Prompt(text.into())),
                "{text}: {sent:?}"
            );
        }
    }
}

/// A refused command was folded into "Ran 1 shell command".
#[test]
fn a_denied_command_is_said_to_be_denied() {
    let mut hn = harness();
    hn.event(Event::Tool(agent_core::ToolCall {
        id: "refused".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "rm -rf build".into(),
        input: serde_json::json!({"command": "rm -rf build"}),
        status: agent_core::ToolStatus::Failed,
        output: Some(
            "The user doesn't want to proceed with this tool use. The tool use was rejected. \
             To tell you how to proceed, the user said:\nkeep the build"
                .into(),
        ),
        ..Default::default()
    }));
    let screen = claudew::ui::transcript::rows(&hn.app, 100, false)
        .iter()
        .map(|row| row.0.iter().map(|s| s.0.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("User rejected command"), "{screen}");
    assert!(screen.contains("keep the build"), "{screen}");
    assert!(!screen.contains("Ran 1 shell command"), "{screen}");
}

/// A command that exited 1 was folded into "Ran 1 shell command" like one that worked.
#[test]
fn a_failed_command_is_said_to_have_failed() {
    let mut hn = harness();
    for (id, status, output) in [
        ("a", agent_core::ToolStatus::Completed, "ok"),
        ("b", agent_core::ToolStatus::Failed, "exit code: 1"),
    ] {
        hn.event(Event::Tool(agent_core::ToolCall {
            id: id.into(),
            name: "execute".into(),
            kind: agent_core::ToolKind::Execute,
            title: "make".into(),
            input: serde_json::json!({"command": "make"}),
            status,
            output: Some(output.into()),
            ..Default::default()
        }));
    }
    let screen = claudew::ui::transcript::rows(&hn.app, 100, false)
        .iter()
        .map(|row| row.0.iter().map(|s| s.0.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("Ran 2 shell commands (1 failed)"),
        "{screen}"
    );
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
fn a_moved_command_is_not_folded_and_says_so_above_its_output() {
    let mut hn = harness();
    hn.event(Event::Tool(moved_command()));
    let screen = claudew::ui::transcript::rows(&hn.app, 100, false)
        .iter()
        .map(|row| row.0.iter().map(|s| s.0.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("In background as task 1"), "{screen}");
    assert!(!screen.contains("Ran 1 shell command"), "{screen}");
}

#[test]
fn quitting_over_a_background_command_warns_first() {
    let mut hn = harness();
    hn.event(Event::Usage(agent_core::Usage {
        background_tasks: 1,
        ..Default::default()
    }));
    hn.type_str("/exit");
    hn.press(KeyCode::Enter);
    assert!(!hn.app.quit);
    hn.type_str("/exit");
    hn.press(KeyCode::Enter);
    assert!(hn.app.quit);
}

#[test]
fn a_resumed_reply_that_was_cut_off_says_so() {
    let mut h = harness();
    h.event(Event::History {
        session_id: "s".into(),
        items: vec![
            agent_core::HistoryItem::User("tell a story".into()),
            agent_core::HistoryItem::Assistant("It was a dark and".into()),
            agent_core::HistoryItem::Interrupted,
        ],
    });
    let screen = h.render().plain();
    assert!(
        screen.contains("Interrupted · What should Wizard do instead?"),
        "{screen}"
    );
}

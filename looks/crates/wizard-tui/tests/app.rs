//! The app driven with backend events and keys, no terminal: what it sends and what it puts in
//! the scrollback.

use agent_core::{Event, Request, RewindPreview, StopReason};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use wizard_tui::app::{retry_summary, App};
use wizard_tui::keys;
use wizard_tui::termcap::Caps;

fn app() -> (App, UnboundedReceiver<Request>) {
    let (tx, rx) = unbounded_channel();
    let caps = Caps::from_lookup(&|_| None);
    (App::new(caps, std::env::temp_dir(), tx), rx)
}

fn key(app: &mut App, code: KeyCode) {
    keys::on_key(app, KeyEvent::new(code, KeyModifiers::NONE));
}

fn typed(app: &mut App, s: &str) {
    for c in s.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn sent(rx: &mut UnboundedReceiver<Request>) -> Vec<Request> {
    let mut v = Vec::new();
    while let Ok(r) = rx.try_recv() {
        v.push(r);
    }
    v
}

fn scrollback(app: &mut App) -> String {
    app.take_rows().iter().map(|l| l.text() + "\n").collect()
}

#[test]
fn stopping_a_turn_keeps_what_was_queued_and_sends_it_next() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "second");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.queue, ["second"]);
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.queue, ["second"], "esc kept the queue");
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    let reqs = sent(&mut rx);
    assert!(reqs.contains(&Request::Cancel));
    assert_eq!(reqs.last(), Some(&Request::Prompt("second".into())));
}

#[test]
fn ctrl_c_while_changing_a_queued_message_keeps_the_queue_in_order() {
    let (mut app, _rx) = app();
    for prompt in ["first", "second", "third"] {
        typed(&mut app, prompt);
        key(&mut app, KeyCode::Enter);
    }
    key(&mut app, KeyCode::Up);
    assert_eq!(app.editor.text(), "third");
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    );
    assert_eq!(app.editor.text(), "second\n\nthird");
}

#[test]
fn ctrl_c_stops_and_sends_nothing_after() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "second");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "draft");
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    );
    assert!(app.queue.is_empty());
    assert_eq!(
        app.editor.text(),
        "draft\n\nsecond",
        "the queue comes back, unsent"
    );
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    let reqs = sent(&mut rx);
    assert!(reqs.contains(&Request::Cancel));
    assert!(
        !reqs.contains(&Request::Prompt("second".into())),
        "{reqs:?}"
    );
}

#[test]
fn up_on_an_empty_composer_takes_back_the_newest_queued_message() {
    let (mut app, _rx) = app();
    app.on_event(Event::TurnStart);
    typed(&mut app, "later");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.queue.len(), 1);
    key(&mut app, KeyCode::Up);
    assert!(app.queue.is_empty());
    assert_eq!(app.editor.text(), "later");
}

#[test]
fn esc_esc_rewinds_and_gives_the_message_back() {
    let (mut app, mut rx) = app();
    typed(&mut app, "do the thing");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    sent(&mut rx);
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Esc);
    assert!(app.menu.is_some(), "esc esc opens the list of messages");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::RewindPreview { turn: 0 }]);
    app.on_event(Event::RewindPreview(RewindPreview {
        turn: 0,
        can_rewind_files: true,
        files: vec!["a.rs".into()],
        insertions: 2,
        deletions: 1,
        can_rewind_conversation: true,
        note: String::new(),
        together: false,
        can_summarize: false,
        message: String::new(),
    }));
    scrollback(&mut app);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Rewind {
            turn: 0,
            conversation: true,
            files: true,
            summarize: false,
        }]
    );
    assert!(
        !scrollback(&mut app).contains("rewound"),
        "not before it is done"
    );
    // the cut conversation says that it is, and is not drawn again
    app.on_event(Event::History {
        session_id: "s2".into(),
        items: vec![],
    });
    assert_eq!(app.editor.text(), "do the thing");
    let sb = scrollback(&mut app);
    assert!(
        sb.contains("rewound the code and conversation to before “do the thing”"),
        "{sb}"
    );
}

#[test]
fn s_in_the_rewind_panel_summarizes_from_that_message() {
    let (mut app, mut rx) = app();
    typed(&mut app, "do the thing");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    app.preview_rewind(0);
    sent(&mut rx);
    app.on_event(Event::RewindPreview(RewindPreview {
        can_rewind_conversation: true,
        can_summarize: true,
        ..Default::default()
    }));
    key(&mut app, KeyCode::Char('s'));
    assert_eq!(
        sent(&mut rx),
        [Request::Rewind {
            turn: 0,
            conversation: false,
            files: false,
            summarize: true,
        }]
    );
}

/// The panel for a rewind of the first message, as wizard answers it.
fn rewind_panel(app: &mut App, files: &[&str], message: &str) -> String {
    typed(app, "just say ok");
    key(app, KeyCode::Enter);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    app.preview_rewind(0);
    app.on_event(Event::RewindPreview(RewindPreview {
        can_rewind_files: true,
        can_rewind_conversation: true,
        together: true,
        files: files.iter().map(|f| f.to_string()).collect(),
        message: message.into(),
        ..Default::default()
    }));
    let (rows, ..) = wizard_tui::live::build(app);
    rows.iter().map(|l| l.text() + "\n").collect()
}

#[test]
fn the_rewind_panel_says_what_it_does_to_files() {
    let (mut app, _rx) = app();
    let many = ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "three.txt"];
    let panel = rewind_panel(&mut app, &many, "just say ok");
    assert!(
        many.iter().all(|f| panel.contains(f)),
        "every file: {panel}"
    );
    assert!(panel.contains("new files are deleted"), "{panel}");
    let (mut app, _rx) = self::app();
    let panel = rewind_panel(&mut app, &[], "just say ok");
    assert!(
        panel.contains("no edits to undo") && !panel.contains("deleted"),
        "{panel}"
    );
}

#[test]
fn a_rewind_of_another_message_than_the_one_named_is_refused() {
    let (mut app, mut rx) = app();
    let panel = rewind_panel(&mut app, &["two.txt"], "reply pineapple");
    assert!(panel.contains("nothing was changed"), "{panel}");
    sent(&mut rx);
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty());
    // what a shell command printed goes out in front of the message
    let (mut app, _rx) = self::app();
    let panel = rewind_panel(&mut app, &[], "$ ls\na.rs\n\njust say ok");
    assert!(!panel.contains("nothing was changed"), "{panel}");
}

#[test]
fn a_rewind_that_fails_is_not_said_to_have_happened() {
    let (mut app, mut rx) = app();
    rewind_panel(&mut app, &["a.rs"], "just say ok");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Error,
        text: "rewind failed: a snapshot is missing".into(),
    });
    let sb = scrollback(&mut app);
    assert!(!sb.contains("rewound") && app.user_turns.len() == 1, "{sb}");
    assert!(app.editor.is_empty());
    // and the next message goes out
    typed(&mut app, "go on");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Prompt("go on".into())]);
}

#[test]
fn a_message_sent_while_a_session_loads_waits_for_it() {
    let (mut app, mut rx) = app();
    app.hold = Some(wizard_tui::app::Hold::Start);
    typed(&mut app, "reply pineapple");
    key(&mut app, KeyCode::Enter);
    // neither Enter nor a warning on the way lets it go early
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Warn,
        text: "an MCP server is slow".into(),
    });
    assert!(sent(&mut rx).is_empty() && app.turn.is_none());
    let (rows, ..) = wizard_tui::live::build(&mut app);
    assert!(rows
        .iter()
        .any(|l| l.text().contains("loading the session")));
    app.on_event(Event::History {
        session_id: "s1".into(),
        items: vec![agent_core::HistoryItem::User("earlier".into())],
    });
    app.on_event(Event::Ready {
        session_id: "s1".into(),
        config: Default::default(),
    });
    let got = sent(&mut rx);
    assert!(
        got.contains(&Request::Prompt("reply pineapple".into())),
        "{got:?}"
    );
    assert_eq!(app.user_turns, ["earlier", "reply pineapple"]);
    let sb = scrollback(&mut app);
    assert!(sb.find("earlier") < sb.find("reply pineapple"), "{sb}");
}

/// The question has been on screen, whole, for long enough to be answered.
fn arm(app: &mut App) {
    app.question_drawn(true);
    if let Some(t) = app.pending.as_mut().and_then(|p| p.shown.as_mut()) {
        *t -= wizard_tui::app::ARM;
    }
}

#[test]
fn typing_never_answers_a_permission() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    let req = agent_core::PermissionRequest {
        id: "p1".into(),
        tool: "Write".into(),
        rule: "src/**".into(),
        ..Default::default()
    };
    app.on_event(Event::Permission(req));
    arm(&mut app);
    // a sentence that starts with the old one-letter answers
    typed(&mut app, "actually no");
    assert!(sent(&mut rx).is_empty(), "letters answered the prompt");
    assert_eq!(app.editor.text(), "actually no");
    assert!(app.pending.is_some());
    // Enter with a draft queues it as a message; it does not answer
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty());
    assert_eq!(app.queue, ["actually no"]);
}

#[test]
fn a_permission_is_a_number_or_enter_once_it_has_been_seen() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    let req = agent_core::PermissionRequest {
        id: "p1".into(),
        tool: "Bash".into(),
        ..Default::default()
    };
    app.on_event(Event::Permission(req.clone()));
    // the moment it appears, Enter is swallowed and a digit is text
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty());
    arm(&mut app);
    key(&mut app, KeyCode::Char('1'));
    assert!(matches!(
        &sent(&mut rx)[..],
        [Request::Decide { allow: true, .. }]
    ));
    // no rule: allow, deny. ↓ then Enter denies
    app.on_event(Event::Permission(req.clone()));
    arm(&mut app);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert!(matches!(
        &sent(&mut rx)[..],
        [Request::Decide { allow: false, .. }]
    ));
    // tab, a reason, Enter: denied with the reason
    app.on_event(Event::Permission(req));
    arm(&mut app);
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "use cargo nextest");
    key(&mut app, KeyCode::Enter);
    match &sent(&mut rx)[..] {
        [Request::Decide {
            allow: false, note, ..
        }] => assert_eq!(note, "use cargo nextest"),
        other => panic!("{other:?}"),
    }
}

/// The reason sits at the end of the line, past the edge of a narrow window.
#[test]
fn a_retry_reason_wraps_instead_of_being_cut() {
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (60, 24);
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Error,
        text: "LLM unavailable (cannot reach http://127.0.0.1:47124/v1/chat/completions: \
               Connection refused); sleeping 5.0s then retrying (attempt 2)"
            .into(),
    });
    let (rows, ..) = wizard_tui::live::build(&mut app);
    let shown: Vec<String> = rows.iter().map(|row| row.text()).collect();
    assert!(
        shown.iter().all(|row| row.chars().count() <= 60),
        "{shown:?}"
    );
    let all = shown.join(" ");
    assert!(
        all.contains("Connection") && all.contains("refused"),
        "{shown:?}"
    );
}

#[test]
fn a_retry_says_why() {
    let why = retry_summary(
        "LLM unavailable (cannot reach https://api.example.com: Connection refused \
         (os error 111)); sleeping 5.0s then retrying (attempt 2)",
    );
    assert_eq!(
        why,
        "retrying · attempt 2 · cannot reach https://api.example.com: Connection refused \
         (os error 111)"
    );
    assert_eq!(
        retry_summary("LLM unavailable (HTTP 500); sleeping 5.0s then retrying (attempt 1)"),
        "retrying · attempt 1 · HTTP 500"
    );
}

#[test]
fn retries_stay_on_the_reel_line_unless_the_turn_fails() {
    let (mut app, _rx) = app();
    app.on_event(Event::TurnStart);
    let n = |t: &str| Event::Notice {
        level: agent_core::NoticeLevel::Warn,
        text: t.into(),
    };
    app.on_event(n(
        "LLM unavailable (429); sleeping 5.0s then retrying (attempt 1)",
    ));
    assert!(scrollback(&mut app).is_empty());
    app.on_event(Event::TurnEnd(StopReason::Error));
    assert!(scrollback(&mut app).contains("attempt 1"));
}

#[test]
fn ctrl_c_does_not_print_an_earlier_retry_as_a_failure() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Warn,
        text: "LLM unavailable (the model stream produced nothing for 600s); sleeping 5.0s then retrying (attempt 1)".into(),
    });
    app.on_event(Event::TextDelta("back online".into()));
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    );
    assert!(sent(&mut rx).contains(&Request::Cancel));
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    let sb = scrollback(&mut app);
    assert!(sb.contains("back online"), "{sb}");
    assert!(!sb.contains("LLM unavailable"), "{sb}");
}

#[test]
fn a_retry_replaces_the_partial_answer_and_a_give_up_has_no_retry_after_it() {
    let (mut app, _rx) = app();
    app.on_event(Event::TurnStart);
    let n = |t: &str| Event::Notice {
        level: agent_core::NoticeLevel::Warn,
        text: t.into(),
    };
    for attempt in 1..=2 {
        app.on_event(Event::TextDelta("partial answer".into()));
        app.on_event(n(&format!(
            "LLM unavailable (HTTP 500); sleeping 5.0s then retrying (attempt {attempt})"
        )));
    }
    app.on_event(Event::TextDelta("partial answer".into()));
    app.on_event(n("giving up after 3 attempts"));
    app.on_event(Event::TurnEnd(StopReason::Error));
    let sb = scrollback(&mut app);
    assert_eq!(sb.matches("partial answer").count(), 1, "{sb}");
    assert!(sb.contains("giving up"), "{sb}");
    assert!(!sb.contains("then retrying"), "{sb}");
}

#[test]
fn streamed_text_reaches_the_scrollback_block_by_block() {
    let (mut app, _rx) = app();
    app.on_event(Event::TurnStart);
    // a block is final once the line after the blank under it is complete: until then that
    // line could still turn the two into one list
    app.on_event(Event::TextDelta(
        "First paragraph.\n\nSecond line\nand".into(),
    ));
    let _ = app.tail_rows(10);
    let sb = scrollback(&mut app);
    assert!(sb.contains("First paragraph."), "{sb}");
    assert!(
        !sb.contains("Second"),
        "the block still being written stays live: {sb}"
    );
    app.on_event(Event::TextDelta(" more.".into()));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let sb = scrollback(&mut app);
    assert!(
        sb.contains("Second line") && sb.contains("and more."),
        "{sb}"
    );
}

#[test]
fn wizards_exit_plan_shows_the_plan_in_full_and_asks_about_it() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    let plan = "1. Rename foo to bar\n2. Run the tests";
    let req = agent_core::PermissionRequest {
        id: "p1".into(),
        tool: "exit_plan".into(),
        title: "Ready to code?".into(),
        input: serde_json::json!({ "plan": plan }),
        ..Default::default()
    };
    app.on_event(Event::Permission(req));
    let sb = scrollback(&mut app);
    assert!(
        sb.contains("Rename foo to bar") && sb.contains("Run the tests"),
        "{sb}"
    );
    let opts: Vec<String> = wizard_tui::app::answer_options(&app.pending.as_ref().unwrap().req)
        .into_iter()
        .map(|o| o.1)
        .collect();
    assert_eq!(opts, ["build it", "keep planning"]);
    arm(&mut app);
    key(&mut app, KeyCode::Char('1'));
    assert!(matches!(
        &sent(&mut rx)[..],
        [Request::Decide { allow: true, .. }]
    ));
}

/// Shift+Tab has an ask stop first, as the docs say, even with permissions off: ask, accept
/// edits, plan, ask.
#[test]
fn shift_tab_starts_at_asking_then_accepts_edits_then_plans() {
    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    let (mut app, mut rx) = app();
    keys::on_key(&mut app, back_tab);
    assert_eq!(
        sent(&mut rx),
        [Request::SetPermissionMode("default".into())]
    );
    app.cfg.permission_mode = "default".into();
    keys::on_key(&mut app, back_tab);
    assert_eq!(
        sent(&mut rx),
        [Request::SetPermissionMode("acceptEdits".into())]
    );
    app.cfg.permission_mode = "acceptEdits".into();
    keys::on_key(&mut app, back_tab);
    assert_eq!(sent(&mut rx), [Request::Prompt("/plan".into())]);
}

#[test]
fn shift_tab_toggles_plan_mode_without_a_payout() {
    let (mut app, mut rx) = app();
    app.cfg.permission_mode = "acceptEdits".into();
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
    );
    assert_eq!(sent(&mut rx), [Request::Prompt("/plan".into())]);
    app.on_event(Event::TurnStart);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Info,
        text: "plan mode on".into(),
    });
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert!(app.payout.is_none(), "a command turn pays nothing out");
}

#[test]
fn the_transcript_view_holds_every_call_whole_and_searches() {
    let (mut app, _rx) = app();
    app.cols = 60;
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let out: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    let call = agent_core::ToolCall {
        id: "c1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "seq 40".into(),
        status: agent_core::ToolStatus::Completed,
        output: Some(out),
        ..Default::default()
    };
    app.on_event(Event::Tool(call));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    // the conversation only names what worked
    // the conversation keeps how the command began
    let sb = scrollback(&mut app);
    assert!(sb.contains("seq 40") && sb.contains("line 4"), "{sb}");
    assert!(!sb.contains("line 5") && sb.contains("+36 lines"), "{sb}");
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
    );
    let mut v = app.view.take().expect("ctrl+o opens the view");
    let frame = v.frame(&app, 20);
    assert!(
        frame.contains("line 40"),
        "the view opens at the end, whole"
    );
    assert!(v.key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE), 20));
    for c in "line 7".chars() {
        v.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), 20);
    }
    v.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20);
    let found = v.frame(&app, 20);
    assert!(found.contains("line 7"));
    assert!(found.contains("match 1 of 1"), "{found}");
    assert!(
        !v.key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE), 20),
        "q closes it"
    );
}

#[test]
fn a_snippet_edit_is_shown_where_it_is_in_the_file() {
    let dir = std::env::temp_dir().join(format!("wizard-tui-placed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = (1..=40).map(|i| format!("    line {i}\n")).collect();
    // after the edit: line 37 changed
    std::fs::write(
        dir.join("f.py"),
        body.replace("    line 37\n", "    line thirty-seven\n"),
    )
    .unwrap();
    let swap = serde_json::json!({
        "path": "f.py", "old_string": "line 37", "new_string": "line thirty-seven",
    });
    let call = agent_core::ToolCall {
        name: "edit_file".into(),
        status: agent_core::ToolStatus::Completed,
        output: Some("Edited f.py: replaced 1 occurrence (line 37)".into()),
        diff: Some(agent_core::FileDiff {
            path: "f.py".into(),
            old: Some("line 37".into()),
            new: "line thirty-seven".into(),
        }),
        input: swap.clone(),
        ..Default::default()
    };
    let placed = wizard_tui::edits::rebuilt(&call, &dir).expect("found in the file");
    let rows: Vec<String> = wizard_tui::transcript::diff_rows(&placed, 80, 20)
        .iter()
        .map(|l| l.text())
        .collect();
    assert!(
        rows.iter().any(|r| r.contains("37 -     line 37")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.contains("37 +     line thirty-seven")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.contains("36       line 36")),
        "context around it: {rows:?}"
    );
    // before the edit, for a permission prompt
    std::fs::write(dir.join("f.py"), &body).unwrap();
    let placed = agent_core::permit::proposed("edit_file", &swap, &dir).0;
    let placed = placed.expect("found");
    assert!(
        placed.new.contains("line thirty-seven") && placed.old.unwrap().contains("    line 37\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_test_that_fails_then_passes_is_the_jackpot() {
    let (mut app, _rx) = app();
    typed(&mut app, "fix the failing test");
    key(&mut app, KeyCode::Enter);
    let run = |id: &str, status| agent_core::ToolCall {
        id: id.into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "cargo test".into(),
        status,
        output: Some("test result".into()),
        ..Default::default()
    };
    app.on_event(Event::Tool(run("1", agent_core::ToolStatus::Failed)));
    app.on_event(Event::Tool(agent_core::ToolCall {
        id: "2".into(),
        name: "edit_file".into(),
        kind: agent_core::ToolKind::Edit,
        title: "src/lib.rs".into(),
        status: agent_core::ToolStatus::Completed,
        diff: Some(agent_core::FileDiff {
            path: "nowhere/lib.rs".into(),
            old: Some("a - b".into()),
            new: "a + b".into(),
        }),
        ..Default::default()
    }));
    app.on_event(Event::Tool(run("3", agent_core::ToolStatus::Completed)));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let p = app.payout.as_ref().expect("a payout");
    assert_eq!(p.landing, wizard_tui::feel::Landing::Jackpot);
    let line = wizard_tui::live::payout_row(p, u64::MAX, true, 120).text();
    assert!(
        line.contains("1 red → green") && !line.contains("failing"),
        "{line}"
    );
}

#[test]
fn only_checks_color_the_landing() {
    // a probe that exits 1 leaves a correct turn green
    let (mut app, _rx) = app();
    typed(&mut app, "where is div");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Tool(agent_core::ToolCall {
        id: "1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "grep -n div calc.py".into(),
        input: serde_json::json!({"command": "grep -n div calc.py"}),
        status: agent_core::ToolStatus::Failed,
        ..Default::default()
    }));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let p = app.payout.as_ref().unwrap();
    assert_eq!(p.landing, wizard_tui::feel::Landing::Clean);
    assert!(!wizard_tui::live::payout_row(p, u64::MAX, true, 120)
        .text()
        .contains("failing"));
}

#[test]
fn a_stopped_command_is_not_a_failure() {
    // a command reports the signal, a stopped subagent the word for it
    let subagent = "Error: tool 'spawn_subagent' failed: cancelled";
    for output in ["terminated by signal", subagent] {
        stopped_call(output);
    }
}

fn stopped_call(output: &str) {
    // real wizard finishes the killed call itself, failed, before the turn ends
    let (mut app, _rx) = app();
    typed(&mut app, "run it");
    key(&mut app, KeyCode::Enter);
    let mut call = agent_core::ToolCall {
        id: "1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "sleep 30 && echo done".into(),
        status: agent_core::ToolStatus::Running,
        ..Default::default()
    };
    app.on_event(Event::Tool(call.clone()));
    key(&mut app, KeyCode::Esc);
    call.status = agent_core::ToolStatus::Failed;
    call.output = Some(output.into());
    app.on_event(Event::Tool(call));
    // long enough to be timed
    app.turn.as_mut().unwrap().started -= std::time::Duration::from_secs(3);
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    let sb = scrollback(&mut app);
    assert!(
        sb.contains("◼ run") && sb.contains("stopped") && !sb.contains("✕ run"),
        "{sb}"
    );
    assert!(!sb.contains("cancelled"), "{sb}");
    let p = app.payout.as_ref().unwrap();
    assert_eq!(p.landing, wizard_tui::feel::Landing::Stopped);
    let line = wizard_tui::live::payout_row(p, u64::MAX, true, 120).text();
    assert!(
        line.starts_with("  ◼ Stopped after") && !line.contains("failing"),
        "{line}"
    );
}

/// A message sent now leaves the step's other calls unstarted; wizard reports each.
#[test]
fn a_call_that_was_left_out_reads_as_not_run() {
    let (mut app, _rx) = app();
    typed(&mut app, "run both");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Tool(agent_core::ToolCall {
        id: "1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "cargo test".into(),
        status: agent_core::ToolStatus::Failed,
        output: Some("not run: your message went first".into()),
        ..Default::default()
    }));
    end_turn(&mut app);
    let sb = scrollback(&mut app);
    assert!(sb.contains("◼ run") && sb.contains("not run"), "{sb}");
    assert!(!sb.contains("✕ run"), "{sb}");
    assert_eq!(
        app.payout.as_ref().unwrap().landing,
        wizard_tui::feel::Landing::Clean
    );
}

#[test]
fn a_denied_call_is_not_a_failure() {
    let (mut app, _rx) = app();
    typed(&mut app, "edit it");
    key(&mut app, KeyCode::Enter);
    let req = agent_core::PermissionRequest {
        id: "p".into(),
        tool: "Bash".into(),
        title: "rm -rf build".into(),
        ..Default::default()
    };
    app.on_event(Event::Permission(req));
    arm(&mut app);
    key(&mut app, KeyCode::Esc);
    app.on_event(Event::Tool(agent_core::ToolCall {
        id: "1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "rm -rf build".into(),
        status: agent_core::ToolStatus::Failed,
        output: Some("The user denied this tool call".into()),
        ..Default::default()
    }));
    end_turn(&mut app);
    let sb = scrollback(&mut app);
    assert!(sb.contains("denied") && !sb.contains("✕ run"), "{sb}");
    assert_eq!(
        app.payout.as_ref().unwrap().landing,
        wizard_tui::feel::Landing::Clean
    );
}

#[test]
fn resume_waits_for_the_list_and_keeps_what_was_typed() {
    let (mut app, mut rx) = app();
    app.on_event(Event::Ready {
        session_id: "s0".into(),
        config: Default::default(),
    });
    assert!(
        !sent(&mut rx).contains(&Request::ListSessions),
        "not at startup: wizard reads every session for it"
    );
    typed(&mut app, "/resume");
    key(&mut app, KeyCode::Enter);
    assert!(app.menu.as_ref().is_some_and(|m| m.loading));
    typed(&mut app, "pars");
    key(&mut app, KeyCode::Enter);
    assert!(
        app.menu.is_some(),
        "Enter waits for the list instead of closing it"
    );
    app.on_event(Event::Sessions(vec![
        agent_core::SessionInfo {
            id: "a".into(),
            title: "Fix the parser".into(),
            cwd: String::new(),
            updated: 0,
        },
        agent_core::SessionInfo {
            id: "b".into(),
            title: "Add a flag".into(),
            cwd: String::new(),
            updated: 0,
        },
    ]));
    let m = app.menu.as_ref().unwrap();
    assert_eq!(m.query, "pars");
    assert_eq!(m.selected().map(|i| i.value.as_str()), Some("a"));
}

#[test]
fn the_tab_says_when_the_session_waits_on_you() {
    use agent_core::status::{Kind, State};
    let (mut app, _rx) = app();
    assert_eq!(app.tab_status().state, State::Idle);
    typed(&mut app, "do it");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.tab_status().state, State::Working);
    assert_eq!(app.tab_status().title, "do it");
    app.on_event(Event::Permission(agent_core::PermissionRequest {
        id: "p".into(),
        tool: "Bash".into(),
        title: "rm -rf build".into(),
        ..Default::default()
    }));
    assert_eq!(app.tab_status().state, State::Blocked(Kind::Permission));
    app.pending = None;
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(app.tab_status().state, State::Done);
}

#[test]
fn the_file_list_sees_files_made_after_launch() {
    let dir = std::env::temp_dir().join(format!("wizard-tui-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old.rs"), "").unwrap();
    let (tx, _rx) = unbounded_channel();
    let mut app = App::new(Caps::from_lookup(&|_| None), dir.clone(), tx);
    let (tx, answers) = std::sync::mpsc::channel();
    app.finder = Some(wizard_tui::finder::spawn(dir.clone(), move |f| {
        tx.send(f).is_ok()
    }));
    // the last word on what is typed
    let selected = |app: &mut App, query: &str| loop {
        let wait = std::time::Duration::from_secs(10);
        let f = answers.recv_timeout(wait).expect("an answer");
        let last = f.complete && f.query == query;
        keys::on_found(app, f);
        if last {
            let m = app.menu.as_ref().expect("the list is open");
            return m.selected().map(|i| i.value.clone());
        }
    };
    typed(&mut app, "@ol");
    assert_eq!(selected(&mut app, "ol").as_deref(), Some("old.rs"));
    app.editor.clear();
    app.menu = None;
    std::fs::write(dir.join("newmod.py"), "").unwrap();
    typed(&mut app, "@newm");
    assert_eq!(selected(&mut app, "newm").as_deref(), Some("newmod.py"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_command_sent_for_a_key_mid_turn_never_ends_the_message_after_it() {
    let (mut app, mut rx) = app();
    app.cfg.permission_mode = "acceptEdits".into();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "second");
    key(&mut app, KeyCode::Enter);
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
    );
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    // the command goes first and has the turn to itself
    let reqs = sent(&mut rx);
    assert_eq!(
        reqs.last(),
        Some(&Request::Prompt("/plan".into())),
        "{reqs:?}"
    );
    assert!(app.turn.as_ref().is_some_and(|t| t.command));
    assert_eq!(app.queue, ["second"]);
    app.on_event(Event::TurnStart);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    // only then the message, whose turn is its own
    assert_eq!(sent(&mut rx), [Request::Prompt("second".into())]);
    assert!(app
        .turn
        .as_ref()
        .is_some_and(|t| !t.command && t.prompt == "second"));
}

#[test]
fn providers_are_not_switched_in_the_middle_of_a_turn() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    app.submit("/provider".into());
    assert!(app.menu.is_none() && sent(&mut rx).is_empty());
    assert!(app.flash.is_some(), "it says why");
}

fn ask(app: &mut App, tool: &str, input: serde_json::Value) {
    app.on_event(Event::Permission(agent_core::PermissionRequest {
        id: "q".into(),
        tool: tool.into(),
        kind: if tool == "execute" {
            agent_core::ToolKind::Execute
        } else {
            agent_core::ToolKind::Other
        },
        title: input
            .get("command")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .into(),
        input,
        ..Default::default()
    }));
}

#[test]
fn a_question_that_has_not_been_drawn_cannot_be_answered_however_old_it_is() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    ask(
        &mut app,
        "execute",
        serde_json::json!({"command": "rm -rf build"}),
    );
    app.pending.as_mut().unwrap().since -= std::time::Duration::from_secs(60);
    key(&mut app, KeyCode::Enter);
    assert!(
        sent(&mut rx).is_empty() && app.pending.is_some(),
        "it was never on screen"
    );
    // on screen, then off it again (the ctrl+o view, a stop, a window too small): not answerable
    arm(&mut app);
    app.question_drawn(false);
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty() && app.pending.is_some());
    // back on screen starts the wait again
    app.question_drawn(true);
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty() && app.pending.is_some());
    arm(&mut app);
    key(&mut app, KeyCode::Enter);
    assert!(matches!(
        &sent(&mut rx)[..],
        [Request::Decide { allow: true, .. }]
    ));
}

#[test]
fn a_plan_scrolled_out_of_view_is_shown_before_it_can_be_approved() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    ask(
        &mut app,
        "exit_plan",
        serde_json::json!({"plan": "1. drop the table"}),
    );
    for code in [KeyCode::Enter, KeyCode::Char('1'), KeyCode::Tab] {
        arm(&mut app);
        app.below = 12;
        key(&mut app, code);
        assert!(std::mem::take(&mut app.to_end), "{code:?} goes to the plan");
        assert!(
            sent(&mut rx).is_empty() && app.pending.is_some(),
            "{code:?} only shows it"
        );
        assert!(!app.pending.as_ref().unwrap().armed() && app.editor.is_empty());
    }
}

#[test]
fn the_next_of_several_questions_waits_to_be_seen_too() {
    let (mut app, mut rx) = app();
    app.on_event(Event::TurnStart);
    let q = |t: &str| serde_json::json!({"question": t, "options": [{"label": "yes"}, {"label": "no"}]});
    ask(
        &mut app,
        "AskUserQuestion",
        serde_json::json!({"questions": [q("one?"), q("two?")]}),
    );
    arm(&mut app);
    key(&mut app, KeyCode::Char('1'));
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty() && app.pending.as_ref().unwrap().question == 1);
}

#[test]
fn the_question_is_pinned_and_shows_the_whole_command() {
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (60, 30);
    app.on_event(Event::TurnStart);
    let cmd = format!(
        "git status {} && rm -rf /important",
        "--porcelain ".repeat(8)
    );
    ask(&mut app, "execute", serde_json::json!({ "command": cmd }));
    let (rows, _, flow) = wizard_tui::live::build(&mut app);
    let pinned: Vec<String> = rows[flow..].iter().map(|l| l.text()).collect();
    assert!(
        pinned.iter().any(|r| r.contains("1 allow")),
        "pinned, so scrolling cannot hide it: {pinned:?}"
    );
    let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    assert!(
        squash(&pinned.concat()).contains(&squash("&& rm -rf /important")),
        "{pinned:?}"
    );
    // more than fits says so, and ctrl+o has all of it
    app.pending = None;
    let long: String = (0..60).map(|i| format!("echo step-{i}\n")).collect();
    ask(&mut app, "execute", serde_json::json!({ "command": long }));
    let (rows, _, flow) = wizard_tui::live::build(&mut app);
    assert!(
        rows[flow..].len() <= app.rows,
        "{} rows",
        rows[flow..].len()
    );
    let text: String = rows[flow..].iter().map(|l| l.text() + "\n").collect();
    assert!(text.contains("more") && text.contains("ctrl+o"), "{text}");
    assert!(app
        .transcript_rows(80)
        .iter()
        .any(|l| l.text().contains("step-59")));
}

#[test]
fn a_dialog_title_of_several_lines_wraps_at_any_width() {
    let (mut app, _rx) = app();
    app.on_event(Event::TurnStart);
    // pi's `ctx.ui.confirm(title, message)` is one title: the two joined by a line break
    let title = "Delete the build directory?\nIt holds 3 GB of artifacts that take twenty minutes to rebuild";
    let q = serde_json::json!({
        "header": "A header that is longer than a narrow row",
        "question": title,
        "options": [{"label": "Yes"}, {"label": "No"}],
    });
    ask(
        &mut app,
        "AskUserQuestion",
        serde_json::json!({"questions": [q]}),
    );
    for cols in [20, 33, 80] {
        app.cols = cols;
        let (rows, _, flow) = wizard_tui::live::build(&mut app);
        let text: Vec<String> = rows[flow..].iter().map(|l| l.text()).collect();
        for row in &text {
            assert!(!row.contains('\n'), "{cols}: a break inside a row: {row:?}");
            assert!(
                wizard_tui::text::width(row) <= cols,
                "{cols}: {row:?} overflows"
            );
        }
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let all = squash(&text.concat());
        assert!(
            all.contains(&squash("Delete the build directory?")),
            "{cols}: {text:?}"
        );
        assert!(
            all.contains(&squash("twenty minutes to rebuild")),
            "{cols}: {text:?}"
        );
        assert!(
            all.contains(&squash("narrow row")),
            "{cols}: the header is cut: {text:?}"
        );
        let first = text.iter().position(|r| r.contains("Delete the")).unwrap();
        assert!(
            !text[first].contains("It holds"),
            "{cols}: the break between title and message is kept: {text:?}"
        );
    }
}

#[test]
fn an_extensions_message_starts_a_turn_or_waits_for_the_running_one() {
    let (mut app, mut rx) = app();
    app.on_event(Event::UserMessage("check the logs".into()));
    assert!(
        matches!(&sent(&mut rx)[..], [Request::Prompt(t)] if t == "check the logs"),
        "idle: it is sent"
    );
    assert!(scrollback(&mut app).contains("check the logs"), "and shown");
    app.on_event(Event::UserMessage("then the tests".into()));
    assert!(sent(&mut rx).is_empty(), "a turn runs: it waits");
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert!(matches!(&sent(&mut rx)[..], [Request::Prompt(t)] if t == "then the tests"));
}

fn stuck_turn(app: &mut App) {
    typed(app, "run it");
    key(app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    app.on_event(Event::Tool(agent_core::ToolCall {
        id: "t1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "sleep 31".into(),
        status: agent_core::ToolStatus::Running,
        ..Default::default()
    }));
}

fn restarted(app: &mut App) {
    app.on_event(Event::History {
        session_id: "s1".into(),
        items: vec![agent_core::HistoryItem::User("run it".into())],
    });
    app.on_event(Event::Ready {
        session_id: "s1".into(),
        config: Default::default(),
    });
}

#[test]
fn a_restart_after_a_stop_ends_the_turn() {
    let (mut app, mut rx) = app();
    app.on_event(Event::Ready {
        session_id: "s1".into(),
        config: Default::default(),
    });
    stuck_turn(&mut app);
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
    );
    sent(&mut rx);
    let before = app.log.len();
    restarted(&mut app);
    assert!(app.turn.is_none(), "the turn is over");
    assert_eq!(app.calls["t1"].status, agent_core::ToolStatus::Failed);
    assert_eq!(app.quiet_calls.get("t1").copied(), Some("stopped"));
    // the conversation is on screen already, so it is not drawn a second time
    let again = app.log[before..]
        .iter()
        .filter(|e| matches!(e, wizard_tui::app::LogEntry::User(_)));
    assert_eq!(again.count(), 0);
    // and the next message goes out
    typed(&mut app, "still there?");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Prompt("still there?".into())]);
}

#[test]
fn a_message_queued_behind_a_stuck_turn_goes_once_wizard_is_back() {
    let (mut app, mut rx) = app();
    app.on_event(Event::Ready {
        session_id: "s1".into(),
        config: Default::default(),
    });
    stuck_turn(&mut app);
    typed(&mut app, "next");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    sent(&mut rx);
    restarted(&mut app);
    let prompts = sent(&mut rx)
        .into_iter()
        .filter(|r| matches!(r, Request::Prompt(_)));
    assert_eq!(
        prompts.collect::<Vec<_>>(),
        [Request::Prompt("next".into())],
        "once, not twice"
    );
    assert!(app
        .turn
        .as_ref()
        .is_some_and(|t| t.prompt == "next" && !t.stopping));
}

/// The turn the jackpot was once wrong about, on the TUI's own events.
fn landed(calls: &[(&str, serde_json::Value, bool)]) -> (wizard_tui::feel::Landing, String) {
    let (mut app, _rx) = app();
    typed(&mut app, "change it");
    key(&mut app, KeyCode::Enter);
    for (i, (kind, input, ok)) in calls.iter().enumerate() {
        app.on_event(Event::Tool(agent_core::ToolCall {
            id: i.to_string(),
            kind: match *kind {
                "edit" => agent_core::ToolKind::Edit,
                _ => agent_core::ToolKind::Execute,
            },
            name: kind.to_string(),
            input: input.clone(),
            status: match ok {
                true => agent_core::ToolStatus::Completed,
                false => agent_core::ToolStatus::Failed,
            },
            ..Default::default()
        }));
    }
    // long enough to be timed
    app.turn.as_mut().unwrap().started -= std::time::Duration::from_secs(3);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let p = app.payout.as_mut().unwrap();
    assert!(p.at.ends_with('M'), "a turn says when it ended: {:?}", p.at);
    // what it adds up to, not what time it is
    p.at.clear();
    let p = app.payout.as_ref().unwrap();
    (
        p.landing,
        wizard_tui::live::payout_row(p, u64::MAX, true, 120).text(),
    )
}

#[test]
fn one_passing_test_does_not_win_over_a_failing_suite() {
    use serde_json::json;
    use wizard_tui::feel::Landing;
    let edit = ("edit", json!({"path": "main.py"}), true);
    let suite = json!({"command": "python3 -m unittest"});
    let one = json!({"command": "python3 -m unittest test_main.T.test_type"});
    let (l, row) = landed(&[
        edit.clone(),
        ("run", suite.clone(), false),
        ("run", one, true),
    ]);
    assert_eq!(l, Landing::Red, "{row}");
    assert!(!row.contains("green") && row.contains("failing"), "{row}");
    // a pass from before the edit, and one that has not ended, win nothing
    let (l, row) = landed(&[("run", suite.clone(), true), edit.clone()]);
    assert_eq!(l, Landing::Clean, "{row}");
    let bg = json!({"command": "python3 -m unittest", "run_in_background": true});
    let (l, row) = landed(&[edit.clone(), ("run", bg, true)]);
    assert_eq!(l, Landing::Clean, "{row}");
    // and one after it does
    assert_eq!(landed(&[edit, ("run", suite, true)]).0, Landing::Jackpot);
}

#[test]
fn the_footer_counts_background_shells_and_ctrl_b_leaves_no_note_behind() {
    let (mut app, mut rx) = app();
    ready_in(&mut app, "bg");
    let mut screen = Screen::new(&mut app, 100, 30);
    let footer = |app: &mut App, screen: &mut Screen| screen.rows(app).join("\n");
    assert!(!footer(&mut app, &mut screen).contains("shell"));
    typed(&mut app, "hang");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    app.on_event(run_call(
        "1",
        "sleep 60",
        agent_core::ToolStatus::Running,
        None,
    ));
    app.background();
    assert!(footer(&mut app, &mut screen).contains("moving the running command"));
    app.on_event(Event::Usage(agent_core::Usage {
        background_tasks: 1,
        ..Default::default()
    }));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let row = footer(&mut app, &mut screen);
    assert!(
        row.contains("1 shell") && !row.contains("moving the running"),
        "{row}"
    );
    app.on_event(Event::Usage(agent_core::Usage {
        background_tasks: 2,
        ..Default::default()
    }));
    assert!(footer(&mut app, &mut screen).contains("2 shells"));
}

#[test]
fn a_long_run_of_commands_is_one_row_after_the_first_few() {
    use agent_core::{ToolKind, ToolStatus};
    let (mut app, _rx) = app();
    typed(&mut app, "loop");
    key(&mut app, KeyCode::Enter);
    for n in 1..=300 {
        app.on_event(Event::Tool(agent_core::ToolCall {
            id: format!("c{n}"),
            kind: ToolKind::Execute,
            name: "execute".into(),
            title: format!("echo step {n}"),
            output: Some(format!("step {n}")),
            status: ToolStatus::Completed,
            ..Default::default()
        }));
    }
    app.on_event(Event::TextDelta("Done.".into()));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let sb = scrollback(&mut app);
    assert!(sb.contains("run  echo step 3"), "{sb}");
    assert!(!sb.contains("echo step 4"), "{sb}");
    assert!(sb.contains("ran 297 commands"), "{sb}");
}

#[test]
fn routine_calls_fold_into_one_row_and_the_rest_stand_out() {
    use agent_core::{ToolKind, ToolStatus};
    let (mut app, _rx) = app();
    typed(&mut app, "fix it");
    key(&mut app, KeyCode::Enter);
    let mut n = 0;
    let mut call = |app: &mut App, kind, name: &str, title: &str, ok: bool| {
        n += 1;
        app.on_event(Event::Tool(agent_core::ToolCall {
            id: format!("c{n}"),
            kind,
            name: name.into(),
            title: title.into(),
            output: Some("Process, not slogans.".into()),
            status: if ok {
                ToolStatus::Completed
            } else {
                ToolStatus::Failed
            },
            ..Default::default()
        }));
    };
    app.on_event(Event::ThoughtDelta("hm".into()));
    call(&mut app, ToolKind::Other, "manual", "", true);
    call(&mut app, ToolKind::Search, "list_files", "src", true);
    app.on_event(Event::ThoughtDelta("hmm".into()));
    for f in ["a.rs", "b.rs", "a.rs"] {
        call(&mut app, ToolKind::Read, "read_file", f, true);
    }
    // it grows on screen before it is done
    let (rows, _, flow) = wizard_tui::live::build(&mut app);
    let live: Vec<String> = rows[..flow].iter().map(|l| l.text()).collect();
    let fold = "used manual, listed src, read 2 files";
    assert!(live.iter().any(|r| r.trim() == fold), "{live:?}");
    // a command ends it and keeps a row of its own
    call(&mut app, ToolKind::Execute, "execute", "git status", true);
    call(&mut app, ToolKind::Execute, "execute", "cargo test", true);
    call(&mut app, ToolKind::Read, "read_file", "gone.rs", false);
    call(&mut app, ToolKind::Read, "read_file", "c.rs", true);
    app.on_event(Event::TextDelta("Done.".into()));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let sb = scrollback(&mut app);
    let at = |s: &str| sb.find(s).unwrap_or_else(|| panic!("no {s:?} in {sb}"));
    let order = [
        fold,
        "run  git status",
        "run  cargo test",
        "read  gone.rs",
        "read c.rs",
        "Done.",
    ]
    .map(at);
    assert!(order.is_sorted(), "{order:?} {sb}");
    assert_eq!(
        sb.matches("Process, not slogans").count(),
        3,
        "the two commands' and the failure's, and no read's: {sb}"
    );
    assert!(!sb.contains("thought"), "{sb}");
    // nothing is lost: ctrl+o has every output
    let all: String = app
        .transcript_rows(80)
        .iter()
        .map(|l| l.text() + "\n")
        .collect();
    assert_eq!(all.matches("Process, not slogans").count(), n, "{all}");
}

/// Ends a turn that took a few seconds: an instant one is not summed up.
fn end_turn(app: &mut App) {
    app.turn.as_mut().unwrap().started -= std::time::Duration::from_secs(3);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
}

#[test]
fn an_instant_turn_is_summed_up_only_if_it_was_cut_short() {
    for (stop, said) in [
        (StopReason::EndTurn, false),
        (StopReason::Cancelled, true),
        (StopReason::Error, true),
    ] {
        let (mut app, _rx) = app();
        typed(&mut app, "go");
        key(&mut app, KeyCode::Enter);
        app.on_event(Event::TurnEnd(stop));
        assert_eq!(app.payout.is_some(), said, "{stop:?}");
    }
}

#[test]
fn an_instant_error_that_was_explained_gets_no_summary() {
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Warn,
        text: "the provider refused the key".into(),
    });
    app.on_event(Event::TurnEnd(StopReason::Error));
    assert!(app.payout.is_none());
}

/// The conversation as full screen shows it: what is committed, then what is still moving.
fn shown(app: &mut App, past: &mut Vec<wizard_tui::piece::Piece>) -> Vec<String> {
    let (live, _, flow) = wizard_tui::live::build(app);
    past.append(&mut app.commits);
    let ctx = wizard_tui::piece::Ctx {
        caps: &app.caps,
        cwd: &app.cwd,
    };
    let past = past.iter().flat_map(|p| p.render(app.cols, &ctx));
    let rows = past.filter(|l| !l.rowless).chain(live[..flow].to_vec());
    rows.map(|l| l.text()).collect()
}

fn row_of(rows: &[String], what: &str) -> usize {
    let at = rows.iter().position(|r| r.contains(what));
    at.unwrap_or_else(|| panic!("no {what:?} in {rows:#?}"))
}

fn running(id: &str, kind: agent_core::ToolKind, name: &str, title: &str) -> agent_core::ToolCall {
    agent_core::ToolCall {
        id: id.into(),
        kind,
        name: name.into(),
        title: title.into(),
        status: agent_core::ToolStatus::Running,
        ..Default::default()
    }
}

fn finished(mut call: agent_core::ToolCall) -> agent_core::ToolCall {
    call.status = agent_core::ToolStatus::Completed;
    call
}

#[test]
fn a_call_ends_on_the_row_it_ran_on() {
    use agent_core::ToolKind::*;
    for (kind, name, title, after) in [
        (Execute, "execute", "sleep 3", "sleep 3"),
        (Execute, "execute", "cargo test", "cargo test"),
        (Read, "read_file", "a.rs", "read a.rs"),
    ] {
        let (mut app, _rx) = app();
        let mut past = Vec::new();
        typed(&mut app, "go");
        key(&mut app, KeyCode::Enter);
        app.on_event(Event::TextDelta("I will wait.".into()));
        shown(&mut app, &mut past);
        let call = running("1", kind, name, title);
        app.on_event(Event::Tool(call.clone()));
        let rows = shown(&mut app, &mut past);
        let at = row_of(&rows, title);
        assert!(
            rows[at - 1].trim().is_empty(),
            "a blank row above: {rows:#?}"
        );
        let status = row_of(&rows, "…");
        app.on_event(Event::Tool(finished(call)));
        let rows = shown(&mut app, &mut past);
        assert_eq!(row_of(&rows, after), at, "{rows:#?}");
        assert_eq!(row_of(&rows, "…"), status, "nor does the status: {rows:#?}");
    }
}

#[test]
fn parallel_calls_keep_their_rows_whichever_ends_first() {
    let (mut app, _rx) = app();
    let mut past = Vec::new();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let agent = |id: &str, what: &str| running(id, agent_core::ToolKind::Other, "task", what);
    let calls = [
        agent("1", "first"),
        agent("2", "second"),
        agent("3", "third"),
    ];
    for c in &calls {
        app.on_event(Event::Tool(c.clone()));
    }
    let names = ["first", "second", "third"];
    let before = shown(&mut app, &mut past);
    let at = names.map(|n| row_of(&before, n));
    for i in [1, 2, 0] {
        app.on_event(Event::Tool(finished(calls[i].clone())));
        let rows = shown(&mut app, &mut past);
        assert_eq!(
            names.map(|n| row_of(&rows, n)),
            at,
            "after {}: {rows:#?}",
            names[i]
        );
    }
    // text does not wait for a call that is still running
    app.on_event(Event::Tool(agent("4", "fourth")));
    app.on_event(Event::Tool(agent("5", "fifth")));
    app.on_event(Event::Tool(finished(agent("5", "fifth"))));
    app.on_event(Event::TextDelta("Meanwhile.".into()));
    let rows = shown(&mut app, &mut past);
    assert!(
        row_of(&rows, "fifth") < row_of(&rows, "Meanwhile."),
        "{rows:#?}"
    );
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let rows = shown(&mut app, &mut past);
    for n in ["first", "second", "third", "fourth", "fifth"] {
        assert_eq!(
            rows.iter().filter(|r| r.contains(n)).count(),
            1,
            "{n}: {rows:#?}"
        );
    }
}

#[test]
fn running_and_finished_routine_calls_share_one_row() {
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let read = |id: &str, f: &str| running(id, agent_core::ToolKind::Read, "read_file", f);
    app.on_event(Event::Tool(finished(read("1", "a.rs"))));
    app.on_event(Event::Tool(read("2", "b.rs")));
    app.on_event(Event::Tool(read("3", "c.rs")));
    let rows = shown(&mut app, &mut Vec::new());
    let calls: Vec<_> = rows.iter().filter(|r| r.contains("read")).collect();
    assert_eq!(
        calls.len(),
        1,
        "said once, not by the status too: {rows:#?}"
    );
    assert!(calls[0].contains("read a.rs, reading 2 files"), "{calls:?}");
}

#[test]
fn the_summary_lands_on_the_row_of_the_status() {
    for text in ["", "All done."] {
        let (mut app, _rx) = app();
        let mut past = Vec::new();
        typed(&mut app, "go");
        key(&mut app, KeyCode::Enter);
        app.on_event(Event::TextDelta(text.into()));
        let rows = shown(&mut app, &mut past);
        let at = row_of(&rows, "…");
        end_turn(&mut app);
        let rows = shown(&mut app, &mut past);
        assert_eq!(row_of(&rows, " for "), at, "as it lands: {rows:#?}");
        app.land_payout();
        let rows = shown(&mut app, &mut past);
        assert_eq!(row_of(&rows, " for "), at, "and for good: {rows:#?}");
    }
    // scrolled back, where the end is out of sight, the status is pinned
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    app.below = 9;
    let (rows, _, flow) = wizard_tui::live::build(&mut app);
    assert!(rows[flow..].iter().any(|l| l.text().contains('…')));
    // and so is what it lands on, until the end is in sight or another turn starts
    let pinned = |app: &mut App| {
        let (rows, _, flow) = wizard_tui::live::build(app);
        rows[flow..].iter().any(|l| l.text().contains(" for "))
    };
    end_turn(&mut app);
    assert!(pinned(&mut app), "as it lands");
    app.land_payout();
    assert!(pinned(&mut app), "and for good");
    app.below = 0;
    assert!(!pinned(&mut app));
    app.below = 9;
    assert!(!pinned(&mut app), "it was seen");
    for what in ["again", "once more"] {
        typed(&mut app, what);
        key(&mut app, KeyCode::Enter);
        app.below = 9;
        assert!(!pinned(&mut app), "a turn has a status of its own");
        end_turn(&mut app);
        assert!(pinned(&mut app));
        app.land_payout();
    }
}

#[test]
fn the_status_says_what_came_last_and_when_nothing_does() {
    let (mut app, _rx) = app();
    typed(&mut app, "write a file");
    key(&mut app, KeyCode::Enter);
    let status = |app: &mut App| {
        let rows = shown(app, &mut Vec::new());
        rows[row_of(&rows, "…")].clone()
    };
    app.on_event(Event::ThoughtDelta("hmm".into()));
    assert!(status(&mut app).contains("thinking"));
    app.on_event(Event::TextDelta("I will write it now.".into()));
    let row = status(&mut app);
    assert!(
        row.contains("~") && row.contains(" tokens"),
        "an estimate says so, and of what: {row}"
    );
    assert!(
        !row.contains("writing") && !row.contains("thinking"),
        "{row}"
    );
    // the model is making the call, and nothing says how far it is
    let quiet = |app: &mut App, s| {
        app.turn.as_mut().unwrap().started -= std::time::Duration::from_secs(s);
        status(app)
    };
    let row = quiet(&mut app, 3);
    assert!(
        row.contains("waiting for the model") && !row.contains("writing"),
        "{row}"
    );
    let row = quiet(&mut app, 9);
    assert!(
        row.contains("· 12s ·") && row.ends_with("waiting for the model"),
        "{row}"
    );
    // the call arrives whole, and what it took to write it counts
    let before = app.turn.as_ref().unwrap().tokens.target();
    let mut call = running("1", agent_core::ToolKind::Edit, "write_file", "big.rs");
    call.input = serde_json::json!({ "content": "x".repeat(4000) });
    app.on_event(Event::Tool(call.clone()));
    let after = app.turn.as_ref().unwrap().tokens.target();
    assert!(after >= before + 1000, "{before} {after}");
    assert!(!status(&mut app).contains("waiting"));
    app.on_event(Event::Tool(finished(call)));
    assert_eq!(app.turn.as_ref().unwrap().tokens.target(), after, "once");
    let row = status(&mut app);
    // it rolls up to what `target` says, above
    assert!(row.contains("· ~") && row.ends_with(" tokens"), "{row}");
}

#[test]
fn a_long_paste_is_one_marker_and_is_sent_whole() {
    let (mut app, mut rx) = app();
    let log: String = (1..=60).map(|i| format!("line {i}\n")).collect();
    typed(&mut app, "fix this: ");
    keys::on_paste(&mut app, &log.replace('\n', "\r\n"));
    typed(&mut app, " thanks");
    assert_eq!(app.editor.text(), "fix this: [pasted #1 · 60 lines] thanks");
    // ctrl+w from right after it takes the marker and nothing is left of it
    for _ in 0.." thanks".len() {
        key(&mut app, KeyCode::Left);
    }
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    );
    assert!(
        !app.editor.text().contains("pasted"),
        "{}",
        app.editor.text()
    );
    app.editor.set_text("fix this: ");
    app.editor.set_cursor(10);
    keys::on_paste(&mut app, &log);
    key(&mut app, KeyCode::Backspace);
    assert_eq!(app.editor.text(), "fix this: ", "one backspace");
    // sent whole, shown short, and it comes back from the history as the marker
    keys::on_paste(&mut app, &log);
    key(&mut app, KeyCode::Enter);
    let want = format!("fix this: {}", log.trim_end());
    assert_eq!(sent(&mut rx), [Request::Prompt(want)]);
    let sb = scrollback(&mut app);
    assert!(
        sb.contains("line 3") && !sb.contains("line 40") && sb.contains("rows"),
        "{sb}"
    );
    key(&mut app, KeyCode::Up);
    assert_eq!(app.editor.text(), "fix this: [pasted #1 · 60 lines]");
    // queued behind the turn, then taken back to edit
    key(&mut app, KeyCode::Enter);
    assert!(app.queue[0].contains("line 60"));
    key(&mut app, KeyCode::Up);
    assert!(
        app.editor.text().starts_with("fix this: [pasted #1"),
        "{}",
        app.editor.text()
    );
    // the same again opens it up
    app.editor.clear();
    keys::on_paste(&mut app, &log);
    keys::on_paste(&mut app, &log);
    assert_eq!(app.editor.text(), log);
}

#[test]
fn a_path_is_not_a_command() {
    let (mut app, mut rx) = app();
    keys::on_paste(&mut app, "/tmp/nowhere/shot.png");
    assert!(app.menu.is_none());
    typed(&mut app, " what is this");
    key(&mut app, KeyCode::Enter);
    assert!(app.turn.as_ref().is_some_and(|t| !t.command));
    assert_eq!(sent(&mut rx).len(), 1);
    let (mut app, _rx) = self::app();
    typed(&mut app, "/mod");
    assert!(app.menu.is_some());
}

#[test]
fn the_footer_says_plan_only_once_wizard_does() {
    let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    let footer = |app: &mut App| {
        let (rows, ..) = wizard_tui::live::build(app);
        rows.last().unwrap().text()
    };
    let says = |app: &mut App, text: &str| {
        app.on_event(Event::Notice {
            level: agent_core::NoticeLevel::Info,
            text: text.into(),
        });
    };
    let (mut app, mut rx) = app();
    app.cfg.permission_mode = "acceptEdits".into();
    typed(&mut app, "edit things");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    keys::on_key(&mut app, back_tab);
    assert!(
        !app.plan && sent(&mut rx).is_empty(),
        "this turn can still edit"
    );
    app.flash = None;
    assert!(
        footer(&mut app).contains("plan after this turn"),
        "{}",
        footer(&mut app)
    );
    // again takes it back
    keys::on_key(&mut app, back_tab);
    app.flash = None;
    assert!(!footer(&mut app).contains("plan"));
    keys::on_key(&mut app, back_tab);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(sent(&mut rx), [Request::Prompt("/plan".into())]);
    app.flash = None;
    assert!(
        !app.plan && !footer(&mut app).contains("plan"),
        "asked for, not on"
    );
    says(&mut app, "plan mode on — the agent investigates read-only");
    assert!(app.plan && footer(&mut app).contains("plan"));
}

#[test]
fn a_bang_command_goes_to_wizard_and_waits_its_turn() {
    let (mut app, mut rx) = app();
    typed(&mut app, "!seq 1 10");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Shell("seq 1 10".into())]);
    assert!(app.turn.is_some());
    // while it runs, the next one is queued like any message
    typed(&mut app, "!ls");
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty() && app.queue == ["!ls"]);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(sent(&mut rx), [Request::Shell("ls".into())]);
}

#[test]
fn ctrl_y_puts_back_a_cut_and_ctrl_c_keeps_the_draft() {
    let (mut app, mut rx) = app();
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    typed(&mut app, "alpha beta");
    keys::on_key(&mut app, ctrl('w'));
    keys::on_key(&mut app, ctrl('a'));
    keys::on_key(&mut app, ctrl('y'));
    assert_eq!(app.editor.text(), "betaalpha ");
    // a cleared draft is one ↑ away
    keys::on_key(&mut app, ctrl('c'));
    assert!(app.editor.is_empty() && app.quit_armed.is_none());
    key(&mut app, KeyCode::Up);
    assert_eq!(app.editor.text(), "betaalpha ");
    // once sent, nothing is cut, and ctrl+y copies the last reply again
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    assert!(!app.editor.has_kill());
}

#[test]
fn ctrl_f_opens_the_session_with_a_search() {
    let (mut app, _rx) = app();
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
    );
    assert!(app.view.is_none(), "nothing to search yet");
    app.echo_user("hello");
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
    );
    assert_eq!(
        app.view.as_ref().and_then(|v| v.typing.as_deref()),
        Some("")
    );
}

#[test]
fn a_running_command_can_be_read_whole_on_screen_and_in_the_transcript() {
    let squash = |s: &str| s.split_whitespace().collect::<String>();
    let long = format!(
        "for i in 1 2 3; do {}; done && rm -rf build",
        "echo step; ".repeat(12)
    );
    for cmd in [long.as_str(), "mkdir -p x &&\ncargo test &&\nrm -rf build"] {
        let (mut app, _rx) = app();
        (app.cols, app.rows) = (80, 30);
        typed(&mut app, "go");
        key(&mut app, KeyCode::Enter);
        let mut call = running("1", agent_core::ToolKind::Execute, "execute", cmd);
        call.input = serde_json::json!({ "command": cmd });
        call.output = Some("step 1\nstep 2\n".into());
        app.on_event(Event::Tool(call.clone()));
        let rows = shown(&mut app, &mut Vec::new()).concat();
        assert!(squash(&rows).contains(&squash(cmd)), "{rows}");
        let all = |app: &App| {
            app.transcript_rows(80)
                .iter()
                .map(|l| l.text() + "\n")
                .collect::<String>()
        };
        let text = all(&app);
        assert!(
            squash(&text).contains(&squash(cmd)) && text.contains("step 1"),
            "{text}"
        );
        // and whole there once it has ended
        app.on_event(Event::Tool(finished(call)));
        assert!(squash(&all(&app)).contains(&squash(cmd)), "{}", all(&app));
    }
    // one taller than the screen says how much is missing, and the composer stays
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (80, 20);
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let cmd: String = (0..60).map(|i| format!("echo {i}\n")).collect();
    let mut call = running("1", agent_core::ToolKind::Execute, "execute", "echo");
    call.input = serde_json::json!({ "command": cmd });
    app.on_event(Event::Tool(call));
    let rows = shown(&mut app, &mut Vec::new());
    assert!(
        rows.len() < 30 && rows.iter().any(|r| r.contains("more rows · ctrl+o")),
        "{rows:#?}"
    );
}

#[test]
fn a_running_command_shows_its_last_lines_in_rows_that_stay() {
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (60, 30);
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let mut call = running("1", agent_core::ToolKind::Execute, "execute", "make");
    call.input = serde_json::json!({ "command": "make" });
    app.on_event(Event::Tool(call.clone()));
    let under = |app: &mut App| -> Vec<String> {
        let rows = shown(app, &mut Vec::new());
        let at = row_of(&rows, "make");
        rows[at + 1..]
            .iter()
            .take_while(|r| r.starts_with("     "))
            .map(|r| r[5..].to_string())
            .collect()
    };
    assert!(under(&mut app).is_empty(), "it has said nothing yet");
    call.output = Some("first\n".into());
    app.on_event(Event::Tool(call.clone()));
    assert_eq!(under(&mut app), ["first", "", ""]);
    let long = "x".repeat(200);
    call.output = Some(format!(
        "old\n\u{1b}[32mgreen\u{1b}[0m\u{7}\n\n{long}\n 10%\r 90%\r"
    ));
    app.on_event(Event::Tool(call.clone()));
    let tail = under(&mut app);
    assert_eq!(tail.len(), 3, "{tail:#?}");
    assert_eq!((tail[0].as_str(), tail[2].as_str()), ("green", " 90%"));
    assert!(
        tail[1].starts_with("xxx") && tail[1].chars().count() <= 55,
        "{tail:#?}"
    );
    // once it ends the usual body says it, once
    call.output = Some("first\nlast\n".into());
    app.on_event(Event::Tool(finished(call)));
    let rows = shown(&mut app, &mut Vec::new()).join("\n");
    assert_eq!(rows.matches("last").count(), 1, "{rows}");
}

#[test]
fn the_transcript_has_running_subagents_and_their_steps_and_holds_still() {
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (80, 12);
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let agent = running(
        "a",
        agent_core::ToolKind::Other,
        "task",
        "survey the callers",
    );
    app.on_event(Event::Tool(agent));
    let mut step = running(
        "s",
        agent_core::ToolKind::Read,
        "read_file",
        "deep/inside.rs",
    );
    step.parent_id = Some("a".into());
    app.on_event(Event::Tool(step.clone()));
    let mut v = wizard_tui::view::View::default();
    let first = v.frame(&app, 12);
    assert!(first.contains("survey the callers") && first.contains("deep/inside.rs"));
    // it grows as output comes, and a reader who scrolled up stays where they are
    step.output = Some((0..40).map(|i| format!("out {i}\n")).collect());
    step.status = agent_core::ToolStatus::Completed;
    app.on_event(Event::Tool(step.clone()));
    assert!(v.frame(&app, 12).contains("out 39"));
    v.up = 20;
    let reading = v.frame(&app, 12).lines().nth(3).map(str::to_string);
    step.id = "t".into();
    app.on_event(Event::Tool(step));
    assert_eq!(
        v.frame(&app, 12).lines().nth(3).map(str::to_string),
        reading
    );
}

/// The screen of a full-screen frame, as the terminal has it.
struct Screen(wizard_tui::full::Full, vt100::Parser);

impl Screen {
    fn new(app: &mut App, cols: u16, rows: u16) -> Screen {
        let enc = wizard_tui::text::Encoding {
            color: false,
            links: false,
        };
        let full = wizard_tui::full::Full::new(cols, rows, enc);
        (app.fullscreen, app.cols, app.rows) = (true, full.row_cols(), rows as usize);
        Screen(full, vt100::Parser::new(rows, cols, 0))
    }

    fn rows(&mut self, app: &mut App) -> Vec<String> {
        let (live, cursor, flow) = wizard_tui::live::build(app);
        let commits = std::mem::take(&mut app.commits);
        let ctx = wizard_tui::piece::Ctx {
            caps: &app.caps,
            cwd: &app.cwd,
        };
        if std::mem::take(&mut app.start_over) {
            self.0.start_over();
        }
        self.0.push(commits, &ctx);
        self.0.overlay = std::mem::take(&mut app.overlay);
        let bytes = self.0.frame(&ctx, &live, flow, cursor);
        self.1.process(bytes.as_bytes());
        let cols = self.1.screen().size().1;
        self.1.screen().rows(0, cols).collect()
    }
}

#[test]
fn the_composer_and_the_conversation_stay_put_under_every_menu() {
    use wizard_tui::menu::List;
    for long in [false, true] {
        for (cols, height) in [(100, 30), (80, 24), (60, 14)] {
            let (mut app, _rx) = app();
            app.commands = vec![agent_core::SlashCommand {
                name: "compact".into(),
                ..Default::default()
            }];
            let mut screen = Screen::new(&mut app, cols, height);
            if long {
                let text: String = (0..60).map(|i| format!("row {i}\n\n")).collect();
                app.on_event(Event::History {
                    session_id: "s".into(),
                    items: vec![agent_core::HistoryItem::Assistant(text)],
                });
            }
            let idle = screen.rows(&mut app);
            let n = idle.len();
            let check = |now: Vec<String>, what: &str| {
                let at = format!("{what}, long {long}, {cols}x{height}: {now:#?}");
                assert!(now[n - 2].starts_with('›'), "the composer, {at}");
                assert_eq!(now[n - 1], idle[n - 1], "the footer, {at}");
                assert_eq!(now[n - 3], idle[n - 3], "the rule, {at}");
                // what is above the menu has not moved
                let first = (0..n).find(|&i| now[i] != idle[i]).unwrap_or(n);
                assert!(first > 0 && n - first <= 16, "{first}, {at}");
            };
            for draft in ["/", "/c", "/comp", "/zzz", "/", ""] {
                app.editor.set_text(draft);
                keys::refresh_menu(&mut app);
                check(screen.rows(&mut app), draft);
            }
            for list in [
                List::models(&app.cfg),
                List::sessions(&[], &app.cwd),
                List::from_picker(&agent_core::provider_flow::Flow::new().view()),
                List::history(
                    ["one".to_string(), "two".to_string()]
                        .iter()
                        .map(|s| s.as_str()),
                ),
                List::rewind(&["first".to_string(), "second".to_string()]),
                List::files(0),
            ] {
                let what = format!("{:?}", list.kind);
                app.menu = Some(list);
                check(screen.rows(&mut app), &what);
            }
            app.menu = None;
            app.help = true;
            let help = screen.rows(&mut app);
            assert_eq!(help[n - 3..], idle[n - 3..], "help, {cols}x{height}");
            app.help = false;
            assert_eq!(screen.rows(&mut app), idle, "and all of it comes back");
        }
    }
}

fn config() -> agent_core::Config {
    let model = |id: &str| agent_core::ModelOption {
        id: id.into(),
        name: String::new(),
        provider: "xai".into(),
    };
    agent_core::Config {
        model: "xai/grok-4.7".into(),
        models: vec![model("xai/grok-4.7"), model("xai/grok-4.6")],
        effort: "high".into(),
        efforts: vec!["low".into(), "high".into()],
        ..Default::default()
    }
}

fn last_row(app: &mut App) -> String {
    app.flash = None;
    let (rows, ..) = wizard_tui::live::build(app);
    rows.last().unwrap().text()
}

#[test]
fn a_setting_is_shown_as_made_only_once_wizard_says_so() {
    let (mut app, mut rx) = app();
    app.on_event(Event::ConfigChanged(config()));
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    typed(&mut app, "/model");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::SetModel("xai/grok-4.6".into())]);
    let row = last_row(&mut app);
    assert!(row.contains("grok-4.7 → grok-4.6 after this turn"), "{row}");
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert!(
        last_row(&mut app).contains("grok-4.7 → grok-4.6…"),
        "asked for, not made"
    );
    let made = agent_core::Config {
        model: "xai/grok-4.6".into(),
        ..config()
    };
    app.on_event(Event::ConfigChanged(made));
    let row = last_row(&mut app);
    assert!(row.contains("grok-4.6") && !row.contains('→'), "{row}");
    // one that wizard refuses is not shown any more, and its reason is
    app.set(wizard_tui::app::Setting::Effort, "low");
    assert!(last_row(&mut app).contains("high → low…"));
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Error,
        text: "Could not change the setting: no".into(),
    });
    assert!(!last_row(&mut app).contains('→'));
}

#[test]
fn effort_is_a_list_and_takes_a_value() {
    let (mut app, mut rx) = app();
    app.on_event(Event::ConfigChanged(config()));
    typed(&mut app, "/effort");
    key(&mut app, KeyCode::Enter);
    let menu = app.menu.as_ref().expect("one Enter opens it");
    assert_eq!(menu.selected().unwrap().label, "high", "at the one it has");
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::SetEffort("low".into()),]);
    assert!(app.turn.is_none() && !scrollback(&mut app).contains("usage"));
}

#[test]
fn help_and_status_open_at_once_and_are_no_turn() {
    let (mut app, mut rx) = app();
    app.on_event(Event::ConfigChanged(config()));
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    for (cmd, says) in [
        ("/help", "rewind to an earlier message"),
        ("/status", "xai/grok-4.7"),
    ] {
        app.submit(cmd.into());
        wizard_tui::live::build(&mut app);
        let text: String = app.overlay.iter().map(|l| l.text() + "\n").collect();
        assert!(text.contains(says), "{cmd}: {text}");
        // Esc closes it, and the turn goes on
        key(&mut app, KeyCode::Esc);
        assert!(!app.help && !app.status && app.queue.is_empty(), "{cmd}");
        assert!(sent(&mut rx).is_empty() && !app.turn.as_ref().unwrap().stopping);
    }
}

#[test]
fn commands_wizard_does_not_have_are_nowhere() {
    let (mut app, _rx) = app();
    let command = |name: &str, what: &str| agent_core::SlashCommand {
        name: name.into(),
        description: what.into(),
        ..Default::default()
    };
    app.on_event(Event::Commands(vec![
        command("upgrade", "plan upgrade (not available here)"),
        command("update-config", "change the configuration"),
    ]));
    typed(&mut app, "/up");
    let menu = app.menu.as_ref().unwrap();
    assert_eq!(
        menu.selected().unwrap().label.trim_start_matches('/'),
        "update-config"
    );
    assert!(!menu.all.iter().any(|i| i.label.contains("upgrade")));
}

#[test]
fn esc_and_ctrl_c_never_cancel_the_tuis_own_command() {
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let (mut app, mut rx) = app();
    app.submit("/provider".into());
    assert_eq!(sent(&mut rx), [Request::Prompt("/provider".into())]);
    for _ in 0..4 {
        key(&mut app, KeyCode::Esc);
    }
    keys::on_key(&mut app, ctrl_c);
    assert!(sent(&mut rx).is_empty(), "no cancel");
    assert!(app.menu.is_none() && !app.turn.as_ref().unwrap().stopping);
    let rows = shown(&mut app, &mut Vec::new()).concat();
    assert!(
        !rows.contains(['◐', '◓', '◑', '◒', '◼']),
        "and no spinner: {rows}"
    );
    assert!(!last_row(&mut app).contains("interrupt"));
    // one the user typed says what it is, and can be stopped
    let (mut app, mut rx) = self::app();
    app.submit("/compact".into());
    sent(&mut rx);
    let rows = shown(&mut app, &mut Vec::new());
    assert!(
        rows.iter()
            .any(|r| r.trim().ends_with("/compact") && !r.starts_with('›')),
        "{rows:?}"
    );
    key(&mut app, KeyCode::Esc);
    assert_eq!(sent(&mut rx), [Request::Cancel]);
}

#[tokio::test]
async fn the_viewer_in_a_split_is_sent_only_what_changed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let busy = std::sync::Arc::new(AtomicBool::new(false));
    let (tx, mut sent) = tokio::sync::mpsc::unbounded_channel();
    app.pop_opened(tx, busy.clone());
    app.feed_pop();
    assert!(
        sent.try_recv().is_err() && app.pop_due().is_none(),
        "not before its width"
    );
    app.pop_cols(50);
    app.feed_pop();
    let first: serde_json::Value = serde_json::from_str(&sent.try_recv().unwrap()).unwrap();
    assert_eq!(
        (first["keep"].as_u64(), first["cols"].as_u64()),
        (Some(0), Some(50))
    );
    assert!(
        first["running"] == true && app.pop_due().is_none(),
        "nothing changed since"
    );

    let mut call = running("1", agent_core::ToolKind::Execute, "execute", "make");
    call.output = Some("line 1\n".into());
    app.on_event(Event::Tool(call.clone()));
    let wait = std::time::Duration::from_millis(300);
    tokio::time::sleep(wait).await;
    // one it has not read yet is not followed by another
    app.feed_pop();
    assert!(sent.try_recv().is_err() && app.pop_due().is_some());
    busy.store(false, Ordering::SeqCst);
    app.feed_pop();
    let next: serde_json::Value = serde_json::from_str(&sent.try_recv().unwrap()).unwrap();
    assert!(next["keep"].as_u64() > Some(0), "{next}");
    assert!(next["rows"].to_string().contains("line 1"), "{next}");
    // a new width is all of it again
    busy.store(false, Ordering::SeqCst);
    app.pop_cols(30);
    tokio::time::sleep(wait).await;
    app.feed_pop();
    let wide: serde_json::Value = serde_json::from_str(&sent.try_recv().unwrap()).unwrap();
    assert_eq!(wide["cols"].as_u64(), Some(30));
}

#[test]
fn the_transcript_has_what_is_being_written_and_keeps_up_without_starting_over() {
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (60, 20);
    let mut rows = wizard_tui::app::Rows::default();
    let mut check = |app: &App, what: &str| {
        let before = rows.all.clone();
        let keep = rows.update(app, 60);
        assert_eq!(rows.all, app.transcript_rows(60), "after {what}");
        assert_eq!(
            rows.all[..keep],
            before[..keep],
            "what it keeps, after {what}"
        );
        (keep, rows.all.len())
    };
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let (_, sent) = check(&app, "the message");
    app.on_event(Event::ThoughtDelta("let me see".into()));
    let (keep, _) = check(&app, "a thought");
    assert_eq!(keep, sent, "what is done stays");
    app.on_event(Event::TextDelta("Working through item 1.".into()));
    app.on_event(Event::TextDelta(" Working through item 2.".into()));
    check(&app, "text");
    let mut v = wizard_tui::view::View::default();
    let frame = v.frame(&app, 20);
    assert!(
        frame.contains("let me see") && frame.contains("item 2."),
        "{frame}"
    );
    app.on_event(Event::TextDelta(" Working through item 3.".into()));
    assert!(v.frame(&app, 20).contains("item 3."), "it is live");
    let call = running("a", agent_core::ToolKind::Other, "task", "look around");
    app.on_event(Event::Tool(call.clone()));
    check(&app, "a subagent");
    let mut step = running("s", agent_core::ToolKind::Read, "read_file", "in.rs");
    step.parent_id = Some("a".into());
    app.on_event(Event::Tool(step.clone()));
    check(&app, "its step");
    app.on_event(Event::Tool(finished(call)));
    check(&app, "its end");
    app.on_event(Event::Tool(finished(step)));
    check(&app, "a step that ended after it");
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    check(&app, "the end of the turn");
}

fn plan_arrives(app: &mut App) {
    ask(app, "exit_plan", serde_json::json!({"plan": "1. build it"}));
}

/// Nothing has been typed for long enough, and the question has been on screen since.
fn pause(app: &mut App) {
    app.typed_at -= wizard_tui::app::PAUSE;
    app.expire();
    arm(app);
}

#[test]
fn a_question_over_a_draft_waits_for_a_pause_and_gives_the_draft_back() {
    let (mut app, mut rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    typed(&mut app, "also update the README, all 3 parts");
    key(&mut app, KeyCode::Left);
    let at = app.editor.cursor();
    plan_arrives(&mut app);
    // typed through its arrival: all of it goes into the message, digits and Tab too
    arm(&mut app);
    for c in ['1', '2', 'x'] {
        key(&mut app, KeyCode::Char(c));
    }
    key(&mut app, KeyCode::Tab);
    assert!(sent(&mut rx).is_empty() && app.pending.as_ref().is_some_and(|p| !p.note));
    assert!(
        app.editor.text().contains("part12xs"),
        "{}",
        app.editor.text()
    );
    let (rows, ..) = wizard_tui::live::build(&mut app);
    let text: String = rows.iter().map(|l| l.text() + "\n").collect();
    assert!(
        text.contains("pause typing to answer") && !text.contains('▸'),
        "{text}"
    );

    // a pause sets the message aside, and only then do keys answer
    let draft = app.editor.text().to_string();
    app.typed_at -= wizard_tui::app::PAUSE;
    app.expire();
    assert!(app.editor.is_empty());
    let (rows, ..) = wizard_tui::live::build(&mut app);
    let text: String = rows.iter().map(|l| l.text() + "\n").collect();
    assert!(
        text.contains("▸ 1 build it") && text.contains("your message is kept"),
        "{text}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(
        sent(&mut rx).is_empty(),
        "not before it has been seen like that"
    );
    arm(&mut app);
    key(&mut app, KeyCode::Char('1'));
    assert!(matches!(
        &sent(&mut rx)[..],
        [Request::Decide { allow: true, .. }]
    ));
    assert_eq!(
        (app.editor.text(), app.editor.cursor()),
        (draft.as_str(), at + 3)
    );
    assert!(app.queue.is_empty(), "and it was not sent");
    assert!(app.editor.can_undo(), "with what can be undone");
}

#[test]
fn typing_on_takes_the_message_back_before_it_answers() {
    let (mut app, mut rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    typed(&mut app, "fix the ");
    plan_arrives(&mut app);
    pause(&mut app);
    assert!(app.editor.is_empty());
    typed(&mut app, "docs");
    assert_eq!(app.editor.text(), "fix the docs");
    assert!(sent(&mut rx).is_empty() && app.pending.is_some());
    // so does a paste
    pause(&mut app);
    keys::on_paste(&mut app, " now");
    assert_eq!(app.editor.text(), "fix the docs now");
    // Enter while typing queues the message, as ever, and answers nothing
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.queue, ["fix the docs now"]);
    assert!(sent(&mut rx).is_empty() && app.pending.is_some());
    // Esc while typing does not turn the plan down: it goes to the question
    typed(&mut app, "more");
    key(&mut app, KeyCode::Esc);
    assert!(sent(&mut rx).is_empty() && app.pending.is_some() && app.editor.is_empty());
    arm(&mut app);
    key(&mut app, KeyCode::Esc);
    assert!(matches!(
        &sent(&mut rx)[..],
        [Request::Decide { allow: false, .. }]
    ));
    assert_eq!(app.editor.text(), "more");
}

#[test]
fn a_draft_is_never_a_reason_and_comes_back_after_one() {
    let (mut app, mut rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    let log: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    typed(&mut app, "see ");
    keys::on_paste(&mut app, &log);
    let draft = app.editor.text().to_string();
    plan_arrives(&mut app);
    pause(&mut app);
    key(&mut app, KeyCode::Tab);
    assert!(app.editor.is_empty());
    // a reason that is given up is dropped
    typed(&mut app, "no, because");
    key(&mut app, KeyCode::Esc);
    assert!(app.editor.is_empty() && app.pending.is_some());
    arm(&mut app);
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "use sqlite");
    key(&mut app, KeyCode::Enter);
    match &sent(&mut rx)[..] {
        [Request::Decide {
            allow: false, note, ..
        }] => assert_eq!(note, "use sqlite"),
        other => panic!("{other:?}"),
    }
    assert_eq!(app.editor.text(), draft);
    assert!(app.pastes.expand(&draft).contains("line 30"));
    // whatever else ends the question gives it back too
    for end in ["stop", "turn", "restart"] {
        plan_arrives(&mut app);
        pause(&mut app);
        assert!(app.editor.is_empty());
        match end {
            "stop" => keys::on_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            ),
            "turn" => app.on_event(Event::TurnEnd(StopReason::EndTurn)),
            _ => app.on_event(Event::Fatal("gone".into())),
        }
        assert!(app.pending.is_none() && app.editor.text() == draft, "{end}");
    }
}

#[test]
fn time_the_user_takes_is_not_work() {
    use std::time::Duration;
    let (mut app, mut rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    let ago = |app: &mut App, s| {
        // everything so far happened this much earlier
        let by = Duration::from_secs(s);
        let turn = app.turn.as_mut().unwrap();
        turn.started -= by;
        if let Some(t) = &mut turn.waiting {
            *t -= by;
        }
    };
    let worked = |app: &App| app.turn.as_ref().unwrap().worked().as_secs();
    ago(&mut app, 5);
    for wait in [30, 600] {
        let before = worked(&app);
        plan_arrives(&mut app);
        ago(&mut app, wait);
        assert_eq!(worked(&app), before, "it stands still meanwhile");
        let said =
            app.turn
                .as_ref()
                .unwrap()
                .motion
                .label(app.turn.as_ref().unwrap().ms(), false, true);
        assert!(!said.contains(&wait.to_string()), "{said}");
        arm(&mut app);
        key(&mut app, KeyCode::Char('1'));
        assert_eq!(worked(&app), before, "and goes on from there");
        ago(&mut app, 2);
    }
    sent(&mut rx);
    assert_eq!(worked(&app), 9);
    // one that is open when the turn ends
    plan_arrives(&mut app);
    ago(&mut app, 3000);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let p = app.payout.as_ref().unwrap();
    assert_eq!(p.took.as_secs(), 9);
    let row = wizard_tui::live::payout_row(p, u64::MAX, true, 100).text();
    assert!(row.contains("9s") || row.contains("9.0s"), "{row}");
}

#[test]
fn one_thing_moves_and_one_clock_runs() {
    let (mut app, _rx) = app();
    app.cols = 100;
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    for (id, what) in [("1", "first"), ("2", "second"), ("3", "third")] {
        let call = running(id, agent_core::ToolKind::Other, "task", what);
        app.on_event(Event::Tool(call));
    }
    let mut make = running("4", agent_core::ToolKind::Execute, "execute", "make all");
    make.output = Some("one\n".into());
    app.on_event(Event::Tool(make));
    let moons = |rows: &[String]| {
        let at = |r: &&String| r.contains(['◐', '◓', '◑', '◒']);
        rows.iter().filter(at).count()
    };
    let rows = shown(&mut app, &mut Vec::new());
    assert_eq!(moons(&rows), 1, "{rows:#?}");
    let clocked = |rows: &[String], t: &str| rows.iter().filter(|r| r.contains(t)).count();
    // as old as the turn is, about: the turn's clock says it
    let back = |app: &mut App, turn: u64, call: u64| {
        let t = app.turn.as_mut().unwrap();
        t.started -= std::time::Duration::from_secs(turn);
        *t.tool_started.get_mut("4").unwrap() -= std::time::Duration::from_secs(call);
    };
    back(&mut app, 20, 20);
    let rows = shown(&mut app, &mut Vec::new());
    assert_eq!(clocked(&rows, "20s"), 1, "{rows:#?}");
    // and once it says something else, its own
    back(&mut app, 60, 0);
    let rows = shown(&mut app, &mut Vec::new());
    assert_eq!(
        (clocked(&rows, "1m 20s"), clocked(&rows, "make all  20s")),
        (1, 1),
        "{rows:#?}"
    );
    assert!(!rows.concat().contains('↓') && !rows.concat().contains("writing"));
}

#[test]
fn the_landing_says_the_result_first_and_nothing_twice() {
    use serde_json::json;
    use wizard_tui::feel::Landing;
    let edit = |f: &str| ("edit", json!({ "path": f }), true);
    let run = |cmd: &str, ok| ("run", json!({ "command": cmd }), ok);
    let words = wizard_tui::feel::VERBS.iter().flat_map(|v| [v.0, v.1]);
    let has_word = |row: &str| words.clone().any(|w| row.contains(w));

    let (l, row) = landed(&[edit("a.rs"), run("cargo test", false)]);
    assert_eq!(l, Landing::Red);
    assert!(
        row.trim().starts_with("✕ 1 check failing after ") && !has_word(&row),
        "{row}"
    );
    // one edit and its run are right above
    let (_, row) = landed(&[edit("a.rs"), run("cargo test", true)]);
    assert!(
        has_word(&row) && row.contains(" for ") && !row.contains('·'),
        "{row}"
    );
    let (_, row) = landed(&[edit("a.rs"), edit("b.rs"), run("make x", true)]);
    assert!(
        row.contains("2 edits") && !row.contains("run") && !row.contains('↓'),
        "{row}"
    );

    // a narrow window loses the word before any of the result
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    end_turn(&mut app);
    let mut p = app.payout.take().unwrap();
    (p.went_green, p.edits, p.added, p.removed) = (1, 3, 40, 12);
    let wide = wizard_tui::live::payout_row(&p, u64::MAX, true, 80).text();
    let narrow = wizard_tui::live::payout_row(&p, u64::MAX, true, 42).text();
    assert!(has_word(&wide) && !has_word(&narrow), "{wide} / {narrow}");
    assert!(
        narrow.contains("1 red → green") && narrow.contains("−12"),
        "{narrow}"
    );
}

fn ready_in(app: &mut App, id: &str) {
    app.on_event(Event::Ready {
        session_id: id.into(),
        config: config(),
    });
}

/// A session with a message, an edit, a list of tasks and some context, on a full screen.
fn in_a_session(app: &mut App, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Request>) {
    ready_in(app, "old");
    typed(app, "the old question");
    key(app, KeyCode::Enter);
    app.on_event(Event::Todos(vec![agent_core::Todo {
        text: "old task".into(),
        ..Default::default()
    }]));
    app.on_event(Event::TextDelta("the old answer".into()));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    app.on_event(Event::Usage(agent_core::Usage {
        context_tokens: 7600,
        ..Default::default()
    }));
    sent(rx);
}

fn load(app: &mut App, id: &str, message: &str) {
    app.on_event(Event::History {
        session_id: id.into(),
        items: vec![
            agent_core::HistoryItem::User(message.into()),
            agent_core::HistoryItem::Assistant(format!("answer to {message}")),
        ],
    });
    ready_in(app, id);
}

/// Everything the TUI shows of the session, in every place that does.
fn everywhere(app: &mut App, screen: &mut Screen) -> String {
    app.flash = None;
    let mut text = screen.rows(app).join("\n");
    app.status = true;
    text += &screen.rows(app).join("\n");
    app.status = false;
    let all = app.transcript_rows(80);
    text += &all.iter().map(|l| l.text() + "\n").collect::<String>();
    text + &app.user_turns.join("\n") + &app.last_reply
}

#[test]
fn opening_a_session_or_a_new_one_replaces_the_conversation() {
    for new in [false, true] {
        let (mut app, mut rx) = app();
        let mut screen = Screen::new(&mut app, 100, 40);
        in_a_session(&mut app, &mut rx);
        let before = everywhere(&mut app, &mut screen);
        assert!(
            before.contains("the old answer") && before.contains("7.6k"),
            "{before}"
        );
        // asked for, and not so yet
        if new {
            app.submit("/clear".into());
            assert_eq!(sent(&mut rx), [Request::NewSession]);
        } else {
            app.hold = Some(wizard_tui::app::Hold::Switch);
        }
        assert!(everywhere(&mut app, &mut screen).contains("the old answer"));
        // a message sent meanwhile is for the one that opens
        app.submit("what next?".into());
        assert!(sent(&mut rx).is_empty());
        match new {
            true => ready_in(&mut app, "new"),
            false => load(&mut app, "new", "another question"),
        }
        assert!(sent(&mut rx).contains(&Request::Prompt("what next?".into())));
        let after = everywhere(&mut app, &mut screen);
        for old in ["the old", "old task", "7.6k"] {
            assert!(!after.contains(old), "{old:?}, new {new}: {after}");
        }
        assert!(
            after.contains("what next?") && after.contains("◆ wizard"),
            "{after}"
        );
        assert_eq!(
            after.contains("answer to another question"),
            !new,
            "{after}"
        );
        assert!(app.todos.is_empty() && app.usage == Default::default());
    }
}

#[test]
fn a_switch_that_is_refused_changes_nothing() {
    let (mut app, mut rx) = app();
    let mut screen = Screen::new(&mut app, 100, 40);
    in_a_session(&mut app, &mut rx);
    let before = everywhere(&mut app, &mut screen);
    app.submit("/clear".into());
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Error,
        text: "New session failed: disk full".into(),
    });
    let after = everywhere(&mut app, &mut screen);
    for kept in ["the old question", "the old answer", "7.6k"] {
        assert!(
            before.contains(kept) && after.contains(kept),
            "{kept:?}: {after}"
        );
    }
    assert!(after.contains("disk full") && app.hold.is_none());
}

#[test]
fn a_session_nobody_asked_for_is_marked_and_keeps_the_record() {
    let (mut app, mut rx) = app();
    let mut screen = Screen::new(&mut app, 100, 40);
    in_a_session(&mut app, &mut rx);
    typed(&mut app, "stuck");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    ready_in(&mut app, "another");
    let text = everywhere(&mut app, &mut screen);
    let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("no {s:?} in {text}"));
    assert!(at("the old answer") < at("the model does not have what is above"));
    assert!(!text.contains("7.6k") && app.user_turns.is_empty());
    // the same session read back after a restart is no other one
    let (mut app, mut rx) = self::app();
    let mut screen = Screen::new(&mut app, 100, 40);
    in_a_session(&mut app, &mut rx);
    typed(&mut app, "stuck");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    load(&mut app, "old", "the old question");
    let text = everywhere(&mut app, &mut screen);
    assert!(
        text.contains("the old answer") && !text.contains("does not have"),
        "{text}"
    );
}

#[test]
fn inline_marks_where_another_session_begins() {
    let (mut app, mut rx) = app();
    app.fullscreen = false;
    in_a_session(&mut app, &mut rx);
    scrollback(&mut app);
    app.hold = Some(wizard_tui::app::Hold::Switch);
    load(&mut app, "new", "another question");
    let sb = scrollback(&mut app);
    let at = |s: &str| sb.find(s).unwrap_or_else(|| panic!("no {s:?} in {sb}"));
    assert!(at("the model does not have what is above") < at("another question"));
    assert!(app.usage == Default::default() && app.user_turns == ["another question"]);
}

#[test]
fn the_transcript_of_another_session_of_the_same_size_is_not_the_last_one() {
    let (mut app, _rx) = app();
    (app.cols, app.rows) = (80, 20);
    ready_in(&mut app, "a");
    app.hold = Some(wizard_tui::app::Hold::Switch);
    load(&mut app, "b", "first one");
    let mut v = wizard_tui::view::View::default();
    assert!(v.frame(&app, 20).contains("answer to first one"));
    let mut rows = wizard_tui::app::Rows::default();
    rows.update(&app, 80);
    app.hold = Some(wizard_tui::app::Hold::Switch);
    load(&mut app, "c", "other one");
    let frame = v.frame(&app, 20);
    assert!(
        frame.contains("answer to other one") && !frame.contains("first one"),
        "{frame}"
    );
    rows.update(&app, 80);
    assert_eq!(rows.all, app.transcript_rows(80));
}

fn found(query: &str, paths: &[&str], complete: bool) -> wizard_tui::finder::Found {
    wizard_tui::finder::Found {
        query: query.into(),
        matches: paths.iter().map(|p| (p.to_string(), Vec::new())).collect(),
        total: paths.len(),
        complete,
        cut: false,
    }
}

fn menu_text(app: &mut App) -> String {
    let (rows, ..) = wizard_tui::live::build(app);
    let rows = rows.iter().chain(&app.overlay);
    rows.map(|l| l.text() + "\n").collect()
}

#[test]
fn only_files_found_for_what_was_typed_are_shown_as_such_and_picked() {
    use wizard_tui::finder::Ask;
    let (mut app, mut rx) = app();
    let (tx, asked) = std::sync::mpsc::channel();
    app.finder = Some(tx);
    typed(&mut app, "see @ta");
    assert!(matches!(asked.recv().unwrap(), Ask::Open(q) if q.is_empty()));
    assert!(matches!(asked.recv().unwrap(), Ask::Query(q) if q == "t"));
    assert!(matches!(asked.recv().unwrap(), Ask::Query(q) if q == "ta"));
    // "no file matches" is for when all of them were looked at
    assert!(menu_text(&mut app).contains("searching…"));
    keys::on_found(&mut app, found("ta", &[], false));
    let text = menu_text(&mut app);
    assert!(
        text.contains("searching…") && !text.contains("no file"),
        "{text}"
    );
    // Enter waits, and an answer for something else is not one
    key(&mut app, KeyCode::Enter);
    keys::on_found(&mut app, found("t", &["wrong.rs"], true));
    assert_eq!(app.editor.text(), "see @ta");
    keys::on_found(&mut app, found("ta", &["zz/target_file.rs"], true));
    assert_eq!(app.editor.text(), "see @zz/target_file.rs ");
    assert!(
        app.menu.is_none() && sent(&mut rx).is_empty(),
        "picked, not sent"
    );

    // typing on takes the pick back
    typed(&mut app, "@x");
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "y");
    keys::on_found(&mut app, found("xy", &["xy.rs"], true));
    assert!(app.editor.text().ends_with("@xy"), "{}", app.editor.text());
    keys::on_found(&mut app, found("xy", &[], true));
    assert!(menu_text(&mut app).contains("no file matches"));
}

#[test]
fn a_folder_is_gone_into_and_a_path_with_spaces_goes_as_one() {
    let (mut app, _rx) = app();
    typed(&mut app, "@sr");
    keys::on_found(&mut app, found("sr", &["src/", "src/parser.rs"], true));
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.editor.text(), "@src/");
    let m = app.menu.as_ref().expect("still open, for what is in it");
    assert!(m.query == "src/" && m.loading);
    keys::on_found(&mut app, found("src/", &["src/parser.rs"], true));
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "@src/parser.rs ");
    typed(&mut app, "@no");
    keys::on_found(&mut app, found("no", &["my notes.md"], true));
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "@src/parser.rs \"my notes.md\" ");
    assert!(app.flash.is_some(), "and it says why");
    // how many there are, not how many are listed, and whether that is all
    typed(&mut app, "@f");
    let paths: Vec<String> = (0..20).map(|i| format!("f{i}.rs")).collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let more = wizard_tui::finder::Found {
        total: 49_097,
        cut: true,
        ..found("f", &paths, true)
    };
    keys::on_found(&mut app, more);
    let text = menu_text(&mut app);
    assert!(
        text.contains("1/49097") && text.contains("too many files"),
        "{text}"
    );
    // what comes again does not move the selection off its file
    key(&mut app, KeyCode::Down);
    let was = app.menu.as_ref().unwrap().selected().unwrap().value.clone();
    keys::on_found(&mut app, found("f", &["f.rs", "f0.rs", "f1.rs"], true));
    assert_eq!(app.menu.as_ref().unwrap().selected().unwrap().value, was);
}

#[test]
fn what_is_not_known_of_an_edit_is_said_and_never_counted() {
    use agent_core::{FileDiff, ToolCall, ToolKind, ToolStatus};
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    let call = |id: &str, name: &str, old: Option<&str>, output: &str| ToolCall {
        id: id.into(),
        name: name.into(),
        kind: ToolKind::Edit,
        status: ToolStatus::Completed,
        output: Some(output.into()),
        input: serde_json::json!({
            "path": "/no/such/f", "content": "new", "replace_all": true,
            "old_string": "old", "new_string": "new",
        }),
        diff: Some(FileDiff {
            path: "/no/such/f".into(),
            old: old.map(Into::into),
            new: "new".into(),
        }),
        ..Default::default()
    };
    let over = call("1", "write_file", None, "Overwrote /no/such/f (3 bytes)");
    let six = "Edited /no/such/f: replaced 6 occurrences (first at line 12)";
    let swap = call("2", "edit_file", Some("old"), six);
    for (c, said) in [
        (&over, ["overwrite", "old text not known"]),
        (&swap, ["6 places", "12 - old"]),
    ] {
        let head = wizard_tui::transcript::tool_header(c, "●", None, 0, 80, &app.cwd).text();
        let body = wizard_tui::transcript::tool_body(c, 80, true);
        let text: String = body.iter().map(|l| l.text() + "\n").collect();
        assert!(!head.contains("+1") && !head.contains('−'), "{head}");
        let all = format!("{head}\n{text}");
        assert!(said.iter().all(|s| all.contains(s)), "{all}");
    }
    app.on_event(Event::Tool(over));
    app.on_event(Event::Tool(swap));
    assert!(app.turn.as_ref().unwrap().unsure);
}

#[test]
fn answers_can_be_changed_and_are_looked_over_before_they_are_sent() {
    let (mut app, mut rx) = app();
    ask(
        &mut app,
        "interview",
        serde_json::json!({"questions": [
            {"question": "Which language?", "options": ["Rust", "Go"]},
            {"question": "What else?", "multiSelect": true, "options": ["Tests", "Docs"]},
            {"question": "What name?"},
        ]}),
    );
    arm(&mut app);
    key(&mut app, KeyCode::Enter);
    arm(&mut app);
    // a typed answer is one more, not the only one
    key(&mut app, KeyCode::Char(' '));
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "also benches");
    key(&mut app, KeyCode::Enter);
    assert!(menu_text(&mut app).contains("● also benches"));
    arm(&mut app);
    // back, and the first is changed
    key(&mut app, KeyCode::Left);
    arm(&mut app);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    arm(&mut app);
    key(&mut app, KeyCode::Enter);
    arm(&mut app);
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.pending.as_ref().unwrap().question, 2, "nothing to pick");
    key(&mut app, KeyCode::Right);
    let text = menu_text(&mut app);
    for want in ["→ Go", "→ Tests, also benches", "→ not answered"] {
        assert!(text.contains(want), "{want} in {text}");
    }
    // the answers have to be seen before they can be sent
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty() && app.pending.is_some());
    arm(&mut app);
    key(&mut app, KeyCode::Char('3'));
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "the TUI");
    key(&mut app, KeyCode::Enter);
    arm(&mut app);
    key(&mut app, KeyCode::Enter);
    let all = sent(&mut rx);
    let Some(Request::Answer { answers, .. }) = all.last() else {
        panic!("{all:?}");
    };
    let said: Vec<&str> = answers.iter().map(|a| a.1.as_str()).collect();
    assert_eq!(said, ["Go", "Tests, also benches", "the TUI"]);
    assert!(app.pending.is_none());
}

#[test]
fn one_question_is_answered_at_once() {
    let (mut app, mut rx) = app();
    ask(
        &mut app,
        "interview",
        serde_json::json!({"questions": [{"question": "Which?", "options": ["A", "B"]}]}),
    );
    arm(&mut app);
    key(&mut app, KeyCode::Char('2'));
    let all = sent(&mut rx);
    assert!(
        matches!(all.last(), Some(Request::Answer { answers, .. }) if answers[0].1 == "B"),
        "{all:?}"
    );
}

#[test]
fn a_question_the_user_was_never_shown_is_said_to_be() {
    let call = |status, output: &str| agent_core::ToolCall {
        id: "i".into(),
        name: "interview".into(),
        status,
        input: serde_json::json!({"questions": [{"question": "Rust or Go?"}]}),
        output: Some(output.into()),
        ..Default::default()
    };
    let told = "The user dismissed the interview without answering. Proceed using your best \
                judgment for:\n\n1. Rust or Go?";
    let shown = |app: &App| -> String {
        let rows = app.transcript_rows(120);
        rows.iter().map(|l| l.text() + "\n").collect()
    };
    let (mut app, _rx) = app();
    app.on_event(Event::TurnStart);
    app.on_event(Event::Tool(call(agent_core::ToolStatus::Running, "")));
    for _ in 0..2 {
        app.on_event(Event::Tool(call(agent_core::ToolStatus::Completed, told)));
    }
    let text = shown(&app);
    let want = "Rust or Go?  → not shown to you; the model was told you dismissed it";
    assert_eq!(text.matches(want).count(), 1, "{text}");
}

#[test]
fn only_the_words_that_changed_are_marked() {
    use ratatui::style::Modifier;
    let d = |old: &str, new: &str| agent_core::FileDiff {
        path: "f.rs".into(),
        old: Some(old.into()),
        new: new.into(),
    };
    // no tints here (nothing was asked of a terminal): the words are underlined
    let marked = |d: &agent_core::FileDiff| -> Vec<String> {
        let rows = wizard_tui::transcript::diff_rows(d, 80, 20);
        let words = |l: &wizard_tui::text::Line| -> String {
            let on =
                |s: &&wizard_tui::text::Span| s.style.add_modifier.contains(Modifier::UNDERLINED);
            l.spans.iter().filter(on).map(|s| s.text.as_str()).collect()
        };
        rows.iter().map(words).filter(|w| !w.is_empty()).collect()
    };
    let one = d("say(\"hi {name}\");\n", "say(\"hello {name}\");\n");
    assert_eq!(marked(&one), ["hi", "hello"]);
    // a new line, or one that is all different, says so as it is
    assert!(marked(&d("a\n", "a\nb\n")).is_empty());
    assert!(marked(&d("alpha\n", "omega\n")).is_empty());
    // and an added line is not only told by its sign
    let rows = wizard_tui::transcript::diff_rows(&d("", "let x = \"s\";\n"), 80, 20);
    let code = rows[0].spans.iter().filter(|s| s.text.contains("let"));
    assert!(
        code.clone().count() == 1 && code.into_iter().all(|s| s.style == wizard_tui::style::ok())
    );
}

#[test]
fn what_an_edit_did_is_still_there_when_its_session_is_opened_again() {
    use agent_core::{FileDiff, HistoryItem, ToolCall, ToolKind, ToolStatus};
    let dir = std::env::temp_dir().join(format!("wizard-tui-again-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let call = |id: &str, old: Option<&str>| ToolCall {
        id: id.into(),
        name: "write_file".into(),
        kind: ToolKind::Edit,
        status: ToolStatus::Completed,
        input: serde_json::json!({"path": "/no/such/f", "content": "new\n"}),
        output: Some("Overwrote /no/such/f (4 bytes)".into()),
        diff: Some(FileDiff {
            path: "/no/such/f".into(),
            old: old.map(Into::into),
            new: "new\n".into(),
        }),
        ..Default::default()
    };
    let start = || {
        let (mut app, rx) = app();
        app.kept = wizard_tui::kept::Kept::new(dir.clone());
        (app, rx)
    };
    let (mut first, _rx) = start();
    first.session_id = "s-1".into();
    typed(&mut first, "go");
    key(&mut first, KeyCode::Enter);
    first.on_event(Event::TurnStart);
    for _ in 0..2 {
        // said twice, kept once
        first.on_event(Event::Tool(call("call-0", Some("a\nb\n"))));
    }
    first.on_event(Event::TurnEnd(StopReason::EndTurn));
    let open = |session: &str| {
        let (mut app, rx) = start();
        app.on_event(Event::History {
            session_id: session.into(),
            items: vec![
                HistoryItem::User("go".into()),
                HistoryItem::Tool(call("history-x", None)),
            ],
        });
        let rows = app.transcript_rows(80);
        (rows.iter().map(|l| l.text() + "\n").collect::<String>(), rx)
    };
    let (text, _rx) = open("s-1");
    assert!(text.contains("+1 −2") && text.contains("- a"), "{text}");
    let (text, _rx) = open("s-2");
    assert!(text.contains("old text not known"), "{text}");
    first.kept.forget("s-1");
    let (text, _rx) = open("s-1");
    assert!(text.contains("old text not known"), "{text}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn how_a_call_ended_is_never_cut_off() {
    use agent_core::{ToolCall, ToolKind, ToolStatus};
    let (app, _rx) = app();
    let ctx = wizard_tui::piece::Ctx {
        caps: &app.caps,
        cwd: &app.cwd,
    };
    let command = format!("echo {} > LAST.txt", "a long command ".repeat(12));
    for word in ["denied", "stopped"] {
        for cols in [24, 40, 80, 100] {
            let piece = wizard_tui::piece::Piece::Call(Box::new(wizard_tui::piece::CallPiece {
                call: ToolCall {
                    name: "execute".into(),
                    kind: ToolKind::Execute,
                    status: ToolStatus::Failed,
                    title: command.clone(),
                    input: serde_json::json!({ "command": command }),
                    ..Default::default()
                },
                elapsed: Some(std::time::Duration::from_secs(75)),
                children: 0,
                quiet: Some(word),
            }));
            let head = piece.render(cols, &ctx)[0].clone().truncate(cols).text();
            assert!(head.trim_end().ends_with(word), "{cols}: {head:?}");
        }
    }
    // one that was refused never had a diff, and still says what it was
    let write = ToolCall {
        name: "write_file".into(),
        kind: ToolKind::Edit,
        status: ToolStatus::Failed,
        ..Default::default()
    };
    assert_eq!(wizard_tui::transcript::label(&write), "write");
}

/// An app in vim mode, and the footer it draws.
fn vim() -> (App, UnboundedReceiver<Request>) {
    let (mut app, rx) = app();
    app.vim.set_enabled(true);
    (app, rx)
}

fn bottom(app: &mut App) -> String {
    let (live, ..) = wizard_tui::live::build(app);
    live.last().expect("a footer").text()
}

#[test]
fn vim_edits_the_draft_and_enter_sends_it_from_normal() {
    let (mut app, mut rx) = vim();
    typed(&mut app, "fix the the bug");
    assert!(bottom(&mut app).contains("insert"));
    key(&mut app, KeyCode::Esc);
    assert!(bottom(&mut app).contains("normal"));
    typed(&mut app, "0wdw");
    assert_eq!(app.editor.text(), "fix the bug");
    typed(&mut app, "u.zq");
    assert_eq!(
        app.editor.text(),
        "fix the bug",
        "undone, done again, and no letter typed"
    );
    typed(&mut app, "A now");
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx)
        .iter()
        .any(|r| matches!(r, Request::Prompt(t) if t == "fix the bug now")));
    typed(&mut app, "j");
    assert_eq!(app.editor.text(), "j", "the next message starts in insert");
}

#[test]
fn esc_leaves_insert_before_it_stops_the_turn() {
    let (mut app, mut rx) = vim();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    assert!(bottom(&mut app).contains("esc esc to interrupt"));
    let stops = |rx: &mut _| sent(rx).iter().any(|r| matches!(r, Request::Cancel));
    key(&mut app, KeyCode::Esc);
    assert!(!stops(&mut rx), "the first only leaves insert");
    typed(&mut app, "d");
    key(&mut app, KeyCode::Esc);
    assert!(!stops(&mut rx), "nor does one that drops half a command");
    key(&mut app, KeyCode::Esc);
    assert!(stops(&mut rx));
}

#[test]
fn vim_takes_a_paste_as_one_character() {
    let (mut app, mut rx) = vim();
    let (one, two) = ("one\n".repeat(20), "two\n".repeat(20));
    typed(&mut app, "a ");
    keys::on_paste(&mut app, &one);
    keys::on_paste(&mut app, &two);
    let whole = app.editor.text().to_string();
    let second = &whole[whole.rfind("[pasted").unwrap()..];
    // the cursor is on the last marker, at its start, and goes over them one key at a time
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.editor.cursor(), whole.len() - second.len());
    typed(&mut app, "h");
    assert_eq!(app.editor.cursor(), 2);
    typed(&mut app, "x");
    assert_eq!(app.editor.text(), format!("a {second}"));
    typed(&mut app, "p");
    assert!(app
        .editor
        .text()
        .starts_with(&format!("a {second}[pasted #1")));
    typed(&mut app, "uu");
    assert_eq!(app.editor.text(), whole);
    typed(&mut app, "V~");
    assert!(
        app.editor.text().ends_with(&whole[2..]),
        "{}",
        app.editor.text()
    );
    key(&mut app, KeyCode::Enter);
    let want = format!("A {one}{two}");
    assert!(sent(&mut rx)
        .iter()
        .any(|r| matches!(r, Request::Prompt(t) if *t == want.trim_end())));
}

#[test]
fn vim_recalls_searches_and_shows_what_is_selected() {
    use ratatui::style::Modifier;
    let (mut app, _rx) = vim();
    app.editor.history_push("an earlier one");
    key(&mut app, KeyCode::Esc);
    typed(&mut app, "k");
    assert_eq!(app.editor.text(), "an earlier one");
    assert_eq!(app.editor.cursor(), "an earlier on".len(), "on a character");
    typed(&mut app, "0wve");
    let (live, ..) = wizard_tui::live::build(&mut app);
    let picked: String = live
        .iter()
        .flat_map(|l| &l.spans)
        .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(picked, "earlier");
    assert!(bottom(&mut app).contains("visual"));
    key(&mut app, KeyCode::Esc);
    typed(&mut app, "/");
    assert_eq!(
        app.menu.as_ref().map(|m| m.kind),
        Some(wizard_tui::menu::Kind::History)
    );
    // what is typed there is the query
    typed(&mut app, "dd");
    assert_eq!(app.editor.text(), "an earlier one");
    // and ctrl+[ is Esc
    let esc = KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL);
    keys::on_key(&mut app, esc);
    assert!(app.menu.is_none());
}

#[test]
fn slash_vim_turns_it_on_and_off() {
    let (mut app, mut rx) = app();
    for on in [true, false] {
        app.submit("/vim".into());
        assert_eq!(app.vim.enabled, on);
        assert_eq!(bottom(&mut app).contains("insert"), on);
    }
    assert!(!sent(&mut rx)
        .iter()
        .any(|r| matches!(r, Request::Prompt(_))));
}

#[test]
fn vim_keys_never_answer_a_permission_and_a_reason_is_typed() {
    let (mut app, mut rx) = vim();
    key(&mut app, KeyCode::Esc);
    app.on_event(Event::TurnStart);
    let req = agent_core::PermissionRequest {
        id: "p1".into(),
        tool: "Bash".into(),
        ..Default::default()
    };
    app.on_event(Event::Permission(req));
    arm(&mut app);
    typed(&mut app, "jkGggddxpyyYvVuo.~");
    let answered = |rx: &mut _| {
        let all = sent(rx);
        all.iter().any(|r| matches!(r, Request::Decide { .. }))
    };
    assert!(!answered(&mut rx) && app.pending.is_some());
    // a reason is not vim's, in whatever mode the draft was
    let (mut app, mut rx) = vim();
    key(&mut app, KeyCode::Esc);
    app.on_event(Event::TurnStart);
    let req = agent_core::PermissionRequest {
        id: "p2".into(),
        tool: "Bash".into(),
        ..Default::default()
    };
    app.on_event(Event::Permission(req));
    arm(&mut app);
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "dd use x");
    assert!(!bottom(&mut app).contains("normal"));
    key(&mut app, KeyCode::Enter);
    match &sent(&mut rx)[..] {
        [Request::Decide {
            allow: false, note, ..
        }] => assert_eq!(note, "dd use x"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_footer_names_the_model() {
    let (mut app, _rx) = app();
    let model = |id: &str, name: &str| agent_core::ModelOption {
        id: id.into(),
        name: name.into(),
        ..Default::default()
    };
    app.cfg.models = vec![
        model("claude/claude-opus-5-5", "Opus 5.5"),
        model("claude/opus", "Opus 5.5 (opus)"),
        model("xai/grok-4.7", "grok-4.7 (xai)"),
    ];
    for (id, said) in [
        ("claude/claude-opus-5-5", "Opus 5.5"),
        ("claude/opus", "Opus 5.5 (opus)"),
        // the provider only tells rows of the list apart
        ("xai/grok-4.7", "grok-4.7"),
        ("local/not-listed", "not-listed"),
    ] {
        app.cfg.model = id.into();
        let (live, ..) = wizard_tui::live::build(&mut app);
        let footer = live.last().expect("a footer").text();
        assert_eq!(footer.trim(), said);
    }
}

#[test]
fn the_footer_names_the_model_that_took_over() {
    let (mut app, _rx) = app();
    app.cfg.models = vec![agent_core::ModelOption {
        id: "claude/claude-fable-5-2".into(),
        name: "Fable 5.2".into(),
        ..Default::default()
    }];
    app.cfg.model = "claude/claude-fable-5-2".into();
    app.cfg.served_by = "claude-opus-4-8".into();
    let (live, ..) = wizard_tui::live::build(&mut app);
    let footer = live.last().expect("a footer").text();
    assert_eq!(footer.trim(), "claude-opus-4-8 (fallback from Fable 5.2)");
}

/// Each subagent run has a live row above the composer: its name, what it is doing and for
/// how long, then how it ended. The rows go when the runs do.
#[test]
fn subagents_have_live_rows_above_the_composer() {
    let (mut app, _rx) = app();
    let live = |app: &mut App| -> String {
        let (rows, ..) = wizard_tui::live::build(app);
        rows.iter().map(|l| l.text() + "\n").collect()
    };
    app.on_event(Event::Subagents(agent_core::subagents::sample()));
    let text = live(&mut app);
    for row in agent_core::subagents::SAMPLE_ROWS {
        assert!(text.contains(row), "{row} is missing from:\n{text}");
    }
    app.on_event(Event::Subagents(Vec::new()));
    assert!(!live(&mut app).contains("worker ·"));
}

/// wizard says `text` to a command a key sent, and that command's turn ends.
fn answered(app: &mut App, text: &str) {
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Info,
        text: text.into(),
    });
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
}

/// The open list, which full screen draws over the conversation.
fn drawn(app: &mut App) -> String {
    wizard_tui::live::build(app);
    app.overlay.iter().map(|l| l.text() + "\n").collect()
}

const TWO_PROVIDERS: &str = "configured providers:\n- fake (openai) m @ http://x · ready (current)\n- down (openai) m @ http://y · not running: start the server at http://y";

/// Adding a provider is a list, a field and a check. Nothing is typed as a command, the key
/// shows as dots and reaches only wizard, and a key wizard refuses asks for another.
#[test]
fn a_provider_is_added_from_the_list_with_only_its_key() {
    let (mut app, mut rx) = app();
    app.submit("/provider".into());
    assert_eq!(sent(&mut rx), [Request::Prompt("/provider".into())]);
    answered(&mut app, TWO_PROVIDERS);
    // the last row opens what can be added
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Prompt("/provider add".into())]);
    answered(
        &mut app,
        "providers to add:\n- openai · OpenAI · key\n- url · OpenAI-compatible server · url\n\nusage: /provider add <name>",
    );
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "sk-secret");
    let rows = drawn(&mut app);
    assert!(
        rows.contains("OpenAI key") && rows.contains("•••••••••"),
        "{rows}"
    );
    assert!(!rows.contains("sk-secret"), "a key is never drawn: {rows}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Prompt("/provider add openai sk-secret".into())]
    );
    let rows = drawn(&mut app);
    assert!(rows.contains("checking OpenAI…"), "{rows}");

    // refused: wizard's words, and the same field again
    answered(
        &mut app,
        "api.openai.com rejected that key (401). Nothing was added.",
    );
    let rows = drawn(&mut app);
    assert!(
        rows.contains("api.openai.com rejected that key (401) · OpenAI key"),
        "{rows}"
    );
    keys::on_paste(&mut app, "sk-good\n");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Prompt("/provider add openai sk-good".into())]
    );
    // taken: its model is asked for, and wizard has not listed any yet, so enter keeps the default
    answered(&mut app, "added openai\n\nswitched to model openai/gpt");
    let rows = drawn(&mut app);
    assert!(
        rows.contains("added openai \u{b7} pick its model"),
        "{rows}"
    );
    key(&mut app, KeyCode::Enter);
    // then the list is asked for again, to open on what was added
    assert_eq!(sent(&mut rx), [Request::Prompt("/provider".into())]);
    let said = scrollback(&mut app);
    assert!(!said.contains("sk-"), "nor echoed: {said}");
}

/// A server is asked for its URL and then a key it may not have.
#[test]
fn a_server_is_added_by_its_url_and_may_have_no_key() {
    let (mut app, mut rx) = app();
    app.submit("/provider".into());
    answered(&mut app, "no provider is set up.");
    key(&mut app, KeyCode::Enter);
    answered(
        &mut app,
        "providers to add:\n- openai · OpenAI · key\n- url · OpenAI-compatible server · url",
    );
    sent(&mut rx);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "http://127.0.0.1:8080/v1");
    let rows = drawn(&mut app);
    assert!(
        rows.contains("http://127.0.0.1:8080/v1"),
        "a URL is no secret: {rows}"
    );
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "sk-old");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Prompt(
            "/provider add http://127.0.0.1:8080/v1 sk-old".into()
        )]
    );
    // a refused key is asked for again, and the URL is kept
    answered(
        &mut app,
        "127.0.0.1:8080 rejected that key (401). Nothing was added.",
    );
    let rows = drawn(&mut app);
    assert!(rows.contains("rejected that key (401) · its key"), "{rows}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Prompt(
            "/provider add http://127.0.0.1:8080/v1".into()
        )]
    );
    // a server that is not there is asked for its URL again
    answered(
        &mut app,
        "127.0.0.1:8080 did not list its models: name one. Nothing was added.",
    );
    let rows = drawn(&mut app);
    assert!(rows.contains("the server's base URL"), "{rows}");
}

/// Delete asks before it removes, and any other key takes the question back.
#[test]
fn a_provider_is_removed_on_a_second_delete() {
    let (mut app, mut rx) = app();
    app.submit("/provider".into());
    answered(&mut app, TWO_PROVIDERS);
    sent(&mut rx);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Delete);
    assert!(sent(&mut rx).is_empty(), "the first only asks");
    let rows = drawn(&mut app);
    assert!(rows.contains("del again removes down"), "{rows}");
    key(&mut app, KeyCode::Up);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Delete);
    assert!(
        sent(&mut rx).is_empty(),
        "moving away took the question back"
    );
    key(&mut app, KeyCode::Delete);
    assert_eq!(
        sent(&mut rx),
        [Request::Prompt("/provider remove down".into())]
    );
    // and the list comes back
    answered(&mut app, "removed down");
    assert_eq!(sent(&mut rx), [Request::Prompt("/provider".into())]);
}

#[test]
fn the_status_line_command_draws_above_the_footer() {
    let dir = std::env::temp_dir().join(format!("wizard-tui-statusline-{}", std::process::id()));
    let (home, project) = (dir.join("home"), dir.join("project"));
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let command = if cfg!(windows) {
        "'on ' + [Console]::In.ReadToEnd().Substring(0, 1)"
    } else {
        "printf 'on %s\n' \"$(cat | head -c 1)\""
    };
    let set = serde_json::json!({"statusLine": {"type": "command", "command": command}});
    std::fs::write(home.join(".claude/settings.json"), set.to_string()).unwrap();
    let (tx, _rx) = unbounded_channel();
    let mut app = App::new(Caps::from_lookup(&|_| None), project, tx);
    app.cols = 80;
    app.load_status_line(&home);
    let began = std::time::Instant::now();
    while app
        .statusline_rows()
        .iter()
        .all(|l| !l.text().contains("on {"))
    {
        app.statusline_tick();
        assert!(began.elapsed().as_secs() < 10, "the command never drew");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let (rows, ..) = wizard_tui::live::build(&mut app);
    let text: Vec<String> = rows.iter().map(|l| l.text()).collect();
    let line = text.iter().position(|r| r.contains("on {")).expect("drawn");
    assert_eq!(text[line], "  on {", "indented by two: {text:#?}");
    assert!(line + 1 < text.len(), "the footer is under it: {text:#?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A reply that comes during a turn goes in the scrollback where it came, and what the turn
/// writes next goes under it: it is buried, so there is no panel, and Esc still stops the turn.
#[test]
fn a_reply_during_a_turn_is_buried_by_what_follows() {
    let (mut app, mut rx) = app();
    app.commands.push(agent_core::SlashCommand {
        name: "usage".into(),
        during_turn: agent_core::DuringTurn::Now,
        ..Default::default()
    });
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TextDelta("streaming ".into()));
    sent(&mut rx);
    typed(&mut app, "/usage");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Prompt("/usage".into())]);
    app.on_event(Event::Notice {
        level: agent_core::NoticeLevel::Info,
        text: "plan limits\nweek 40%".into(),
    });
    app.on_event(Event::TextDelta("and more.".into()));
    key(&mut app, KeyCode::Esc);
    assert!(sent(&mut rx).contains(&Request::Cancel));
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    let sb = scrollback(&mut app);
    assert!(
        sb.find("week 40%").unwrap() < sb.find("and more.").unwrap(),
        "{sb}"
    );
}

/// A list the model never finished is not drawn again on the next turn, only once it
/// writes one, and it goes away when every item is done.
#[test]
fn a_task_list_shows_only_while_this_turn_is_working_through_it() {
    use agent_core::{Todo, TodoStatus};
    let (mut app, mut rx) = app();
    ready_in(&mut app, "s");
    let list = |done: bool| {
        let status = if done {
            TodoStatus::Completed
        } else {
            TodoStatus::InProgress
        };
        vec![
            Todo {
                text: "write it".into(),
                status: TodoStatus::Completed,
                ..Default::default()
            },
            Todo {
                text: "ship it".into(),
                status,
                ..Default::default()
            },
        ]
    };
    let tasks = |app: &mut App| {
        let (rows, ..) = wizard_tui::live::build(app);
        rows.iter().any(|l| l.text().contains("tasks"))
    };

    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Todos(list(false)));
    assert!(tasks(&mut app), "a list written this turn is drawn");
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    sent(&mut rx);

    typed(&mut app, "second");
    key(&mut app, KeyCode::Enter);
    assert!(!tasks(&mut app), "last turn's unfinished list stays hidden");
    app.on_event(Event::Todos(list(false)));
    assert!(tasks(&mut app), "until the model writes it again");
    app.on_event(Event::Todos(list(true)));
    assert!(!tasks(&mut app), "and a finished list goes away");
}

fn run_call(
    id: &str,
    command: &str,
    status: agent_core::ToolStatus,
    output: Option<&str>,
) -> Event {
    Event::Tool(agent_core::ToolCall {
        id: id.into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        input: serde_json::json!({ "command": command }),
        output: output.map(str::to_string),
        status,
        ..Default::default()
    })
}

#[test]
fn steering_keeps_the_row_of_the_command_that_is_running() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    let command = "sleep 3; exit 7";
    app.on_event(run_call(
        "c1",
        command,
        agent_core::ToolStatus::Running,
        None,
    ));
    typed(&mut app, "also this");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).contains(&Request::Steer("also this".into())));
    let turn = app.turn.as_ref().expect("the turn goes on");
    assert_eq!(turn.running, ["c1"], "it still runs");
    app.on_event(run_call(
        "c1",
        command,
        agent_core::ToolStatus::Failed,
        Some("exit code 7"),
    ));
    assert!(app.turn.as_ref().expect("still going").running.is_empty());
    let all = scrollback(&mut app);
    assert!(all.contains("sleep 3; exit 7"), "{all}");
}

#[test]
fn a_steered_message_is_in_the_conversation_only_once_it_is_read() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    app.on_event(run_call(
        "1",
        "sleep 60",
        agent_core::ToolStatus::Running,
        None,
    ));
    typed(&mut app, "look at this");
    key(&mut app, KeyCode::Enter);
    scrollback(&mut app);
    key(&mut app, KeyCode::Enter);
    assert!(
        !scrollback(&mut app).contains("look at this"),
        "not sent yet"
    );
    let live = |app: &mut App| -> String {
        let (rows, ..) = wizard_tui::live::build(app);
        rows.iter().map(|l| l.text() + "\n").collect()
    };
    assert!(live(&mut app).contains("look at this  not read yet"));
    for read in [false, true] {
        app.on_event(Event::Steered {
            text: "look at this".into(),
            read,
        });
    }
    assert!(scrollback(&mut app).contains("look at this"));
    assert!(!live(&mut app).contains("not read yet"));
    sent(&mut rx);

    // the turn ends before the message gets to it, and it starts one of its own
    app.on_event(run_call(
        "3",
        "sleep 60",
        agent_core::ToolStatus::Running,
        None,
    ));
    typed(&mut app, "too late");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    app.on_event(Event::TurnStart);
    assert!(scrollback(&mut app).contains("too late"));
    assert!(app.steering.is_empty());
    sent(&mut rx);

    // a `!` command has no model to read it: the message follows the command
    let (mut app, mut rx) = self::app();
    typed(&mut app, "!make");
    key(&mut app, KeyCode::Enter);
    app.on_event(run_call("2", "make", agent_core::ToolStatus::Running, None));
    typed(&mut app, "after it");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Background]);
    assert_eq!(app.queue, ["after it"]);
}

#[test]
fn enter_on_an_empty_composer_sends_the_queue_now() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    app.on_event(run_call(
        "1",
        "sleep 60",
        agent_core::ToolStatus::Running,
        None,
    ));
    // nothing queued: Enter leaves the command alone
    key(&mut app, KeyCode::Enter);
    assert!(!sent(&mut rx).contains(&Request::Background));
    typed(&mut app, "now please");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Steer("now please".into()), Request::Background]
    );
}

#[test]
fn after_wizard_dies_nothing_waits_and_ctrl_c_quits() {
    let (mut app, mut rx) = app();
    app.on_event(Event::Ready {
        session_id: "s-1".into(),
        config: Default::default(),
    });
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Fatal("wizard acp exited".into()));
    sent(&mut rx);
    typed(&mut app, "are you there");
    key(&mut app, KeyCode::Enter);
    assert!(app.turn.is_none(), "no turn that could never end");
    assert_eq!(app.editor.text(), "are you there", "the draft is kept");
    assert!(sent(&mut rx).is_empty());
    let all = scrollback(&mut app);
    assert!(all.contains("wizard --resume s-1"), "{all}");
    for _ in 0..3 {
        keys::on_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        );
    }
    assert!(app.quit);
}

#[test]
fn a_command_typed_in_full_runs_as_typed_whatever_the_list_shows() {
    let commands = |names: &[&str]| {
        Event::Commands(
            names
                .iter()
                .map(|name| agent_core::SlashCommand {
                    name: name.to_string(),
                    description: String::new(),
                    input_hint: String::new(),
                    during_turn: Default::default(),
                })
                .collect(),
        )
    };
    let (mut app, mut rx) = app();
    app.on_event(commands(&[
        "reload-plugins",
        "release-notes",
        "privacy-settings",
    ]));
    typed(&mut app, "/settings");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Prompt("/settings".into())]);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));

    // opens the whole session, the TUI's own `/view`
    typed(&mut app, "/last");
    let top = app.menu.as_ref().and_then(|m| m.selected()).unwrap();
    assert_eq!(top.label, "/last", "the row on top is what Enter runs");
    key(&mut app, KeyCode::Enter);
    assert!(!sent(&mut rx).contains(&Request::Prompt("/release-notes".into())));
    app.view = None;

    typed(&mut app, "/login");
    key(&mut app, KeyCode::Enter);
    assert!(!sent(&mut rx).contains(&Request::Prompt("/reload-plugins".into())));
}

/// A command typed in full runs on the first Enter, with or without an optional argument.
#[test]
fn a_command_typed_in_full_runs_on_the_first_enter() {
    for text in ["/cost", "/deploy", "/login", "/provider"] {
        let (mut app, mut rx) = app();
        app.on_event(Event::Commands(
            [("cost", ""), ("provider", "[name]"), ("deploy", "[where]")]
                .map(|(name, hint)| agent_core::SlashCommand {
                    name: name.into(),
                    input_hint: hint.into(),
                    ..Default::default()
                })
                .to_vec(),
        ));
        typed(&mut app, text);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.editor.text(), "", "{text}");
        if matches!(text, "/cost" | "/deploy") {
            let sent = sent(&mut rx);
            assert!(
                sent.contains(&Request::Prompt(text.into())),
                "{text}: {sent:?}"
            );
        }
    }
}

#[test]
fn a_fuzzy_match_is_completed_and_not_run() {
    let (mut app, mut rx) = app();
    app.on_event(Event::Commands(vec![agent_core::SlashCommand {
        name: "release-notes".into(),
        description: String::new(),
        input_hint: String::new(),
        during_turn: Default::default(),
    }]));
    typed(&mut app, "/rnotes");
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.editor.text(), "/release-notes ");
    assert!(sent(&mut rx).is_empty());
}

#[test]
fn esc_ends_the_wait_for_a_sign_in() {
    let (mut app, mut rx) = app();
    app.on_event(Event::SigningIn(true));
    key(&mut app, KeyCode::Esc);
    assert_eq!(sent(&mut rx), [Request::Cancel]);
}

#[test]
fn enter_on_an_empty_line_stops_a_reply_to_send_what_is_queued() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TextDelta("1. one".into()));
    typed(&mut app, "second");
    key(&mut app, KeyCode::Enter);
    sent(&mut rx);
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Cancel]);
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    assert!(sent(&mut rx).contains(&Request::Prompt("second".into())));

    // with a command running, that moves to the background and the message is read next
    app.on_event(run_call(
        "1",
        "sleep 60",
        agent_core::ToolStatus::Running,
        None,
    ));
    typed(&mut app, "third");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Steer("third".into()), Request::Background]
    );
}

#[test]
fn enter_still_cuts_in_once_the_reply_that_was_thought_about_streams() {
    let (mut app, mut rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    app.on_event(Event::ThoughtDelta("hm".into()));
    for text in ["one", "two"] {
        typed(&mut app, text);
        key(&mut app, KeyCode::Enter);
        key(&mut app, KeyCode::Enter);
        app.on_event(Event::Steered {
            text: text.into(),
            read: false,
        });
    }
    sent(&mut rx);
    let live = |app: &mut App| -> String {
        let (rows, ..) = wizard_tui::live::build(app);
        rows.iter().map(|l| l.text() + "\n").collect()
    };
    assert!(
        !live(&mut app).contains("send queued"),
        "nothing to cut yet"
    );
    app.on_event(Event::TextDelta("A long reply".into()));
    assert!(
        live(&mut app).contains("↵ send queued now"),
        "{}",
        live(&mut app)
    );
    typed(&mut app, "three");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Cancel], "stopped once");

    // the backend sends what was never read as one message, then says so
    app.on_event(Event::TurnEnd(StopReason::Cancelled));
    assert!(sent(&mut rx).is_empty(), "the queued one follows them");
    app.on_event(Event::Steered {
        text: "one\n\ntwo".into(),
        read: true,
    });
    app.on_event(Event::TurnStart);
    assert!(app.steering.is_empty());
    assert_eq!(app.user_turns, ["first", "one\n\ntwo"]);
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert_eq!(sent(&mut rx), [Request::Prompt("three".into())]);
}

#[test]
fn a_model_download_is_shown_and_esc_or_ctrl_c_stops_it() {
    for (code, mods) in [
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let (mut app, mut rx) = app();
        typed(&mut app, "hello");
        key(&mut app, KeyCode::Enter);
        app.on_event(Event::Loading("qwen: 1.2 GB of 20.0 GB (6%)".into()));
        let (rows, ..) = wizard_tui::live::build(&mut app);
        let live: String = rows.iter().map(|l| l.text() + "\n").collect();
        assert!(
            live.contains("1.2 GB of 20.0 GB (6%) · esc stops it"),
            "{live}"
        );
        sent(&mut rx);
        keys::on_key(&mut app, KeyEvent::new(code, mods));
        assert_eq!(sent(&mut rx), [Request::Cancel]);
        let turn = app.turn.as_ref().expect("what was typed still waits");
        assert!(!turn.stopping);
    }
}

#[test]
fn a_call_to_a_tool_that_was_not_offered_is_not_said_to_be_denied() {
    let (mut app, _rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    scrollback(&mut app);
    app.on_event(run_call(
        "1",
        "ls",
        agent_core::ToolStatus::Failed,
        Some("Error: execute_command is not available in this turn; use only the tools you were given"),
    ));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let said = scrollback(&mut app);
    assert!(
        said.contains("not offered") && !said.contains("denied"),
        "{said}"
    );
}

#[test]
fn stopping_is_not_said_once_the_turn_has_ended() {
    let (mut app, _rx) = app();
    typed(&mut app, "!sleep 9");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Esc);
    assert!(app.flash.is_some());
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    assert!(app.flash.is_none(), "{:?}", app.flash);
}

#[test]
fn enter_again_stops_a_model_that_is_still_thinking() {
    let (mut app, mut rx) = app();
    app.on_event(Event::Commands(vec![agent_core::SlashCommand {
        name: "cost".into(),
        description: String::new(),
        input_hint: String::new(),
        during_turn: Default::default(),
    }]));
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    app.on_event(Event::ThoughtDelta("hm".into()));
    let footer = |app: &mut App| -> String {
        app.flash = None;
        let (rows, ..) = wizard_tui::live::build(app);
        rows.iter().map(|l| l.text() + "\n").collect()
    };
    typed(&mut app, "/cost");
    key(&mut app, KeyCode::Enter);
    let said = footer(&mut app);
    assert!(!said.contains("send queued"), "a command waits: {said}");
    typed(&mut app, "now");
    key(&mut app, KeyCode::Enter);
    let said = footer(&mut app);
    assert!(said.contains("send queued at the next step"), "{said}");
    sent(&mut rx);
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut rx),
        [Request::Steer("now".into()), Request::Background]
    );
    let said = footer(&mut app);
    assert!(said.contains("send queued now"), "{said}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut rx), [Request::Cancel]);
    key(&mut app, KeyCode::Enter);
    assert!(sent(&mut rx).is_empty(), "stopped once");
}

#[test]
fn a_queued_message_leaves_no_notes_about_itself() {
    let (mut app, _rx) = app();
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    scrollback(&mut app);
    for read in [false, true] {
        app.on_event(Event::Steered {
            text: "and this".into(),
            read,
        });
    }
    let said = scrollback(&mut app);
    assert!(
        !said.contains("Queued") && !said.contains("Read:"),
        "{said}"
    );
}

#[test]
fn quitting_over_a_background_command_asks_once() {
    let ctrl = |app: &mut App, c| {
        keys::on_key(app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    };
    let running = Event::Usage(agent_core::Usage {
        background_tasks: 1,
        ..Default::default()
    });
    let (mut first, _rx) = app();
    first.on_event(running.clone());
    first.submit("/quit".into());
    assert!(!first.quit);
    assert!(scrollback(&mut first).contains("background command"));
    first.submit("/quit".into());
    assert!(first.quit);

    let (mut app, _rx) = app();
    app.on_event(running);
    ctrl(&mut app, 'd');
    assert!(!app.quit);
    ctrl(&mut app, 'd');
    assert!(app.quit);
}

#[test]
fn the_selected_row_of_the_list_stays_on_a_short_screen() {
    let (mut app, _rx) = app();
    ready_in(&mut app, "short");
    for height in [6, 7, 8] {
        let mut screen = Screen::new(&mut app, 80, height);
        app.editor.clear();
        app.menu = None;
        typed(&mut app, "/");
        for _ in 0..3 {
            let rows = screen.rows(&mut app).join("\n");
            assert!(rows.contains('▸'), "{height} rows:\n{rows}");
            key(&mut app, KeyCode::Down);
        }
    }
}

#[test]
fn a_turn_too_quick_to_time_shows_no_time() {
    let (mut app, _rx) = app();
    typed(&mut app, "go");
    key(&mut app, KeyCode::Enter);
    app.on_event(run_call(
        "1",
        "true",
        agent_core::ToolStatus::Completed,
        None,
    ));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    app.land_payout();
    let said = scrollback(&mut app);
    assert!(!said.contains("0.0s"), "{said}");
}

#[test]
fn the_header_keeps_the_end_of_a_long_path_at_any_width() {
    let (mut app, _rx) = app();
    app.version = "2026.1.2".into();
    app.cwd = "/srv/first-directory-name-number-one/and-another-long-one/the-project".into();
    // it is written before the terminal has been asked how wide it is
    app.commit_header();
    for cols in [40, 60, 100] {
        let header = app.commits.clone();
        let mut screen = Screen::new(&mut app, cols, 12);
        let rows = screen.rows(&mut app);
        app.commits = header;
        let row = rows
            .iter()
            .find(|r| r.contains("wizard 2026.1.2"))
            .unwrap_or_else(|| panic!("no header at {cols}: {rows:#?}"));
        assert!(
            row.trim_end().ends_with("one/the-project"),
            "{cols}: {row:?}"
        );
    }
}

#[test]
fn a_queued_message_shows_one_hint_for_sending_it_now() {
    let (mut app, _rx) = app();
    app.cols = 100;
    typed(&mut app, "first");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    typed(&mut app, "second");
    key(&mut app, KeyCode::Enter);
    let hints = |app: &mut App| {
        let (rows, ..) = wizard_tui::live::build(app);
        let said: String = rows.iter().map(|l| l.text() + "\n").collect();
        (
            said.matches("ctrl+x ctrl+s").count(),
            said.matches("↵ send queued").count(),
        )
    };
    assert_eq!(hints(&mut app), (0, 1));
    // a draft: `↵` would queue it, and the chord is what sends
    typed(&mut app, "third");
    assert_eq!(hints(&mut app), (1, 0));
    // no room in the footer for its hint
    app.editor.clear();
    app.cols = 30;
    assert_eq!(hints(&mut app), (1, 0));
}

#[test]
fn a_loaded_session_says_why_a_call_did_not_run() {
    let (mut app, _rx) = app();
    let call = |id: &str, output: &str| {
        agent_core::HistoryItem::Tool(agent_core::ToolCall {
            id: id.into(),
            name: "execute".into(),
            kind: agent_core::ToolKind::Execute,
            status: agent_core::ToolStatus::Failed,
            input: serde_json::json!({ "command": format!("touch {id}") }),
            output: Some(output.into()),
            ..Default::default()
        })
    };
    app.on_event(Event::History {
        session_id: "s1".into(),
        items: vec![
            call(
                "a",
                "The user doesn't want to proceed with this tool use. STOP.",
            ),
            call("b", "not run: interrupted"),
            call(
                "c",
                "interrupted by the user before it finished; it may have run partly",
            ),
        ],
    });
    let sb = scrollback(&mut app);
    for word in ["  denied", "  not run", "  stopped"] {
        assert!(sb.contains(word), "{word}: {sb}");
    }
    assert!(!sb.contains("want to proceed"), "{sb}");
}

#[test]
fn a_reason_typed_with_a_denial_is_under_the_call() {
    let (mut app, _rx) = app();
    typed(&mut app, "clean up");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Permission(agent_core::PermissionRequest {
        id: "p".into(),
        tool: "Bash".into(),
        title: "rm -rf build".into(),
        ..Default::default()
    }));
    arm(&mut app);
    key(&mut app, KeyCode::Tab);
    typed(&mut app, "keep the build");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::Tool(agent_core::ToolCall {
        id: "1".into(),
        name: "execute".into(),
        kind: agent_core::ToolKind::Execute,
        title: "rm -rf build".into(),
        status: agent_core::ToolStatus::Failed,
        output: Some(
            "The user doesn't want to proceed with this tool use. The tool use was rejected. \
             To tell you how to proceed, the user said:\nkeep the build"
                .into(),
        ),
        ..Default::default()
    }));
    end_turn(&mut app);
    let sb = scrollback(&mut app);
    assert!(
        sb.contains("denied") && sb.contains("keep the build"),
        "{sb}"
    );
}

#[test]
fn why_a_tool_failed_is_not_cut_off_its_line() {
    let (mut app, _rx) = app();
    app.cols = 90;
    let why = format!(
        "subagent 'worker' chat failed: {}: the model is gone",
        "so ".repeat(40)
    );
    app.on_event(Event::History {
        session_id: "s1".into(),
        items: vec![agent_core::HistoryItem::Tool(agent_core::ToolCall {
            id: "a".into(),
            name: "spawn_subagent".into(),
            kind: agent_core::ToolKind::Other,
            status: agent_core::ToolStatus::Failed,
            output: Some(format!("tool 'spawn_subagent' failed: {why}")),
            ..Default::default()
        })],
    });
    let sb = scrollback(&mut app);
    assert!(sb.contains("model is gone"), "{sb}");
}

#[test]
fn how_to_leave_a_stopped_wizard_is_said_once() {
    let (mut app, _rx) = app();
    app.on_event(Event::Fatal("No space left on device".into()));
    typed(&mut app, "hello");
    key(&mut app, KeyCode::Enter);
    let sb = scrollback(&mut app);
    assert_eq!(sb.matches("ctrl+c twice to quit").count(), 1, "{sb}");
    assert_eq!(app.editor.text(), "hello");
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
fn a_moved_command_says_so_on_its_row_and_shows_no_time() {
    let (mut app, _rx) = app();
    typed(&mut app, "build");
    key(&mut app, KeyCode::Enter);
    app.on_event(Event::TurnStart);
    app.on_event(Event::Tool(agent_core::ToolCall {
        status: agent_core::ToolStatus::Running,
        output: None,
        ..moved_command()
    }));
    std::thread::sleep(std::time::Duration::from_millis(150));
    app.on_event(Event::Tool(moved_command()));
    app.on_event(Event::TurnEnd(StopReason::EndTurn));
    let said = scrollback(&mut app);
    let row = said.lines().find(|l| l.contains("run  make")).expect(&said);
    assert!(row.ends_with("in background as task 1"), "{said}");
}

#[test]
fn resume_with_an_id_opens_that_session() {
    let (mut app, mut rx) = app();
    app.submit("/resume abc".into());
    assert_eq!(sent(&mut rx), [Request::LoadSession("abc".into())]);
}

#[test]
fn a_resumed_reply_that_was_cut_off_says_so() {
    let (mut app, _rx) = app();
    app.on_event(Event::History {
        session_id: "s".into(),
        items: vec![
            agent_core::HistoryItem::User("tell a story".into()),
            agent_core::HistoryItem::Assistant("It was a dark and".into()),
            agent_core::HistoryItem::Interrupted,
        ],
    });
    let sb = scrollback(&mut app);
    assert!(sb.contains("◼ Stopped"), "{sb}");
}

#[test]
fn inspect_jobs_without_cancelling_or_losing_the_draft() {
    let (mut app, mut rx) = app();
    let live = |app: &mut App| -> String {
        wizard_tui::live::build(app)
            .0
            .iter()
            .map(|l| l.text() + "\n")
            .collect()
    };
    typed(&mut app, "test");
    key(&mut app, KeyCode::Enter);
    let mut shell = agent_core::Shell {
        id: 2,
        session: String::new(),
        command: "make check".into(),
        elapsed: 68,
        tail: "\x1b[31mfirst\x1b[m".into(),
    };
    app.on_event(Event::Shells(vec![shell.clone()]));
    let agent = agent_core::Subagent {
        run: 7,
        task: "find a bug".into(),
        recent: vec!["read lib.rs".into()],
        ..agent_core::subagents::sample().remove(0)
    };
    app.on_event(Event::Subagents(vec![agent]));
    let text = live(&mut app);
    assert!(
        text.contains("1 background shell · 1 agent   ↓ inspect")
            && text.contains("1:08  make check"),
        "{text}"
    );
    key(&mut app, KeyCode::Down);
    let text = live(&mut app);
    assert!(text.contains("first") && !text.contains('\x1b'), "{text}");
    shell.tail = "second".into();
    app.on_event(Event::Shells(vec![shell]));
    assert!(live(&mut app).contains("second"));
    key(&mut app, KeyCode::Up);
    app.on_event(Event::Shells(vec![]));
    let text = live(&mut app);
    assert!(
        text.contains("find a bug") && text.contains("read lib.rs") && text.contains("1/1"),
        "{text}"
    );
    key(&mut app, KeyCode::Esc);
    assert!(!live(&mut app).contains("find a bug"));
    typed(&mut app, "next");
    keys::on_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
    );
    assert!(live(&mut app).contains("find a bug"));
    app.on_event(Event::Subagents(vec![]));
    assert!(!live(&mut app).contains("switch   esc close"));
    assert_eq!(app.editor.text(), "next");
    assert_eq!(sent(&mut rx), [Request::Prompt("test".into())]);
}

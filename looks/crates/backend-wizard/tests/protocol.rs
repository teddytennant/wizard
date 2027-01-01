//! Behaviors a recording cannot show: queueing, errors, odd chunks.

mod common;

use agent_core::*;
use backend_wizard::wire;
use common::{chunk, last_id, ready};
use serde_json::{json, Value};

fn drain(run: &mut common::Run) -> Vec<Event> {
    std::mem::take(&mut run.events)
}

#[test]
fn prompt_during_a_turn_waits_for_it() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("first".into()));
    run.request(Request::Prompt("second".into()));
    let prompts = |run: &common::Run| {
        run.sent
            .iter()
            .filter(|m| m["method"] == "session/prompt")
            .count()
    };
    assert_eq!(prompts(&run), 1);
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    // The hidden /status runs before the queued prompt goes out (the harness
    // answers the probe inside `line`, which releases the queue).
    let texts: Vec<_> = run
        .sent
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| {
            m["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(texts, ["first", "/status", "second"]);
    let ends = run
        .events
        .iter()
        .filter(|e| matches!(e, Event::TurnEnd(_)))
        .count();
    let starts = run
        .events
        .iter()
        .filter(|e| **e == Event::TurnStart)
        .count();
    assert_eq!((starts, ends), (2, 1));
}

/// Wizard says which model took over after a safeguard fallback, and when the picked one is back.
#[test]
fn a_fallback_model_reaches_the_config() {
    let mut run = ready();
    drain(&mut run);
    let mut served = |model: Value| {
        run.line(
            &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
            "sessionUpdate":"session_info_update","_meta":{"wizard":{"servedBy":model}}}}}),
        );
        match drain(&mut run).as_slice() {
            [Event::ConfigChanged(c)] => c.served_by.clone(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(served(json!("claude-opus-4-8")), "claude-opus-4-8");
    assert_eq!(served(Value::Null), "");
}

/// A command wizard says runs beside a turn goes out at once and gets no turn of its own; what it
/// says arrives as a notice and not as the running turn's text. A command it does not say that of
/// waits like a message.
#[test]
fn a_command_that_runs_beside_a_turn_is_sent_at_once() {
    let mut run = ready();
    run.inbound(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"usage","description":"d","_meta":{"duringTurn":"now"}},
            {"name":"compact","description":"d","_meta":{"duringTurn":"wait"}}]}}}),
    );
    run.request(Request::Prompt("work".into()));
    drain(&mut run);
    run.request(Request::Prompt("/usage".into()));
    run.request(Request::Prompt("/compact".into()));
    assert_eq!(prompt_texts(&run), ["work", "/usage"]);
    let id = last_id(&run, "session/prompt");
    run.line(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"5 tokens"},
        "_meta":{"wizard":{"command":true}}}}}),
    );
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    let evs = drain(&mut run);
    assert!(
        evs.iter()
            .any(|e| matches!(e, Event::Notice { text, .. } if text == "5 tokens")),
        "{evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|e| matches!(e, Event::TextDelta(_) | Event::TurnEnd(_))),
        "{evs:?}"
    );
}

fn prompt_texts(run: &common::Run) -> Vec<String> {
    run.sent
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| {
            m["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn steered(run: &common::Run) -> Vec<(String, bool)> {
    let events = run.events.iter();
    events
        .filter_map(|e| match e {
            Event::Steered { text, read } => Some((text.clone(), *read)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_steer_goes_to_the_running_turn_and_is_read_without_stopping_it() {
    let mut run = ready();
    run.request(Request::Prompt("first".into()));
    drain(&mut run);
    run.request(Request::Steer("also this".into()));
    let steer = run.sent.last().unwrap();
    assert_eq!(steer["method"], "_wizard/steer");
    assert_eq!(
        steer["params"],
        json!({"sessionId": "s1", "text": "also this"})
    );
    assert!(!run.sent.iter().any(|m| m["method"] == "session/cancel"));
    assert_eq!(steered(&run), [("also this".to_string(), false)]);

    // wizard read it: the text comes back at that point in the turn, which goes on
    run.line(&chunk("s1", "user_message_chunk", "also this"));
    run.line(&chunk("s1", "agent_message_chunk", "doing both"));
    assert_eq!(steered(&run).last(), Some(&("also this".to_string(), true)));
    assert!(!run.events.iter().any(|e| matches!(e, Event::TurnEnd(_))));
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    assert_eq!(
        prompt_texts(&run),
        ["first", "/status"],
        "read once, sent once"
    );
}

#[test]
fn a_steer_the_turn_never_read_is_the_next_prompt_even_after_a_cancel() {
    for stop in ["end_turn", "cancelled"] {
        let mut run = ready();
        run.request(Request::Prompt("first".into()));
        run.request(Request::Prompt("queued".into()));
        run.request(Request::Steer("read this now".into()));
        if stop == "cancelled" {
            run.request(Request::Cancel);
        }
        drain(&mut run);
        let asked = |run: &common::Run| -> Vec<String> {
            let texts = prompt_texts(run).into_iter();
            texts.filter(|t| t != "/status").collect()
        };
        let id = last_id(&run, "session/prompt");
        run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":stop}}));
        assert_eq!(asked(&run), ["first", "read this now"], "{stop}");
        assert_eq!(steered(&run), [("read this now".to_string(), true)]);

        // a cancel drops what was queued for later, not what was meant for now
        let id = last_id(&run, "session/prompt");
        run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
        assert_eq!(
            asked(&run).contains(&"queued".to_string()),
            stop == "end_turn"
        );
    }
}

#[test]
fn steers_a_turn_never_read_are_one_prompt_in_order() {
    let mut run = ready();
    run.request(Request::Prompt("first".into()));
    run.request(Request::Steer("one".into()));
    run.request(Request::Steer("two".into()));
    run.request(Request::Cancel);
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"cancelled"}}));
    let asked = prompt_texts(&run)
        .into_iter()
        .filter(|t| t != "/status")
        .collect::<Vec<_>>();
    assert_eq!(asked, ["first", "one\n\ntwo"]);
    assert_eq!(
        steered(&run).last(),
        Some(&("one\n\ntwo".to_string(), true))
    );
}

#[test]
fn a_cancel_while_a_model_loads_stops_the_wait_and_keeps_what_was_typed() {
    let mut run = ready();
    run.line(&json!({"jsonrpc":"2.0","method":"_wizard/loading",
        "params":{"text":"pulling qwen","start":true}}));
    assert!(run.events.contains(&Event::Loading("pulling qwen".into())));
    run.request(Request::Cancel);
    assert_eq!(run.sent.last().unwrap()["method"], "_wizard/stop_loading");
    assert!(!run.sent.iter().any(|m| m["method"] == "session/cancel"));
}

#[test]
fn answers_of_commands_typed_in_a_row_are_apart() {
    let mut run = ready();
    run.request(Request::Prompt("/model".into()));
    for text in ["already on fake", "configured providers:"] {
        run.line(
            &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1",
            "update":{"sessionUpdate":"agent_message_chunk",
                "content":{"type":"text","text":text},"_meta":{"wizard":{"answer":true}}}}}),
        );
    }
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    let said: Vec<&str> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Notice { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(said, ["already on fake", "configured providers:"]);
}

#[test]
fn a_message_stopped_before_the_session_opened_is_named() {
    let mut run = common::Run::new("/work/proj", None);
    run.request(Request::Prompt("fix the test\nplease".into()));
    run.request(Request::Cancel);
    assert!(run.events.contains(&Event::Notice {
        level: agent_core::NoticeLevel::Info,
        text: "Interrupted before it was sent: \u{201c}fix the test\u{201d}".into(),
    }));
    assert_eq!(
        run.events.last(),
        Some(&Event::TurnEnd(agent_core::StopReason::Cancelled))
    );
}

#[test]
fn a_steer_with_no_model_turn_to_read_it_is_a_prompt() {
    let mut run = ready();
    run.request(Request::Steer("hello".into()));
    assert_eq!(prompt_texts(&run), ["hello"]);
    // a command is never handed to the model's turn
    run.request(Request::Steer("/model".into()));
    assert!(!run.sent.iter().any(|m| m["method"] == "_wizard/steer"));
    assert!(steered(&run).is_empty());
}

fn rows(session: &str, rows: serde_json::Value) -> serde_json::Value {
    json!({"jsonrpc":"2.0","method":"_wizard/subagents","params":{"sessionId":session,"subagents":rows}})
}

#[test]
fn subagent_rows_are_asked_for_and_passed_on() {
    let mut run = ready();
    let init = run.sent.iter().find(|m| m["method"] == "initialize");
    assert_eq!(
        init.unwrap()["params"]["_meta"]["wizard"]["subagents"],
        true
    );
    drain(&mut run);

    // two at once, one of them detached, then one fails
    run.line(&rows(
        "s1",
        json!([
            {"run":1,"name":"worker","task":"t","background":false,"activity":"thinking","started":100,"ended":null,"failed":null},
            {"run":2,"name":"reviewer","task":"t","background":true,"activity":"execute: cargo test","started":101,"ended":null,"failed":null},
        ]),
    ));
    run.line(&rows(
        "s1",
        json!([
            {"run":1,"name":"worker","task":"t","background":false,"activity":"thinking","started":100,"ended":104,"failed":"401 Unauthorized"},
            {"run":2,"name":"reviewer","task":"t","background":true,"activity":"thinking","started":101,"ended":null,"failed":null},
        ]),
    ));
    run.line(&rows(
        "other",
        json!([{"run":9,"name":"stranger","started":1}]),
    ));
    let lists: Vec<&Vec<Subagent>> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Subagents(runs) => Some(runs),
            _ => None,
        })
        .collect();
    assert_eq!(lists.len(), 2, "another session's rows are not ours");
    assert_eq!(lists[0][1].activity, "execute: cargo test");
    assert_eq!(lists[0][1].run, 2);
    assert_eq!(lists[0][1].task, "t");
    assert!(lists[0][1].background && !lists[0][0].background);
    assert_eq!(lists[1][0].failed.as_deref(), Some("401 Unauthorized"));
    assert_eq!((lists[1][0].started, lists[1][0].ended), (100, Some(104)));
    assert_eq!(lists[1][1].ended, None);

    // the clock in a look's row is the backend's to keep moving
    assert!(run.core.subagents_live(), "one is still running");
    run.line(&rows("s1", json!([])));
    assert!(!run.core.subagents_live());
}

#[test]
fn a_new_or_resumed_session_starts_with_no_subagent_rows() {
    let mut run = ready();
    run.line(&rows(
        "s1",
        json!([{"run":1,"name":"worker","background":true,"activity":"thinking","started":100}]),
    ));
    drain(&mut run);
    run.request(Request::LoadSession("s2".into()));
    let id = last_id(&run, "session/load");
    // the replayed transcript holds a message that was once a steer: it is history now
    let mut replayed = chunk("s2", "user_message_chunk", "an old steer");
    replayed["params"]["update"]["_meta"] = json!({"isReplay": true});
    run.line(&replayed);
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{}}));
    assert!(run.events.contains(&Event::Subagents(Vec::new())));
    assert!(steered(&run).is_empty());
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::History { items, .. } if items == &[HistoryItem::User("an old steer".into())])));
}

#[test]
fn cancel_drops_queued_prompts() {
    let mut run = ready();
    run.request(Request::Prompt("first".into()));
    run.request(Request::Prompt("second".into()));
    run.request(Request::Cancel);
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"cancelled"}}));
    let texts: Vec<_> = run
        .sent
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| {
            m["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(texts, ["first", "/status"]);
}

#[test]
fn prompts_sent_before_ready_are_held() {
    let mut run = common::Run::new("/work/proj", None);
    run.request(Request::Prompt("early".into()));
    assert!(run.sent.is_empty());
    run.out(&json!({"id": 1, "method": "initialize"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
    run.out(&json!({"id": 2, "method": "session/new"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s9","configOptions":[]}}));
    let last = run.sent.last().unwrap();
    assert_eq!(last["method"], "session/prompt");
    assert_eq!(last["params"]["sessionId"], "s9");
}

#[test]
fn prompt_error_becomes_notice_and_error_turn_end() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("hi".into()));
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"Internal error","data":"403 spending-limit"}}));
    assert_eq!(
        run.events,
        [
            Event::TurnStart,
            Event::Notice {
                level: NoticeLevel::Error,
                text: "Internal error: 403 spending-limit".into()
            },
            Event::TurnEnd(StopReason::Error),
        ]
    );
}

#[test]
fn a_turn_error_that_repeats_what_was_said_adds_nothing() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("hi".into()));
    let id = last_id(&run, "session/prompt");
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "[wizard] 401 bad key\nReplace it.",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Authentication required","data":"401 bad key\nReplace it."}}));
    let notices: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Notice { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(notices, ["401 bad key\nReplace it."]);
}

#[test]
fn a_failed_call_that_was_said_is_not_said_again() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("hi".into()));
    let id = last_id(&run, "session/prompt");
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "[wizard] out of credit",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"Internal error","data":"out of credit"}}));
    let notices: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Notice { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(notices, ["out of credit"]);
    assert!(run.events.contains(&Event::TurnEnd(StopReason::Error)));
}

#[test]
fn a_background_task_that_ends_is_said_and_leaves_the_count() {
    let mut run = ready();
    drain(&mut run);
    let tasks = |running: u64, ended: serde_json::Value| {
        json!({"jsonrpc":"2.0","method":"_wizard/tasks",
               "params":{"sessionId":"s1","running":running,"ended":ended}})
    };
    run.line(&tasks(1, json!([])));
    run.line(&tasks(
        0,
        json!([{"id":1,"command":"make\nmake check","status":"exit 2"}]),
    ));
    let counts: Vec<usize> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Usage(u) => Some(u.background_tasks),
            _ => None,
        })
        .collect();
    assert_eq!(counts, [1, 0]);
    assert!(run.events.contains(&Event::Notice {
        level: NoticeLevel::Info,
        text: "background task 1 ended: exit 2 · make".into()
    }));
}

/// An elision line is a notice, an error is a warning: the chunk's `_meta.wizard.level` says which,
/// and an older wizard that sends neither field still gets a warning.
#[test]
fn a_notice_is_info_and_an_error_is_a_warning() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("hi".into()));
    let say = |run: &mut common::Run, text: &str, level: Option<&str>| {
        let mut line = chunk("s1", "agent_message_chunk", text);
        if let Some(level) = level {
            line["params"]["update"]["_meta"] = json!({"wizard": {"level": level}});
        }
        run.line(&line);
    };
    say(
        &mut run,
        "[wizard] elided 2 oversized or stale tool results; no summarization call needed",
        Some("info"),
    );
    say(&mut run, "[wizard] 401 bad key", Some("error"));
    say(&mut run, "[wizard] from an older wizard", None);
    let levels: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Notice { level, text } => Some((*level, text.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        levels,
        [
            (
                NoticeLevel::Info,
                "elided 2 oversized or stale tool results; no summarization call needed"
            ),
            (NoticeLevel::Warn, "401 bad key"),
            (NoticeLevel::Warn, "from an older wizard"),
        ]
    );
}

#[test]
fn option_change_rejected_by_the_server_is_a_warning() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::SetEffort("high".into()));
    let id = last_id(&run, "session/set_config_option");
    run.line(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Invalid request","data":"a turn is running; set options between turns"}}));
    assert_eq!(
        run.events,
        [Event::Notice {
            level: NoticeLevel::Warn,
            text: "Options can only be changed between turns.".into()
        }]
    );
}

#[test]
fn bare_model_tag_prefers_the_current_provider() {
    let mut run = ready();
    run.request(Request::SetModel("grok-4.6".into()));
    // Two providers carry grok-4.6 and neither is current: sent as typed.
    assert_eq!(run.sent.last().unwrap()["params"]["value"], "grok-4.6");
    // one change at a time
    let id = last_id(&run, "session/set_config_option");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{}}));
    run.request(Request::SetModel("xai/grok-4.6".into()));
    assert_eq!(run.sent.last().unwrap()["params"]["value"], "xai/grok-4.6");
}

/// A pick asks wizard to save it, and so does the prompt a `/provider use` goes out as. A flag,
/// or a model put back on a session, does not.
#[test]
fn only_a_pick_is_saved_as_the_default() {
    let mut run = ready();
    let save = json!({"wizard": {"saveDefault": true}});
    for (request, meta) in [
        (Request::SetModel("xai/grok-4.6".into()), &save),
        (Request::UseModel("xai/grok-4.6".into()), &json!(null)),
        (Request::SetEffort("low".into()), &save),
        (Request::UseEffort("low".into()), &json!(null)),
        (Request::SetPermissionMode("auto".into()), &json!(null)),
    ] {
        run.request(request.clone());
        let params = &run.sent.last().unwrap()["params"];
        assert_eq!(&params["_meta"], meta, "{request:?}");
        let id = last_id(&run, "session/set_config_option");
        run.line(&json!({"jsonrpc":"2.0","id":id,"result":{}}));
    }
    run.request(Request::Prompt("/provider use xai".into()));
    assert_eq!(run.sent.last().unwrap()["params"]["_meta"], save);
    let turn = last_id(&run, "session/prompt");

    // a pick that waits for the turn is still one when it is put back on the session meanwhile
    run.request(Request::SetEffort("high".into()));
    run.request(Request::UseEffort("high".into()));
    run.line(&json!({"jsonrpc":"2.0","id":turn,"result":{"stopReason":"end_turn"}}));
    let id = last_id(&run, "session/set_config_option");
    let set = run.sent.iter().find(|m| m["id"] == id).unwrap();
    assert_eq!(set["params"]["value"], "high");
    assert_eq!(set["params"]["_meta"], save);

    // one that could not be saved says so, and not that the change was refused
    drain(&mut run);
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{
        "configOptions":[],"_meta":{"wizard":{"saveError":"disk full"}}}}));
    let said = Event::Notice {
        level: NoticeLevel::Error,
        text: "Not saved as your default: disk full".into(),
    };
    assert!(drain(&mut run).contains(&said));
}

#[test]
fn model_ids_split_at_the_first_slash_only() {
    let run = ready();
    let Some(Event::Ready { config, .. }) = run
        .events
        .iter()
        .find(|e| matches!(e, Event::Ready { .. }))
        .cloned()
    else {
        panic!()
    };
    assert_eq!(
        config.models[0],
        ModelOption {
            id: "openrouter/anthropic/claude-sonnet-5".into(),
            name: "anthropic/claude-sonnet-5".into(),
            provider: "openrouter".into()
        }
    );
    assert_eq!(config.backend, "wizard 3.7.1");
    assert_eq!(wire::split_model("panel"), ("", "panel"));
}

#[test]
fn wizard_injected_lines_are_warnings_not_text() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("hi".into()));
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "\n[wizard] the response stream dropped; it restarts below\n",
    ));
    run.line(&chunk("s1", "agent_message_chunk", "[x] normal"));
    assert_eq!(
        run.events[1],
        Event::Notice {
            level: NoticeLevel::Warn,
            text: "the response stream dropped; it restarts below".into()
        }
    );
    assert_eq!(run.events[2], Event::TextDelta("[x] normal".into()));
}

#[test]
fn updates_for_other_sessions_are_ignored() {
    let mut run = ready();
    drain(&mut run);
    run.line(&chunk("someone-else", "agent_message_chunk", "nope"));
    assert!(run.events.is_empty());
}

#[test]
fn session_switch_during_a_turn_is_refused() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Prompt("hi".into()));
    let before = run.sent.len();
    run.request(Request::NewSession);
    run.request(Request::LoadSession("old".into()));
    assert_eq!(run.sent.len(), before);
    assert_eq!(
        run.events
            .iter()
            .filter(|e| matches!(
                e,
                Event::Notice {
                    level: NoticeLevel::Warn,
                    ..
                }
            ))
            .count(),
        2
    );
}

#[test]
fn new_session_reemits_ready() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::NewSession);
    let id = last_id(&run, "session/new");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":"s2","configOptions":[]}}));
    assert!(matches!(&run.events[0], Event::Ready { session_id, .. } if session_id == "s2"));
    run.request(Request::Prompt("x".into()));
    assert_eq!(run.sent.last().unwrap()["params"]["sessionId"], "s2");
}

#[test]
fn failed_resume_falls_back_to_a_new_session() {
    let mut run = common::Run::new("/work/proj", Some("gone"));
    run.out(&json!({"id": 1, "method": "initialize"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
    let id = last_id(&run, "session/load");
    run.line(
        &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32002,"message":"Resource not found"}}),
    );
    assert!(
        matches!(&run.events[0], Event::Notice { level: NoticeLevel::Warn, text } if text.contains("gone"))
    );
    assert_eq!(run.sent.last().unwrap()["method"], "session/new");
}

#[test]
fn startup_failure_is_fatal() {
    let mut run = common::Run::new("/work/proj", None);
    run.out(&json!({"id": 1, "method": "initialize"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
    let id = last_id(&run, "session/new");
    run.line(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Authentication required"}}));
    assert!(
        matches!(&run.events[0], Event::ConfigChanged(c) if c.backend.starts_with("wizard")),
        "the version is known before the failure"
    );
    assert!(matches!(&run.events[1], Event::Fatal(t) if t.contains("Authentication required")));
}

#[test]
fn agent_requests_get_answers() {
    let mut run = ready();
    run.line(&json!({"jsonrpc":"2.0","id":77,"method":"fs/read_text_file","params":{}}));
    let r = run.sent.last().unwrap();
    assert_eq!(
        (r["id"].as_u64(), r["error"]["code"].as_i64()),
        (Some(77), Some(-32601))
    );
}

/// A look does not answer for the person: a call to approve goes to the frontend, and "always"
/// takes the rule wizard offered.
#[test]
fn a_permission_request_waits_for_the_frontend_and_always_takes_the_offered_rule() {
    let mut run = ready();
    let before = run.sent.len();
    run.line(&json!({"jsonrpc":"2.0","id":78,"method":"session/request_permission","params":{"sessionId":"s1",
        "toolCall":{"toolCallId":"c9","title":"execute: rm -rf build","kind":"execute","rawInput":{"command":"rm -rf build"}},
        "options":[{"optionId":"allow","name":"Yes","kind":"allow_once"},
            {"optionId":"allow-always","name":"Yes, and don't ask again for rm -rf build commands during this session","kind":"allow_always"},
            {"optionId":"reject","name":"No","kind":"reject_once"}]}}));
    assert_eq!(
        run.sent.len(),
        before,
        "nothing answers it but the frontend"
    );
    let Some(Event::Permission(req)) = run.events.last() else {
        panic!("{:?}", run.events)
    };
    assert_eq!(
        (req.tool.as_str(), req.title.as_str()),
        ("execute", "rm -rf build")
    );
    assert_eq!(req.rule, "rm -rf build");
    run.request(Request::Decide {
        id: "78".into(),
        allow: true,
        scope: DecideScope::Always,
        note: String::new(),
    });
    assert_eq!(
        run.sent.last().unwrap()["result"]["outcome"]["optionId"],
        "allow-always"
    );
}

/// wizard reads `_meta.feedback` beside a "no" and a plan's answer only, so what is typed
/// beside a "yes" to a tool has to reach the running turn as a message.
#[test]
fn a_note_beside_a_yes_reaches_the_turn() {
    let mut run = ready();
    run.request(Request::Prompt("first".into()));
    run.line(&json!({"jsonrpc":"2.0","id":78,"method":"session/request_permission","params":{"sessionId":"s1",
        "toolCall":{"toolCallId":"c9","title":"execute: rm -rf build","kind":"execute","rawInput":{"command":"rm -rf build"}},
        "options":[{"optionId":"allow","name":"Yes","kind":"allow_once"},
            {"optionId":"reject","name":"No","kind":"reject_once"}]}}));
    run.request(Request::Decide {
        id: "78".into(),
        allow: true,
        scope: DecideScope::Once,
        note: "then run the tests".into(),
    });
    let sent = &run.sent[run.sent.len() - 2..];
    // before the answer, so it is there when the step after this call starts
    assert_eq!(sent[0]["method"], "_wizard/steer");
    assert_eq!(sent[0]["params"]["text"], "then run the tests");
    assert_eq!(sent[1]["result"]["outcome"]["optionId"], "allow");
    assert_eq!(steered(&run), [("then run the tests".to_string(), false)]);
}

#[test]
fn acp_diff_blocks_fill_file_diff() {
    let mut run = ready();
    drain(&mut run);
    run.line(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"tool_call","toolCallId":"c1","title":"edit_file: a.rs","kind":"edit","status":"in_progress","rawInput":{"path":"a.rs"}}}}));
    run.line(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed",
        "content":[{"type":"diff","path":"a.rs","oldText":"a","newText":"b"},{"type":"content","content":{"type":"text","text":"ok"}}]}}}));
    let Event::Tool(t) = run.events.last().unwrap() else {
        panic!()
    };
    assert_eq!(
        t.diff,
        Some(FileDiff {
            path: "a.rs".into(),
            old: Some("a".into()),
            new: "b".into()
        })
    );
    assert_eq!(t.output.as_deref(), Some("ok"));
    assert_eq!(t.title, "a.rs");
}

#[test]
fn update_for_unknown_tool_still_yields_a_call() {
    let mut run = ready();
    drain(&mut run);
    run.line(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"tool_call_update","toolCallId":"zz","status":"failed"}}}),
    );
    assert!(
        matches!(&run.events[0], Event::Tool(t) if t.id == "zz" && t.status == ToolStatus::Failed)
    );
}

#[test]
fn refresh_replays_cached_commands_and_config() {
    let mut run = ready();
    drain(&mut run);
    run.request(Request::Refresh);
    assert!(matches!(&run.events[0], Event::Commands(c) if c.len() == 3));
    assert!(matches!(&run.events[1], Event::ConfigChanged(c) if c.effort == "low"));
}

#[test]
fn todo_read_output_is_parsed() {
    let todos = wire::parse_todo_lines("✓ a\n▸ b\n☐ c\nnoise");
    assert_eq!(todos.len(), 3);
    assert_eq!(
        todos[1],
        Todo {
            text: "b".into(),
            status: TodoStatus::InProgress,
            active: None
        }
    );
}

#[test]
fn rfc3339_parses_offsets_and_garbage() {
    assert_eq!(
        wire::parse_rfc3339("2026-10-05T17:21:40.665160287+00:00"),
        1791220900
    );
    assert_eq!(wire::parse_rfc3339("2026-10-05T19:21:40Z"), 1791228100);
    assert_eq!(wire::parse_rfc3339("2026-10-05T19:21:40+02:00"), 1791220900);
    assert_eq!(wire::parse_rfc3339("nope"), 0);
    assert_eq!(wire::parse_rfc3339(""), 0);
}

#[test]
fn usage_parser_reads_status_and_cost_text() {
    let none = Default::default();
    let u = wire::parse_usage(
        "usage: 27821 prompt + 196 completion tokens\ncontext: 9377 tokens",
        &none,
    )
    .unwrap();
    assert_eq!(
        (u.input_tokens, u.output_tokens, u.context_tokens),
        (27821, 196, 9377)
    );
    assert!(wire::parse_usage("model: x", &none).is_none());
}

fn background_count(run: &common::Run) -> Option<usize> {
    run.events.iter().rev().find_map(|e| match e {
        Event::Usage(u) => Some(u.background_tasks),
        _ => None,
    })
}

fn one_command_in_the_background(run: &mut common::Run) {
    run.line(&json!({"jsonrpc":"2.0","method":"_wizard/tasks",
        "params":{"sessionId":"s1","running":1,"ended":[]}}));
}

/// What the printed answer does not say, the count of background commands above all, stays as
/// the protocol reported it.
#[test]
fn printed_usage_keeps_the_background_count() {
    let mut run = ready();
    one_command_in_the_background(&mut run);
    run.line(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1",
        "update":{"sessionUpdate":"available_commands_update",
                  "availableCommands":[{"name":"cost","description":""}]}}}),
    );
    drain(&mut run);
    run.request(Request::Prompt("/cost".into()));
    let id = last_id(&run, "session/prompt");
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "session usage: 3 prompt + 4 completion tokens",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    assert_eq!(background_count(&run), Some(1));
}

#[test]
fn a_new_session_keeps_the_background_count() {
    let mut run = ready();
    one_command_in_the_background(&mut run);
    drain(&mut run);
    run.request(Request::NewSession);
    let id = last_id(&run, "session/new");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":"s2","configOptions":[]}}));
    assert_eq!(background_count(&run), Some(1));
    // the old session's command ends, and is said
    drain(&mut run);
    run.line(&json!({"jsonrpc":"2.0","method":"_wizard/tasks",
        "params":{"sessionId":"s1","running":0,
                  "ended":[{"id":1,"command":"sleep 9","status":"exit 0"}]}}));
    assert_eq!(background_count(&run), Some(0));
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Notice { text, .. }
        if text.starts_with("background task 1 ended"))));
}

#[test]
fn frontend_only_list_matches_the_server_doc() {
    for c in [
        "clear",
        "resume",
        "login",
        "settings",
        "dashboard",
        "vim",
        "ui",
        "view",
        "quit",
        "exit",
    ] {
        assert!(backend_wizard::FRONTEND_ONLY.contains(&c), "{c}");
    }
}

#[test]
fn command_turn_is_recognized_even_when_the_prompt_beat_the_commands_list() {
    let mut run = common::Run::new("/work/proj", None);
    run.request(Request::Prompt("/status".into()));
    run.out(&json!({"id": 1, "method": "initialize"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
    run.out(&json!({"id": 2, "method": "session/new"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","configOptions":[]}}));
    // The prompt is already out; the commands list arrives after it was sent.
    assert_eq!(run.sent.last().unwrap()["method"], "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"available_commands_update","availableCommands":[{"name":"status","description":"d"}]}}}));
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "usage: 5 prompt + 6 completion tokens",
    ));
    let id = last_id(&run, "session/prompt");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    assert!(run
        .events
        .iter()
        .any(|e| matches!(e, Event::Notice { text, .. } if text.starts_with("usage: 5"))));
    assert!(!run.events.iter().any(|e| matches!(e, Event::TextDelta(_))));
}

#[test]
fn an_asking_core_puts_a_finished_plan_to_the_frontend() {
    let mut run = ready();
    run.events.clear();
    run.line(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"tool_call","toolCallId":"call-3","title":"exit_plan","kind":"other","status":"in_progress","rawInput":{"plan":"1. edit"}}}}));
    let before = run.sent.len();
    run.line(&json!({"jsonrpc":"2.0","id":9,"method":"session/request_permission","params":{"sessionId":"s1",
        "toolCall":{"toolCallId":"call-3","title":"Ready to code?","kind":"switch_mode","rawInput":{"plan":"1. edit"}},
        "options":[{"optionId":"approve","name":"Yes, proceed","kind":"allow_once"},{"optionId":"keep-planning","name":"No, keep planning","kind":"reject_once"}]}}));
    assert_eq!(
        run.sent.len(),
        before,
        "nothing answers it but the frontend"
    );
    let Some(Event::Permission(req)) = run.events.last() else {
        panic!("{:?}", run.events)
    };
    assert_eq!((req.id.as_str(), req.tool.as_str()), ("9", "exit_plan"));
    assert_eq!(req.input["plan"], "1. edit");
    run.request(Request::Decide {
        id: "9".into(),
        allow: false,
        scope: DecideScope::Once,
        note: String::new(),
    });
    let r = run.sent.last().unwrap();
    assert_eq!(
        (
            r["id"].as_u64(),
            r["result"]["outcome"]["optionId"].as_str()
        ),
        (Some(9), Some("keep-planning"))
    );
}

/// Wizard asks before it says that the call has started, so there is no call to look up, and
/// the request names its tool only in the title.
#[test]
fn a_request_for_a_call_that_has_not_started_says_which_tool_it_is() {
    let mut run = ready();
    let mut ask = |id: &str, title: &str, input: serde_json::Value| {
        run.line(&json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":"s1",
            "toolCall":{"toolCallId":id,"title":title,"kind":"edit","rawInput":input},
            "options":[{"optionId":"allow","name":"Yes","kind":"allow_once"},{"optionId":"reject","name":"No","kind":"reject_once"}]}}));
        let Some(Event::Permission(req)) = run.events.last() else {
            panic!("{:?}", run.events)
        };
        (req.tool.clone(), req.title.clone())
    };
    let said = |tool: &str, title: &str| (tool.to_string(), title.to_string());
    let write = json!({"path": "config.txt", "content": "only = 1\n"});
    assert_eq!(
        ask("a", "write_file: config.txt", write),
        said("write_file", "config.txt")
    );
    let run_it = json!({"command": "cargo test: all"});
    assert_eq!(
        ask("b", "execute: cargo test: all", run_it),
        said("execute", "cargo test: all")
    );
    // a title that names no tool is left as it is
    let plan = json!({"plan": "1. edit"});
    assert_eq!(ask("c", "Ready to code?", plan), said("", "Ready to code?"));
}

#[test]
fn a_cancel_answers_an_open_question() {
    let mut run = ready();
    run.line(&json!({"jsonrpc":"2.0","id":10,"method":"session/request_permission","params":{"sessionId":"s1",
        "toolCall":{"toolCallId":"x"},"options":[{"optionId":"approve","kind":"allow_once"}]}}));
    run.request(Request::Cancel);
    assert!(run
        .sent
        .iter()
        .any(|m| m["id"] == 10 && m["result"]["outcome"]["outcome"] == "cancelled"));
}

#[test]
fn two_user_messages_in_a_row_replay_as_two() {
    let mut run = common::Run::new("/work/proj", Some("s1"));
    run.out(&json!({"id": 1, "method": "initialize"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
    let id = last_id(&run, "session/load");
    for text in ["please slow", "please write"] {
        run.line(
            &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
            "sessionUpdate":"user_message_chunk","content":{"type":"text","text":text},"_meta":{"isReplay":true}}}}),
        );
    }
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"configOptions":[]}}));
    let Some(Event::History { items, .. }) = run
        .events
        .iter()
        .find(|e| matches!(e, Event::History { .. }))
    else {
        panic!("{:?}", run.events)
    };
    assert_eq!(
        items,
        &vec![
            HistoryItem::User("please slow".into()),
            HistoryItem::User("please write".into())
        ]
    );
}

#[test]
fn error_detail_is_never_raw_json() {
    let e = json!({"code": -32002, "message": "Resource not found", "data": {"uri": "s9", "message": "no session s9"}});
    assert_eq!(
        wire::rpc_error_text(&e),
        "Resource not found: no session s9"
    );
    let e = json!({"code": -32002, "message": "Resource not found", "data": {"uri": "s9"}});
    assert_eq!(wire::rpc_error_text(&e), "Resource not found");
}

/// Rewind goes through wizard's own `/rewind`, run hidden: the bare command lists the turns
/// for a preview, `/rewind <n>` goes back, and the cut session is loaded again.
#[test]
fn rewind_maps_a_user_message_to_wizards_turn_and_reloads_the_session() {
    let mut run = ready();
    run.inbound(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"status","description":"d"},{"name":"rewind","description":"d"}]}}}),
    );
    for text in ["fix the parser", "add tests"] {
        run.request(Request::Prompt(text.into()));
        let id = last_id(&run, "session/prompt");
        run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    }
    drain(&mut run);
    run.request(Request::RewindPreview { turn: 1 });
    let id = run
        .core
        .rewind_request_id()
        .expect("a hidden /rewind is in flight");
    let sent_text = |run: &common::Run| {
        run.sent.last().unwrap()["params"]["prompt"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(sent_text(&run), "/rewind");
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "rewind to before turn:\n  8 — add tests · lib.rs\n  7 — fix the parser · parser.rs, mod.rs\n\n/rewind <turn> restores the files and truncates the conversation.",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    let evs = drain(&mut run);
    let p = evs
        .iter()
        .find_map(|e| match e {
            Event::RewindPreview(p) => Some(p.clone()),
            _ => None,
        })
        .expect("a preview");
    assert_eq!(
        (p.turn, p.files.clone(), p.together),
        (1, vec!["lib.rs".to_string()], false)
    );
    assert!(p.can_rewind_conversation && p.can_rewind_files);
    assert!(
        !evs.iter().any(|e| matches!(
            e,
            Event::TextDelta(_) | Event::Notice { .. } | Event::TurnStart
        )),
        "{evs:?}"
    );

    run.request(Request::Rewind {
        turn: 1,
        conversation: true,
        files: true,
        summarize: false,
    });
    assert_eq!(sent_text(&run), "/rewind 8 both");
    let id = run.core.rewind_request_id().unwrap();
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "rewound to before turn 8: restored lib.rs; conversation truncated",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    assert_eq!(run.sent.last().unwrap()["method"], "session/load");
}

#[test]
fn a_rewind_preview_mid_turn_says_why_it_cannot() {
    let mut run = ready();
    run.inbound(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"available_commands_update","availableCommands":[{"name":"rewind","description":"d"}]}}}));
    run.request(Request::Prompt("go".into()));
    drain(&mut run);
    run.request(Request::RewindPreview { turn: 0 });
    let evs = drain(&mut run);
    assert!(evs.iter().any(|e| matches!(e, Event::RewindPreview(p) if !p.can_rewind_conversation && p.note.contains("turn"))));
}

/// A rewind undoes the edits of the chosen message and of every one after it, so a preview
/// that names only the chosen one's says nothing will change and then deletes files.
#[test]
fn a_rewind_preview_names_the_files_of_every_later_message() {
    let mut run = ready();
    run.inbound(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"rewind","description":"d"}]}}}),
    );
    for text in ["just say ok", "create three.txt", "and change it"] {
        run.request(Request::Prompt(text.into()));
        let id = last_id(&run, "session/prompt");
        run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    }
    drain(&mut run);
    run.request(Request::RewindPreview { turn: 0 });
    let id = run.core.rewind_request_id().unwrap();
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "rewind to before turn:\n  3 — and change it · three.txt, b.rs\n  2 — create three.txt · three.txt\n  1 — just say ok\n",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    let evs = drain(&mut run);
    let p = evs
        .iter()
        .find_map(|e| match e {
            Event::RewindPreview(p) => Some(p.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(p.files, ["three.txt", "b.rs"]);
    assert_eq!(p.message, "just say ok");

    // what it did is said once the cut session is back
    run.request(Request::Rewind {
        turn: 0,
        conversation: true,
        files: true,
        summarize: false,
    });
    let id = run.core.rewind_request_id().unwrap();
    run.line(&chunk(
        "s1",
        "agent_message_chunk",
        "rewound to before turn 1: restored /nowhere/three.txt; conversation truncated",
    ));
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
    let id = last_id(&run, "session/load");
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"configOptions":[]}}));
    let evs = drain(&mut run);
    let at = |f: &dyn Fn(&Event) -> bool| evs.iter().position(f);
    let ready = at(&|e| matches!(e, Event::Ready { .. })).expect("reloaded");
    let said = at(
        &|e| matches!(e, Event::Notice { text, .. } if text == "rewind deleted /nowhere/three.txt"),
    );
    assert!(said.is_some_and(|s| s > ready), "{evs:?}");
}

fn sent_methods(run: &common::Run, from: usize) -> Vec<String> {
    let said = |m: &serde_json::Value| {
        let p = &m["params"];
        match m["method"].as_str().unwrap_or("") {
            "session/set_config_option" => format!("{}={}", p["configId"], p["value"]),
            "session/prompt" => format!("prompt {}", p["prompt"][0]["text"]),
            other => other.to_string(),
        }
    };
    run.sent[from..]
        .iter()
        .map(said)
        .map(|s| s.replace('"', ""))
        .collect()
}

/// A setting changed while a turn (or the hidden usage probe after one) runs was refused, and
/// the choice was lost. It waits for the end, and goes before the next message, which is the
/// one it was made for.
#[test]
fn a_setting_changed_mid_turn_is_made_before_the_next_message() {
    let mut run = ready();
    run.request(Request::Prompt("one".into()));
    let turn = last_id(&run, "session/prompt");
    drain(&mut run);
    let from = run.sent.len();
    run.request(Request::SetEffort("low".into()));
    run.request(Request::SetEffort("high".into()));
    run.request(Request::SetPermissionMode("auto".into()));
    run.request(Request::Prompt("two".into()));
    assert!(sent_methods(&run, from).is_empty(), "not while it runs");
    assert!(!drain(&mut run)
        .iter()
        .any(|e| matches!(e, Event::Notice { .. })));

    run.line(&json!({"jsonrpc":"2.0","id":turn,"result":{"stopReason":"end_turn"}}));
    // after the hidden probe, which `Run` answers: the last choice of each, one at a time, and
    // only then the message
    let first = last_id(&run, "session/set_config_option");
    assert_eq!(
        sent_methods(&run, from),
        ["prompt /status", "thought_level=high"]
    );
    let from = from + 1;
    run.line(&json!({"jsonrpc":"2.0","id":first,"result":{"configOptions":[]}}));
    let second = last_id(&run, "session/set_config_option");
    // one that is refused says so, and does not hold up what is behind it
    run.line(
        &json!({"jsonrpc":"2.0","id":second,"error":{"code":-32602,"message":"no such mode"}}),
    );
    assert_eq!(
        sent_methods(&run, from),
        ["thought_level=high", "permission_mode=auto", "prompt two"]
    );
    let evs = drain(&mut run);
    let refused =
        |e: &Event| matches!(e, Event::Notice { text, .. } if text.contains("no such mode"));
    assert!(evs.iter().any(refused), "{evs:?}");
}

#[test]
fn interview_questions_are_answered_with_the_answers() {
    let mut run = ready();
    run.line(&json!({"jsonrpc":"2.0","id":31,"method":"session/request_permission","params":{"sessionId":"s1",
        "toolCall":{"toolCallId":"call-7","title":"interview","kind":"other",
            "rawInput":{"questions":[{"question":"Which database?","options":["sqlite","postgres"]}]}},
        "options":[{"optionId":"answer","name":"Answer","kind":"allow_once"},{"optionId":"skip","name":"Skip","kind":"reject_once"}]}}));
    let Some(Event::Permission(req)) = run.events.last() else {
        panic!("{:?}", run.events)
    };
    assert_eq!((req.id.as_str(), req.tool.as_str()), ("31", "interview"));
    run.request(Request::Answer {
        id: "31".into(),
        answers: vec![("Which database?".into(), "postgres".into())],
    });
    let r = run.sent.last().unwrap();
    assert_eq!(r["id"], 31);
    assert_eq!(r["result"]["outcome"]["optionId"], "answer");
    assert_eq!(r["result"]["_meta"]["answers"], json!(["postgres"]));
}

#[test]
fn an_extensions_message_reaches_the_frontend_as_a_message() {
    let mut run = ready();
    let message = |session: &str, text: &str| json!({"jsonrpc":"2.0","method":"_wizard/message","params":{"sessionId":session,"text":text}});
    run.line(&message("s1", "run the tests again"));
    run.line(&message("other", "not this session's"));
    let said: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::UserMessage(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(said, ["run the tests again"]);
}

#[test]
fn a_sign_in_is_waited_on_until_cancel_ends_it() {
    let mut run = ready();
    let session = run.core.session_id().expect("a session").to_string();
    run.line(&json!({"jsonrpc":"2.0","method":"_wizard/sign_in","params":
        {"sessionId": session, "methodId": "chatgpt-oauth", "force": false}}));
    let id = last_id(&run, "authenticate");
    let asked = run.sent.last().expect("authenticate");
    assert_eq!(asked["params"]["_meta"]["sessionId"], session.as_str());
    assert_eq!(asked["params"]["_meta"]["force"], false);
    assert!(drain(&mut run).contains(&Event::SigningIn(true)));

    run.request(Request::Cancel);
    let sent = run.sent.last().expect("a cancel");
    assert_eq!(sent["method"], "_wizard/cancel_sign_in");
    assert!(drain(&mut run).contains(&Event::SigningIn(false)));
    // the answer to the wait that was given up says nothing
    run.line(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"cancelled"}}));
    assert!(drain(&mut run).is_empty());
}

#[test]
fn a_reply_that_was_cut_off_replays_as_interrupted() {
    let mut run = common::Run::new("/work/proj", Some("s1"));
    run.out(&json!({"id": 1, "method": "initialize"}));
    run.inbound(&json!({"jsonrpc":"2.0","id":1,"result":{}}));
    let id = last_id(&run, "session/load");
    run.line(
        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{
        "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"It was a"},
        "_meta":{"wizard":{"interrupted":true}}},"_meta":{"isReplay":true}}}),
    );
    run.line(&json!({"jsonrpc":"2.0","id":id,"result":{"configOptions":[]}}));
    let Some(Event::History { items, .. }) = run
        .events
        .iter()
        .find(|e| matches!(e, Event::History { .. }))
    else {
        panic!("{:?}", run.events)
    };
    assert_eq!(
        items,
        &vec![
            HistoryItem::Assistant("It was a".into()),
            HistoryItem::Interrupted
        ]
    );
}

#[test]
fn shell_snapshots_replace_only_their_own_session() {
    let mut run = ready();
    assert_eq!(run.sent[0]["params"]["_meta"]["wizard"]["taskRows"], true);
    drain(&mut run);
    let update = |session: &str, active: Value| {
        json!({"jsonrpc":"2.0", "method":"_wizard/tasks",
        "params":{"sessionId":session,"running":active.as_array().unwrap().len(),"active":active,"ended":[]}})
    };
    for (sid, tail) in [("s1", "a"), ("s2", "b"), ("s2", "c")] {
        run.line(&update(
            sid,
            json!([{"id":1,"command":"make","tail":tail,"elapsed":9}]),
        ));
    }
    run.line(&update("s1", json!([])));
    let snapshots: Vec<_> = run
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Shells(shells) => Some(shells),
            _ => None,
        })
        .collect();
    assert_eq!(snapshots[2].len(), 2);
    assert_eq!(snapshots[3].len(), 1);
    assert_eq!(snapshots[3][0].session, "s2");
    assert_eq!(snapshots[3][0].tail, "c");
}

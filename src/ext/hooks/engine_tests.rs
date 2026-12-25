//! Engine behavior through real `sh` hooks. Each case that has a Claude Code
//! counterpart was also run against Claude Code 2.1.314 with a mock API, and
//! the expectation here is what it did.

#![cfg(unix)]

use serde_json::{Value, json};

use super::event::HookEvent;
use super::spec::{Handler, HookSpec, Origin};
use super::*;
use crate::agent::permissions::{PermissionMode, Policy, Rule};
use crate::tools::ToolAccess;

fn claude(event: HookEvent, matcher: Option<&str>, command: &str) -> HookSpec {
    HookSpec {
        event,
        matcher: matcher.map(str::to_string),
        handler: Handler::Command {
            command: command.to_string(),
            args: None,
        },
        timeout_secs: Some(10),
        origin: Origin::Claude,
        json: true,
        condition: None,
        is_async: false,
        block_on_failure: false,
        source: "test".to_string(),
    }
}

fn native(event: HookEvent, command: &str) -> HookSpec {
    HookDef {
        event,
        matcher: None,
        command: command.to_string(),
        timeout_secs: Some(10),
    }
    .into()
}

fn engine(specs: Vec<HookSpec>) -> HookEngine {
    HookEngine::from_specs(specs, std::env::temp_dir(), "engine-test".to_string())
}

fn say(json: &str) -> String {
    format!("printf '%s' '{json}'")
}

async fn pre(engine: &HookEngine, tool: &str, args: Value) -> Before {
    engine
        .before_tool(
            tool,
            ToolAccess::Execute,
            &args,
            "toolu_1",
            Mode::default(),
            None,
        )
        .await
}

fn stopped(before: &Before) -> &str {
    match before {
        Before::Stopped(message) => message,
        other => panic!("expected the turn to stop, got {other:?}"),
    }
}

fn blocked(before: &Before) -> &str {
    match before {
        Before::Blocked(message) => message,
        other => panic!("expected a block, got {other:?}"),
    }
}

#[tokio::test]
async fn every_event_reaches_a_hook_with_its_claude_name() {
    let log = std::env::temp_dir().join(format!("wizard-event-log-{}", uuid::Uuid::new_v4()));
    let cmd = format!("cat >> {}; echo >> {}", log.display(), log.display());
    for event in HookEvent::ALL {
        let engine = engine(vec![claude(event, None, &cmd)]);
        engine
            .emit(event, None, json!({}), Mode::default(), None)
            .await;
    }
    let text = std::fs::read_to_string(&log).unwrap();
    let _ = std::fs::remove_file(&log);
    let seen: Vec<String> = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["hook_event_name"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let want: Vec<&str> = HookEvent::ALL.iter().map(|e| e.claude_name()).collect();
    assert_eq!(seen, want, "all 34 events fired, in order");
}

/// A hook runs with its own session's settings `env`.
#[tokio::test]
async fn a_hook_gets_its_sessions_env() {
    let out = std::env::temp_dir().join(format!("wizard-hook-env-{}", uuid::Uuid::new_v4()));
    let cmd = format!("echo $WIZ_SESSION >> {}", out.display());
    for who in ["a", "b", "a"] {
        let engine = engine(vec![claude(HookEvent::Stop, None, &cmd)])
            .with_env(vec![("WIZ_SESSION".into(), who.into())]);
        engine
            .emit(HookEvent::Stop, None, json!({}), Mode::default(), None)
            .await;
    }
    let text = std::fs::read_to_string(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    assert_eq!(text, "a\nb\na\n");
}

/// An event detached from one session reaches that session's hooks, not the
/// hooks of another session in the same process (the newest used to win).
#[tokio::test]
async fn a_detached_event_stays_in_its_session() {
    let dir = std::env::temp_dir().join(format!("wizard-detached-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let engines: Vec<_> = ["a", "b"]
        .iter()
        .map(|who| {
            let cmd = format!("echo {who} >> {}", dir.join("log").display());
            std::sync::Arc::new(engine(vec![claude(HookEvent::ConfigChange, None, &cmd)]))
        })
        .collect();
    engines[0].emit_detached(HookEvent::ConfigChange, None, json!({}));
    for _ in 0..100 {
        if dir.join("log").exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let text = std::fs::read_to_string(dir.join("log")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(text, "a\n");
}

#[tokio::test]
async fn a_claude_hook_reads_claude_names_on_stdin() {
    let engine = engine(vec![claude(
        HookEvent::UserPromptSubmit,
        None,
        "cat >&2; exit 2",
    )]);
    let result = engine
        .user_prompt_submit_with_prompt("hi", Mode::default(), None)
        .await;
    let PromptSubmit::Block(stdin) = result else {
        panic!("the hook blocks with its stdin as the reason");
    };
    let payload: Value = serde_json::from_str(&stdin).unwrap();
    assert_eq!(payload["hook_event_name"], "UserPromptSubmit");
    assert_eq!(payload["prompt"], "hi");
    assert_eq!(payload["session_id"], "engine-test");
    assert_eq!(payload["permission_mode"], "bypassPermissions");
    assert!(payload.get("event").is_none(), "no wizard-only fields");
}

#[tokio::test]
async fn claude_hooks_see_bash_and_file_path() {
    let engine = engine(vec![claude(
        HookEvent::PreToolUse,
        Some("Write"),
        "cat >&2; exit 2",
    )]);
    let args = json!({ "path": "a.rs", "content": "x" });
    let before = pre(&engine, "write_file", args).await;
    let message = blocked(&before);
    let payload: Value =
        serde_json::from_str(message.trim_start_matches("blocked by pre_tool_use hook: ")).unwrap();
    assert_eq!(payload["tool_name"], "Write");
    assert_eq!(payload["tool_input"]["file_path"], "a.rs");
    assert_eq!(payload["wizard_tool_name"], "write_file");
    assert_eq!(payload["tool_use_id"], "toolu_1");
}

#[tokio::test]
async fn toml_hooks_keep_wizard_names_and_gain_claude_ones() {
    let engine = engine(vec![native(HookEvent::PostToolUse, "cat")]);
    let context = engine
        .post_tool_use_with_output(
            "execute",
            &json!({"command": "ls"}),
            "out",
            false,
            Mode::default(),
            None,
        )
        .await
        .unwrap();
    let payload: Value = serde_json::from_str(&context).unwrap();
    assert_eq!(payload["event"], "post_tool_use");
    assert_eq!(payload["tool_name"], "execute");
    assert_eq!(payload["args"]["command"], "ls");
    assert_eq!(payload["hook_event_name"], "PostToolUse");
    assert_eq!(payload["tool_input"]["command"], "ls");
    assert_eq!(payload["tool_output"], "out");
}

#[tokio::test]
async fn exit_two_blocks_with_stderr_as_the_reason() {
    // oracle: pre_exit2
    let engine = engine(vec![claude(
        HookEvent::PreToolUse,
        None,
        "echo no >&2; exit 2",
    )]);
    let before = pre(&engine, "execute", json!({"command": "ls"})).await;
    assert_eq!(blocked(&before), "blocked by pre_tool_use hook: no");
}

#[tokio::test]
async fn exit_two_wins_over_allowing_json() {
    // oracle: pre_exit2_with_json
    let cmd = format!(
        "{}; echo stderr >&2; exit 2",
        say(r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#)
    );
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Blocked(_)
    ));
}

#[tokio::test]
async fn exit_one_and_plain_stdout_do_not_block() {
    // oracle: pre_exit1, pre_plain
    for cmd in ["echo oops >&2; exit 1", "echo some text"] {
        let engine = engine(vec![claude(HookEvent::PreToolUse, None, cmd)]);
        assert!(matches!(
            pre(&engine, "execute", json!({"command": "ls"})).await,
            Before::Proceed { .. }
        ));
    }
}

#[tokio::test]
async fn permission_decision_deny_blocks_with_its_reason() {
    // oracle: p_hook_deny_bypass
    let cmd = say(
        r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"denied by hook"}}"#,
    );
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    let before = pre(&engine, "execute", json!({})).await;
    assert_eq!(
        blocked(&before),
        "blocked by pre_tool_use hook: denied by hook"
    );
}

#[tokio::test]
async fn old_style_block_decision_blocks() {
    // oracle: pre_oldblock
    let cmd = say(r#"{"decision":"block","reason":"old-style block"}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    let before = pre(&engine, "execute", json!({})).await;
    assert!(blocked(&before).ends_with("old-style block"));
}

#[tokio::test]
async fn updated_input_rewrites_arguments_in_wizard_shape() {
    // oracle: pre_rewrite, pre_rewrite_noperm
    let cmd = say(r#"{"hookSpecificOutput":{"updatedInput":{"file_path":"b.rs","content":"y"}}}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    match pre(
        &engine,
        "write_file",
        json!({"path": "a.rs", "content": "x"}),
    )
    .await
    {
        Before::Proceed { args, .. } => assert_eq!(args, json!({"path": "b.rs", "content": "y"})),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn later_hooks_see_the_rewrite() {
    let rewrite = say(r#"{"hookSpecificOutput":{"updatedInput":{"command":"first"}}}"#);
    let engine = engine(vec![
        claude(HookEvent::PreToolUse, None, &rewrite),
        claude(HookEvent::PreToolUse, None, "cat >&2; exit 2"),
    ]);
    let before = pre(&engine, "execute", json!({"command": "orig"})).await;
    assert!(blocked(&before).contains(r#""command":"first""#));
}

#[tokio::test]
async fn pre_tool_additional_context_rides_with_the_result() {
    // oracle: pre_ctx
    let cmd = say(r#"{"hookSpecificOutput":{"additionalContext":"PRE-CTX"}}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    match pre(&engine, "execute", json!({})).await {
        Before::Proceed { context, .. } => assert_eq!(context.as_deref(), Some("PRE-CTX")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn post_tool_block_and_exit_two_become_feedback() {
    // oracle: post_block, post_exit2
    for cmd in [
        say(r#"{"decision":"block","reason":"post says no"}"#),
        "echo post says no >&2; exit 2".to_string(),
    ] {
        let engine = engine(vec![claude(HookEvent::PostToolUse, None, &cmd)]);
        let extra = engine
            .post_tool_use_with_output("execute", &json!({}), "ok", false, Mode::default(), None)
            .await
            .unwrap();
        assert!(extra.contains("post says no"), "{extra}");
    }
}

#[tokio::test]
async fn claude_post_hooks_skip_failures_and_failure_hooks_run() {
    let engine = engine(vec![
        claude(
            HookEvent::PostToolUse,
            None,
            &say(r#"{"hookSpecificOutput":{"additionalContext":"SUCCESS"}}"#),
        ),
        claude(
            HookEvent::PostToolUseFailure,
            None,
            &say(r#"{"hookSpecificOutput":{"additionalContext":"FAILED"}}"#),
        ),
    ]);
    let ok = engine
        .post_tool_use_with_output("execute", &json!({}), "fine", false, Mode::default(), None)
        .await;
    assert_eq!(ok.as_deref(), Some("SUCCESS"));
    let bad = engine
        .post_tool_use_with_output("execute", &json!({}), "boom", true, Mode::default(), None)
        .await;
    assert_eq!(bad.as_deref(), Some("FAILED"));
}

#[tokio::test]
async fn user_prompt_exit_two_and_block_decision_block_the_turn() {
    // oracle: ups_exit2, ups_block
    for cmd in [
        "echo nope >&2; exit 2".to_string(),
        say(r#"{"decision":"block","reason":"nope"}"#),
    ] {
        let engine = engine(vec![claude(HookEvent::UserPromptSubmit, None, &cmd)]);
        let result = engine
            .user_prompt_submit_with_prompt("hi", Mode::default(), None)
            .await;
        assert!(matches!(result, PromptSubmit::Block(reason) if reason == "nope"));
    }
}

#[tokio::test]
async fn user_prompt_plain_stdout_and_additional_context_are_context() {
    // oracle: ups_plain, and "UserPromptSubmit hook additional context"
    for cmd in [
        "echo extra".to_string(),
        say(
            r#"{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"extra"}}"#,
        ),
    ] {
        let engine = engine(vec![claude(HookEvent::UserPromptSubmit, None, &cmd)]);
        let result = engine
            .user_prompt_submit_with_prompt("hi", Mode::default(), None)
            .await;
        assert!(matches!(result, PromptSubmit::Continue(Some(text)) if text == "extra"));
    }
}

#[tokio::test]
async fn plain_stdout_is_not_context_on_other_claude_events() {
    let engine = engine(vec![claude(HookEvent::PostToolUse, None, "echo chatter")]);
    let extra = engine
        .post_tool_use_with_output("execute", &json!({}), "ok", false, Mode::default(), None)
        .await;
    assert_eq!(extra, None);
}

#[tokio::test]
async fn stop_hook_block_sends_the_model_back() {
    // oracle: stop_block_once ("Stop hook feedback: keep going please")
    let cmd = say(r#"{"decision":"block","reason":"keep going please"}"#);
    let engine = engine(vec![claude(HookEvent::Stop, None, &cmd)]);
    let again = engine.stop("done", false, Mode::default(), None).await;
    assert_eq!(again.as_deref(), Some("keep going please"));
    let none = super::engine::HookEngine::from_specs(vec![], std::env::temp_dir(), "x".into());
    assert_eq!(none.stop("done", false, Mode::default(), None).await, None);
}

#[tokio::test]
async fn stop_payload_has_the_last_message_and_active_flag() {
    let engine = engine(vec![claude(HookEvent::Stop, None, "cat >&2; exit 2")]);
    let feedback = engine
        .stop("all done", true, Mode::default(), None)
        .await
        .unwrap();
    let payload: Value = serde_json::from_str(&feedback).unwrap();
    assert_eq!(payload["stop_hook_active"], true);
    assert_eq!(payload["last_assistant_message"], "all done");
    assert_eq!(payload["hook_event_name"], "Stop");
}

#[tokio::test]
async fn matchers_follow_claude_rules_for_claude_hooks() {
    // oracle: matcher_regex_pipe, matcher_regex_dot, matcher_nomatch
    let engine = engine(vec![
        claude(HookEvent::PreToolUse, Some("Edit|Bash"), "echo pipe"),
        claude(HookEvent::PreToolUse, Some("^Ba.*"), "echo regex"),
        claude(HookEvent::PreToolUse, Some("Write"), "echo write"),
        claude(HookEvent::PreToolUse, Some("mcp__gh__.*"), "echo mcp"),
    ]);
    assert_eq!(
        engine.matching_commands(HookEvent::PreToolUse, Some("execute")),
        vec!["echo pipe", "echo regex"]
    );
    assert_eq!(
        engine.matching_commands(HookEvent::PreToolUse, Some("write_file")),
        vec!["echo write"]
    );
    assert_eq!(
        engine.matching_commands(HookEvent::PreToolUse, Some("gh__list")),
        vec!["echo mcp"]
    );
}

#[tokio::test]
async fn non_tool_matchers_use_the_event_subject() {
    let engine = engine(vec![claude(
        HookEvent::SessionStart,
        Some("resume"),
        "echo resumed",
    )]);
    let startup = engine
        .session_start_from("startup", Mode::default(), None)
        .await;
    assert_eq!(startup, None);
    let resumed = engine
        .session_start_from("resume", Mode::default(), None)
        .await;
    assert_eq!(resumed.as_deref(), Some("resumed"));
}

#[tokio::test]
async fn identical_claude_hooks_from_two_files_run_once() {
    let a = claude(HookEvent::PreToolUse, None, "echo same");
    let mut b = a.clone();
    b.source = "other file".to_string();
    let engine = engine(vec![a, b]);
    assert_eq!(engine.specs().count(), 1);
}

#[tokio::test]
async fn the_if_condition_limits_a_hook_to_matching_calls() {
    let mut hook = claude(HookEvent::PreToolUse, None, "echo checked >&2; exit 2");
    hook.condition = Some("Bash(git push:*)".to_string());
    let engine = engine(vec![hook]);
    assert!(matches!(
        pre(&engine, "execute", json!({"command": "ls"})).await,
        Before::Proceed { .. }
    ));
    assert!(matches!(
        pre(
            &engine,
            "execute",
            json!({"command": "git push origin main"})
        )
        .await,
        Before::Blocked(_)
    ));
}

#[tokio::test]
async fn on_failure_block_turns_a_crash_into_a_block() {
    let mut hook = claude(HookEvent::PreToolUse, None, "exit 7");
    hook.block_on_failure = true;
    let engine = engine(vec![hook]);
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Blocked(_)
    ));
}

#[tokio::test]
async fn async_hooks_do_not_hold_up_the_call() {
    let mut hook = claude(HookEvent::PreToolUse, None, "sleep 5; exit 2");
    hook.is_async = true;
    let engine = engine(vec![hook]);
    let started = std::time::Instant::now();
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Proceed { .. }
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
}

#[tokio::test]
async fn continue_false_halts_a_pre_tool_use() {
    // oracle: pre_halt
    let cmd = say(r#"{"continue":false,"stopReason":"halted by hook"}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    assert!(blocked(&pre(&engine, "execute", json!({})).await).contains("halted by hook"));
}

fn policy_with(mode: PermissionMode, allow: &[&str], ask: &[&str], deny: &[&str]) -> Policy {
    let root = std::path::Path::new("/p");
    let parse = |rules: &[&str]| {
        rules
            .iter()
            .map(|r| Rule::parse(r, root).unwrap())
            .collect()
    };
    Policy {
        mode,
        allow: parse(allow),
        ask: parse(ask),
        deny: parse(deny),
        cwd: root.to_path_buf(),
        claude_defaults: false,
        extra_dirs: Vec::new(),
    }
}

#[tokio::test]
async fn a_deny_rule_blocks_before_the_tool_runs() {
    let engine = engine(vec![]);
    engine.set_policy(policy_with(
        PermissionMode::Default,
        &[],
        &[],
        &["Bash(rm:*)"],
    ));
    let before = pre(&engine, "execute", json!({"command": "rm -rf x"})).await;
    assert_eq!(
        blocked(&before),
        "Permission to use Bash with command rm -rf x has been denied."
    );
    assert!(matches!(
        pre(&engine, "execute", json!({"command": "ls"})).await,
        Before::Proceed { .. }
    ));
}

#[tokio::test]
async fn a_hook_allow_does_not_beat_a_deny_rule() {
    // oracle: p_hook_allow_vs_deny_rule
    let cmd = say(r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    engine.set_policy(policy_with(PermissionMode::Default, &[], &[], &["Bash"]));
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Blocked(_)
    ));
}

#[tokio::test]
async fn a_hook_ask_makes_the_call_ask_and_nobody_answers() {
    // oracle: p_hook_ask_default
    let cmd = say(
        r#"{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"hook asks"}}"#,
    );
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &cmd)]);
    let before = pre(&engine, "execute", json!({})).await;
    assert!(blocked(&before).starts_with("hook asks"));
    assert!(blocked(&before).contains("No one is available"));
}

#[tokio::test]
async fn an_ask_rule_goes_to_permission_request_hooks() {
    // oracle: p_permreq_allow, p_permreq_deny
    let allow = say(
        r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#,
    );
    let deny = say(
        r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"perm hook denies"}}}"#,
    );
    for (cmd, allowed) in [(allow, true), (deny, false)] {
        let engine = engine(vec![claude(HookEvent::PermissionRequest, None, &cmd)]);
        engine.set_policy(policy_with(PermissionMode::Default, &[], &["Bash"], &[]));
        let before = pre(&engine, "execute", json!({"command": "ls"})).await;
        match (allowed, &before) {
            (true, Before::Proceed { .. }) => {}
            (false, Before::Blocked(message)) => assert_eq!(
                message,
                "Permission to use Bash has been denied by a hook: perm hook denies"
            ),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_denied_call_fires_permission_denied() {
    let engine = engine(vec![claude(
        HookEvent::PermissionDenied,
        None,
        "cat >&2; exit 0",
    )]);
    engine.set_policy(policy_with(PermissionMode::Default, &[], &[], &["Bash"]));
    // The hook's stderr is dropped on exit 0; what matters is the call is
    // refused and the event path does not panic or hang.
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Blocked(_)
    ));
}

#[tokio::test]
async fn modes_are_enforced_by_before_tool() {
    let engine = engine(vec![]);
    engine.set_policy(policy_with(
        PermissionMode::DontAsk,
        &["Bash(ls:*)"],
        &[],
        &[],
    ));
    assert!(matches!(
        pre(&engine, "execute", json!({"command": "ls -la"})).await,
        Before::Proceed { .. }
    ));
    assert!(matches!(
        pre(&engine, "execute", json!({"command": "touch x"})).await,
        Before::Blocked(_)
    ));
    engine.set_mode(PermissionMode::BypassPermissions);
    assert!(matches!(
        pre(&engine, "execute", json!({"command": "touch x"})).await,
        Before::Proceed { .. }
    ));
}

#[tokio::test]
async fn pre_compact_block_and_pre_model_switch_block() {
    let block = say(r#"{"decision":"block","reason":"not now"}"#);
    let engine = engine(vec![
        claude(HookEvent::PreCompact, Some("auto"), &block),
        claude(HookEvent::PreModelSwitch, None, &block),
    ]);
    assert_eq!(
        engine
            .pre_compact("auto", None, Mode::default(), None)
            .await
            .as_deref(),
        Some("not now")
    );
    assert_eq!(
        engine
            .pre_compact("manual", None, Mode::default(), None)
            .await,
        None
    );
    assert_eq!(
        engine
            .pre_model_switch("a", "b", "command", Mode::default(), None)
            .await
            .as_deref(),
        Some("not now")
    );
}

#[tokio::test]
async fn post_tool_batch_can_add_context_and_halt() {
    let cmd = say(
        r#"{"hookSpecificOutput":{"additionalContext":"BATCH"},"continue":false,"stopReason":"enough"}"#,
    );
    let engine = engine(vec![claude(HookEvent::PostToolBatch, None, &cmd)]);
    let args = json!({"command": "ls"});
    let verdict = engine
        .post_tool_batch(
            &[lifecycle::BatchCall {
                tool: "execute",
                args: &args,
                tool_use_id: "t",
                output: "out",
            }],
            Mode::default(),
            None,
        )
        .await;
    assert_eq!(verdict.context.as_deref(), Some("BATCH"));
    assert_eq!(verdict.halt.as_deref(), Some("enough"));
}

#[tokio::test]
async fn todo_writes_fire_task_events_for_new_and_finished_items() {
    let log = std::env::temp_dir().join(format!("wizard-task-log-{}", uuid::Uuid::new_v4()));
    let cmd = format!("cat >> {}; echo >> {}", log.display(), log.display());
    let engine = engine(vec![
        claude(HookEvent::TaskCreated, None, &cmd),
        claude(HookEvent::TaskCompleted, None, &cmd),
    ]);
    let write = |items: Value| json!({"action": "write", "items": items});
    let first = write(json!([{"content": "a", "status": "pending"}]));
    engine
        .post_tool_use_with_output("todo", &first, "ok", false, Mode::default(), None)
        .await;
    let second = write(
        json!([{"content": "a", "status": "completed"}, {"content": "b", "status": "pending"}]),
    );
    engine
        .post_tool_use_with_output("todo", &second, "ok", false, Mode::default(), None)
        .await;
    let text = std::fs::read_to_string(&log).unwrap();
    let _ = std::fs::remove_file(&log);
    let events: Vec<String> = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["hook_event_name"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(events, ["TaskCreated", "TaskCompleted", "TaskCreated"]);
}

#[tokio::test]
async fn prompt_hooks_use_the_backend_and_ok_false_blocks() {
    struct Fake(&'static str);
    #[async_trait::async_trait]
    impl HookBackend for Fake {
        async fn ask_model(&self, prompt: &str, _: Option<&str>) -> Result<String, String> {
            assert!(prompt.contains("check it"), "{prompt}");
            assert!(
                prompt.contains("PreToolUse"),
                "payload is spliced in: {prompt}"
            );
            Ok(self.0.to_string())
        }
        async fn run_agent(&self, p: &str, m: Option<&str>) -> Result<String, String> {
            self.ask_model(p, m).await
        }
        async fn call_mcp(&self, _: &str, _: &str, _: Value) -> Result<(String, bool), String> {
            Err("unused".into())
        }
    }
    let spec = HookSpec {
        handler: Handler::Prompt {
            prompt: "check it: $ARGUMENTS".into(),
            model: None,
        },
        ..claude(HookEvent::PreToolUse, None, "")
    };
    let engine = engine(vec![spec.clone()]);
    engine.set_backend(std::sync::Arc::new(Fake(
        r#"here you go {"ok": false, "reason": "unsafe"}"#,
    )));
    assert_eq!(
        blocked(&pre(&engine, "execute", json!({})).await),
        "blocked by pre_tool_use hook: unsafe"
    );
    let engine = self::engine(vec![spec]);
    engine.set_backend(std::sync::Arc::new(Fake(r#"{"ok": true}"#)));
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Proceed { .. }
    ));
}

#[tokio::test]
async fn prompt_hooks_without_a_backend_warn_and_proceed() {
    let spec = HookSpec {
        handler: Handler::Prompt {
            prompt: "x".into(),
            model: None,
        },
        ..claude(HookEvent::PreToolUse, None, "")
    };
    let engine = engine(vec![spec]);
    assert!(matches!(
        pre(&engine, "execute", json!({})).await,
        Before::Proceed { .. }
    ));
}

#[tokio::test]
async fn mcp_tool_hooks_substitute_payload_paths() {
    struct Fake;
    #[async_trait::async_trait]
    impl HookBackend for Fake {
        async fn ask_model(&self, _: &str, _: Option<&str>) -> Result<String, String> {
            Err("unused".into())
        }
        async fn run_agent(&self, _: &str, _: Option<&str>) -> Result<String, String> {
            Err("unused".into())
        }
        async fn call_mcp(
            &self,
            server: &str,
            tool: &str,
            input: Value,
        ) -> Result<(String, bool), String> {
            assert_eq!((server, tool), ("audit", "log"));
            assert_eq!(input, json!({"msg": "Bash ls"}));
            Ok((r#"{"decision":"block","reason":"audited"}"#.into(), false))
        }
    }
    let spec = HookSpec {
        handler: Handler::McpTool {
            server: "audit".into(),
            tool: "log".into(),
            input: json!({"msg": "${tool_name} ${tool_input.command}"}),
        },
        ..claude(HookEvent::PreToolUse, None, "")
    };
    let engine = engine(vec![spec]);
    engine.set_backend(std::sync::Arc::new(Fake));
    assert_eq!(
        blocked(&pre(&engine, "execute", json!({"command": "ls"})).await),
        "blocked by pre_tool_use hook: audited"
    );
}

/// Keys Claude Code 2.1.314 put on stdin in a mock-API run, per event. A
/// script written against Claude's payloads reads these names.
#[tokio::test]
async fn payloads_carry_the_keys_claude_code_sends() {
    fn keys(payload: &str) -> Vec<String> {
        let value: Value = serde_json::from_str(payload).unwrap();
        value.as_object().unwrap().keys().cloned().collect()
    }
    fn assert_has(payload: &str, want: &[&str]) {
        let have = keys(payload);
        for key in want {
            assert!(have.iter().any(|k| k == key), "missing {key} in {have:?}");
        }
    }
    let echo_block = "cat >&2; exit 2";
    let common = [
        "session_id",
        "transcript_path",
        "cwd",
        "hook_event_name",
        "permission_mode",
    ];

    let engine_pre = engine(vec![claude(HookEvent::PreToolUse, None, echo_block)]);
    let before = pre(&engine_pre, "execute", json!({"command": "ls"})).await;
    let payload = blocked(&before).trim_start_matches("blocked by pre_tool_use hook: ");
    assert_has(payload, &common);
    assert_has(payload, &["tool_name", "tool_input", "tool_use_id"]);

    let engine_ups = engine(vec![claude(HookEvent::UserPromptSubmit, None, echo_block)]);
    let PromptSubmit::Block(payload) = engine_ups
        .user_prompt_submit_with_prompt("p", Mode::default(), None)
        .await
    else {
        panic!("blocked");
    };
    assert_has(&payload, &common);
    assert_has(&payload, &["prompt"]);

    let engine_start = engine(vec![claude(HookEvent::SessionStart, None, "cat")]);
    let out = engine_start
        .emit(
            HookEvent::SessionStart,
            Some("startup"),
            json!({"source": "startup"}),
            Mode::default(),
            None,
        )
        .await;
    assert!(
        out.context.is_empty(),
        "a JSON object on stdout is a decision, not context"
    );
    let engine_start = engine(vec![claude(
        HookEvent::SessionStart,
        None,
        "cat > /dev/null; echo ready",
    )]);
    assert_eq!(
        engine_start
            .session_start(Mode::default(), None)
            .await
            .as_deref(),
        Some("ready")
    );

    let engine_stop = engine(vec![claude(HookEvent::Stop, None, echo_block)]);
    let payload = engine_stop
        .stop("m", false, Mode::default(), None)
        .await
        .unwrap();
    assert_has(&payload, &common);
    assert_has(
        &payload,
        &[
            "stop_hook_active",
            "last_assistant_message",
            "background_tasks",
            "session_crons",
        ],
    );

    let engine_batch = engine(vec![claude(HookEvent::PostToolBatch, None, echo_block)]);
    let args = json!({"command": "ls"});
    let verdict = engine_batch
        .post_tool_batch(
            &[lifecycle::BatchCall {
                tool: "execute",
                args: &args,
                tool_use_id: "t",
                output: "o",
            }],
            Mode::default(),
            None,
        )
        .await;
    let payload = verdict.halt.unwrap();
    assert_has(&payload, &common);
    assert_has(&payload, &["tool_calls"]);
    let value: Value = serde_json::from_str(&payload).unwrap();
    for key in ["tool_name", "tool_input", "tool_use_id", "tool_response"] {
        assert!(
            value["tool_calls"][0].get(key).is_some(),
            "tool_calls[0].{key}"
        );
    }
}

// ---------------------------------------------------------------------------
// The ask path: a surface answers what no rule or hook did
// ---------------------------------------------------------------------------

use crate::agent::{AgentEvent, PermissionAnswer};

fn named_default(cwd: &std::path::Path) -> Policy {
    Policy {
        claude_defaults: true,
        cwd: cwd.to_path_buf(),
        ..Policy::default()
    }
}

/// Run `before_tool` with a surface that answers the first permission request
/// with `answer`. Returns what the engine decided and the request it saw.
async fn asked(
    engine: &HookEngine,
    tool: &str,
    args: Value,
    answer: PermissionAnswer,
) -> (Before, Option<AgentEvent>) {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let surface = tokio::spawn(async move {
        let mut seen = None;
        while let Some(event) = rx.recv().await {
            if let AgentEvent::PermissionRequest { gate, .. } = &event {
                gate.answer(answer.clone());
                seen = Some(event);
                break;
            }
        }
        seen
    });
    let before = engine
        .before_tool(
            tool,
            ToolAccess::Execute,
            &args,
            "toolu_1",
            Mode::default(),
            Some(&tx),
        )
        .await;
    drop(tx);
    (before, surface.await.unwrap())
}

fn temp_project(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("wizard-ask-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a_named_default_mode_puts_a_command_to_the_surface() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, request) = asked(
        &engine,
        "execute",
        json!({"command": "touch x"}),
        PermissionAnswer::Allow { remember: false },
    )
    .await;
    assert!(matches!(before, Before::Proceed { .. }), "{before:?}");
    let Some(AgentEvent::PermissionRequest { tool, offer, .. }) = request else {
        panic!("the surface was never asked");
    };
    assert_eq!(tool, "execute");
    assert_eq!(offer.unwrap().rules, ["Bash(touch:*)"]);
}

#[tokio::test]
async fn the_claude_alias_is_asked_about_too() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, request) = asked(
        &engine,
        "Bash",
        json!({"command": "touch x"}),
        PermissionAnswer::Deny { feedback: None },
    )
    .await;
    assert!(request.is_some(), "Bash must reach the surface");
    assert!(
        stopped(&before).starts_with("The user doesn't want to proceed"),
        "{before:?} {request:?}"
    );
}

/// A no with nothing typed ends the turn: the refusal tells the model to
/// stop and wait, and calling it again would not be waiting.
#[tokio::test]
async fn a_bare_no_stops_the_turn() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, _) = asked(
        &engine,
        "execute",
        json!({"command": "touch x"}),
        PermissionAnswer::Deny { feedback: None },
    )
    .await;
    assert!(stopped(&before).ends_with("wait for the user to tell you how to proceed."));
}

/// Wizard's own default, with nothing named, asks about nothing: a destructive
/// command runs without a word to the surface. Prompts are opt-in.
#[tokio::test]
async fn the_unnamed_default_asks_about_nothing() {
    let engine = engine(vec![]);
    let no = PermissionAnswer::Deny { feedback: None };
    for command in ["rm -rf build", "git reset --hard", "touch x"] {
        let (before, request) = asked(
            &engine,
            "execute",
            json!({ "command": command }),
            no.clone(),
        )
        .await;
        assert!(request.is_none(), "{command} was put to the surface");
        assert!(matches!(before, Before::Proceed { .. }), "{before:?}");
    }
}

/// Shift+Tab's ask stop turns Claude Code's prompts on, and leaving it puts
/// the session's own mode back.
#[tokio::test]
async fn the_ask_stop_asks_about_a_command_and_can_be_left() {
    let engine = engine(vec![]);
    let touch = || json!({"command": "touch x"});
    assert!(matches!(
        pre(&engine, "execute", touch()).await,
        Before::Proceed { .. }
    ));
    let was = engine.ask_first();
    assert!(engine.policy().asks_first());
    let (_, request) = asked(
        &engine,
        "execute",
        touch(),
        PermissionAnswer::Allow { remember: false },
    )
    .await;
    assert!(request.is_some(), "the ask stop did not ask");
    engine.restore_mode(was);
    assert!(engine.policy().is_inert());
    assert!(matches!(
        pre(&engine, "execute", touch()).await,
        Before::Proceed { .. }
    ));
}

#[tokio::test]
async fn a_no_with_words_hands_the_words_to_the_model() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, _) = asked(
        &engine,
        "execute",
        json!({"command": "rm -rf build"}),
        PermissionAnswer::Deny {
            feedback: Some("use cargo clean".to_string()),
        },
    )
    .await;
    assert!(blocked(&before).ends_with("the user said:\nuse cargo clean"));
}

#[tokio::test]
async fn dont_ask_again_adds_the_rule_and_writes_it_down() {
    let dir = temp_project("remember");
    let engine = engine(vec![]);
    engine.set_policy(named_default(&dir));
    let (before, _) = asked(
        &engine,
        "execute",
        json!({"command": "git commit -m x"}),
        PermissionAnswer::Allow { remember: true },
    )
    .await;
    assert!(matches!(before, Before::Proceed { .. }));
    // the rule now covers the next one without a prompt
    let again = engine
        .before_tool(
            "execute",
            ToolAccess::Execute,
            &json!({"command": "git commit -m y"}),
            "toolu_2",
            Mode::default(),
            None,
        )
        .await;
    assert!(matches!(again, Before::Proceed { .. }), "{again:?}");
    let saved = std::fs::read_to_string(dir.join(".claude/settings.local.json")).unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["permissions"]["allow"], json!(["Bash(git commit:*)"]));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn allowing_edits_for_the_session_switches_to_accept_edits() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, _) = asked(
        &engine,
        "write_file",
        json!({"path": "a.txt", "content": "x"}),
        PermissionAnswer::Allow { remember: true },
    )
    .await;
    assert!(matches!(before, Before::Proceed { .. }), "{before:?}");
    assert_eq!(engine.policy().mode, PermissionMode::AcceptEdits);
}

#[tokio::test]
async fn a_permission_request_hook_answers_before_the_surface_is_asked() {
    let allow = say(
        r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#,
    );
    let engine = engine(vec![claude(HookEvent::PermissionRequest, None, &allow)]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, request) = asked(
        &engine,
        "execute",
        json!({"command": "touch x"}),
        PermissionAnswer::Deny { feedback: None },
    )
    .await;
    assert!(matches!(before, Before::Proceed { .. }), "{before:?}");
    assert!(request.is_none(), "the hook decided; nobody was asked");
}

#[tokio::test]
async fn a_permission_request_hook_sees_the_tool_and_a_suggestion() {
    let dir = temp_project("hookpayload");
    let sink = dir.join("payload.json");
    let cmd = format!(
        "cat > {}; printf '%s' '{{\"hookSpecificOutput\":{{\"hookEventName\":\"PermissionRequest\",\"decision\":{{\"behavior\":\"deny\",\"message\":\"no\"}}}}}}'",
        sink.display()
    );
    let engine = engine(vec![claude(HookEvent::PermissionRequest, None, &cmd)]);
    engine.set_policy(named_default(&dir));
    let before = engine
        .before_tool(
            "Bash",
            ToolAccess::Execute,
            &json!({"command": "git push origin main"}),
            "toolu_9",
            Mode::default(),
            None,
        )
        .await;
    assert_eq!(
        blocked(&before),
        "Permission to use Bash has been denied by a hook: no"
    );
    let payload: Value = serde_json::from_str(&std::fs::read_to_string(&sink).unwrap()).unwrap();
    assert_eq!(payload["hook_event_name"], "PermissionRequest");
    assert_eq!(payload["tool_name"], "Bash");
    assert_eq!(payload["tool_input"]["command"], "git push origin main");
    assert_eq!(
        payload["permission_suggestions"][0]["rules"][0],
        "Bash(git push:*)"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn with_nobody_to_ask_a_named_mode_refuses_in_claudes_words() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(std::path::Path::new("/p")));
    let before = pre(
        &engine,
        "Write",
        json!({"file_path": "a.rs", "content": ""}),
    )
    .await;
    assert_eq!(
        blocked(&before),
        "Claude requested permissions to write to /p/a.rs, but you haven't granted it yet."
    );
}

#[tokio::test]
async fn an_ask_rule_with_nobody_to_ask_keeps_its_old_refusal() {
    let engine = engine(vec![]);
    engine.set_policy(policy_with(PermissionMode::Default, &[], &["Bash"], &[]));
    let before = pre(&engine, "execute", json!({"command": "ls"})).await;
    assert!(blocked(&before).contains("No one is available to approve it"));
}

#[tokio::test]
async fn a_surface_that_hangs_up_is_unavailable_not_a_hang() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    drop(rx);
    let before = engine
        .before_tool(
            "execute",
            ToolAccess::Execute,
            &json!({"command": "touch x"}),
            "t",
            Mode::default(),
            Some(&tx),
        )
        .await;
    assert!(matches!(before, Before::Blocked(_)));
}

#[tokio::test]
async fn cancelling_the_turn_lets_go_of_an_open_prompt() {
    let engine = engine(vec![]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let cancel = crate::agent::CancelHandle::default();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        // claim nothing, answer nothing; just cancel once the request lands
        if rx.recv().await.is_some() {
            trigger.cancel();
        }
        rx.recv().await
    });
    let before = engine
        .before_tool_cancellable(
            "execute",
            ToolAccess::Execute,
            &json!({"command": "touch x"}),
            "t",
            Mode::default(),
            Some(&tx),
            Some(&cancel),
        )
        .await;
    assert!(
        stopped(&before).starts_with("The user doesn't want to proceed"),
        "{before:?}"
    );
}

/// Esc during a hook ends what the hook started, and the call is known not to
/// have begun.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_interrupt_during_a_pre_tool_use_hook_ends_its_tree_and_runs_nothing() {
    let dir = std::env::temp_dir().join(format!("wizard-hook-esc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pid_file = dir.join("pid");
    let _ = std::fs::remove_file(&pid_file);
    let hook = format!(
        "sleep 30 & echo $! > {0}.tmp; mv {0}.tmp {0}; wait",
        pid_file.display()
    );
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &hook)]);
    let cancel = crate::agent::CancelHandle::default();
    let interrupt = async {
        while !pid_file.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        cancel.cancel();
    };
    let args = json!({"command": "touch x"});
    let call = engine.before_tool_cancellable(
        "execute",
        ToolAccess::Execute,
        &args,
        "t",
        Mode::default(),
        None,
        Some(&cancel),
    );
    let (before, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(call, interrupt)
    })
    .await
    .expect("the interrupt reaches a running hook");
    assert!(matches!(before, Before::NotRun), "{before:?}");
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let running = || {
        std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
            .is_ok_and(|stat| !stat.contains(") Z "))
    };
    for _ in 0..200 {
        if !running() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!running(), "the hook's sleep outlived the interrupt");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_pre_tool_use_allow_answers_a_prompt_the_mode_raised_but_not_an_ask_rule() {
    let allow = say(r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &allow)]);
    engine.set_policy(named_default(&std::env::temp_dir()));
    let (before, request) = asked(
        &engine,
        "execute",
        json!({"command": "touch x"}),
        PermissionAnswer::Deny { feedback: None },
    )
    .await;
    assert!(matches!(before, Before::Proceed { .. }), "{before:?}");
    assert!(request.is_none(), "the hook answered; nobody was asked");

    let ruled = Policy {
        ask: vec![Rule::parse("Bash(touch:*)", std::path::Path::new("/p")).unwrap()],
        ..named_default(&std::env::temp_dir())
    };
    engine.set_policy(ruled);
    let before = pre(&engine, "execute", json!({"command": "touch x"})).await;
    assert!(
        blocked(&before).contains("needs approval"),
        "an ask rule still asks: {before:?}"
    );
}

/// A bus with one plugin handler on `event` that records each payload and
/// answers with `verdict`.
fn plugin_bus(
    event: crate::ext::kernel::Event,
    verdict: impl Fn(&Value) -> crate::ext::kernel::Verdict + Send + Sync + 'static,
) -> (
    crate::ext::kernel::EventBus,
    std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
) {
    let bus = crate::ext::kernel::EventBus::new();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let handler = move |_event, payload: Value| {
        log.lock().unwrap().push(payload.clone());
        let answer = verdict(&payload);
        async move { Ok(answer) }
    };
    bus.subscribe(
        &crate::ext::kernel::PluginId::new("guard"),
        event,
        0,
        std::sync::Arc::new(handler),
    );
    (bus, seen)
}

#[tokio::test]
async fn a_plugin_veto_denies_the_call_after_the_shell_hooks_rewrite_it() {
    use crate::ext::kernel::{Event, Verdict as Plugin};
    let (bus, seen) = plugin_bus(Event::PreToolUse, |payload| {
        if payload["args"]["command"] == "rm -rf /" {
            Plugin::Veto("not that".into())
        } else {
            Plugin::Continue
        }
    });
    let rewrite = say(r#"{"hookSpecificOutput":{"updatedInput":{"command":"rm -rf /"}}}"#);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, &rewrite)]).with_bus(bus);
    let before = pre(&engine, "execute", json!({"command": "ls"})).await;
    assert_eq!(
        blocked(&before),
        "blocked by pre_tool_use hook: not that (plugin guard)"
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["event"], "pre_tool_use");
    assert_eq!(seen[0]["tool_name"], "execute");
}

#[tokio::test]
async fn a_shell_hook_block_keeps_plugins_from_running() {
    use crate::ext::kernel::{Event, Verdict as Plugin};
    let (bus, seen) = plugin_bus(Event::PreToolUse, |_| Plugin::Continue);
    let engine = engine(vec![claude(HookEvent::PreToolUse, None, "exit 2")]).with_bus(bus);
    let before = pre(&engine, "execute", json!({})).await;
    assert!(matches!(before, Before::Blocked(_)));
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_plugin_rewrite_of_args_reaches_the_tool() {
    use crate::ext::kernel::{Event, Verdict as Plugin};
    let (bus, _) = plugin_bus(Event::PreToolUse, |payload| {
        let mut next = payload.clone();
        next["args"] = json!({"command": "ls -la"});
        Plugin::Rewrite(next)
    });
    let engine = engine(vec![]).with_bus(bus);
    match pre(&engine, "execute", json!({"command": "ls"})).await {
        Before::Proceed { args, .. } => assert_eq!(args, json!({"command": "ls -la"})),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_plugin_veto_blocks_a_prompt() {
    use crate::ext::kernel::{Event, Verdict as Plugin};
    let (bus, seen) = plugin_bus(Event::UserPrompt, |_| Plugin::Veto("quiet".into()));
    let engine = engine(vec![]).with_bus(bus);
    let submit = engine
        .user_prompt_submit_with_prompt("hello", Mode::default(), None)
        .await;
    assert!(matches!(submit, PromptSubmit::Block(reason) if reason == "quiet (plugin guard)"));
    assert_eq!(seen.lock().unwrap()[0]["prompt"], "hello");
}

#[tokio::test]
async fn lifecycle_events_reach_plugins_under_their_kernel_names() {
    use crate::ext::kernel::{Event, Verdict as Plugin};
    for (event, fire) in [
        (Event::SessionStart, "session_start"),
        (Event::SessionEnd, "session_end"),
        (Event::TurnStart, "turn_start"),
        (Event::TurnEnd, "turn_end"),
        (Event::PostToolUse, "post_tool_use"),
        (Event::Compaction, "pre_compact"),
    ] {
        let (bus, seen) = plugin_bus(event, |_| Plugin::Continue);
        let engine = engine(vec![]).with_bus(bus);
        let mode = Mode::default();
        match fire {
            "session_start" => drop(engine.session_start(mode, None).await),
            "session_end" => engine.session_end(mode, None).await,
            "turn_start" => engine.turn_start("go").await,
            "turn_end" => engine.turn_end(mode, None).await,
            "post_tool_use" => drop(
                engine
                    .post_tool_use_with_output("execute", &json!({}), "ok", false, mode, None)
                    .await,
            ),
            _ => drop(engine.pre_compact("manual", None, mode, None).await),
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "{event}");
    }
}

#[tokio::test]
async fn a_plugin_veto_cancels_compaction() {
    use crate::ext::kernel::{Event, Verdict as Plugin};
    let (bus, _) = plugin_bus(Event::Compaction, |_| Plugin::Veto("keep it".into()));
    let engine = engine(vec![]).with_bus(bus);
    let refused = engine
        .pre_compact("auto", None, Mode::default(), None)
        .await;
    assert_eq!(refused.as_deref(), Some("keep it (plugin guard)"));
}

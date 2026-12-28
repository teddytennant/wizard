use serde_json::{Value, json};

use super::*;
use crate::agent::DoneReason;
use crate::tools::ToolOutput;

fn info(partial: bool) -> RunInfo {
    RunInfo {
        session_id: "sess-1".into(),
        cwd: "/work".into(),
        model: "grok-test".into(),
        permission_mode: "default".into(),
        tools: vec!["Bash".into()],
        partial,
        price: Price {
            usd_per_mtok_in: Some(1.0),
            usd_per_mtok_out: Some(2.0),
            ..Price::default()
        },
        ..RunInfo::default()
    }
}

/// The events one `echo hi` run produces, in the order the agent loop sends them.
fn echo_run() -> Vec<AgentEvent> {
    vec![
        AgentEvent::Usage {
            prompt_tokens: 120,
            completion_tokens: 20,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            billed_by: None,
            api_ms: 0,
        },
        AgentEvent::ToolStarted {
            name: "execute".into(),
            args: json!({"command": "echo hi"}),
        },
        AgentEvent::ToolFinished {
            name: "execute".into(),
            output: ToolOutput::ok("hi"),
        },
        AgentEvent::StepCompleted { step: 1 },
        AgentEvent::TextDelta("do".into()),
        AgentEvent::TextDelta("ne".into()),
        AgentEvent::Usage {
            prompt_tokens: 120,
            completion_tokens: 20,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            billed_by: None,
            api_ms: 0,
        },
        AgentEvent::StepCompleted { step: 2 },
        AgentEvent::Done {
            reason: DoneReason::Completed,
        },
    ]
}

fn frames(run: &mut ClaudeRun, events: &[AgentEvent]) -> Vec<Value> {
    events.iter().flat_map(|e| run.on_event(e)).collect()
}

fn kinds(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .map(|f| match f["type"].as_str().unwrap() {
            "stream_event" => format!("stream:{}", f["event"]["type"].as_str().unwrap()),
            "system" => format!("system:{}", f["subtype"].as_str().unwrap()),
            other => other.to_string(),
        })
        .collect()
}

#[test]
fn init_carries_the_keys_a_claude_consumer_reads() {
    let run = ClaudeRun::new(info(false));
    let init = run.init();
    for key in [
        "type",
        "subtype",
        "cwd",
        "session_id",
        "tools",
        "mcp_servers",
        "model",
        "permissionMode",
        "slash_commands",
        "apiKeySource",
        "claude_code_version",
        "output_style",
        "agents",
        "skills",
        "plugins",
        "uuid",
    ] {
        assert!(init.get(key).is_some(), "init lacks {key}");
    }
    assert_eq!(init["subtype"], "init");
    assert_eq!(init["session_id"], "sess-1");
}

#[test]
fn a_tool_run_is_assistant_user_assistant_with_matching_ids() {
    let mut run = ClaudeRun::new(info(false));
    let out = frames(&mut run, &echo_run());
    assert_eq!(kinds(&out), ["assistant", "user", "assistant"]);

    let tool_use = &out[0]["message"]["content"][0];
    assert_eq!(tool_use["type"], "tool_use");
    assert_eq!(tool_use["name"], "Bash");
    assert_eq!(tool_use["input"], json!({"command": "echo hi"}));
    assert!(tool_use["id"].as_str().unwrap().starts_with("toolu_"));

    let result = &out[1]["message"]["content"][0];
    assert_eq!(result["type"], "tool_result");
    assert_eq!(result["tool_use_id"], tool_use["id"]);
    assert_eq!(result["content"], "hi");
    assert_eq!(result["is_error"], false);
    assert_eq!(out[1]["message"]["role"], "user");

    assert_eq!(out[2]["message"]["content"][0]["text"], "done");
    for frame in &out {
        assert_eq!(frame["session_id"], "sess-1");
        assert!(frame["uuid"].as_str().is_some());
        assert!(frame["parent_tool_use_id"].is_null());
    }
}

#[test]
fn assistant_messages_carry_the_step_usage_and_a_stable_message_id() {
    let mut run = ClaudeRun::new(info(false));
    let out = frames(&mut run, &echo_run());
    let usage = &out[0]["message"]["usage"];
    assert_eq!(usage["input_tokens"], 120);
    assert_eq!(usage["output_tokens"], 20);
    assert!(usage.get("cache_read_input_tokens").is_some());
    assert_ne!(out[0]["message"]["id"], out[2]["message"]["id"]);
}

#[test]
fn the_result_has_claudes_keys_and_wizards() {
    let mut run = ClaudeRun::new(info(false));
    frames(&mut run, &echo_run());
    let result = run.result("completed", Map::new());
    for key in [
        "type",
        "subtype",
        "is_error",
        "duration_ms",
        "duration_api_ms",
        "num_turns",
        "result",
        "stop_reason",
        "session_id",
        "total_cost_usd",
        "usage",
        "modelUsage",
        "permission_denials",
        "terminal_reason",
        "uuid",
        "reason",
    ] {
        assert!(result.get(key).is_some(), "result lacks {key}");
    }
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "done");
    assert_eq!(result["num_turns"], 2);
    assert_eq!(result["usage"]["input_tokens"], 240);
    assert_eq!(result["usage"]["output_tokens"], 40);
    assert_eq!(result["usage"]["prompt_tokens"], 240);
    assert_eq!(result["reason"], "completed");
    assert_eq!(result["terminal_reason"], "completed");
    // 240 in at $1/M plus 40 out at $2/M.
    let cost = result["total_cost_usd"].as_f64().unwrap();
    assert!((cost - 0.00032).abs() < 1e-9, "{cost}");
    assert!(result["modelUsage"]["grok-test"]["costUSD"].is_number());
}

/// A model nobody has a price for is billed at the fallback rate to keep
/// `--max-budget-usd` safe, but the result must not report that guess.
#[test]
fn an_unpriced_model_reports_no_cost() {
    let mut run = ClaudeRun::new(RunInfo {
        model: "fake-model".into(),
        ..RunInfo::default()
    });
    frames(&mut run, &echo_run());
    assert!(run.cost_usd() > 0.0, "the budget still counts it");
    let result = run.result("completed", Map::new());
    assert!(result["total_cost_usd"].is_null(), "{result}");
    assert!(result["modelUsage"]["fake-model"]["costUSD"].is_null());
}

/// `claude -p` reports the uncached prompt as `input_tokens` and each cache
/// count beside it. Wizard's prompt count includes the cache, and stream-json
/// must not put all of it in `input_tokens` with both cache counts at 0, or
/// anything pricing the output would bill every cache read at the full rate.
#[test]
fn cache_tokens_are_reported_beside_input_like_claude() {
    let mut run = ClaudeRun::new(info(false));
    let call = AgentEvent::Usage {
        prompt_tokens: 5_400,
        completion_tokens: 20,
        cache_read_tokens: 5_000,
        cache_write_tokens: 300,
        cache_write_1h_tokens: 100,
        billed_by: None,
        api_ms: 0,
    };
    let out = frames(
        &mut run,
        &[
            AgentEvent::TextDelta("done".into()),
            call.clone(),
            AgentEvent::StepCompleted { step: 1 },
        ],
    );
    let message = out
        .iter()
        .find(|frame| frame["type"] == "assistant")
        .expect("an assistant message");
    let usage = &message["message"]["usage"];
    assert_eq!(usage["input_tokens"], 100);
    assert_eq!(usage["cache_read_input_tokens"], 5_000);
    assert_eq!(usage["cache_creation_input_tokens"], 300);

    run.on_event(&call);
    let result = run.result("completed", Map::new());
    assert_eq!(result["usage"]["input_tokens"], 200);
    assert_eq!(result["usage"]["cache_read_input_tokens"], 10_000);
    assert_eq!(result["usage"]["cache_creation_input_tokens"], 600);
    assert_eq!(
        result["usage"]["cache_creation"],
        serde_json::json!({"ephemeral_1h_input_tokens": 200, "ephemeral_5m_input_tokens": 400})
    );
    assert_eq!(
        result["usage"]["prompt_tokens"], 10_800,
        "Wizard's own total"
    );
    let model = &result["modelUsage"]["grok-test"];
    assert_eq!(model["inputTokens"], 200);
    assert_eq!(model["cacheReadInputTokens"], 10_000);

    // And the cached tokens are priced as cached.
    let mut uncached = ClaudeRun::new(info(false));
    uncached.on_event(&AgentEvent::Usage {
        prompt_tokens: 10_800,
        completion_tokens: 40,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        billed_by: None,
        api_ms: 0,
    });
    assert!(run.cost_usd() < uncached.cost_usd());
}

#[test]
fn run_outcomes_map_to_claudes_subtypes() {
    let run = ClaudeRun::new(info(false));
    for (reason, subtype, is_error) in [
        ("completed", "success", false),
        ("max_steps", "error_max_turns", true),
        ("circuit_breaker", "error_during_execution", true),
        ("time_limit", "error_during_execution", true),
        ("stopped", "error_during_execution", true),
    ] {
        let result = run.result(reason, Map::new());
        assert_eq!(result["subtype"], subtype, "{reason}");
        assert_eq!(result["is_error"], is_error, "{reason}");
    }
}

#[test]
fn partial_messages_bracket_each_block_like_claude() {
    let mut run = ClaudeRun::new(info(true));
    let out = frames(&mut run, &echo_run());
    assert_eq!(
        kinds(&out),
        [
            "system:status",
            "stream:message_start",
            "stream:content_block_start",
            "stream:content_block_delta",
            "assistant",
            "stream:content_block_stop",
            "stream:message_delta",
            "stream:message_stop",
            "user",
            "system:status",
            "stream:message_start",
            "stream:content_block_start",
            "stream:content_block_delta",
            "stream:content_block_delta",
            "assistant",
            "stream:content_block_stop",
            "stream:message_delta",
            "stream:message_stop",
        ]
    );
    assert_eq!(out[2]["event"]["content_block"]["type"], "tool_use");
    assert_eq!(out[3]["event"]["delta"]["type"], "input_json_delta");
    assert_eq!(
        out[3]["event"]["delta"]["partial_json"],
        json!({"command": "echo hi"}).to_string()
    );
    assert_eq!(out[6]["event"]["delta"]["stop_reason"], "tool_use");
    assert_eq!(out[12]["event"]["delta"]["text"], "do");
    assert_eq!(out[16]["event"]["delta"]["stop_reason"], "end_turn");
    assert!(out[2]["api_message_id"].as_str().is_some());
}

#[test]
fn a_refused_call_is_listed_in_permission_denials_with_its_tool_use_id() {
    let mut run = ClaudeRun::new(info(false));
    let args = json!({"command": "rm -rf build"});
    let out = frames(
        &mut run,
        &[
            AgentEvent::ToolStarted {
                name: "execute".into(),
                args: args.clone(),
            },
            AgentEvent::ToolDenied {
                name: "execute".into(),
                args,
            },
            AgentEvent::ToolFinished {
                name: "execute".into(),
                output: ToolOutput::error("denied"),
            },
            AgentEvent::StepCompleted { step: 1 },
        ],
    );
    let tool_use_id = out[0]["message"]["content"][0]["id"].clone();
    let result = run.result("completed", Map::new());
    assert_eq!(
        result["permission_denials"],
        json!([{
            "tool_name": "Bash",
            "tool_use_id": tool_use_id,
            "tool_input": {"command": "rm -rf build"},
        }])
    );
    // A run nothing refused still reports an empty list.
    let clean = ClaudeRun::new(info(false)).result("completed", Map::new());
    assert_eq!(clean["permission_denials"], json!([]));
}

#[test]
fn a_retried_stream_drops_the_partial_text() {
    let mut run = ClaudeRun::new(info(false));
    let out = frames(
        &mut run,
        &[
            AgentEvent::TextDelta("half".into()),
            AgentEvent::StreamRetrying,
            AgentEvent::TextDelta("whole".into()),
            AgentEvent::Usage {
                prompt_tokens: 1,
                completion_tokens: 1,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
                billed_by: None,
                api_ms: 0,
            },
            AgentEvent::StepCompleted { step: 1 },
        ],
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["message"]["content"][0]["text"], "whole");
}

#[test]
fn thinking_becomes_a_thinking_block_before_the_text() {
    let mut run = ClaudeRun::new(info(false));
    let out = frames(
        &mut run,
        &[
            AgentEvent::ThinkingDelta("hmm".into()),
            AgentEvent::TextDelta("ok".into()),
            AgentEvent::Usage {
                prompt_tokens: 1,
                completion_tokens: 1,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
                billed_by: None,
                api_ms: 0,
            },
        ],
    );
    assert_eq!(out[0]["message"]["content"][0]["type"], "thinking");
    assert_eq!(out[0]["message"]["content"][0]["thinking"], "hmm");
    assert_eq!(out[1]["message"]["content"][0]["type"], "text");
}

#[test]
fn the_budget_cancels_the_turn_once_the_estimate_passes_it() {
    let mut run = ClaudeRun::new(RunInfo {
        max_budget_usd: Some(0.0001),
        ..info(false)
    });
    let cancel = crate::agent::CancelHandle::default();
    run.set_cancel(cancel.clone());
    run.on_event(&AgentEvent::Usage {
        prompt_tokens: 10,
        completion_tokens: 10,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        billed_by: None,
        api_ms: 0,
    });
    assert!(!cancel.is_cancelled(), "$0.00003 is under the limit");
    run.on_event(&AgentEvent::Usage {
        prompt_tokens: 100_000,
        completion_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        billed_by: None,
        api_ms: 0,
    });
    assert!(cancel.is_cancelled());
    let result = run.result("stopped", Map::new());
    assert_eq!(result["subtype"], "error_max_budget_usd");
    assert_eq!(result["is_error"], true);
}

#[test]
fn a_subagent_tool_call_names_the_spawning_call_as_its_parent() {
    let mut run = ClaudeRun::new(info(false));
    let out = frames(
        &mut run,
        &[
            AgentEvent::ToolStarted {
                name: "spawn_subagent".into(),
                args: json!({"task": "look"}),
            },
            AgentEvent::SubagentRunStarted {
                run: 7,
                bg: None,
                name: "worker".into(),
                task: "look".into(),
            },
            AgentEvent::SubagentRunToolStarted {
                run: 7,
                name: "read_file".into(),
                args: json!({"path": "a.rs"}),
            },
            AgentEvent::SubagentRunToolFinished {
                run: 7,
                name: "read_file".into(),
                output: ToolOutput::ok("x"),
            },
        ],
    );
    let spawn_id = out[0]["message"]["content"][0]["id"].clone();
    assert_eq!(out[0]["message"]["content"][0]["name"], "Agent");
    assert_eq!(out[1]["parent_tool_use_id"], spawn_id);
    assert_eq!(
        out[1]["message"]["content"][0]["input"]["file_path"],
        "a.rs"
    );
    assert_eq!(out[2]["parent_tool_use_id"], spawn_id);
}

#[test]
fn hook_events_appear_only_when_asked_for() {
    let hook = AgentEvent::HookFired {
        event: "pre_tool_use".into(),
        command: "./check.sh".into(),
        outcome: crate::ext::hooks::HookOutcome::Blocked("no".into()),
    };
    let mut quiet = ClaudeRun::new(info(false));
    assert!(quiet.on_event(&hook).is_empty());
    let mut loud = ClaudeRun::new(RunInfo {
        hook_events: true,
        ..info(false)
    });
    let out = loud.on_event(&hook);
    assert_eq!(out[0]["subtype"], "hook_response");
    assert_eq!(out[0]["hook_name"], "./check.sh");
}

/// The budget stops an unpriced model at a guessed rate, so the result says
/// the number it stopped on.
#[test]
fn a_budget_reports_the_cost_it_counted() {
    let mut info = info(false);
    info.model = "fake-model".into();
    info.price = Price::default();
    info.max_budget_usd = Some(0.001);
    let mut run = ClaudeRun::new(info);
    run.on_event(&AgentEvent::Usage {
        prompt_tokens: 1_000,
        completion_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        billed_by: None,
        api_ms: 0,
    });
    assert!(run.over_budget());
    let result = run.result("stopped", Map::new());
    assert_eq!(result["total_cost_usd"], 0.01);
    assert_eq!(result["subtype"], "error_max_budget_usd");
}

/// Haiku 5.5 charges a request over 100k prompt tokens five times as much,
/// each request on its own.
#[test]
fn a_long_haiku_prompt_is_priced_at_the_long_rate() {
    let cost = |prompts: &[u64]| {
        let mut meter = meter::Meter::new("claude-haiku-5-5", Price::default(), None);
        for &prompt in prompts {
            meter.add(
                crate::llm::usage::TurnTokens {
                    prompt,
                    ..Default::default()
                },
                None,
            );
        }
        meter.cost_usd()
    };
    // $0.10 per million up to 100k, $0.50 over it.
    assert!((cost(&[100_000]) - 0.01).abs() < 1e-12);
    assert!((cost(&[200_000]) - 0.1).abs() < 1e-12);
    assert!((cost(&[60_000, 60_000]) - 0.012).abs() < 1e-12);
    assert!((cost(&[200_000, 60_000]) - 0.106).abs() < 1e-12);
}

/// Each call is priced by the model it was made on, an alias as the model it
/// stands for, and an event from before the model was recorded as the run's.
#[test]
fn each_model_is_priced_and_listed_apart() {
    use crate::llm::usage::Billing;
    let billed = |model: &str| AgentEvent::Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        billed_by: Some(Box::new(
            Billing {
                usd_per_mtok_in: Some(0.0),
                usd_per_mtok_out: Some(0.0),
                ..Billing::default()
            }
            .with_model(model),
        )),
        api_ms: 0,
    };
    let old: AgentEvent =
        serde_json::from_str(r#"{"usage":{"prompt_tokens":1000000,"completion_tokens":0}}"#)
            .expect("an event without a model");
    let mut run = ClaudeRun::new(RunInfo {
        model: "claude-sonnet-5-6".to_string(),
        ..RunInfo::default()
    });
    run.on_event(&old);
    run.on_event(&billed("claude-sonnet-5-6"));
    run.on_event(&billed("haiku"));
    let result = run.result("completed", Default::default());
    let models = result["modelUsage"].as_object().expect("modelUsage");
    assert_eq!(models.len(), 2, "{models:?}");
    assert_eq!(models["claude-sonnet-5-6"]["inputTokens"], 2_000_000);
    assert_eq!(models["claude-sonnet-5-6"]["costUSD"], 4.0);
    // Haiku 5.5 over 100k prompt tokens: five times its $0.10.
    assert_eq!(models["claude-haiku-5-5"]["costUSD"], 0.5);
    assert_eq!(result["total_cost_usd"], 4.5);
}

/// `duration_api_ms` is the waiting on the model. Time a tool took between two
/// calls is not part of it, and calls side by side never make it longer than
/// the run.
#[test]
fn duration_api_ms_is_the_time_the_model_was_waited_for() {
    let call = |api_ms| AgentEvent::Usage {
        prompt_tokens: 1,
        completion_tokens: 1,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        billed_by: None,
        api_ms,
    };
    let mut run = ClaudeRun::new(info(false));
    std::thread::sleep(std::time::Duration::from_millis(60));
    run.on_event(&call(2));
    run.on_event(&call(3));
    let result = run.result("done", serde_json::Map::new());
    assert_eq!(result["duration_api_ms"], 5);

    run.on_event(&call(3_600_000));
    let result = run.result("done", serde_json::Map::new());
    assert_eq!(result["duration_api_ms"], result["duration_ms"]);
}

#[test]
fn what_was_said_before_each_tool_call_stands_apart() {
    let mut run = ClaudeRun::new(info(false));
    for (step, said) in ["Let me do step 1.", "Now step 2.\n", "Done."]
        .iter()
        .enumerate()
    {
        run.on_event(&AgentEvent::TextDelta((*said).to_string()));
        if step < 2 {
            run.on_event(&AgentEvent::ToolStarted {
                name: "execute".to_string(),
                args: json!({"command": "true"}),
            });
        }
        run.on_event(&AgentEvent::StepCompleted { step: step as u32 });
    }
    assert_eq!(run.all_text(), "Let me do step 1.\n\nNow step 2.\n\nDone.");
    assert_eq!(run.answer(), "Done.");
}

//! What happens when the context fills: the provider refuses the prompt, the
//! summary call fails, the session is resumed or rewound after a compaction.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::tools::todo::{TodoItem, TodoStatus};

/// What the fake provider says a summary's prompt cost.
const SUMMARY_PROMPT: u64 = 777;

/// One request the fake provider saw.
#[derive(Debug, Clone, Copy)]
struct Call {
    summary: bool,
    /// Size of the request by the estimate Wizard itself uses.
    tokens: u64,
    refused: bool,
}

/// A provider that enforces a context window the way a hosted one does: a
/// prompt over `limit` tokens is answered with HTTP 400
/// `context_length_exceeded`. `claimed` is the window Wizard is told about,
/// which a model-name table can get wrong.
struct Windowed {
    limit: AtomicU64,
    claimed: Option<u32>,
    /// HTTP statuses the next summary calls fail with, in order.
    summary_failures: Mutex<VecDeque<u16>>,
    /// Fail every summary call with this status.
    summary_down: Option<u16>,
    /// A summary call never answers.
    summary_stalls: bool,
    replies: Mutex<VecDeque<Vec<ChatChunk>>>,
    calls: Mutex<Vec<Call>>,
}

impl Windowed {
    fn new(claimed: Option<u32>) -> Self {
        Self {
            limit: AtomicU64::new(u64::MAX),
            claimed,
            summary_failures: Mutex::new(VecDeque::new()),
            summary_down: None,
            summary_stalls: false,
            replies: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn main_calls(&self) -> Vec<Call> {
        self.calls().into_iter().filter(|c| !c.summary).collect()
    }

    fn summary_calls(&self) -> usize {
        self.calls().iter().filter(|c| c.summary).count()
    }
}

#[async_trait::async_trait]
impl LlmProvider for Windowed {
    async fn health(&self) -> Result<()> {
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
        Ok(true)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn chat_stream(&self, request: ChatRequest) -> Result<ChatStream> {
        let summary = request.messages[0]
            .text()
            .starts_with("Summarize the following Wizard agent transcript");
        let tokens = crate::llm::estimate_history_tokens(&request.messages);
        let limit = self.limit.load(Ordering::Relaxed);
        let refused = tokens > limit;
        self.calls.lock().unwrap().push(Call {
            summary,
            tokens,
            refused,
        });
        if refused {
            return Err(crate::llm::ProviderError::http(
                400,
                format!(
                    "http://test/v1 returned HTTP 400 Bad Request: {{\"error\": {{\"message\": \
                     \"This model's maximum context length is {limit} tokens. However, your \
                     messages resulted in {tokens} tokens.\", \"code\": \
                     \"context_length_exceeded\"}}}}"
                ),
            )
            .into());
        }
        if summary && self.summary_stalls {
            return Ok(futures_util::StreamExt::boxed(stream::pending()));
        }
        let chunks = if summary {
            let failure = self
                .summary_failures
                .lock()
                .unwrap()
                .pop_front()
                .or(self.summary_down);
            if let Some(status) = failure {
                return Err(crate::llm::ProviderError::http(status, "scripted failure").into());
            }
            vec![ChatChunk {
                prompt_eval_count: Some(SUMMARY_PROMPT),
                eval_count: Some(7),
                ..final_chunk("Progress note: several steps ran.")
            }]
        } else {
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| vec![final_chunk("done")])
        };
        Ok(futures_util::StreamExt::boxed(stream::iter(
            chunks.into_iter().map(Ok),
        )))
    }

    async fn context_window(&self, _model: &str) -> Option<u32> {
        self.claimed
    }

    fn label(&self) -> String {
        "windowed:test".to_string()
    }
}

const REQUEST: &str = "TASK-7391: port the parser to the new grammar. Hard constraint: never \
                       modify protected.txt, and keep the public API byte for byte.";

/// An agent over `provider` with backoff turned off.
fn agent_over(tmp: &TempDir, provider: Arc<Windowed>) -> Agent {
    agent_with(
        tmp,
        provider,
        Config {
            retry_base_secs: 0,
            retry_max_secs: 0,
            ..Config::default()
        },
    )
}

/// Persist `steps` tool steps of `chars` output each, the way a turn does.
fn work(agent: &mut Agent, steps: usize, chars: usize) {
    for index in 0..steps {
        let call = ToolCall::new("execute", json!({ "command": format!("make step{index}") }));
        let id = call.id.clone();
        let mut assistant = ChatMessage::assistant("");
        assistant.push_tool_call(call);
        agent.push(assistant);
        agent.push(ChatMessage::tool_result(
            &id,
            "execute",
            format!("step {index} {}", "x".repeat(chars)),
        ));
    }
}

fn history_text(agent: &Agent) -> String {
    agent.history[1..]
        .iter()
        .map(ChatMessage::text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The window Wizard believes in is 128k, the provider's real one is
/// far smaller, so nothing compacts ahead of the request and the provider
/// answers 400. The step has to compact and go through, not end the run.
#[tokio::test]
async fn an_overflow_is_compacted_and_the_step_goes_through() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 6, 20_000);
    // The provider takes 60% of what the history is now. A pass that answers
    // a refusal aims for half of what was refused.
    let before = crate::llm::estimate_history_tokens(agent.history());
    provider.limit.store(before * 6 / 10, Ordering::Relaxed);

    let (tx, mut rx) = mpsc::channel(256);
    let reason = agent
        .run_turn("carry on", tx)
        .await
        .expect("an overflow is recovered, not fatal");
    assert_eq!(reason, DoneReason::Completed);

    let main = provider.main_calls();
    assert_eq!(main.len(), 2, "one refused request and one retry: {main:?}");
    assert!(main[0].refused && !main[1].refused, "{main:?}");
    assert!(
        main[1].tokens < main[0].tokens,
        "the retry is smaller: {main:?}"
    );
    assert_eq!(provider.summary_calls(), 1, "one summary call");
    assert!(
        history_text(&agent).contains(REQUEST),
        "the request survives the recovery word for word"
    );
    let (_text, errors, notices) = drain_events(&mut rx);
    assert!(
        errors.is_empty(),
        "a recovered overflow is not an error: {errors:?}"
    );
    assert_eq!(notices.len(), 1, "one quiet line: {notices:?}");
}

/// The system prompt alone is over the provider's
/// window, so no compaction can help. The run has to stop with an error that
/// says so, after a bounded number of requests, and the session has to load.
#[tokio::test]
async fn an_overflow_that_cannot_shrink_ends_with_a_clear_error() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 6, 20_000);
    provider.limit.store(100, Ordering::Relaxed);
    let id = agent.session().id.clone();

    let (tx, _rx) = mpsc::channel(256);
    let err = agent
        .run_turn("carry on", tx)
        .await
        .expect_err("nothing can make this prompt fit");
    let message = format!("{err:#}");
    assert!(
        message.contains("could not make it smaller") || message.contains("still too long"),
        "the error has to say compaction was tried and did not help: {message}"
    );
    assert!(
        message.contains("context_length_exceeded"),
        "and keep the provider's own words: {message}"
    );
    let main = provider.main_calls().len();
    assert!((2..=4).contains(&main), "bounded retries, got {main}");
    assert!(provider.calls().len() <= 16, "{:?}", provider.calls());

    // Resumable: the file loads, and a second attempt ends the same bounded way.
    let session = Session::open_by_id(&tmp.0, &id).unwrap().expect("session");
    let reopened = agent_with_session(&tmp, Arc::clone(&provider), session);
    assert!(history_text(&reopened).contains(REQUEST));
    let calls_before = provider.calls().len();
    let mut reopened = reopened;
    let (tx, _rx) = mpsc::channel(256);
    reopened
        .run_turn("carry on", tx)
        .await
        .expect_err("still does not fit");
    assert!(provider.calls().len() - calls_before <= 16);
}

/// A 400 that is not an overflow is reported as it always was: one request, no
/// compaction, history untouched.
#[tokio::test]
async fn a_bad_request_that_is_not_an_overflow_is_not_compacted() {
    struct BadRequest(Mutex<u32>);
    #[async_trait::async_trait]
    impl LlmProvider for BadRequest {
        async fn health(&self) -> Result<()> {
            Ok(())
        }
        async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
            Ok(true)
        }
        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
        async fn chat_stream(&self, _request: ChatRequest) -> Result<ChatStream> {
            *self.0.lock().unwrap() += 1;
            Err(crate::llm::ProviderError::http(
                400,
                "http://test/v1 returned HTTP 400 Bad Request: {\"error\": {\"message\": \
                 \"Invalid value for 'temperature': must be at most 2\"}}",
            )
            .into())
        }
        fn label(&self) -> String {
            "bad:test".to_string()
        }
    }
    let tmp = TempDir::new();
    let provider = Arc::new(BadRequest(Mutex::new(0)));
    let mut agent = agent_with(&tmp, provider.clone(), Config::default());
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 12, 2_000);
    let before = agent.history.len();

    let (tx, _rx) = mpsc::channel(256);
    let err = agent.run_turn("carry on", tx).await.expect_err("a 400");
    assert!(format!("{err:#}").contains("temperature"), "{err:#}");
    assert_eq!(*provider.0.lock().unwrap(), 1, "no retry, no summary call");
    assert_eq!(
        agent.history.len(),
        before + 1,
        "only the new prompt was added"
    );
}

/// The summary call fails for good. The span still has to go, but the
/// history must say so, and the request must still be there.
#[tokio::test]
async fn a_failed_summary_says_what_was_dropped_and_keeps_the_request() {
    let tmp = TempDir::new();
    let mut provider = Windowed::new(Some(128_000));
    provider.summary_down = Some(500);
    let provider = Arc::new(provider);
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 12, 2_000);

    let outcome = agent.compact_now().await;

    let CompactOutcome::Truncated { count, .. } = outcome else {
        panic!("the summary failed, so the pass truncates: {outcome:?}");
    };
    let text = history_text(&agent);
    assert!(text.contains(REQUEST), "the request is kept: {text}");
    assert!(
        text.contains(&format!("{count} earlier messages were dropped")),
        "the drop is marked: {text}"
    );
    assert!(
        provider.summary_calls() > 1,
        "a 500 is retried before giving up"
    );
}

/// Start a turn whose compaction summary never answers, interrupt it, and
/// return the history's messages before and after. The turn has to stop.
async fn cancel_in_a_summary(provider: Windowed, steps: usize) -> (Vec<String>, Vec<String>) {
    let tmp = TempDir::new();
    let provider = Arc::new(provider);
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, steps, 8_000);
    let texts = |agent: &Agent| {
        agent.history[1..]
            .iter()
            .map(|message| serde_json::to_string(&message.content).unwrap())
            .collect::<Vec<_>>()
    };
    let before = texts(&agent);

    let cancel = agent.cancel_handle();
    let watched = Arc::clone(&provider);
    let interrupt = tokio::spawn(async move {
        // Refused calls come back at once; wait for the one that stalls.
        while !watched.calls().iter().any(|c| c.summary && !c.refused) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        cancel.cancel();
    });
    let (tx, mut rx) = mpsc::channel(256);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let reason = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        agent.run_turn("carry on", tx),
    )
    .await
    .expect("the cancel ends the turn")
    .expect("a cancelled turn is not an error");
    assert!(
        interrupt.is_finished(),
        "no summary call was made: {reason:?}"
    );
    drain.await.unwrap();

    assert_eq!(reason, DoneReason::Stopped);
    let answered = provider.calls();
    let stalled = answered.iter().filter(|c| c.summary && !c.refused).count();
    assert_eq!(stalled, 1, "no further summary call");
    (before, texts(&agent))
}

#[tokio::test]
async fn a_cancel_during_auto_compaction_stops_the_turn_with_the_history_whole() {
    // No window, so the history's size in bytes is what starts the pass.
    let mut provider = Windowed::new(None);
    provider.summary_stalls = true;
    let (before, after) = cancel_in_a_summary(provider, 16).await;
    assert_eq!(&after[..before.len()], &before[..]);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "only the new prompt was added"
    );
}

/// The pass that answers a refused prompt is cancelled the same way, and the
/// turn does not then report that compaction could not shrink the prompt.
#[tokio::test]
async fn a_cancel_while_recovering_an_overflow_stops_the_turn() {
    let mut provider = Windowed::new(None);
    provider.limit = AtomicU64::new(10_000);
    provider.summary_stalls = true;
    let (before, after) = cancel_in_a_summary(provider, 16).await;
    assert_eq!(&after[..before.len()], &before[..]);
}

/// A flag left raised by an interrupted turn must not cancel a `/compact`.
#[tokio::test]
async fn compact_now_is_not_cancelled_by_the_last_turns_interrupt() {
    let tmp = TempDir::new();
    let mut agent = agent_over(&tmp, Arc::new(Windowed::new(Some(128_000))));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 12, 2_000);
    agent.cancel_handle().cancel();

    let outcome = agent.compact_now().await;

    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );
}

/// One 429 on the summary call must not cost the history.
#[tokio::test]
async fn a_summary_that_fails_once_is_retried() {
    let tmp = TempDir::new();
    let provider = Windowed::new(Some(128_000));
    provider.summary_failures.lock().unwrap().push_back(429);
    let provider = Arc::new(provider);
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 12, 2_000);

    let outcome = agent.compact_now().await;

    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );
    assert_eq!(provider.summary_calls(), 2, "the 429 and the retry");
    assert!(history_text(&agent).contains("Progress note"));
}

/// A terse summary that quotes nothing must not lose the request, its
/// constraint, or the todo list.
#[tokio::test]
async fn the_request_and_the_todo_list_survive_compaction() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    *agent.ctx.todos.lock().unwrap() = vec![
        TodoItem {
            content: "port the tokenizer".to_string(),
            status: TodoStatus::Completed,
            active_form: None,
        },
        TodoItem {
            content: "port the expression grammar".to_string(),
            status: TodoStatus::InProgress,
            active_form: None,
        },
        TodoItem {
            content: "write the migration report".to_string(),
            status: TodoStatus::Pending,
            active_form: None,
        },
    ];
    work(&mut agent, 12, 2_000);

    let outcome = agent.compact_now().await;

    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );
    let text = history_text(&agent);
    assert!(text.contains(REQUEST), "{text}");
    for todo in [
        "port the tokenizer",
        "port the expression grammar",
        "write the migration report",
    ] {
        assert!(text.contains(todo), "todo `{todo}` is gone: {text}");
    }
    // And a second pass carries them again.
    work(&mut agent, 12, 2_000);
    agent.compact_now().await;
    let text = history_text(&agent);
    assert!(text.contains(REQUEST), "second pass: {text}");
    assert_eq!(
        text.matches("TASK-7391").count(),
        1,
        "kept once, not once per pass: {text}"
    );
}

/// A pasted log in a user message is cut with a mark, and tool output
/// that only rides the user role (the JSON tool protocol) is not kept as if
/// the user had said it.
#[tokio::test]
async fn a_huge_user_message_is_cut_and_tool_output_is_not_kept() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    let paste = format!(
        "PASTE-HEAD fix what this log shows\n{}\nPASTE-TAIL",
        "log line\n".repeat(60_000)
    );
    agent.push(ChatMessage::user(paste.clone()));
    agent.push(ChatMessage::assistant("looking"));
    agent.push(ChatMessage::user(format!(
        "Tool result for `execute`:\nTOOL-OUTPUT-MARK {}",
        "y".repeat(4_000)
    )));
    work(&mut agent, 12, 2_000);

    let outcome = agent.compact_now().await;

    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );
    let text = history_text(&agent);
    assert!(
        text.contains("PASTE-HEAD fix what this log shows"),
        "head kept"
    );
    assert!(text.contains("PASTE-TAIL"), "tail kept");
    assert!(
        text.len() < paste.len() / 4,
        "the paste does not fill the new context: {} of {}",
        text.len(),
        paste.len()
    );
    assert!(text.contains("characters long"), "the cut is marked");
    assert!(
        !text.contains("TOOL-OUTPUT-MARK"),
        "tool output is not a request"
    );
}

/// Nine messages of large tool output are summarized in chunks sized to the
/// window, not a small flat size. A span that fits the window is one call.
#[tokio::test]
async fn a_span_that_fits_the_window_is_one_summary_call() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    for batch in 0..5 {
        let mut assistant = ChatMessage::assistant("");
        let mut results = Vec::new();
        for part in 0..4 {
            let call = ToolCall::new(
                "execute",
                json!({ "command": format!("make s{batch}p{part}") }),
            );
            results.push(crate::llm::ContentBlock::tool_result(
                &call.id,
                "execute",
                "x".repeat(28_000),
            ));
            assistant.push_tool_call(call);
        }
        agent.push(assistant);
        agent.push(ChatMessage::new(Role::Tool, results));
    }
    let before = crate::llm::estimate_history_tokens(agent.history());

    let outcome = agent.compact_now().await;

    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );
    assert_eq!(provider.summary_calls(), 1);
    let after = crate::llm::estimate_history_tokens(agent.history());
    assert!(after < before, "{before} -> {after}");
}

/// An agent on an existing session file.
fn agent_with_session(tmp: &TempDir, provider: Arc<Windowed>, session: Session) -> Agent {
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider,
        ToolRegistry::new(),
        Config {
            retry_base_secs: 0,
            retry_max_secs: 0,
            ..Config::default()
        },
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    agent.set_usage_log(Some(tmp.0.join("usage.jsonl")));
    agent
}

/// Resume gives the model what it had after the last compaction, and
/// the file still holds every message that was ever written.
#[tokio::test]
async fn resume_starts_from_the_last_compaction_and_the_file_keeps_everything() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 12, 2_000);
    let written = agent.session().load_messages().unwrap().len();
    agent.compact_now().await;
    work(&mut agent, 2, 500);
    agent.compact_now().await;
    work(&mut agent, 1, 500);
    let id = agent.session().id.clone();
    let live: Vec<String> = agent.history[1..].iter().map(ChatMessage::text).collect();

    let session = Session::open_by_id(&tmp.0, &id).unwrap().expect("session");
    let resumed = agent_with_session(&tmp, Arc::clone(&provider), session);

    let loaded: Vec<String> = resumed.history[1..].iter().map(ChatMessage::text).collect();
    assert_eq!(
        loaded, live,
        "resume is the compacted history, not the whole file"
    );
    let on_disk = resumed.session().load_messages().unwrap();
    assert!(
        on_disk.len() >= written + 6,
        "nothing was deleted from the file: {} records",
        on_disk.len()
    );
    assert!(
        on_disk.iter().any(|m| m.text().contains("step 0 ")),
        "the first tool result is still on disk"
    );
}

/// Rewinding to a turn before a compaction brings back what that turn had,
/// and rewinding to one after it keeps the compacted history.
#[tokio::test]
async fn rewind_past_a_compaction_brings_the_older_history_back() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));

    let (tx, _rx) = mpsc::channel(256);
    agent.run_turn(REQUEST, tx).await.expect("turn one");
    work(&mut agent, 6, 2_000);
    let (tx, _rx) = mpsc::channel(256);
    agent.run_turn("second turn", tx).await.expect("turn two");
    work(&mut agent, 6, 2_000);
    let outcome = agent.compact_now().await;
    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );
    let (tx, _rx) = mpsc::channel(256);
    agent.run_turn("third turn", tx).await.expect("turn three");
    let turns: Vec<u64> = agent
        .session()
        .turn_markers()
        .unwrap()
        .iter()
        .map(|marker| marker.turn)
        .collect();
    assert_eq!(turns.len(), 3);
    let compacted = agent.history.len();

    // Back to the start of turn three: the compaction is older, so it holds.
    agent.rewind_to(turns[2]).expect("rewind");
    assert!(history_text(&agent).contains(COMPACT_SUMMARY_HEADING));
    assert!(agent.history.len() < compacted);
    assert!(!history_text(&agent).contains("third turn"));

    // Back to the start of turn two: the compaction is gone with the turn it
    // happened in, and turn one's messages are whole again.
    agent.rewind_to(turns[1]).expect("rewind");
    let text = history_text(&agent);
    assert!(!text.contains(COMPACT_SUMMARY_HEADING), "{text}");
    assert!(!text.contains("second turn"));
    assert_eq!(
        agent.history[1].text(),
        REQUEST,
        "turn one's prompt is a real message again"
    );
    assert!(text.contains("step 0 ") && text.contains("step 5 "));
}

/// A session written before compaction records carried a tail count still
/// loads whole, its note where it was written.
#[tokio::test]
async fn an_old_session_with_a_plain_compaction_note_loads_whole() {
    let tmp = TempDir::new();
    let path = tmp.0.join("old.jsonl");
    let lines = [
        r#"{"timestamp":"2026-06-09T13:45:02Z","cwd":"/tmp/project","version":1}"#,
        r#"{"timestamp":"2026-06-09T13:45:03Z","turn":1,"prompt":"first"}"#,
        r#"{"timestamp":"2026-06-09T13:45:03Z","message":{"role":"user","content":[{"type":"text","text":"first"}]}}"#,
        r#"{"timestamp":"2026-06-09T13:45:04Z","message":{"role":"assistant","content":[{"type":"text","text":"one"}]}}"#,
        r#"{"timestamp":"2026-06-09T13:45:05Z","message":{"role":"system","content":[{"type":"text","text":"[Compacted progress summary]\nold note"}]},"system_note":true}"#,
        r#"{"timestamp":"2026-06-09T13:45:06Z","message":{"role":"user","content":[{"type":"text","text":"second"}]}}"#,
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let session = Session::open_by_id(&tmp.0, "old")
        .unwrap()
        .expect("session");
    let provider = Arc::new(Windowed::new(None));

    let agent = agent_with_session(&tmp, provider, session);

    let texts: Vec<String> = agent.history[1..].iter().map(ChatMessage::text).collect();
    assert_eq!(
        texts,
        [
            "first",
            "one",
            "[Compacted progress summary]\nold note",
            "second"
        ]
    );
}

/// A kill while the compaction record is being written leaves half a line.
/// The session must load (as it was before the pass) and take new records.
#[tokio::test]
async fn a_half_written_compaction_record_leaves_the_session_loadable() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 12, 2_000);
    let whole = agent.session().load_history().unwrap().len();
    agent.compact_now().await;
    let id = agent.session().id.clone();
    let path = agent.session().path().to_path_buf();
    drop(agent);

    // Cut the last record (the compaction note) in half, newline and all.
    let bytes = std::fs::read(&path).unwrap();
    let body = &bytes[..bytes.len() - 1];
    let start = body.iter().rposition(|&b| b == b'\n').unwrap() + 1;
    assert!(
        String::from_utf8_lossy(&body[start..]).contains(COMPACT_SUMMARY_HEADING),
        "the last record is the compaction note"
    );
    std::fs::write(&path, &bytes[..start + (body.len() - start) / 2]).unwrap();

    let session = Session::open_by_id(&tmp.0, &id).unwrap().expect("session");
    let mut resumed = agent_with_session(&tmp, Arc::clone(&provider), session);
    assert_eq!(
        resumed.history.len() - 1,
        whole,
        "everything before the pass"
    );
    assert!(!history_text(&resumed).contains(COMPACT_SUMMARY_HEADING));

    resumed.push(ChatMessage::user("after the crash"));
    let reloaded = resumed.session().load_history().unwrap();
    assert_eq!(reloaded.len(), whole + 1);
    assert_eq!(reloaded.last().unwrap().text(), "after the crash");
}

/// A summary is a paid call. Without its event, `total_cost_usd` and
/// `--max-budget-usd` leave it out.
#[tokio::test]
async fn a_compaction_in_a_turn_reports_what_it_used() {
    let tmp = TempDir::new();
    let provider = Arc::new(Windowed::new(Some(128_000)));
    let mut agent = agent_over(&tmp, Arc::clone(&provider));
    agent.push(ChatMessage::user(REQUEST));
    work(&mut agent, 6, 20_000);
    let before = crate::llm::estimate_history_tokens(agent.history());
    provider.limit.store(before * 6 / 10, Ordering::Relaxed);

    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("carry on", tx).await.expect("recovered");
    assert_eq!(provider.summary_calls(), 1);
    let mut prompts = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Usage { prompt_tokens, .. } = event {
            prompts.push(prompt_tokens);
        }
    }
    assert!(prompts.contains(&SUMMARY_PROMPT), "{prompts:?}");
}

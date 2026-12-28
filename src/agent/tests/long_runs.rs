//! What ends, interrupts or outlasts a long run: the tool breakers across
//! turns, the deadline and the interrupt inside a call, a provider outage,
//! an empty reply, and background work at the finish.

use super::*;

/// A tool that reports failure every time, the way a failing test suite does.
struct FailingTool;

#[async_trait::async_trait]
impl crate::tools::Tool for FailingTool {
    fn name(&self) -> &str {
        "suite"
    }
    fn description(&self) -> &str {
        "Run the suite (test tool; always fails)."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    async fn execute(
        &self,
        _args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        Ok(ToolOutput::error("FAIL: 3 tests failed"))
    }
}

/// A tool that takes a minute and never looks at the cancel handle.
struct SlowTool;

#[async_trait::async_trait]
impl crate::tools::Tool for SlowTool {
    fn name(&self) -> &str {
        "slow"
    }
    fn description(&self) -> &str {
        "Take a minute (test tool)."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    async fn execute(
        &self,
        _args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(ToolOutput::ok("finished"))
    }
}

fn registry_of(tool: Arc<dyn crate::tools::Tool>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(tool);
    registry
}

fn budget_of(total: Duration) -> Option<budget::TimeBudget> {
    Some(budget::TimeBudget::new(
        Instant::now(),
        total,
        budget::DEFAULT_WRAP_UP_AT,
        budget::DEFAULT_FINISH_AT,
    ))
}

/// Every tool call in history has its result, by id.
fn calls_are_paired(history: &[ChatMessage]) -> bool {
    let answered: Vec<String> = history
        .iter()
        .flat_map(|message| message.tool_results())
        .map(|result| result.tool_use_id.clone())
        .collect();
    history
        .iter()
        .flat_map(|message| message.tool_calls())
        .all(|call| answered.contains(&call.id))
}

/// The breaker that ended one cycle of a continuous run ended every later
/// cycle on its first failing command, because nothing reset the count.
#[tokio::test]
async fn a_tripped_tool_breaker_does_not_carry_into_the_next_turn() {
    let tmp = TempDir::new();
    // The trip warns first, so the turn ends one failure after it.
    let trip = crate::agent::dispatch::TOOL_FAILURE_TRIP as usize + 1;
    let mut script: Vec<Vec<ChatChunk>> = (0..trip)
        .map(|_| vec![tool_call_chunk("suite", json!({}))])
        .collect();
    // The next turn: one failing run, then the model moves on.
    script.push(vec![tool_call_chunk("suite", json!({}))]);
    script.push(vec![final_chunk("The suite still fails; here is why.")]);
    let (mut agent, provider) =
        test_agent_in(&tmp, script, Vec::new(), registry_of(Arc::new(FailingTool)));

    let (tx, _rx) = mpsc::channel(256);
    let first = agent.run_turn("make it pass", tx).await.expect("turn ok");
    assert_eq!(
        first,
        DoneReason::CircuitBreaker,
        "a real loop inside one turn still trips"
    );
    assert_eq!(provider.requests.lock().unwrap().len(), trip);

    let (tx, _rx) = mpsc::channel(256);
    let second = agent.run_turn("try again", tx).await.expect("turn ok");
    assert_eq!(
        second,
        DoneReason::Completed,
        "one failing command must not end the turn after the trip"
    );
}

/// `--max-hours` was checked between steps, so a tool that outlived the
/// deadline held the run until it returned.
#[tokio::test]
async fn the_deadline_interrupts_a_tool_call_in_flight() {
    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![vec![tool_call_chunk("slow", json!({}))]],
        Vec::new(),
        registry_of(Arc::new(SlowTool)),
    );
    agent.set_time_budget(budget_of(Duration::from_millis(200)));

    let (tx, _rx) = mpsc::channel(256);
    let started = Instant::now();
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::TimeLimit);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the run outlived its deadline by {:?}",
        started.elapsed()
    );
    assert!(
        calls_are_paired(agent.history()),
        "the interrupted call still has to be answered"
    );
    let results: Vec<&str> = agent
        .history()
        .iter()
        .flat_map(|message| message.tool_results())
        .map(|result| result.content.as_str())
        .collect();
    assert!(
        results
            .last()
            .is_some_and(|last| last.contains("may have run partly or fully")),
        "the model must not be told the call never ran: {results:?}"
    );
}

/// A provider that accepts the request and never answers it.
#[derive(Debug)]
struct SilentProvider;

#[async_trait::async_trait]
impl LlmProvider for SilentProvider {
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
        std::future::pending().await
    }
    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }
    fn label(&self) -> String {
        "silent:test".to_string()
    }
}

/// Ctrl-C and SIGTERM raise the cancel handle. A request the provider had
/// not started answering was awaited with nothing watching it.
#[tokio::test]
async fn an_interrupt_ends_a_model_request_that_has_not_been_answered() {
    let tmp = TempDir::new();
    let mut agent = agent_with(&tmp, Arc::new(SilentProvider), Config::default());
    let cancel = agent.cancel_handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
    });

    let (tx, mut rx) = mpsc::channel(64);
    let reason = tokio::time::timeout(Duration::from_secs(5), agent.run_turn("hi", tx))
        .await
        .expect("the interrupt has to end the pending request")
        .expect("turn ok");
    assert_eq!(reason, DoneReason::Stopped);
    // the wait for the answer that never came is still time spent on the API
    let mut waited = 0;
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Usage { api_ms, .. } = event {
            waited += api_ms;
        }
    }
    assert!(waited >= 100, "{waited}");
}

/// The backoff between retries watched the interrupt and not the clock, so a
/// run could overrun `--max-hours` by a whole `retry_max_secs`.
#[tokio::test]
async fn the_deadline_ends_a_backoff_sleep() {
    let tmp = TempDir::new();
    let provider = Arc::new(FailingProvider {
        calls: Mutex::new(0),
    });
    let mut agent = agent_with(
        &tmp,
        provider,
        Config {
            retry_base_secs: 30,
            retry_max_secs: 30,
            ..Config::default()
        },
    );
    agent.set_time_budget(budget_of(Duration::from_millis(200)));

    let (tx, _rx) = mpsc::channel(64);
    let started = Instant::now();
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::TimeLimit);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the backoff was slept out: {:?}",
        started.elapsed()
    );
}

/// A one-shot run nobody is watching waits a provider outage out, like a
/// continuous one, and is still bounded by the ladder's patience.
#[tokio::test(start_paused = true)]
async fn an_unattended_one_shot_run_waits_a_down_provider_out() {
    let tmp = TempDir::new();
    let provider = Arc::new(FailingProvider {
        calls: Mutex::new(0),
    });
    let mut agent = agent_with(
        &tmp,
        provider.clone(),
        Config {
            continuous: false,
            retry_base_secs: 0,
            retry_max_secs: 0,
            ..Config::default()
        },
    );
    agent.set_unattended(true);

    let started = tokio::time::Instant::now();
    let (tx, _rx) = mpsc::channel(256);
    let reason = agent
        .run_turn("do something", tx)
        .await
        .expect("the turn resolves rather than hanging");
    assert_eq!(reason, DoneReason::CircuitBreaker);
    assert!(
        started.elapsed() > Duration::from_secs(60 * 60),
        "it gave up after {:?}",
        started.elapsed()
    );
    assert!(
        *provider.calls.lock().unwrap() > crate::agent::turn::RETRY_ATTEMPTS + 1,
        "more than the watched turn's budget"
    );
}

/// Provider whose every call is refused the way a bad key is.
#[derive(Debug)]
struct RefusingProvider {
    status: u16,
    calls: Mutex<u32>,
}

#[async_trait::async_trait]
impl LlmProvider for RefusingProvider {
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
        *self.calls.lock().unwrap() += 1;
        Err(crate::llm::ProviderError::http(self.status, "refused").into())
    }
    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }
    fn label(&self) -> String {
        "refusing:test".to_string()
    }
}

/// Waiting is for errors that can fix themselves. A bad key, an unknown model
/// and a bad request end an unattended run on the first answer.
#[tokio::test(start_paused = true)]
async fn an_unattended_run_does_not_wait_on_an_error_that_cannot_fix_itself() {
    for status in [400, 401, 403, 404] {
        let tmp = TempDir::new();
        let provider = Arc::new(RefusingProvider {
            status,
            calls: Mutex::new(0),
        });
        let mut agent = agent_with(&tmp, provider.clone(), Config::default());
        agent.set_unattended(true);

        let (tx, _rx) = mpsc::channel(64);
        let err = agent
            .run_turn("do something", tx)
            .await
            .expect_err("a permanent error fails the turn");
        assert!(format!("{err:#}").contains("refused"), "{err:#}");
        assert_eq!(*provider.calls.lock().unwrap(), 1, "HTTP {status}");
    }
}

/// A headless run ends when the model finishes, and its background work with
/// it. The first finish over a running command is told so; a second is a
/// wait: the run sleeps until the command is over and hands the model its
/// note, as `claude -p` does. Before, the model was told to wait itself and
/// polled with `task_output` and `sleep`, 6 to 17 calls a run.
#[tokio::test]
async fn a_finish_over_running_background_work_waits_for_it() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![final_chunk("Started the build.")],
            vec![final_chunk("Waiting for the build.")],
            vec![final_chunk("The build printed built.")],
        ],
        Vec::new(),
        ToolRegistry::new(),
    );
    agent.set_print(true);
    let id = agent
        .ctx
        .tasks
        .spawn("cargo build", sh("sleep 1; echo built"));

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("build it", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "start, the note, then after the build");
    let note = format!("task #{id} `cargo build`");
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|message| message.role == Role::User && message.text().contains(&note)),
        "the second request names the running task"
    );
    let last = requests[2]
        .messages
        .iter()
        .map(|m| m.text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        last.contains(&format!("[background task #{id} finished (exit 0)]"))
            && last.contains("built"),
        "the second request carries the build's note: {last}"
    );
}

/// The wait is a wait on the run, so stopping the run ends it.
#[tokio::test]
async fn stopping_the_run_ends_the_wait_for_background_work() {
    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![final_chunk("Started the server.")],
            vec![final_chunk("Waiting on it.")],
        ],
        Vec::new(),
        ToolRegistry::new(),
    );
    agent.set_print(true);
    agent.ctx.tasks.spawn("serve", sh("sleep 60"));
    let cancel = agent.cancel_handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    });

    let started = Instant::now();
    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("serve it", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Stopped);
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A background child the way `execute` starts one.
fn sh(script: &str) -> tokio::process::Child {
    use crate::platform::process::ProcessGroupExt;
    crate::platform::shell::tokio_command(script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .own_process_group()
        .spawn()
        .expect("spawn")
}

/// In a chat the agent outlives the turn and so does the command, so a
/// finish over one is ordinary.
#[tokio::test]
async fn a_watched_turn_may_finish_over_background_work() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![vec![final_chunk("Started the build.")]],
        Vec::new(),
        ToolRegistry::new(),
    );
    agent.ctx.tasks.add("cargo build --release");

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("build it", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

/// A resumed session gets its todo list back from the last `todo` write in
/// its history.
#[tokio::test]
async fn a_resumed_session_keeps_its_todo_list() {
    let tmp = TempDir::new();
    let items = json!([
        { "content": "write a.txt", "status": "completed" },
        { "content": "run the slow build", "status": "in_progress" },
    ]);
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tools::todo::TodoTool));
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "todo",
                json!({ "action": "write", "items": items }),
            )],
            vec![final_chunk("Planned.")],
        ],
        Vec::new(),
        registry,
    );
    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("plan it", tx).await.expect("turn ok");
    drop(agent);

    let session = Session::open_latest(&tmp.0)
        .expect("readable")
        .expect("the session just written");
    let resumed = agent_with_session(&tmp, session);
    let todos = resumed.todos();
    assert_eq!(todos.len(), 2, "{todos:?}");
    assert_eq!(todos[1].content, "run the slow build");
    assert_eq!(todos[1].status, crate::tools::todo::TodoStatus::InProgress);
}

fn agent_with_session(tmp: &TempDir, session: Session) -> Agent {
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    Agent::new(
        ScriptedProvider::new(Vec::new()),
        ToolRegistry::new(),
        Config::default(),
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent")
}

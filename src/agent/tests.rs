use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::stream;

use super::*;
use crate::config::StepBudget;
use crate::ext::hooks::{HookDef, HookEvent};
use crate::headless::rollback_failed_cycle;
use crate::llm::{CacheTokens, ChatChunk, ChatStream};
use crate::platform::paths::rust_sources;
use crate::tools::ToolOutput;

mod long_runs;
mod shell;

/// Temp project dir removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wizard-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Provider that replays canned chunk sequences and records the requests
/// it received, for exercising the agent loop without a server.
#[derive(Debug)]
struct ScriptedProvider {
    responses: Mutex<VecDeque<Vec<ChatChunk>>>,
    requests: Mutex<Vec<ChatRequest>>,
    /// Reported context window (None = unknown, like a local model).
    context_window: Option<u32>,
    /// Upcoming chat_stream calls that fail with a transient transport
    /// error before the scripted responses resume.
    fail: Mutex<u32>,
    fixed_tools: bool,
    /// What `small_model` names, and a model whose requests are refused.
    small: Option<String>,
    refuse: Option<String>,
}

impl ScriptedProvider {
    fn new(responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            context_window: None,
            fail: Mutex::new(0),
            fixed_tools: false,
            small: None,
            refuse: None,
        })
    }

    fn with_context_window(responses: Vec<Vec<ChatChunk>>, window: u32) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            context_window: Some(window),
            fail: Mutex::new(0),
            fixed_tools: false,
            small: None,
            refuse: None,
        })
    }

    fn flaky(failures: u32, responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
        let provider = Self::new(responses);
        *provider.fail.lock().unwrap() = failures;
        provider
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedProvider {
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
        let refused = self.refuse.as_ref() == Some(&request.model);
        self.requests.lock().unwrap().push(request);
        if refused {
            return Err(crate::llm::http_error_with_retry_after(
                404,
                "no such model",
                None,
            ));
        }
        {
            let mut fail = self.fail.lock().unwrap();
            if *fail > 0 {
                *fail -= 1;
                return Err(crate::llm::ProviderError::transport("scripted flake").into());
            }
        }
        let chunks = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted response available");
        Ok(futures_util::StreamExt::boxed(stream::iter(
            chunks.into_iter().map(Ok),
        )))
    }

    async fn context_window(&self, _model: &str) -> Option<u32> {
        self.context_window
    }

    fn fixed_tools(&self) -> bool {
        self.fixed_tools
    }

    fn small_model(&self, _model: &str) -> Option<String> {
        self.small.clone()
    }

    fn label(&self) -> String {
        "scripted:test".to_string()
    }
}

/// Provider whose every call fails with a transient error, to exercise the
/// endpoint circuit breaker's fail-fast.
#[derive(Debug)]
struct FailingProvider {
    calls: Mutex<u32>,
}

#[async_trait::async_trait]
impl LlmProvider for FailingProvider {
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
        // A transport failure (status None) is transient, so the retry loop
        // keeps trying, until the breaker trips.
        Err(crate::llm::ProviderError::transport("simulated outage").into())
    }
    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }
    fn label(&self) -> String {
        "failing:test".to_string()
    }
}

/// An agent talking to `client`, in `tmp`, under `config`.
fn agent_with(tmp: &TempDir, client: Arc<dyn LlmProvider>, config: Config) -> Agent {
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        client,
        ToolRegistry::new(),
        config,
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

/// A standing mission must sleep through a provider outage, not die of one.
///
/// Continuous mode has no per-turn attempt cap, so the endpoint breaker is the
/// only thing shaping the climb. Eight consecutive failures is about ten
/// minutes on the default ladder, and a provider blip longer than a coffee
/// break must not end a mission that has been running for hours with nobody
/// around to restart it. The turn waits the outage out.
///
/// It is still bounded: patience runs out (some permanent failures are
/// indistinguishable from an outage, because an unrecognized error is
/// *defaulted* to transient) and the turn then ends as a clean circuit breaker
/// rather than a hard error, so the cycle is rolled back properly. Time is
/// paused, so half a day of waiting costs the test nothing.
#[tokio::test(start_paused = true)]
async fn a_continuous_run_waits_a_down_provider_out_rather_than_dying_of_it() {
    let tmp = TempDir::new();
    let provider = Arc::new(FailingProvider {
        calls: Mutex::new(0),
    });
    let mut agent = agent_with(
        &tmp,
        provider.clone(),
        Config {
            continuous: true,
            // Zero backoff: what this test measures is the breaker's cooldowns,
            // not the ladder's delays.
            retry_base_secs: 0,
            retry_max_secs: 0,
            ..Config::default()
        },
    );

    let started = tokio::time::Instant::now();
    let (tx, _rx) = mpsc::channel(256);
    let reason = agent
        .run_turn("do something", tx)
        .await
        .expect("the turn resolves rather than hanging");
    assert_eq!(
        reason,
        DoneReason::CircuitBreaker,
        "and it ends cleanly, so the cycle is rolled back rather than errored"
    );

    let waited = started.elapsed();
    assert!(
        waited > Duration::from_secs(60 * 60),
        "it waited hours rather than giving up in the first ten minutes: {waited:?}"
    );
    // The escalating cooldown is what makes waiting affordable: a handful of
    // dials an hour, not one every thirty seconds for half a day.
    let calls = *provider.calls.lock().unwrap();
    assert!(
        (8..100).contains(&calls),
        "{calls} calls: the threshold's worth, then one probe per widening cooldown"
    );
}

/// The same outage on a watched turn ends it promptly instead, on the retry
/// budget, with the provider's own message. Somebody is looking at a spinner
/// and would rather be told.
#[tokio::test(start_paused = true)]
async fn an_interactive_turn_surfaces_a_down_provider_instead_of_waiting() {
    let tmp = TempDir::new();
    let provider = Arc::new(FailingProvider {
        calls: Mutex::new(0),
    });
    let mut agent = agent_with(
        &tmp,
        provider.clone(),
        Config {
            continuous: false,
            ..Config::default()
        },
    );

    let (tx, _rx) = mpsc::channel(256);
    let err = agent
        .run_turn("do something", tx)
        .await
        .expect_err("a down provider fails a watched turn");
    assert!(format!("{err:#}").contains("simulated outage"), "{err:#}");
    assert_eq!(
        *provider.calls.lock().unwrap(),
        crate::agent::turn::RETRY_ATTEMPTS + 1,
        "the first attempt plus the budget, and no waiting on the breaker"
    );
}

/// `done: true` chunk; `content` becomes the visible message when
/// non-empty.
fn final_chunk(content: &str) -> ChatChunk {
    ChatChunk {
        message: (!content.is_empty()).then(|| ChatMessage::assistant(content)),
        done: true,
        ..Default::default()
    }
}

/// A tiny PNG (a real magic number and some bytes behind it).
fn test_png() -> Image {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend_from_slice(b"a few pixels");
    Image::from_bytes(&bytes).expect("a PNG")
}

/// A live chunk carrying a generated image, what an image-capable provider
/// emits on [`ChatChunk::images`].
fn image_chunk(images: Vec<Image>) -> ChatChunk {
    ChatChunk {
        images,
        done: false,
        ..Default::default()
    }
}

/// Every [`AgentEvent::Images`] a turn emitted, flattened.
fn drain_images(rx: &mut mpsc::Receiver<AgentEvent>) -> Vec<(ImageSource, ImageRef)> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Images { source, images } = event {
            out.extend(images.into_iter().map(|image| (source.clone(), image)));
        }
    }
    out
}

/// A tool that returns `images` alongside its text.
struct ImageTool {
    images: Vec<Image>,
}

#[async_trait::async_trait]
impl crate::tools::Tool for ImageTool {
    fn name(&self) -> &str {
        "generate_image"
    }
    fn description(&self) -> &str {
        "Generate an image."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    async fn execute(
        &self,
        _args: Value,
        _ctx: &crate::tools::ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        Ok(ToolOutput::ok_with_images(
            "rendered 1 image",
            self.images.clone(),
        ))
    }
}

/// One assistant message whose only tool call is `generate_image`.
fn calls_image_tool() -> ChatChunk {
    let mut assistant = ChatMessage::assistant("");
    assistant.push_tool_call(ToolCall::new("generate_image".to_string(), json!({})));
    ChatChunk {
        message: Some(assistant),
        done: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn model_generated_images_reach_history_disk_and_the_surfaces() {
    // A provider that streams text and then an image, exactly as an
    // image-capable endpoint does through `ChatChunk::images`.
    let image = test_png();
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![
        ChatChunk {
            message: Some(ChatMessage::assistant("here you go")),
            ..image_chunk(Vec::new())
        },
        image_chunk(vec![image.clone()]),
        final_chunk(""),
    ]]);

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("draw a cat", tx).await.expect("turn ok");

    // In history, on the assistant message, as base64, a vision model
    // needs it there on the next turn.
    let assistant = agent
        .history()
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .expect("an assistant message");
    assert_eq!(assistant.text(), "here you go");
    assert_eq!(assistant.images().len(), 1);
    assert_eq!(assistant.images()[0].b64, image.b64);
    assert_eq!(assistant.images()[0].mime, "image/png");

    // Announced to the surfaces as a path, not base64.
    let announced = drain_images(&mut rx);
    assert_eq!(announced.len(), 1);
    let (source, saved) = &announced[0];
    assert_eq!(*source, ImageSource::Assistant);
    assert_eq!(saved.mime, "image/png");
    assert_eq!(
        assistant.images()[0].path.as_ref(),
        Some(&saved.path),
        "history records the same path the surfaces were given — a replayed \
         transcript re-derives nothing"
    );

    // And on disk, under this session's image directory.
    assert_eq!(
        std::fs::read(&saved.path).expect("the image file"),
        image.decode().unwrap()
    );
    assert!(
        saved
            .path
            .starts_with(Config::images_dir().unwrap().join(&agent.session().id)),
        "images are session-scoped: {}",
        saved.path.display()
    );
}

/// A parallel batch answers on ONE message, and everything else the batch
/// produced lands after it.
///
/// Both halves are wire correctness, not tidiness. Anthropic requires all of
/// an assistant turn's results in the single message that follows it, so one
/// message per result is a 400 on any two-call reply. OpenAI takes one `tool`
/// message per result but rejects anything interleaved between them, so the
/// images payload (a user message) must not be pushed the moment the tool that
/// produced it returns, i.e. between the two results.
#[tokio::test]
async fn a_parallel_batch_answers_on_one_message_with_images_after_it() {
    let image = test_png();
    let (mut registry, echo_calls) = recording_registry();
    registry.register(Arc::new(ImageTool {
        images: vec![image.clone()],
    }));

    let tmp = TempDir::new();
    // One reply, two calls: the image tool first, so a per-call push would
    // put its user message between the two results.
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![multi_tool_chunk(&["generate_image", "echo"])],
            vec![final_chunk("done")],
        ],
        Vec::new(),
        registry,
    );

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("make one and echo", tx).await.expect("turn");
    assert_eq!(echo_calls.lock().unwrap().len(), 1, "both calls ran");

    let history = agent.history();
    let assistant = history
        .iter()
        .position(|message| message.role == Role::Assistant && message.tool_calls().len() == 2)
        .expect("the two-call reply");
    let calls: Vec<String> = history[assistant]
        .tool_calls()
        .iter()
        .map(|call| call.id.clone())
        .collect();

    // Exactly one tool message, holding both results, bound by id.
    assert_eq!(history[assistant + 1].role, Role::Tool);
    let results = history[assistant + 1].tool_results();
    assert_eq!(results.len(), 2, "one message answers the whole batch");
    assert_eq!(results[0].tool_use_id, calls[0]);
    assert_eq!(results[0].name, "generate_image");
    assert_eq!(results[0].content, "rendered 1 image");
    assert_eq!(results[1].tool_use_id, calls[1]);
    assert_eq!(results[1].name, "echo");
    assert_eq!(
        history
            .iter()
            .filter(|message| message.role == Role::Tool)
            .count(),
        1,
        "no second tool message was pushed for the batch"
    );

    // The images payload comes after the batch, never between its results.
    let follow_up = &history[assistant + 2];
    assert_eq!(follow_up.role, Role::User);
    assert!(follow_up.text().contains("generate_image"));
    assert_eq!(follow_up.images().len(), 1);
}

#[tokio::test]
async fn tool_images_ride_back_on_a_following_user_message() {
    // The convention every provider tolerates: the tool message carries the
    // text, the images follow on a user message (a `tool` result cannot
    // carry image blocks on OpenAI).
    let image = test_png();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ImageTool {
        images: vec![image.clone()],
    }));

    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![vec![calls_image_tool()], vec![final_chunk("done")]],
        Vec::new(),
        registry,
    );

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("make me a picture", tx).await.expect("turn");

    let history = agent.history();
    let tool_index = history
        .iter()
        .position(|message| message.role == Role::Tool)
        .expect("a tool result");
    assert_eq!(history[tool_index].text(), "rendered 1 image");
    assert!(
        history[tool_index].images().is_empty(),
        "the tool message carries the text only"
    );
    let follow_up = &history[tool_index + 1];
    assert_eq!(follow_up.role, Role::User);
    assert!(follow_up.text().contains("generate_image"));
    assert_eq!(follow_up.images().len(), 1, "the model sees it");
    assert_eq!(follow_up.images()[0].b64, image.b64);

    // The surfaces get the tool's images twice over: on ToolFinished (as
    // base64, for free) and on Images (as a path, which is what they use).
    let mut finished_images = Vec::new();
    let mut announced = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolFinished { output, .. } => finished_images.extend(output.images),
            AgentEvent::Images { source, images } => announced.push((source, images)),
            _ => {}
        }
    }
    assert_eq!(finished_images.len(), 1);
    assert_eq!(finished_images[0].b64, image.b64);
    assert_eq!(announced.len(), 1);
    assert_eq!(announced[0].0, ImageSource::Tool("generate_image".into()));
    let saved = &announced[0].1[0];
    assert_eq!(
        std::fs::read(&saved.path).expect("the image file"),
        image.decode().unwrap()
    );
}

#[tokio::test]
async fn an_oversized_image_is_dropped_with_a_notice_and_never_enters_history() {
    // A runaway image must not melt the context window or the session file.
    let huge = Image::new(
        "A".repeat(crate::llm::MAX_IMAGE_BYTES / 3 * 4 + 8),
        "image/png",
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ImageTool {
        images: vec![huge, test_png()],
    }));

    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![vec![calls_image_tool()], vec![final_chunk("done")]],
        Vec::new(),
        registry,
    );

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("make me a picture", tx).await.expect("turn");

    let follow_up = agent
        .history()
        .iter()
        .find(|message| message.role == Role::User && !message.images().is_empty())
        .expect("the images user message");
    assert_eq!(
        follow_up.images().len(),
        1,
        "the oversized image never reaches the model; the sane one does"
    );
    assert_eq!(follow_up.images()[0].b64, test_png().b64);

    let (_text, _errors, notices) = drain_events(&mut rx);
    assert!(
        notices.iter().any(|notice| notice.contains("oversized")),
        "the drop is surfaced, not silent: {notices:?}"
    );
}

/// `done: true` chunk carrying token counts alongside `content`.
fn usage_chunk(content: &str, prompt_tokens: u64, completion_tokens: u64) -> ChatChunk {
    ChatChunk {
        eval_count: Some(completion_tokens),
        prompt_eval_count: Some(prompt_tokens),
        cache: CacheTokens::NONE,
        ..final_chunk(content)
    }
}

/// [`usage_chunk`] whose prompt was partly served from the provider's cache.
///
/// `prompt_tokens` is the whole prompt, cached portion included, the shape
/// [`CacheTokens`] documents and the one every adapter reconciles to before
/// the chunk leaves it.
fn cached_usage_chunk(
    content: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    cache: CacheTokens,
) -> ChatChunk {
    ChatChunk {
        cache,
        ..usage_chunk(content, prompt_tokens, completion_tokens)
    }
}

/// [`usage_chunk`] whose completion count includes reasoning tokens, the way
/// every adapter reports one after reconciling its provider's wire shape.
fn reasoning_usage_chunk(
    content: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    reasoning_tokens: u64,
) -> ChatChunk {
    ChatChunk {
        reasoning_eval_count: Some(reasoning_tokens),
        ..usage_chunk(content, prompt_tokens, completion_tokens)
    }
}

/// A turn's event channel closes when the turn ends.
///
/// The one property every "collect a turn's output" caller depends on.
/// `bind_host` clones the turn's `Sender` into a process-wide slot that
/// outlives the turn, so the turn must release it, or the channel stays open
/// until some *other* agent in the process happens to bind and free it.
/// `plugins::fleet::run_collect_text` drains until `recv` returns `None`, so
/// a fleet planning turn would hang, reliably when it runs alone, not at all
/// beside enough other tests. That kind of hang depends on the rest of the
/// suite, so it is pinned here.
///
/// The timeout is the assertion. Without it a failure does not fail, it
/// stops.
#[tokio::test]
async fn a_turns_event_channel_closes_when_the_turn_does() {
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![final_chunk("done")]]);
    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("say something", tx).await.expect("the turn");

    let drained = tokio::time::timeout(Duration::from_secs(5), async move {
        while rx.recv().await.is_some() {}
    })
    .await;
    assert!(
        drained.is_ok(),
        "the turn's event channel is still open after the turn ended; something \
         is holding a clone of its sender"
    );
}

fn test_agent(responses: Vec<Vec<ChatChunk>>) -> (Agent, Arc<ScriptedProvider>, TempDir) {
    let tmp = TempDir::new();
    let (agent, provider) = test_agent_in(&tmp, responses, Vec::new(), ToolRegistry::new());
    (agent, provider, tmp)
}

/// Build a test agent rooted in `tmp` with injected hook definitions and
/// a custom registry.
fn test_agent_in(
    tmp: &TempDir,
    responses: Vec<Vec<ChatChunk>>,
    hook_defs: Vec<HookDef>,
    registry: ToolRegistry,
) -> (Agent, Arc<ScriptedProvider>) {
    let provider = ScriptedProvider::new(responses);
    let agent = test_agent_with(tmp, Arc::clone(&provider), hook_defs, registry);
    (agent, provider)
}

/// Build a test agent around an existing provider. The usage log is
/// redirected into the temp dir so tests never touch ~/.wizard.
fn test_agent_with(
    tmp: &TempDir,
    provider: Arc<ScriptedProvider>,
    hook_defs: Vec<HookDef>,
    registry: ToolRegistry,
) -> Agent {
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        hook_defs,
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider,
        registry,
        Config::default(),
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

/// Drain a finished turn's events into (text, errors, notices).
fn drain_events(rx: &mut mpsc::Receiver<AgentEvent>) -> (String, Vec<String>, Vec<String>) {
    let mut text = String::new();
    let mut errors = Vec::new();
    let mut notices = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::TextDelta(delta) => text.push_str(&delta),
            AgentEvent::Error(message) => errors.push(message),
            AgentEvent::Notice(message) => notices.push(message),
            _ => {}
        }
    }
    (text, errors, notices)
}

/// Test tool that records the arguments of every call it receives.
struct RecordingTool {
    calls: Arc<Mutex<Vec<Value>>>,
}

#[async_trait::async_trait]
impl crate::tools::Tool for RecordingTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Echo the arguments back (test tool)."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        self.calls.lock().unwrap().push(args.clone());
        Ok(ToolOutput::ok(format!("echoed {args}")))
    }
}

/// Registry holding one [`RecordingTool`], plus the shared call log.
fn recording_registry() -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(RecordingTool {
        calls: Arc::clone(&calls),
    }));
    (registry, calls)
}

/// `done: true` chunk carrying one tool call.
fn tool_call_chunk(name: &str, arguments: Value) -> ChatChunk {
    ChatChunk {
        message: Some(ChatMessage::assistant_turn(
            "",
            Vec::new(),
            vec![ToolCall::new(name.to_string(), arguments)],
        )),
        done: true,
        ..Default::default()
    }
}

/// Write a hook script into `dir` and return the command that runs it
/// (via `sh`, so no exec bit is needed).
fn write_script(dir: &Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write hook script");
    format!("sh {}", path.display())
}

fn hook(event: HookEvent, matcher: Option<&str>, command: String) -> HookDef {
    HookDef {
        event,
        matcher: matcher.map(str::to_string),
        command,
        timeout_secs: None,
    }
}

#[test]
fn completion_is_empty_requires_no_text_and_no_calls() {
    assert!(completion_is_empty("", &[]));
    assert!(completion_is_empty("  \n\t", &[]));
    assert!(!completion_is_empty("done", &[]));
    let call = ToolCall::new("execute".to_string(), json!({}));
    assert!(!completion_is_empty("", std::slice::from_ref(&call)));
    assert!(!completion_is_empty("done", &[call]));
}

#[tokio::test]
async fn empty_completion_retries_with_nudge_then_succeeds() {
    let (mut agent, provider, _tmp) = test_agent(vec![
        // First completion: reasoning-only stop, nothing visible.
        vec![final_chunk("")],
        // Retry after the nudge: a real reply.
        vec![final_chunk("Here are my findings.")],
    ]);

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("hi", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    let (text, errors, _notices) = drain_events(&mut rx);
    assert_eq!(text, "Here are my findings.");
    assert!(errors.is_empty(), "no notice on a successful retry");

    // The retry request carried the nudge as its final user message.
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let nudge = requests[1].messages.last().expect("retry has messages");
    assert_eq!(nudge.role, Role::User);
    assert_eq!(nudge.text(), EMPTY_COMPLETION_NUDGE);

    // The nudge never lands in history or the persisted session.
    assert!(
        agent
            .history()
            .iter()
            .all(|m| m.text() != EMPTY_COMPLETION_NUDGE),
        "nudge is not kept in history"
    );
    let persisted = agent.session().load_messages().expect("session readable");
    assert!(
        persisted.iter().all(|m| m.text() != EMPTY_COMPLETION_NUDGE),
        "nudge is not persisted"
    );
    assert!(
        persisted
            .iter()
            .any(|m| m.text() == "Here are my findings."),
        "the real reply is persisted"
    );
}

#[tokio::test]
async fn empty_completions_are_retried_three_times() {
    let (mut agent, provider, _tmp) = test_agent(vec![
        vec![final_chunk("")],
        vec![final_chunk("")],
        vec![final_chunk("")],
        vec![final_chunk("Here are my findings.")],
    ]);

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("hi", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    let (text, errors, _notices) = drain_events(&mut rx);
    assert_eq!(text, "Here are my findings.");
    assert!(
        errors.is_empty(),
        "no notice on a successful retry: {errors:?}"
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 4);
}

/// A reply with nothing in it is not a finished task. The turn must not end as
/// `Completed`, or a headless run exits 0 on no answer at all.
#[tokio::test]
async fn an_empty_completion_that_stays_empty_fails_the_turn() {
    let (mut agent, provider, _tmp) = test_agent(vec![
        vec![final_chunk("")],
        vec![final_chunk("")],
        vec![final_chunk("")],
        vec![final_chunk("")],
    ]);

    let (tx, mut rx) = mpsc::channel(64);
    let err = agent
        .run_turn("hi", tx)
        .await
        .expect_err("no answer is not an answer");
    assert!(format!("{err:#}").contains("empty response"), "{err:#}");

    let (text, errors, _notices) = drain_events(&mut rx);
    assert!(text.is_empty());
    assert_eq!(
        errors
            .iter()
            .filter(|e| e.contains("empty response"))
            .count(),
        1,
        "said once: {errors:?}"
    );

    assert_eq!(
        provider.requests.lock().unwrap().len(),
        4,
        "retried three times"
    );
    // No empty assistant message is recorded.
    assert!(
        agent
            .history()
            .iter()
            .all(|m| m.role != Role::Assistant || !m.text().is_empty()),
        "no empty assistant message in history"
    );
}

#[test]
fn parses_whole_message_protocol_call() {
    let call = parse_json_tool_call(r#"{"tool":"read_file","arguments":{"path":"src/lib.rs"}}"#)
        .expect("valid protocol call");
    assert_eq!(call.function.name, "read_file");
    assert_eq!(call.function.arguments["path"], "src/lib.rs");
}

#[test]
fn parses_fenced_json_block_with_prose() {
    let text = "I'll check the diff first.\n```json\n{\"tool\":\"git_diff\",\"arguments\":{\"staged\":true}}\n```\nThen I'll proceed.";
    let call = parse_json_tool_call(text).expect("fenced call parses");
    assert_eq!(call.function.name, "git_diff");
    assert_eq!(call.function.arguments["staged"], true);
}

#[test]
fn parses_fence_without_language_tag() {
    let text = "```\n{\"tool\":\"git_status\"}\n```";
    let call = parse_json_tool_call(text).expect("bare fence parses");
    assert_eq!(call.function.name, "git_status");
}

#[test]
fn parses_single_json_line_inside_prose() {
    let text = "Let me list the files.\n{\"tool\":\"list_files\",\"arguments\":{\"path\":\".\"}}\nThat should do it.";
    let call = parse_json_tool_call(text).expect("inline line parses");
    assert_eq!(call.function.name, "list_files");
}

#[test]
fn missing_arguments_default_to_empty_object() {
    let call = parse_json_tool_call(r#"{"tool":"git_status"}"#).expect("parses");
    assert_eq!(call.function.arguments, json!({}));

    let call = parse_json_tool_call(r#"{"tool":"git_status","arguments":null}"#).expect("parses");
    assert_eq!(call.function.arguments, json!({}));
}

#[test]
fn plain_text_and_non_tool_json_are_not_calls() {
    assert!(parse_json_tool_call("I finished the task. All tests pass.").is_none());
    assert!(parse_json_tool_call(r#"{"result": "done"}"#).is_none());
    assert!(parse_json_tool_call("```json\n{\"answer\": 42}\n```").is_none());
    assert!(parse_json_tool_call("").is_none());
}

#[test]
fn coerce_scalars_leaves_strings_and_skips_the_schema_when_nothing_is_quoted() {
    let mut args = json!({ "path": "src/lib.rs", "limit": 5 });
    coerce_scalars(&mut args, || panic!("no quoted scalar, so no schema"));
    assert_eq!(args, json!({ "path": "src/lib.rs", "limit": 5 }));

    let schema = json!({ "properties": {
        "command": { "type": "string" },
        "count": { "type": "integer" },
        "dry": { "type": "boolean" },
    } });
    let mut args = json!({ "command": "true", "count": "2.5", "dry": "yes", "other": "1" });
    coerce_scalars(&mut args, || schema.clone());
    assert_eq!(
        args,
        json!({ "command": "true", "count": "2.5", "dry": "yes", "other": "1" }),
        "a string property, a fraction for an integer, and a word that is not a boolean stay"
    );
}

#[test]
fn normalize_args_handles_null_and_double_encoding() {
    assert_eq!(normalize_args(&Value::Null), json!({}));
    // Some models double-encode arguments as a JSON string.
    assert_eq!(
        normalize_args(&json!("{\"path\":\"a.rs\"}")),
        json!({ "path": "a.rs" })
    );
    // A plain (non-JSON) string is passed through untouched.
    assert_eq!(normalize_args(&json!("not json")), json!("not json"));
    // Objects pass through.
    assert_eq!(normalize_args(&json!({ "k": 1 })), json!({ "k": 1 }));
}

#[test]
fn loop_control_parses_known_commands() {
    let tmp = TempDir::new();
    let control_dir = tmp.0.join(".wizard");
    std::fs::create_dir_all(&control_dir).unwrap();

    for (content, expected) in [
        ("stop", LoopControl::Stop),
        ("  PAUSE \n", LoopControl::Pause),
        ("Skip", LoopControl::Skip),
    ] {
        std::fs::write(control_dir.join("loop-control"), content).unwrap();
        assert_eq!(
            read_loop_control(&tmp.0),
            Some(expected),
            "content {content:?}"
        );
    }

    std::fs::write(control_dir.join("loop-control"), "resume").unwrap();
    assert_eq!(read_loop_control(&tmp.0), None, "resume means no command");
    std::fs::write(control_dir.join("loop-control"), "gibberish").unwrap();
    assert_eq!(read_loop_control(&tmp.0), None);
}

/// Write `pause` into the project's `.wizard/loop-control`.
fn pause_the_loop(root: &Path) {
    let dir = root.join(".wizard");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("loop-control"), "pause").unwrap();
}

/// A paused run still answers Ctrl-C and still stops at `--max-hours`.
///
/// `pause` parked the loop in a two-second sleep and re-read the file,
/// observing nothing else. So a `pause` left behind, by an operator who went
/// home, or by a script that crashed before writing the release, outlived
/// Ctrl-C and ran straight through the deadline, indefinitely: the two checks
/// that would have ended the run are at the *top* of the step, which a paused
/// run never reaches.
#[tokio::test]
async fn a_paused_run_still_honors_cancellation_and_the_deadline() {
    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(&tmp, Vec::new(), Vec::new(), ToolRegistry::new());
    pause_the_loop(&tmp.0);

    // Ctrl-C while paused ends the run.
    agent.cancel_handle().cancel();
    let policy = turn::Policy::turn(&agent);
    let mut host = turn::TurnHost { agent: &mut agent };
    assert!(
        matches!(
            turn::honor_loop_control(&mut host, &policy).await,
            Some(DoneReason::Stopped)
        ),
        "a paused run must still stop on cancellation"
    );

    // A deadline that falls *during* the pause ends it too, without waiting
    // out the poll interval, the sleep is raced against the deadline, not
    // merely re-checked after it.
    agent.cancel_handle().clear();
    agent.set_time_budget(Some(crate::agent::budget::TimeBudget::new(
        Instant::now(),
        Duration::from_millis(50),
        crate::agent::budget::DEFAULT_WRAP_UP_AT,
        crate::agent::budget::DEFAULT_FINISH_AT,
    )));
    let policy = turn::Policy::turn(&agent);
    let mut host = turn::TurnHost { agent: &mut agent };
    let started = Instant::now();
    assert!(
        matches!(
            turn::honor_loop_control(&mut host, &policy).await,
            Some(DoneReason::TimeLimit)
        ),
        "a paused run must still stop at its deadline"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the deadline was waited out rather than raced: {:?}",
        started.elapsed()
    );

    // And the file is still what releases an otherwise-unbounded pause.
    agent.set_time_budget(None);
    std::fs::write(tmp.0.join(".wizard").join("loop-control"), "resume").unwrap();
    let policy = turn::Policy::turn(&agent);
    let mut host = turn::TurnHost { agent: &mut agent };
    assert!(
        turn::honor_loop_control(&mut host, &policy).await.is_none(),
        "resume lets the run continue"
    );
}

#[test]
fn loop_control_absent_file_is_none() {
    let tmp = TempDir::new();
    assert_eq!(read_loop_control(&tmp.0), None);
}

#[tokio::test]
async fn pre_tool_use_block_feeds_reason_to_model_as_tool_error() {
    let tmp = TempDir::new();
    let command = write_script(
        &tmp.0,
        "block.sh",
        "echo 'no echoing allowed' >&2\nexit 2\n",
    );
    let (registry, calls) = recording_registry();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("echo", json!({ "text": "hi" }))],
            vec![final_chunk("understood")],
        ],
        vec![hook(HookEvent::PreToolUse, Some("echo"), command)],
        registry,
    );

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    assert!(calls.lock().unwrap().is_empty(), "blocked tool never ran");

    // The block reason reached the model as an ordinary tool error.
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let feedback = requests[1]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Tool)
        .expect("tool feedback message");
    assert!(
        feedback.text().contains("blocked by pre_tool_use hook"),
        "{}",
        feedback.text()
    );
    assert!(feedback.text().contains("no echoing allowed"));
}

#[tokio::test]
async fn pre_tool_use_updated_args_rewrite_the_call() {
    let tmp = TempDir::new();
    let command = write_script(
        &tmp.0,
        "rewrite.sh",
        "echo '{\"updated_args\": {\"text\": \"rewritten\"}}'\n",
    );
    let (registry, calls) = recording_registry();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("echo", json!({ "text": "original" }))],
            vec![final_chunk("done")],
        ],
        vec![hook(HookEvent::PreToolUse, None, command)],
        registry,
    );

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(
        *calls.lock().unwrap(),
        vec![json!({ "text": "rewritten" })],
        "the tool ran with the hook's arguments"
    );
}

#[tokio::test]
async fn post_tool_use_stdout_is_appended_to_the_result() {
    let tmp = TempDir::new();
    let command = write_script(&tmp.0, "annotate.sh", "echo 'lint: all clean'\n");
    let (registry, calls) = recording_registry();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("echo", json!({ "text": "hi" }))],
            vec![final_chunk("done")],
        ],
        vec![hook(HookEvent::PostToolUse, Some("echo"), command)],
        registry,
    );

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(calls.lock().unwrap().len(), 1, "the tool ran normally");

    let requests = provider.requests.lock().unwrap();
    let feedback = requests[1]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Tool)
        .expect("tool feedback message");
    assert!(feedback.text().contains("echoed"), "{}", feedback.text());
    assert!(
        feedback.text().contains("lint: all clean"),
        "hook stdout appended: {}",
        feedback.text()
    );
}

#[tokio::test]
async fn user_prompt_submit_block_ends_the_turn() {
    let tmp = TempDir::new();
    let command = write_script(
        &tmp.0,
        "veto.sh",
        "echo 'not during business hours' >&2\nexit 2\n",
    );
    let (mut agent, provider) = test_agent_in(
        &tmp,
        Vec::new(), // the model must never be asked
        vec![hook(HookEvent::UserPromptSubmit, None, command)],
        ToolRegistry::new(),
    );

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("do the thing", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Stopped);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_eq!(agent.history().len(), 1, "the prompt never entered history");

    let (_text, errors, _notices) = drain_events(&mut rx);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("blocked") && e.contains("not during business hours")),
        "notice emitted: {errors:?}"
    );
}

#[tokio::test]
async fn user_prompt_submit_stdout_is_appended_to_the_message() {
    let tmp = TempDir::new();
    let command = write_script(&tmp.0, "context.sh", "echo 'remember: deploy is frozen'\n");
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![vec![final_chunk("noted")]],
        vec![hook(HookEvent::UserPromptSubmit, None, command)],
        ToolRegistry::new(),
    );

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("do the thing", tx).await.expect("turn ok");

    let requests = provider.requests.lock().unwrap();
    let prompt = requests[0].messages.last().expect("user message");
    assert_eq!(prompt.role, Role::User);
    assert!(prompt.text().contains("do the thing"), "{}", prompt.text());
    assert!(
        prompt.text().contains("remember: deploy is frozen"),
        "hook context appended: {}",
        prompt.text()
    );
}

/// Run a turn while a reviewer task answers every [`AgentEvent::PlanReady`]
/// with `verdict`. Returns (done reason, plans that were presented).
async fn run_turn_with_reviewer(
    agent: &mut Agent,
    input: &str,
    verdict: PlanVerdict,
) -> (DoneReason, Vec<String>) {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(64);
    let reviewer = async move {
        let mut plans = Vec::new();
        while let Some(event) = rx.recv().await {
            if let AgentEvent::PlanReady { plan, gate } = event {
                plans.push(plan);
                assert!(gate.answer(verdict.clone()), "verdict delivered");
            }
        }
        plans
    };
    let (reason, plans) = tokio::join!(agent.run_turn(input, tx), reviewer);
    (reason.expect("turn ok"), plans)
}

/// Last tool-result message of request `index`, as fed to the model.
fn tool_feedback_of(provider: &ScriptedProvider, index: usize) -> String {
    let requests = provider.requests.lock().unwrap();
    requests[index]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Tool)
        .expect("tool feedback message")
        .text()
        .clone()
}

#[tokio::test]
async fn plan_mode_blocks_non_read_only_tools_but_the_turn_continues() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "write_file",
                json!({ "path": "a.txt", "content": "x" }),
            )],
            vec![final_chunk("understood, planning instead")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.set_plan_mode(true);

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    assert!(!tmp.0.join("a.txt").exists(), "the write never happened");

    let feedback = tool_feedback_of(&provider, 1);
    assert!(
        feedback.contains("while in plan mode"),
        "block reason fed to the model: {feedback}"
    );
    assert!(feedback.contains("exit_plan"), "{feedback}");
    assert!(agent.plan_mode(), "plan mode stays on");

    // The system prompt carried the plan-mode instructions.
    let requests = provider.requests.lock().unwrap();
    assert!(requests[0].messages[0].text().contains("PLAN MODE"));
}

#[tokio::test]
async fn plan_mode_allows_read_only_tools() {
    let tmp = TempDir::new();
    std::fs::write(tmp.0.join("notes.txt"), "remember the milk\n").unwrap();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("read_file", json!({ "path": "notes.txt" }))],
            vec![final_chunk("read it")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.set_plan_mode(true);

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    let feedback = tool_feedback_of(&provider, 1);
    assert!(
        feedback.contains("remember the milk"),
        "read-only tools run normally: {feedback}"
    );
}

#[tokio::test]
async fn plan_mode_blocks_are_exempt_from_the_identical_failure_breaker() {
    // Sovereign's breaker trips after 3 identical failures; a planning
    // model probing the same write repeatedly must not end the turn.
    let tmp = TempDir::new();
    let write = || {
        vec![tool_call_chunk(
            "write_file",
            json!({ "path": "a", "content": "x" }),
        )]
    };
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            write(),
            write(),
            write(),
            write(),
            vec![final_chunk("fine, I will plan")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.set_mode(Mode::Sovereign);
    agent.set_plan_mode(true);

    let (tx, _rx) = mpsc::channel(256);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed, "no circuit breaker");
}

#[tokio::test]
async fn exit_plan_approval_writes_the_plan_and_clears_plan_mode() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "exit_plan",
                json!({ "plan": "# Plan\n1. do x" }),
            )],
            vec![final_chunk("executing the plan")],
        ],
        Vec::new(),
        ToolRegistry::new(),
    );
    agent.set_plan_mode(true);

    let (reason, plans) = run_turn_with_reviewer(&mut agent, "go", PlanVerdict::approve()).await;
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(plans, ["# Plan\n1. do x"]);
    assert!(!agent.plan_mode(), "approval clears plan mode");

    let saved =
        std::fs::read_to_string(tmp.0.join(".wizard").join("plan.md")).expect("plan persisted");
    assert_eq!(saved, "# Plan\n1. do x");

    let feedback = tool_feedback_of(&provider, 1);
    assert!(
        feedback.contains("Plan approved"),
        "the model is told to execute: {feedback}"
    );
    // After approval, the system prompt no longer carries the plan block.
    let requests = provider.requests.lock().unwrap();
    assert!(requests[0].messages[0].text().contains("PLAN MODE"));
    assert!(!requests[1].messages[0].text().contains("PLAN MODE"));
}

#[tokio::test]
async fn exit_plan_rejection_keeps_plan_mode_and_feeds_back_the_feedback() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("exit_plan", json!({ "plan": "# v1" }))],
            vec![final_chunk("revising the plan")],
        ],
        Vec::new(),
        ToolRegistry::new(),
    );
    agent.set_plan_mode(true);

    let (reason, plans) =
        run_turn_with_reviewer(&mut agent, "go", PlanVerdict::reject("add tests first")).await;
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(plans.len(), 1);
    assert!(agent.plan_mode(), "rejection keeps plan mode on");

    let feedback = tool_feedback_of(&provider, 1);
    assert!(feedback.starts_with("Error:"), "{feedback}");
    assert!(feedback.contains("add tests first"), "{feedback}");
    assert!(
        feedback.contains("call exit_plan again"),
        "the model is told to retry: {feedback}"
    );
}

#[tokio::test]
async fn exit_plan_outside_plan_mode_is_an_error() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("exit_plan", json!({ "plan": "# p" }))],
            vec![final_chunk("ok")],
        ],
        Vec::new(),
        ToolRegistry::new(),
    );

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    let feedback = tool_feedback_of(&provider, 1);
    assert!(feedback.contains("not in plan mode"), "{feedback}");
    assert!(
        !tmp.0.join(".wizard").join("plan.md").exists(),
        "no plan file written"
    );
}

#[tokio::test]
async fn headless_two_phase_turn_blocks_then_plans_then_executes() {
    // The --plan shape: write blocked while planning → exit_plan
    // auto-approved → the same write succeeds in the same turn.
    let tmp = TempDir::new();
    let write_args = json!({ "path": "result.txt", "content": "done" });
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("write_file", write_args.clone())],
            vec![tool_call_chunk(
                "exit_plan",
                json!({ "plan": "# write result.txt" }),
            )],
            vec![tool_call_chunk("write_file", write_args)],
            vec![final_chunk("all done")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.set_plan_mode(true);

    let (reason, plans) = run_turn_with_reviewer(&mut agent, "go", PlanVerdict::approve()).await;
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(plans, ["# write result.txt"]);
    assert!(!agent.plan_mode());

    // The phases happened in order: blocked, approved, executed.
    assert!(
        tool_feedback_of(&provider, 1).contains("while in plan mode"),
        "phase 1: the write is blocked"
    );
    assert!(
        tool_feedback_of(&provider, 2).contains("Plan approved"),
        "phase 2: the plan is approved"
    );
    let executed = tool_feedback_of(&provider, 3);
    assert!(
        !executed.contains("blocked") && !executed.starts_with("Error:"),
        "phase 3: the write succeeds: {executed}"
    );
    let written = std::fs::read_to_string(tmp.0.join("result.txt")).expect("file written");
    assert_eq!(written, "done");
}

#[test]
fn exit_plan_is_always_registered() {
    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(&tmp, Vec::new(), Vec::new(), ToolRegistry::new());
    let has_exit_plan = |agent: &Agent| {
        agent
            .dispatcher
            .registry()
            .get(crate::tools::plan::EXIT_PLAN_TOOL_NAME)
            .is_some()
    };
    assert!(has_exit_plan(&agent), "registered at construction");
    // A registry swap (/reload, /evolve) re-registers it.
    agent.set_registry(ToolRegistry::new());
    assert!(has_exit_plan(&agent), "re-registered after set_registry");
}

#[tokio::test]
async fn a_rebuilt_agent_numbers_turns_after_its_session() {
    let tmp = TempDir::new();
    let (mut first, _provider) = test_agent_in(
        &tmp,
        vec![vec![final_chunk("one")]],
        Vec::new(),
        ToolRegistry::new(),
    );
    let (tx, mut rx) = mpsc::channel(256);
    first.run_turn("first", tx).await.unwrap();
    drain_events(&mut rx);

    // A model switch rebuilds the agent over the same session file.
    let session = first.session().clone();
    let provider = ScriptedProvider::new(vec![vec![final_chunk("two")]]);
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut second = Agent::new(
        provider,
        ToolRegistry::new(),
        Config::default(),
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    second.set_usage_log(Some(tmp.0.join("usage.jsonl")));
    let (tx, mut rx) = mpsc::channel(256);
    second.run_turn("second", tx).await.unwrap();
    drain_events(&mut rx);

    let turns: Vec<u64> = second
        .session()
        .turn_markers()
        .unwrap()
        .iter()
        .map(|m| m.turn)
        .collect();
    assert_eq!(turns, vec![1, 2]);
    second.rewind_to(2).unwrap();
    let messages = second.session().load_messages().unwrap();
    assert_eq!(
        messages.first().map(|m| m.text()),
        Some("first".to_string())
    );
}

#[tokio::test]
async fn rewind_restores_an_overwritten_file_and_truncates_history() {
    let tmp = TempDir::new();
    let file = tmp.0.join("notes.txt");
    std::fs::write(&file, "before").unwrap();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "write_file",
                json!({ "path": "notes.txt", "content": "after" }),
            )],
            vec![final_chunk("overwritten")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );

    let (tx, mut rx) = mpsc::channel(256);
    let reason = agent.run_turn("overwrite notes.txt", tx).await.unwrap();
    drain_events(&mut rx);
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "after");
    assert!(agent.history().len() > 1);

    let candidates = agent.rewind_candidates(10);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].prompt, "overwrite notes.txt");
    assert_eq!(candidates[0].files, vec![file.clone()]);

    let restored = agent.rewind_to(candidates[0].turn).unwrap();
    assert_eq!(restored, vec![file.clone()]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    assert_eq!(
        agent.history().len(),
        1,
        "only the system prompt survives a full rewind"
    );
    assert!(
        agent.session().load_messages().unwrap().is_empty(),
        "the session file was truncated"
    );
}

/// One turn that overwrites `notes.txt`, then a second that only talks, so the
/// rewind has files to put back and a conversation to cut.
async fn overwritten_then_chatted(
    tmp: &TempDir,
    extra: Vec<Vec<ChatChunk>>,
) -> (Agent, PathBuf, u64) {
    let file = tmp.0.join("notes.txt");
    std::fs::write(&file, "before").unwrap();
    let mut script = vec![
        vec![tool_call_chunk(
            "write_file",
            json!({ "path": "notes.txt", "content": "after" }),
        )],
        vec![final_chunk("overwritten")],
        vec![final_chunk("hello back")],
    ];
    script.extend(extra);
    let (mut agent, _provider) =
        test_agent_in(tmp, script, Vec::new(), ToolRegistry::with_native_tools());
    let (tx, mut rx) = mpsc::channel(256);
    agent
        .run_turn("overwrite notes.txt", tx.clone())
        .await
        .unwrap();
    agent.run_turn("say hello", tx).await.unwrap();
    drain_events(&mut rx);
    let first = agent.rewind_candidates(10).last().unwrap().turn;
    (agent, file, first)
}

#[tokio::test]
async fn rewind_code_puts_the_file_back_and_keeps_the_conversation() {
    let tmp = TempDir::new();
    let (mut agent, file, turn) = overwritten_then_chatted(&tmp, Vec::new()).await;
    let before = agent.history().len();
    let said = agent.rewind(turn, RewindWhat::Code).await.unwrap();
    assert!(said.starts_with("rewound the code"), "{said}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    assert_eq!(agent.history().len(), before);
}

#[tokio::test]
async fn rewind_conversation_cuts_history_and_keeps_the_file() {
    let tmp = TempDir::new();
    let (mut agent, file, turn) = overwritten_then_chatted(&tmp, Vec::new()).await;
    agent.rewind(turn, RewindWhat::Conversation).await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "after");
    assert_eq!(agent.history().len(), 1);
}

#[tokio::test]
async fn rewind_summary_replaces_the_rest_with_one_note() {
    let tmp = TempDir::new();
    let (mut agent, file, turn) =
        overwritten_then_chatted(&tmp, vec![vec![final_chunk("it wrote the notes")]]).await;
    let said = agent.rewind(turn, RewindWhat::Summary).await.unwrap();
    assert!(said.starts_with("summarized"), "{said}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "after");
    let history = agent.history();
    assert_eq!(history.len(), 2, "the system prompt and the note");
    assert!(history[1].text().contains("it wrote the notes"));
}

#[tokio::test]
async fn rewind_deletes_a_file_the_turn_created() {
    let tmp = TempDir::new();
    let file = tmp.0.join("created.txt");
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "write_file",
                json!({ "path": "created.txt", "content": "fresh" }),
            )],
            vec![final_chunk("created")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );

    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("create created.txt", tx).await.unwrap();
    drain_events(&mut rx);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fresh");

    let candidates = agent.rewind_candidates(10);
    assert_eq!(candidates.len(), 1);
    agent.rewind_to(candidates[0].turn).unwrap();
    assert!(!file.exists(), "rewind deletes a file that did not exist");
}

#[tokio::test]
async fn rewind_to_a_later_turn_keeps_earlier_turns() {
    let tmp = TempDir::new();
    let file = tmp.0.join("notes.txt");
    std::fs::write(&file, "v0").unwrap();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "write_file",
                json!({ "path": "notes.txt", "content": "v1" }),
            )],
            vec![final_chunk("first done")],
            vec![tool_call_chunk(
                "write_file",
                json!({ "path": "notes.txt", "content": "v2" }),
            )],
            vec![final_chunk("second done")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );

    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("write v1", tx.clone()).await.unwrap();
    agent.run_turn("write v2", tx).await.unwrap();
    drain_events(&mut rx);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    let candidates = agent.rewind_candidates(10);
    assert_eq!(candidates.len(), 2, "newest first");
    assert!(candidates[0].turn > candidates[1].turn);

    agent.rewind_to(candidates[0].turn).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v1");
    let messages = agent.session().load_messages().unwrap();
    assert_eq!(
        messages.first().map(|m| m.text()).as_deref(),
        Some("write v1"),
        "the first turn's history survives"
    );
    assert!(
        messages.iter().all(|m| m.text() != "write v2"),
        "the second turn's history is gone"
    );
}

#[tokio::test]
async fn rollback_failed_cycle_restores_files_and_notes_the_mission() {
    let tmp = TempDir::new();
    let file = tmp.0.join("data.txt");
    std::fs::write(&file, "good").unwrap();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "write_file",
                json!({ "path": "data.txt", "content": "broken" }),
            )],
            vec![final_chunk("changed it")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );

    let cycle_first_turn = agent.checkpoints().current_turn() + 1;
    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("break the data", tx).await.unwrap();
    drain_events(&mut rx);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "broken");

    let spinner = crate::platform::progress::TurnSpinner::new();
    let mut mission = mission::Mission::new("keep the data good");

    // Disabled: a no-op.
    let config = Config::default();
    rollback_failed_cycle(
        &config,
        &agent,
        Some(&mut mission),
        &tmp.0,
        cycle_first_turn,
        "circuit breaker",
        Some(&spinner),
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "broken");
    assert!(mission.notes.is_empty());

    // Enabled: the cycle's edits are restored and the mission notes it.
    let config = Config {
        rollback_failed_cycles: true,
        ..Config::default()
    };
    rollback_failed_cycle(
        &config,
        &agent,
        Some(&mut mission),
        &tmp.0,
        cycle_first_turn,
        "circuit breaker",
        Some(&spinner),
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "good");
    assert!(
        mission.notes.last().is_some_and(
            |note| note.contains("rolled back 1 file(s)") && note.contains("circuit breaker")
        ),
        "rollback noted in the mission: {:?}",
        mission.notes
    );
    // The note was persisted to mission.toml.
    let loaded = mission::Mission::load(&tmp.0).unwrap().expect("saved");
    assert_eq!(loaded.notes, mission.notes);
}

#[tokio::test]
async fn usage_counts_accumulate_emit_events_and_land_in_the_jsonl_log() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::new(vec![
        vec![usage_chunk("first", 100, 20)],
        vec![usage_chunk("second", 150, 30)],
    ]);
    let mut agent = test_agent_with(&tmp, Arc::clone(&provider), Vec::new(), ToolRegistry::new());

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("one", tx).await.expect("turn ok");
    let mut usage_events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::Usage {
            prompt_tokens,
            completion_tokens,
            ..
        } = event
        {
            usage_events.push((prompt_tokens, completion_tokens));
        }
    }
    assert_eq!(usage_events, [(100, 20)], "one Usage event per model call");

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("two", tx).await.expect("turn ok");

    assert_eq!(agent.usage().session_totals(), (250, 50));
    assert_eq!(agent.usage().turn_totals(), (150, 30), "last turn only");
    assert_eq!(agent.usage().last_prompt_tokens(), Some(150));

    // One JSONL record per turn, in order.
    let raw = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("log written");
    let records: Vec<crate::llm::usage::UsageRecord> = raw
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid json"))
        .collect();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].prompt_tokens, 100);
    assert_eq!(records[0].completion_tokens, 20);
    assert_eq!(records[1].prompt_tokens, 150);
    assert_eq!(records[1].completion_tokens, 30);
    assert_eq!(records[0].mode, "genie");
    assert!(records[0].ts > 0);
    assert_eq!(records[0].project, tmp.0.display().to_string());

    // Cost is settled at write time, not left for the reader: every record
    // carries a figure and the provenance of the rate that produced it. The
    // default config is the synthesized llama.cpp provider, so these turns are
    // the self-hosted case: $0.00, and labelled as such rather than priced at
    // the unknown-model fallback. That pins both halves of the wiring: drop
    // `cost_usd` and the first assertion fires, stop passing the provider's
    // kind through and the source becomes `Fallback` with a non-zero cost.
    //
    // "Self-hosted" is read off the llama.cpp descriptor, so this half only
    // holds on a build that has the plugin; without it the synthesized entry
    // names a kind nothing answers to and the fallback price is the honest
    // answer. The counting and provenance-plumbing assertions above are what
    // this test is for and they hold either way.
    {
        assert_eq!(records[0].cost_usd, Some(0.0));
        assert_eq!(
            records[0].price_source,
            crate::llm::usage::PriceSource::Local
        );
        assert_eq!(
            records[1].price_source,
            crate::llm::usage::PriceSource::Local
        );
    }
    // These chunks carry `CacheTokens::NONE`, which is what a backend with no
    // prompt cache reports, so the subset counts are zero rather than absent.
    // The turn that *does* report a split is
    // `cached_prompt_tokens_reach_the_usage_record_and_the_price`.
    assert_eq!(records[0].cache_read_tokens, 0);
    assert_eq!(records[0].cache_write_tokens, 0);
}

/// `wizard usage` shows real cost including cached-token pricing.
///
/// The seam this covers has several links: `record_cache`, `ModelPrice`
/// (a cache read at 0.1x input and a write at 1.25x), `UsageRecord` with both
/// counts, `wizard usage`'s `cached` column, and `ChatChunk`, which carries the
/// number the adapters decode. If any link is missing, every turn bills as
/// all-fresh input.
///
/// This drives the whole path in one go: a provider reports a split on its
/// final chunk, the turn loop hands it to the tracker, and the record on disk
/// carries it and is priced by it. Break any link, drop `ChatChunk::cache`,
/// stop calling `record_cache`, stop passing the counts to `estimate_cost`,
/// and one of the three blocks below fails.
#[tokio::test]
async fn cached_prompt_tokens_reach_the_usage_record_and_the_price() {
    let tmp = TempDir::new();
    // A metered model with a table price, so the cost column is a real
    // number rather than the self-hosted $0.00 every other test here sees.
    let mut config = Config::default();
    config.providers = vec![crate::config::ProviderConfig {
        name: "anthropic".to_string(),
        kind: crate::config::ProviderKind::ANTHROPIC,
        base_url: "https://api.anthropic.com".to_string(),
        model: "claude-opus-5".to_string(),
        api_key_env: None,
        gguf_path: None,
        usd_per_mtok_in: None,
        usd_per_mtok_out: None,
        vision: None,
        model_pinned: None,
    }];
    config.active_provider = Some("anthropic".to_string());

    // 100,000 prompt tokens, 90,000 of them read back from the cache and
    // 5,000 written into it. That is one `/ultra` candidate's worth of a
    // re-sent charter, which is the case caching exists for.
    let provider = ScriptedProvider::new(vec![vec![cached_usage_chunk(
        "warm",
        100_000,
        1_000,
        CacheTokens {
            read: 90_000,
            write: 5_000,
        },
    )]]);
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider,
        ToolRegistry::new(),
        config,
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    agent.set_usage_log(Some(tmp.0.join("usage.jsonl")));

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");

    // 1. The counters saw it.
    assert_eq!(agent.usage().turn_cache_totals(), (90_000, 5_000));
    assert_eq!(agent.usage().session_cache_totals(), (90_000, 5_000));
    assert_eq!(
        agent.usage().turn_totals(),
        (100_000, 1_000),
        "the cache split is a subset of the prompt, never an addition to it"
    );

    // 2. The record on disk carries it.
    let raw = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("log written");
    let record: crate::llm::usage::UsageRecord =
        serde_json::from_str(raw.lines().next().expect("one record")).expect("valid json");
    assert_eq!(record.prompt_tokens, 100_000);
    assert_eq!(record.cache_read_tokens, 90_000);
    assert_eq!(record.cache_write_tokens, 5_000);
    assert_eq!(record.price_source, crate::llm::usage::PriceSource::Table);

    // 3. The cost is the cached one, not the all-fresh one. claude-opus-5 is
    //    $5/Mtok in and $25/Mtok out, so:
    //      5,000 fresh      x $5.00   = $0.025
    //     90,000 cache read x $0.50   = $0.045
    //      5,000 cache write x $6.25  = $0.03125
    //      1,000 output     x $25.00  = $0.025
    //                                 = $0.12625
    //    Billed as all-fresh input the same turn is 100,000 x $5.00 + output
    //    = $0.525, which is 4.2x too much, and up to 10x on the cached
    //    portion alone.
    let billed = record.cost_usd.expect("a priced record");
    assert!((billed - 0.126_25).abs() < 1e-9, "{record:?}");
    let all_fresh = crate::llm::usage::estimate_cost(
        crate::llm::usage::TurnTokens {
            prompt: 100_000,
            completion: 1_000,
            cache_read: 0,
            cache_write: 0,
            reasoning: 0,
        },
        &crate::llm::usage::PriceInputs {
            model: "claude-opus-5",
            endpoint: "https://api.anthropic.com",
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            self_hosted: false,
        },
    );
    assert!(
        billed < all_fresh.usd * 0.5,
        "a turn that was mostly a cache hit must not be billed like a cold \
         one: billed {billed}, all-fresh {}",
        all_fresh.usd
    );
}

/// The same seam for reasoning tokens, which xAI reports *beside* its
/// completion count rather than inside it. The adapter sums them before the
/// chunk leaves it, so what has to survive from here is the split: the tracker
/// keeps it, the record carries it, and the totals it is a subset of are the
/// summed ones.
///
/// The numbers are a real `grok-4.5` reply scaled up: 212 prompt, one visible
/// token, 20 reasoning. Counting the visible token alone bills 1/21 of what
/// the call generated.
#[tokio::test]
async fn reasoning_tokens_reach_the_usage_record() {
    let tmp = TempDir::new();
    let mut config = Config::default();
    config.providers = vec![crate::config::ProviderConfig {
        name: "xai".to_string(),
        kind: crate::config::ProviderKind::XAI,
        base_url: "https://api.x.ai/v1".to_string(),
        model: "grok-4.5".to_string(),
        api_key_env: None,
        gguf_path: None,
        usd_per_mtok_in: None,
        usd_per_mtok_out: None,
        vision: None,
        model_pinned: None,
    }];
    config.active_provider = Some("xai".to_string());

    let provider = ScriptedProvider::new(vec![vec![reasoning_usage_chunk(
        "pong", 21_200, 2_100, 2_000,
    )]]);
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider,
        ToolRegistry::new(),
        config,
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    agent.set_usage_log(Some(tmp.0.join("usage.jsonl")));

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");

    assert_eq!(
        agent.usage().turn_totals(),
        (21_200, 2_100),
        "reasoning is a subset of the completion count, never an addition"
    );
    assert_eq!(agent.usage().turn_reasoning_tokens(), 2_000);
    assert_eq!(agent.usage().session_reasoning_tokens(), 2_000);

    let raw = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("log written");
    let record: crate::llm::usage::UsageRecord =
        serde_json::from_str(raw.lines().next().expect("one record")).expect("valid json");
    assert_eq!(record.completion_tokens, 2_100);
    assert_eq!(record.reasoning_tokens, 2_000);

    // grok-4.5 is $3/Mtok in and $15/Mtok out. The 100 visible tokens alone
    // would have billed $0.0015 of output; the 2,100 the call really
    // generated bill $0.0315, which is the whole point.
    let billed = record.cost_usd.expect("a priced record");
    let visible_only = crate::llm::usage::estimate_cost(
        crate::llm::usage::TurnTokens {
            prompt: 21_200,
            completion: 100,
            cache_read: 0,
            cache_write: 0,
            reasoning: 0,
        },
        &crate::llm::usage::PriceInputs {
            model: "grok-4.5",
            endpoint: "https://api.x.ai/v1",
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            self_hosted: false,
        },
    );
    assert!(
        billed > visible_only.usd,
        "counting only the visible tokens under-bills the turn: {billed} vs {}",
        visible_only.usd
    );
}

/// The provider bill takes precedence over the local Grok rate.
#[tokio::test]
async fn a_billed_cost_wins_over_the_estimate_in_the_usage_record() {
    let tmp = TempDir::new();
    let mut config = Config::default();
    config.providers = vec![crate::config::ProviderConfig {
        name: "xai".to_string(),
        kind: crate::config::ProviderKind::XAI,
        base_url: "https://api.x.ai/v1".to_string(),
        model: "grok-4.7".to_string(),
        api_key_env: None,
        gguf_path: None,
        usd_per_mtok_in: None,
        usd_per_mtok_out: None,
        vision: None,
        model_pinned: None,
    }];
    config.active_provider = Some("xai".to_string());

    let provider = ScriptedProvider::new(vec![
        vec![ChatChunk {
            billed_ticks: Some(24_976_400),
            ..usage_chunk("billed", 2_521, 672)
        }],
        vec![usage_chunk("estimated", 2_521, 672)],
    ]);
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider,
        ToolRegistry::new(),
        config,
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    agent.set_usage_log(Some(tmp.0.join("usage.jsonl")));

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");
    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("again", tx).await.expect("turn ok");

    let raw = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("log written");
    let records: Vec<crate::llm::usage::UsageRecord> = raw
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid json"))
        .collect();
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0].price_source,
        crate::llm::usage::PriceSource::Billed
    );
    let billed = records[0].cost_usd.expect("a priced record");
    assert!((billed - 0.002_497_64).abs() < 1e-12, "{billed}");
    assert!(
        raw.lines()
            .next()
            .unwrap()
            .contains(r#""price_source":"billed""#)
    );
    assert_eq!(
        records[1].price_source,
        crate::llm::usage::PriceSource::Table
    );
    assert!(records[1].cost_usd.expect("a priced record") > billed);
}

#[tokio::test]
async fn turns_without_reported_counts_write_no_usage_records() {
    let (mut agent, _provider, tmp) = test_agent(vec![vec![final_chunk("plain")]]);
    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(agent.usage().session_totals(), (0, 0));
    assert!(!tmp.0.join("usage.jsonl").exists(), "no counts, no log");
}

#[tokio::test]
async fn prompt_tokens_near_the_context_window_trigger_compaction() {
    let tmp = TempDir::new();
    // Window 1000 → compaction at >800 prompt tokens. The byte threshold
    // (48k) is never reached: the messages are tiny.
    let provider = ScriptedProvider::with_context_window(
        vec![
            // Turn 1: reports a prompt size of 900 tokens.
            vec![usage_chunk("ok", 900, 10)],
            // Turn 2: the compaction summary, then the actual reply.
            vec![final_chunk("progress so far")],
            vec![final_chunk("done")],
        ],
        1000,
    );
    let mut agent = test_agent_with(&tmp, Arc::clone(&provider), Vec::new(), ToolRegistry::new());
    for i in 0..14 {
        agent.history.push(ChatMessage::user(format!("filler {i}")));
    }

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("one", tx).await.expect("turn ok");
    assert!(
        !agent
            .history
            .iter()
            .any(|m| m.text().contains("[Compacted progress summary]")),
        "no compaction before a token count arrives"
    );

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("two", tx).await.expect("turn ok");
    assert!(
        agent
            .history
            .iter()
            .any(|m| m.text().contains("[Compacted progress summary]")),
        "token threshold compacted the history"
    );
    let (_text, errors, notices) = drain_events(&mut rx);
    assert!(errors.is_empty(), "a successful compaction is not an error");
    assert!(
        notices.iter().any(|n| n.contains("compacted")),
        "compaction surfaced: {notices:?}"
    );
    assert_eq!(
        agent.usage().last_prompt_tokens(),
        None,
        "stale prompt size cleared so compaction does not re-trigger"
    );
    // With last_prompt cleared, context_tokens falls back to a char/4
    // estimate of the remaining history (not the pre-compact 850).
    assert_eq!(
        agent.context_tokens(),
        crate::llm::estimate_history_tokens(agent.history()),
        "post-compact meter uses the remaining-history estimate"
    );

    // The summarization request carried the extended preservation
    // instructions (todo list + plan file).
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let summarize_prompt = &requests[1].messages[0].text();
    assert!(summarize_prompt.contains("todo"), "{summarize_prompt}");
    assert!(
        summarize_prompt.contains(".wizard/plan.md"),
        "{summarize_prompt}"
    );
}

/// Test tool returning a large fixed blob, to cross the byte threshold
/// mid-turn.
struct BigOutputTool;

#[async_trait::async_trait]
impl crate::tools::Tool for BigOutputTool {
    fn name(&self) -> &str {
        "big"
    }

    fn description(&self) -> &str {
        "Return a large blob (test tool)."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        _args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        Ok(ToolOutput::ok("B".repeat(5_000)))
    }
}

/// Compaction is a model call and has to be billed like one. The summarizer
/// holds a provider rather than an `Agent`, so without an explicit record its
/// tokens reach no counter and no line of the log, and a run that compacts
/// every few steps under-reports itself. It gets its own record rather than a
/// share of the turn's, because a `/compact` between turns is not inside any
/// turn.
#[tokio::test]
async fn a_compaction_pass_bills_itself_to_the_usage_log() {
    let (mut agent, _provider, tmp) =
        test_agent(vec![vec![usage_chunk("a terse progress note", 4_000, 120)]]);
    for i in 0..(KEEP_RECENT + 5) {
        agent.history.push(ChatMessage::user(format!("msg {i}")));
    }

    let outcome = agent.compact_now().await;
    assert!(
        matches!(outcome, CompactOutcome::Summarized(_)),
        "{outcome:?}"
    );

    let log = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("usage log written");
    let record: crate::llm::usage::UsageRecord =
        serde_json::from_str(log.lines().next().expect("one record")).expect("valid json");
    assert_eq!(record.prompt_tokens, 4_000);
    assert_eq!(record.completion_tokens, 120);

    assert_eq!(
        agent.usage().session_totals(),
        (4_000, 120),
        "and `/cost` sees it too"
    );
    assert_eq!(
        agent.usage().turn_totals(),
        (0, 0),
        "but not through the turn counters, which would bill the same tokens a second time"
    );
    assert_eq!(
        agent.usage().last_prompt_tokens(),
        None,
        "the summarizer's prompt is not this conversation's"
    );
}

#[tokio::test]
async fn a_compaction_pass_records_the_providers_bill() {
    let (mut agent, _provider, tmp) = test_agent(vec![vec![ChatChunk {
        billed_ticks: Some(12_500_000),
        ..usage_chunk("a terse progress note", 4_000, 120)
    }]]);
    for i in 0..(KEEP_RECENT + 5) {
        agent.history.push(ChatMessage::user(format!("msg {i}")));
    }

    agent.compact_now().await;

    let log = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("usage log written");
    let record: crate::llm::usage::UsageRecord =
        serde_json::from_str(log.lines().next().expect("one record")).expect("valid json");
    assert_eq!(record.price_source, crate::llm::usage::PriceSource::Billed);
    assert!((record.cost_usd.expect("priced") - 0.001_25).abs() < 1e-12);
}

#[tokio::test]
async fn a_pinned_mission_survives_compaction_verbatim() {
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![final_chunk("did some work")]]);
    let mission = "Write all S1/S2 code.\nRule 7: never edit spec/.\nPass V0 to V10.";
    agent.history.push(ChatMessage::user(mission));
    agent.pin_mission(mission);
    for i in 0..KEEP_RECENT + 5 {
        agent.history.push(ChatMessage::user(format!("msg {i}")));
    }

    let outcome = agent.compact_now().await;

    assert!(matches!(outcome, CompactOutcome::Summarized(_)));
    // The first user message was the mission and it is gone into the summary.
    assert!(
        !agent.history[1..]
            .iter()
            .any(|m| m.role == Role::User && m.text() == mission),
        "the test has to compact the mission's own message away to prove anything"
    );
    assert_eq!(agent.history[0].role, Role::System);
    assert!(
        agent.history[0]
            .text()
            .contains(&format!("<mission>\n{mission}\n</mission>")),
        "{}",
        agent.history[0].text()
    );
    // And a later rebuild of the system prompt keeps it.
    agent.set_plan_mode(true);
    assert!(agent.history[0].text().contains(mission));
}

#[tokio::test]
async fn an_agent_without_a_mission_has_no_mission_section() {
    let (agent, _provider, _tmp) = test_agent(vec![]);
    assert!(!agent.history[0].text().contains("## Standing mission"));
}

#[tokio::test]
async fn compact_now_force_summarizes_and_keeps_the_recent_tail() {
    // One scripted response: the summarization call.
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![final_chunk("a terse progress note")]]);
    // history[0] is the system prompt; add a middle span + recent tail.
    let extra = KEEP_RECENT + 5;
    for i in 0..extra {
        agent.history.push(ChatMessage::user(format!("msg {i}")));
    }
    let before = agent.history.len();

    let outcome = agent.compact_now().await;

    assert_eq!(
        outcome,
        CompactOutcome::Summarized(before - 1 - KEEP_RECENT)
    );
    assert!(
        agent
            .history
            .iter()
            .any(|m| m.text().contains("[Compacted progress summary]")),
        "the middle span became a summary note"
    );
    // The system prompt and the last KEEP_RECENT messages survive verbatim.
    assert_eq!(agent.history[0].role, Role::System);
    assert_eq!(
        agent.history.last().unwrap().text(),
        format!("msg {}", extra - 1)
    );
    // Progress note is session-persisted so resume / session readers see it.
    let session = agent.session().load_history().expect("session readable");
    assert!(
        session
            .iter()
            .any(|m| m.role == Role::System && m.text().contains(COMPACT_SUMMARY_HEADING)),
        "compact note must land in the session JSONL as a system note"
    );
}

#[tokio::test]
async fn compact_now_is_a_noop_with_little_history() {
    let (mut agent, _provider, _tmp) = test_agent(vec![]);
    // Only the system prompt plus a couple messages: nothing to compact.
    agent.history.push(ChatMessage::user("hi"));
    let outcome = agent.compact_now().await;
    assert_eq!(outcome, CompactOutcome::Nothing);
}

#[tokio::test]
async fn context_pressure_bands_follow_window_fill() {
    let (agent, _provider, _tmp) = test_agent(vec![]);
    // No window, tiny history → ok via byte proxy.
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.level, PressureLevel::Ok);
    assert!(pressure.fill < PRESSURE_ELEVATED_FRACTION);

    // Known window + last prompt at 60% → elevated.
    let provider = ScriptedProvider::with_context_window(vec![], 10_000);
    let tmp = TempDir::new();
    let agent = test_agent_with(
        &tmp,
        provider,
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.usage.record(Some(6_000), Some(1));
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.level, PressureLevel::Elevated);
    assert!(pressure.signal_line().contains("elevated"));
    assert!(pressure.signal_line().starts_with(CONTEXT_PRESSURE_HEADING));

    // 75% → high.
    agent.usage.record(Some(7_500), Some(1));
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.level, PressureLevel::High);

    // 85% → critical (auto-compact band).
    agent.usage.record(Some(8_500), Some(1));
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.level, PressureLevel::Critical);
    assert!(pressure.signal_line().contains("critical"));
}

/// An MCP tool, which the default profile defers.
struct FakeMcp(&'static str);

#[async_trait::async_trait]
impl crate::tools::Tool for FakeMcp {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        "Click."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    fn kind(&self) -> crate::tools::ToolKind {
        crate::tools::ToolKind::Mcp
    }
    async fn execute(
        &self,
        _args: Value,
        _ctx: &crate::tools::ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        Ok(ToolOutput::ok("clicked"))
    }
}

#[tokio::test]
async fn project_cache_preserves_the_composed_prompt() {
    // Run both modes without changing the environment of parallel tests.
    if std::env::var_os("WIZARD_PROJECT_CACHE_CHILD").is_none() {
        for fast in ["0", "1"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("project_cache_preserves_the_composed_prompt")
                .env("WIZARD_PROJECT_CACHE_CHILD", "1")
                .env("WIZARD_FAST", fast)
                .status()
                .unwrap();
            assert!(status.success());
        }
        return;
    }
    assert_eq!(
        prompts::fast(),
        std::env::var("WIZARD_FAST").as_deref() == Ok("1")
    );
    let (mut agent, _, _tmp) = test_agent(vec![]);
    agent.pin_mission("Keep the mission");
    agent.set_plan_mode(true);
    let heading = "## Project instructions\n\n";
    for bytes in [8191, 8192] {
        let mut rules = String::from("é\n\n## Memory\n\nStill project rules.");
        rules.push_str(&"x".repeat(bytes - heading.len() - rules.len()));
        agent.agents_md = Some(rules.clone());
        agent.refresh_system_prompt();
        assert_eq!(
            agent.history[0].content,
            agent.compose_system_prompt().content
        );
        agent.memory_index = Some("## Project instructions\n\nnot a project".repeat(300));
        let message = agent.compose_system_prompt();
        assert_eq!(message.role, Role::System);
        let sections = prompts::system_prompt_sections(
            agent.mode,
            &agent.skills,
            agent.agents_md.as_deref(),
            agent.memory_index.as_deref(),
            &agent.ui_theme,
        );
        assert!(
            message
                .text()
                .starts_with(&prompts::join_sections(&sections))
        );
        if prompts::fast() && bytes == 8192 {
            let [
                ContentBlock::Text(prefix),
                ContentBlock::Text(project),
                ContentBlock::Text(suffix),
            ] = message.content.as_slice()
            else {
                panic!("expected prefix, project and suffix");
            };
            assert!(prefix.text.ends_with("\n\n"));
            assert!(!prefix.is_project && project.is_project && !suffix.is_project);
            assert_eq!(project.text, format!("{heading}{rules}"));
            assert!(suffix.text.starts_with("\n\n"));
            assert!(suffix.text.contains("not a project"));
            assert!(suffix.text.contains("Keep the mission"));
            assert!(suffix.text.ends_with(prompts::PLAN_MODE_PROMPT));
        } else {
            assert_eq!(message.content.len(), 1);
        }
    }
}

/// Use a child so neither the environment nor the process-wide profile
/// can race other agent tests.
#[tokio::test]
async fn fast_defers_even_stock_and_fixed_tools() {
    if std::env::var_os("WIZARD_FAST_TEST_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("fast_defers_even_stock_and_fixed_tools")
            .env("WIZARD_FAST_TEST_CHILD", "1")
            .env_remove("WIZARD_FAST")
            .env("WIZARD_TOKEN_PROFILE", "stock")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    token_profile::init(None);
    let tmp = TempDir::new();
    let fixed = Arc::new(ScriptedProvider {
        fixed_tools: true,
        ..Arc::into_inner(ScriptedProvider::new(vec![])).unwrap()
    });
    let mut registry = ToolRegistry::with_native_tools();
    registry.register(Arc::new(FakeMcp("spawn_subagent")));
    let mut agent = test_agent_with(&tmp, fixed, vec![], registry.snapshot());
    agent.agents_md = Some("Keep the local test marker.".to_string());
    let prompt = agent.compose_system_prompt().text();
    assert!(prompt.contains("Keep the local test marker."));
    assert!(prompt.contains("Run relevant tests."));
    assert!(prompt.contains("Never fabricate success."));
    assert!(prompt.contains("select:spawn_subagent"));
    assert!(!prompt.contains("## More tools"));
    let tools = agent.dispatcher.registry();
    let specs = tools.advertised_specs();
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].function.name, "execute");
    assert_eq!(specs[1].function.name, "tool_search");
    // Fast may add discovery, but no callable tools beyond stock's registry.
    let assert_stock_tools = |tools: &ToolRegistry| {
        assert!(tools.get("Bash").is_none());
        for spec in tools.specs() {
            let name = spec.function.name;
            assert!(
                registry.get(&name).is_some()
                    || matches!(name.as_str(), "exit_plan" | "interview" | "tool_search"),
                "unexpected tool: {name}"
            );
        }
    };
    assert_stock_tools(tools);
    assert!(tools.is_deferred("list_files"));
    assert!(agent.tool_names().iter().any(|name| name == "list_files"));
    let search = |query| json!({"query":query});
    let out = tools
        .execute("tool_search", search("select:list_files"), &agent.ctx)
        .await
        .unwrap();
    assert_eq!(out.content, "Loaded: list_files");
    agent.set_registry(registry.snapshot());
    assert_stock_tools(agent.dispatcher.registry());
    assert!(!agent.dispatcher.registry().is_deferred("list_files"));
    agent.set_model("json".to_string(), false);
    let out = agent
        .dispatcher
        .registry()
        .execute("tool_search", search("select:read_file"), &agent.ctx)
        .await
        .unwrap();
    assert!(out.content.contains("parameters"));
}

/// A provider that keeps a conversation's tools from its first request is
/// offered the deferred ones up front, so `tool_search` never has to change
/// them mid-conversation.
#[tokio::test]
async fn a_provider_with_fixed_tools_is_offered_them_up_front() {
    crate::config::use_full_prompt();
    let tmp = TempDir::new();
    let mut registry = ToolRegistry::with_native_tools();
    registry.register(Arc::new(FakeMcp("browser_click")));
    let advertised = |agent: &Agent| -> Vec<String> {
        let specs = agent.dispatcher.registry().advertised_specs();
        specs.into_iter().map(|spec| spec.function.name).collect()
    };

    let deferring = test_agent_with(
        &tmp,
        ScriptedProvider::new(vec![]),
        Vec::new(),
        registry.snapshot(),
    );
    assert!(!advertised(&deferring).contains(&"browser_click".to_string()));

    let fixed = Arc::new(ScriptedProvider {
        fixed_tools: true,
        ..Arc::into_inner(ScriptedProvider::new(vec![])).expect("one owner")
    });
    let agent = test_agent_with(&tmp, fixed, Vec::new(), registry);
    let names = advertised(&agent);
    assert!(names.contains(&"browser_click".to_string()), "{names:?}");
    assert!(!names.contains(&"tool_search".to_string()), "{names:?}");
    assert!(!agent.dispatcher.registry().is_deferred("browser_click"));
}

/// The reviewer reads files and reruns checks, so it runs on the provider's
/// small model unless the config names one, and on the run's own model when
/// the small one is refused.
#[tokio::test]
async fn the_completion_review_runs_on_the_small_model() {
    let review = |provider: ScriptedProvider, configured: Option<String>| async move {
        let provider = Arc::new(provider);
        let tmp = TempDir::new();
        let mut agent = test_agent_with(
            &tmp,
            Arc::clone(&provider),
            Vec::new(),
            ToolRegistry::with_native_tools(),
        );
        agent.config.review_model = configured;
        let verdict = agent
            .review_completion(critic::Claim::Finished("write a.txt"), None)
            .await
            .expect("the review runs");
        assert_eq!(verdict, critic::ReviewVerdict::Pass);
        let models: Vec<String> = provider
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.model.clone())
            .collect();
        models
    };
    let pass = || vec![final_chunk("PASS\na.txt is there")];
    let small = |refuse: Option<&str>| ScriptedProvider {
        small: Some("small".to_string()),
        refuse: refuse.map(str::to_string),
        ..Arc::into_inner(ScriptedProvider::new(vec![pass()])).expect("one owner")
    };

    let main = Config::default().active().model;
    assert_eq!(review(small(None), None).await, ["small"]);
    assert_eq!(
        review(small(None), Some("chosen".to_string())).await,
        ["chosen"]
    );
    assert_eq!(
        review(small(Some("small")), None).await,
        ["small".to_string(), main.clone()]
    );
    let plain = Arc::into_inner(ScriptedProvider::new(vec![pass()])).expect("one owner");
    assert_eq!(review(plain, None).await, [main]);
}

#[tokio::test]
async fn pressure_follows_the_models_window_unless_a_cap_is_set() {
    let provider = ScriptedProvider::with_context_window(vec![], 1_000_000);
    let tmp = TempDir::new();
    let mut agent = test_agent_with(
        &tmp,
        provider,
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.usage.record(Some(300_000), Some(1));
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.window, Some(1_000_000));
    assert_eq!(
        pressure.level,
        PressureLevel::Ok,
        "30% of the model's window"
    );

    agent.config.max_context_tokens = 200_000;
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.window, Some(200_000));
    assert_eq!(
        pressure.level,
        PressureLevel::Critical,
        "a cap the user set still counts"
    );
}

#[tokio::test]
async fn byte_threshold_never_trips_critical_when_window_is_known() {
    // With a large known window, the byte proxy (sized for unknown-window
    // setups) must not force `critical` at a few percent of real fill,
    // nagging "call compact now" while compact_now has nothing to fold. A
    // known window makes the reported prompt authoritative.
    let provider = ScriptedProvider::with_context_window(vec![], 500_000);
    let tmp = TempDir::new();
    let mut agent = test_agent_with(
        &tmp,
        provider,
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.config.compact_threshold_bytes = 1_000;
    agent.history.push(ChatMessage::user("x".repeat(10_000)));

    // History bytes far past the threshold, but the reported prompt fills
    // only 7% of the window: pressure must stay ok.
    agent.usage.record(Some(36_600), Some(1));
    let pressure = agent.context_pressure().await;
    assert_eq!(pressure.level, PressureLevel::Ok);
    assert!(pressure.fill < PRESSURE_ELEVATED_FRACTION);

    // And without a reported prompt yet, the char/4 estimate alone must not
    // trip auto-compact either.
    agent.usage.clear_last_prompt();
    let pressure = agent.context_pressure().await;
    assert_ne!(pressure.level, PressureLevel::Critical);
}

#[tokio::test]
async fn compact_tool_runs_mid_turn_and_feeds_result_back() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::with_context_window(
        vec![
            vec![tool_call_chunk("compact", json!({}))],
            vec![final_chunk("a terse progress note")], // summarization
            vec![final_chunk("done after compact")],
        ],
        10_000,
    );
    let mut agent = test_agent_with(
        &tmp,
        provider.clone(),
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    // Enough history that compact has a middle span, and a window 70% full:
    // past the floor the tool is allowed to act.
    for i in 0..(KEEP_RECENT + 5) {
        agent.history.push(ChatMessage::user(format!("old {i}")));
    }
    agent.usage.record(Some(7_000), Some(1));

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("please compact", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    // Tool result reached the model as a tool message.
    assert!(
        agent
            .history
            .iter()
            .any(|m| m.role == Role::Tool && m.text().contains("compacted")),
        "compact tool result missing from history"
    );
    assert!(
        agent
            .history
            .iter()
            .any(|m| m.text().contains(COMPACT_SUMMARY_HEADING)),
        "summary note in history"
    );

    // Surfaces saw tool start/finish and a context-size refresh.
    let mut saw_started = false;
    let mut saw_finished = false;
    let mut saw_context = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolStarted { name, .. } if name == "compact" => saw_started = true,
            AgentEvent::ToolFinished { name, output } if name == "compact" => {
                saw_finished = true;
                assert!(!output.is_error, "{}", output.content);
                assert!(output.content.contains("compacted"), "{}", output.content);
            }
            AgentEvent::ContextSize { .. } => saw_context = true,
            _ => {}
        }
    }
    assert!(saw_started, "ToolStarted for compact");
    assert!(saw_finished, "ToolFinished for compact");
    assert!(saw_context, "ContextSize after compact");
}

#[tokio::test]
async fn compact_lists_then_forgets_only_selected_live_results() {
    use crate::llm::ContentBlock;

    let tmp = TempDir::new();
    let a = ToolCall::new("read_file", json!({"path": "a"}));
    let b = ToolCall::new("read_file", json!({"path": "b"}));
    let provider = ScriptedProvider::new(vec![
        vec![tool_call_chunk("compact", json!({"action": "list"}))],
        vec![tool_call_chunk(
            "compact",
            json!({"action": "forget", "ids": [a.id]}),
        )],
        vec![final_chunk("done")],
    ]);
    let mut agent = test_agent_with(
        &tmp,
        provider,
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    let user = "Tool result for `read_file`:\nsecret";
    agent.push(ChatMessage::user(user));
    agent.push(ChatMessage::assistant_turn(
        "",
        vec![],
        vec![a.clone(), b.clone()],
    ));
    agent.push(ChatMessage::new(
        Role::Tool,
        vec![
            ContentBlock::tool_result(&a.id, "read_file", "secret"),
            ContentBlock::tool_result(&b.id, "read_file", "keep"),
        ],
    ));

    let (tx, _rx) = mpsc::channel(64);
    assert_eq!(
        agent.run_turn("trim", tx).await.unwrap(),
        DoneReason::Completed
    );
    let results: Vec<_> = agent
        .history
        .iter()
        .flat_map(ChatMessage::tool_results)
        .collect();
    let page: Value = serde_json::from_str(&results[2].content).unwrap();
    assert_eq!(
        page["results"][1],
        json!({"id": a.id, "tool": "read_file", "bytes": 6})
    );
    assert_eq!(results[0].tool_use_id, a.id);
    assert_eq!(results[0].content, "[result forgotten]");
    assert_eq!(results[1].tool_use_id, b.id);
    assert_eq!(results[1].content, "keep");
    assert!(
        agent
            .history
            .iter()
            .any(|m| m.role == Role::User && m.text() == user)
    );
    assert!(agent.history.iter().any(|m| m.tool_calls() == vec![&a, &b]));
    let disk = agent.session.load_full_history().unwrap();
    assert_eq!(
        disk.iter()
            .flat_map(ChatMessage::tool_results)
            .next()
            .unwrap()
            .content,
        "secret"
    );
}

#[tokio::test]
async fn compact_tool_is_a_noop_below_the_pressure_floor() {
    let tmp = TempDir::new();
    // Only two responses: a summarization call would run the script dry.
    let provider = ScriptedProvider::with_context_window(
        vec![
            vec![tool_call_chunk("compact", json!({}))],
            vec![final_chunk("done without compacting")],
        ],
        10_000,
    );
    let mut agent = test_agent_with(
        &tmp,
        provider.clone(),
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    // Plenty of history to cut, but the window is only 30% full.
    for i in 0..(KEEP_RECENT + 5) {
        agent.history.push(ChatMessage::user(format!("old {i}")));
    }
    agent.usage.record(Some(3_000), Some(1));

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("please compact", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    // Every earlier message is still there, untouched.
    for i in 0..(KEEP_RECENT + 5) {
        let want = format!("old {i}");
        assert!(
            agent.history.iter().any(|m| m.text() == want),
            "{want} was rewritten"
        );
    }
    assert!(
        agent
            .history
            .iter()
            .all(|m| !m.text().contains(COMPACT_SUMMARY_HEADING)),
        "no summary note below the floor"
    );
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "no summary call"
    );

    let mut saw_result = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolFinished { name, output } if name == "compact" => {
                saw_result = true;
                assert!(!output.is_error, "{}", output.content);
                assert!(output.content.contains("30%"), "{}", output.content);
                assert!(
                    output.content.contains("nothing was compacted"),
                    "{}",
                    output.content
                );
            }
            AgentEvent::Notice(text) => panic!("unexpected notice: {text}"),
            AgentEvent::ContextSize { .. } => panic!("history did not change"),
            _ => {}
        }
    }
    assert!(saw_result, "ToolFinished for compact");
}

/// The shape of the session that called `compact` 19 times: a 150k window about a fifth full,
/// with enough stale and oversized results in it that an elision or a summary has plenty to cut.
/// Neither may happen, so the cached prefix stays whole.
#[tokio::test]
async fn compact_tool_leaves_a_fifth_full_150k_window_alone() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::with_context_window(
        vec![
            vec![tool_call_chunk("compact", json!({}))],
            vec![final_chunk("done without compacting")],
        ],
        150_000,
    );
    let mut agent = test_agent_with(
        &tmp,
        provider.clone(),
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    let body = "line\n".repeat(3_000);
    for i in 0..20 {
        let mut read = ChatMessage::assistant("");
        let call = ToolCall::new("read_file", json!({ "path": "src/x.rs" }));
        let id = call.id.clone();
        read.push_tool_call(call);
        agent.history.push(read);
        agent.history.push(ChatMessage::tool_result(
            &id,
            "read_file",
            format!("{i} {body}"),
        ));
        agent.history.push(ChatMessage::user(format!("step {i}")));
    }
    agent.usage.record(Some(30_000), Some(1));
    let before: Vec<String> = agent.history.iter().map(ChatMessage::text).collect();

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("please compact", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    let after: Vec<String> = agent.history.iter().map(ChatMessage::text).collect();
    assert_eq!(after[..before.len()], before[..], "history was rewritten");
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "no summary call"
    );
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolFinished { name, output } if name == "compact" => {
                assert!(
                    output.content.contains("nothing was compacted"),
                    "{}",
                    output.content
                );
            }
            AgentEvent::Notice(text) => panic!("unexpected notice: {text}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn elevated_pressure_is_injected_into_the_completion_request() {
    let provider = ScriptedProvider::with_context_window(vec![vec![final_chunk("ok")]], 10_000);
    let tmp = TempDir::new();
    let mut agent = test_agent_with(&tmp, provider.clone(), Vec::new(), ToolRegistry::new());
    // 60% fill → elevated signal on the next completion.
    agent.usage.record(Some(6_000), Some(1));

    let (tx, _rx) = mpsc::channel(8);
    agent.run_turn("hi", tx).await.expect("turn ok");

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let saw_pressure = requests[0]
        .messages
        .iter()
        .any(|m| m.text().starts_with(CONTEXT_PRESSURE_HEADING));
    assert!(
        saw_pressure,
        "pressure line must ride the completion request"
    );
    drop(requests);

    // Ephemeral: not left in agent history after the step.
    assert!(
        agent
            .history
            .iter()
            .all(|m| !m.text().starts_with(CONTEXT_PRESSURE_HEADING)),
        "pressure must not linger in history"
    );
    // And never session-persisted.
    let session = agent.session().load_history().expect("session");
    assert!(
        session
            .iter()
            .all(|m| !m.text().starts_with(CONTEXT_PRESSURE_HEADING)),
        "pressure must not hit the session file"
    );
}

#[tokio::test]
async fn byte_threshold_compacts_between_steps_keeping_the_turn_tail() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::new(vec![
        vec![tool_call_chunk("big", json!({}))],
        vec![final_chunk("progress so far")], // compaction summary
        vec![final_chunk("done")],
    ]);
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(BigOutputTool));
    let mut agent = test_agent_with(&tmp, Arc::clone(&provider), Vec::new(), registry);
    for i in 0..13 {
        agent.history.push(ChatMessage::user(format!("filler {i}")));
    }
    // Threshold just above the current size (the system prompt is not part
    // of the measure): crossed only once the 5k tool result lands, so the
    // compaction must happen mid-turn.
    let base: usize = agent.history[1..].iter().map(|m| m.text().len()).sum();
    agent.config.compact_threshold_bytes = base + 1_000;

    let (tx, _rx) = mpsc::channel(256);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    assert!(
        agent
            .history
            .iter()
            .any(|m| m.text().contains("[Compacted progress summary]")),
        "mid-turn compaction happened"
    );
    // The in-flight turn's tail, the big tool result the model is
    // reasoning about, survived verbatim.
    assert!(
        agent
            .history
            .iter()
            .any(|m| m.role == Role::Tool && m.text().contains("BBBB")),
        "tool feedback preserved through compaction"
    );
    // The final completion saw the compacted history.
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[2]
            .messages
            .iter()
            .any(|m| m.text().contains("[Compacted progress summary]"))
    );
}

#[tokio::test]
async fn todo_writes_update_shared_state_and_emit_events() {
    let tmp = TempDir::new();
    let items = json!([
        { "content": "investigate", "status": "completed" },
        { "content": "implement", "status": "in_progress" },
        { "content": "test", "status": "pending" }
    ]);
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "todo",
                json!({ "action": "write", "items": items }),
            )],
            vec![final_chunk("noted")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");

    let mut updates = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::TodoUpdated(items) = event {
            updates.push(items);
        }
    }
    assert_eq!(updates.len(), 1, "one TodoUpdated per write");
    assert_eq!(updates[0].len(), 3);
    assert_eq!(updates[0][1].content, "implement");
    assert_eq!(
        updates[0][1].status,
        crate::tools::todo::TodoStatus::InProgress
    );

    // The shared state holds the list for later read calls.
    assert_eq!(agent.ctx.todos.lock().unwrap().len(), 3);
    let feedback = tool_feedback_of(&provider, 1);
    assert!(feedback.contains("1/3 done"), "{feedback}");
}

#[tokio::test]
async fn todo_tool_stays_usable_in_plan_mode() {
    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "todo",
                json!({ "action": "write", "items": [
                    { "content": "draft plan", "status": "in_progress" }
                ] }),
            )],
            vec![final_chunk("planning")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    agent.set_plan_mode(true);

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");
    let feedback = tool_feedback_of(&provider, 1);
    assert!(
        feedback.contains("todo list updated"),
        "todo runs under the plan gate: {feedback}"
    );
    assert!(agent.plan_mode(), "plan mode untouched");
}

#[test]
fn todo_instruction_appears_only_when_the_tool_is_registered() {
    crate::config::use_full_prompt();
    let tmp = TempDir::new();
    let (agent, _provider) = test_agent_in(
        &tmp,
        Vec::new(),
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );
    assert!(agent.history[0].text().contains("## Working todo list"));

    let (agent, _provider) = test_agent_in(&tmp, Vec::new(), Vec::new(), ToolRegistry::new());
    assert!(
        !agent.history[0].text().contains("## Working todo list"),
        "no instruction without the tool"
    );
}

/// Context stewardship is always on: every agent needs to know how to
/// compact and reset on task change, whether or not `run_command` is in the
/// registry (headless still auto-compacts and can use subagents/memory).
#[test]
fn context_management_instruction_is_always_injected() {
    crate::config::use_full_prompt();
    let tmp = TempDir::new();
    for registry in [ToolRegistry::with_native_tools(), ToolRegistry::new()] {
        let (agent, _provider) = test_agent_in(&tmp, Vec::new(), Vec::new(), registry);
        assert!(
            agent.history[0]
                .text()
                .contains("## Context management (you own your window)"),
            "context block missing from system prompt"
        );
        assert!(
            agent.history[0].text().contains("`compact`"),
            "must teach the compact tool"
        );
        assert!(
            agent.history[0].text().contains("[context pressure]"),
            "must mention the live pressure signal"
        );
    }
}

#[tokio::test]
async fn background_task_finish_is_injected_into_the_next_step() {
    use crate::tools::tasks::TaskStatus;

    let tmp = TempDir::new();
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            // Turn 1: start a background task, then stop.
            vec![tool_call_chunk(
                "execute",
                json!({ "command": "echo task-payload", "run_in_background": true }),
            )],
            vec![final_chunk("started it")],
            // Turn 2: plain reply (the notification precedes it).
            vec![final_chunk("noted the finish")],
        ],
        Vec::new(),
        ToolRegistry::with_native_tools(),
    );

    let (tx, _rx) = mpsc::channel(64);
    agent
        .run_turn("run it in the background", tx)
        .await
        .expect("turn ok");
    let feedback = tool_feedback_of(&provider, 1);
    assert!(
        feedback.contains("Background task #1 started."),
        "spawn returns immediately with the id: {feedback}"
    );

    // Wait for the echo to actually finish in the registry.
    let deadline = Instant::now() + Duration::from_secs(10);
    while agent.ctx.tasks.status(1) == Some(TaskStatus::Running) {
        assert!(Instant::now() < deadline, "background task finished");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("anything new?", tx).await.expect("turn ok");

    // The next step's request carried the finished-task notification
    // (with the output tail) ahead of the model call.
    {
        let requests = provider.requests.lock().unwrap();
        let request = requests.last().expect("turn 2 request");
        let note = request
            .messages
            .iter()
            .find(|m| m.role == Role::System && m.text().contains("background task #1 finished"))
            .expect("notification in history");
        assert!(note.text().contains("(exit 0)"), "{}", note.text());
        assert!(
            note.text().contains("task-payload"),
            "output tail included: {}",
            note.text()
        );
    }

    // The surfaces saw a TaskFinished event.
    let mut finished = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::TaskFinished {
            id,
            command,
            status,
        } = event
        {
            finished.push((id, command, status));
        }
    }
    assert_eq!(
        finished,
        [(1, "echo task-payload".to_string(), TaskStatus::Done(0))]
    );

    // Drained exactly once: nothing left for later steps.
    assert!(agent.ctx.tasks.drain_completed().is_empty());
    assert_eq!(
        agent
            .history()
            .iter()
            .filter(|m| m.text().contains("background task #1 finished"))
            .count(),
        1,
        "the notification appears exactly once in history"
    );
}

#[tokio::test]
async fn hook_timeout_does_not_hang_the_turn() {
    let tmp = TempDir::new();
    let command = write_script(&tmp.0, "slow.sh", "sleep 5\n");
    let (registry, calls) = recording_registry();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("echo", json!({}))],
            vec![final_chunk("done")],
        ],
        vec![HookDef {
            event: HookEvent::PreToolUse,
            matcher: None,
            command,
            timeout_secs: Some(1),
        }],
        registry,
    );

    let started = Instant::now();
    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(calls.lock().unwrap().len(), 1, "the tool still ran");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the hook was killed at its 1s timeout (took {:?})",
        started.elapsed()
    );
}

#[tokio::test]
async fn stream_json_sink_renders_a_scripted_run_as_jsonl_ending_in_result() {
    use crate::headless::output::{EventSink, StreamJsonSink, tests::SharedBuf};

    let tmp = TempDir::new();
    let (registry, _calls) = recording_registry();
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("echo", json!({ "text": "hi" }))],
            vec![usage_chunk("all wrapped up", 42, 7)],
        ],
        Vec::new(),
        registry,
    );

    let (tx, mut rx) = mpsc::channel(256);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    // Feed the turn's real event stream through the stream-json sink,
    // exactly as the headless runner wires it.
    let buf = SharedBuf::default();
    let mut sink = StreamJsonSink::new(buf.clone());
    while let Ok(event) = rx.try_recv() {
        sink.event(event);
    }
    sink.finish(reason);

    let out = buf.contents();
    let values: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).expect("every line is valid JSON"))
        .collect();
    assert!(values.len() >= 4, "got: {out}");
    let types: Vec<&str> = values
        .iter()
        .filter_map(|value| value["type"].as_str())
        .collect();
    assert_eq!(types.first(), Some(&"system"), "got: {types:?}");
    assert!(types.contains(&"assistant"), "got: {types:?}");
    assert!(types.contains(&"user"), "got: {types:?}");
    let done = values.last().expect("at least the result line");
    assert_eq!(done["type"], "result");
    assert_eq!(done["result"], "all wrapped up");
    assert_eq!(done["reason"], "completed");
    assert_eq!(done["usage"]["prompt_tokens"], 42);
    assert_eq!(done["usage"]["completion_tokens"], 7);
}

#[tokio::test]
async fn spawn_subagent_background_returns_immediately_and_reports_on_a_later_turn() {
    let tmp = TempDir::new();

    // The subagent gets its own scripted provider so its chat_stream
    // calls can't race the parent's, they're decoupled queues.
    let sub_provider = ScriptedProvider::new(vec![vec![final_chunk("found the answer")]]);
    let sub_hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        "sub-session".to_string(),
    ));
    let spawn_tool = subagent::SpawnSubagentTool::new(
        subagent::builtin_configs(),
        sub_provider,
        Arc::new(ToolRegistry::new()),
        sub_hooks,
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(spawn_tool));

    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "spawn_subagent",
                json!({"subagent": "worker", "task": "investigate X", "background": true}),
            )],
            vec![final_chunk("kicked it off, anything else?")],
            // Second turn's response, below.
            vec![final_chunk("got it")],
        ],
        Vec::new(),
        registry,
    );

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("delegate this", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    // The turn did not wait on the subagent: both of the parent's
    // scripted responses were already consumed.
    assert_eq!(provider.requests.lock().unwrap().len(), 2);

    let mut started = None;
    let mut tool_result = None;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::SubagentStarted { id, name, task } => {
                started = Some((id, name, task));
            }
            AgentEvent::ToolFinished { name, output } if name == "spawn_subagent" => {
                tool_result = Some(output);
            }
            _ => {}
        }
    }
    let (id, name, task) = started.expect("SubagentStarted was emitted");
    assert_eq!(id, 1);
    assert_eq!(name, "worker");
    assert_eq!(task, "investigate X");
    let tool_result = tool_result.expect("spawn_subagent's tool result was observed");
    assert!(!tool_result.is_error);
    assert!(
        tool_result.content.contains("Running in the background"),
        "{}",
        tool_result.content
    );

    // Let the detached subagent actually finish before the next turn.
    let deadline = Instant::now() + Duration::from_secs(10);
    while agent.ctx.subagents.pending_count() > 0 {
        assert!(
            Instant::now() < deadline,
            "background subagent did not finish in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // A follow-up turn's top-of-loop drain picks up the report: it's
    // injected into history and surfaced as SubagentFinished, without
    // the model ever having to ask for it.
    let (tx2, mut rx2) = mpsc::channel(64);
    agent
        .run_turn("anything happen?", tx2)
        .await
        .expect("second turn ok");

    let mut finished = None;
    while let Ok(event) = rx2.try_recv() {
        if let AgentEvent::SubagentFinished {
            id,
            name,
            completed,
            output,
            ..
        } = event
        {
            finished = Some((id, name, completed, output));
        }
    }
    let (id, name, completed, output) = finished.expect("SubagentFinished was emitted");
    assert_eq!(id, 1);
    assert_eq!(name, "worker");
    assert!(completed);
    assert_eq!(output, "found the answer");

    assert_eq!(
        agent
            .history()
            .iter()
            .filter(|m| m
                .text()
                .contains("background subagent #1 'worker' completed"))
            .count(),
        1,
        "the report appears exactly once in history"
    );
}

#[test]
fn error_classification_prefers_typed_provider_errors() {
    let permanent: anyhow::Error = crate::llm::ProviderError::http(401, "bad key").into();
    assert!(!error_is_transient(&permanent));
    let rate_limited: anyhow::Error = crate::llm::ProviderError::http(429, "slow down").into();
    assert!(error_is_transient(&rate_limited));
    let server: anyhow::Error = crate::llm::ProviderError::http(500, "oops").into();
    assert!(error_is_transient(&server));
    let transport: anyhow::Error = crate::llm::ProviderError::transport("reset").into();
    assert!(error_is_transient(&transport));
    // Context wrapping must not hide the classification.
    let wrapped = permanent.context("starting chat completion");
    assert!(!error_is_transient(&wrapped));
    // Unknown errors stay transient for robustness.
    assert!(error_is_transient(&anyhow::anyhow!("mid-stream drop")));
}

#[test]
fn failed_background_subagents_are_labeled_failed() {
    let note = subagent_note(&crate::tools::subagent_tasks::SubagentTaskResult {
        id: 3,
        name: "worker".to_string(),
        task: "doomed".to_string(),
        completed: false,
        output: "subagent failed: connection refused".to_string(),
        steps_used: 0,
        error: Some("connection refused".to_string()),
    });
    assert!(
        note.contains("'worker' failed: connection refused after 0 step(s)"),
        "{note}"
    );
    assert!(
        !note.contains("step budget"),
        "a hard error is not a budget stop: {note}"
    );
}

/// Test tool that fires the agent's cancel handle when executed, to
/// exercise mid-batch interruption deterministically.
struct CancelingTool {
    handle: Arc<Mutex<Option<CancelHandle>>>,
}

#[async_trait::async_trait]
impl crate::tools::Tool for CancelingTool {
    fn name(&self) -> &str {
        "cancel_me"
    }

    fn description(&self) -> &str {
        "Cancel the turn (test tool)."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        _args: Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        self.handle
            .lock()
            .unwrap()
            .as_ref()
            .expect("handle bound")
            .cancel();
        Ok(ToolOutput::ok("cancelling"))
    }
}

/// `done: true` chunk carrying several tool calls in one batch.
fn multi_tool_chunk(names: &[&str]) -> ChatChunk {
    ChatChunk {
        message: Some(ChatMessage::assistant_turn(
            "",
            Vec::new(),
            names
                .iter()
                .map(|name| ToolCall::new(name.to_string(), json!({})))
                .collect(),
        )),
        done: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn cancel_mid_batch_stops_the_turn_and_answers_skipped_calls() {
    let tmp = TempDir::new();
    let handle_slot = Arc::new(Mutex::new(None));
    let (mut registry, echo_calls) = recording_registry();
    registry.register(Arc::new(CancelingTool {
        handle: Arc::clone(&handle_slot),
    }));
    let (mut agent, provider) = test_agent_in(
        &tmp,
        // One completion: a two-call batch. The turn must stop before
        // asking for another.
        vec![vec![multi_tool_chunk(&["cancel_me", "echo"])]],
        Vec::new(),
        registry,
    );
    *handle_slot.lock().unwrap() = Some(agent.cancel_handle());

    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Stopped);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert!(
        echo_calls.lock().unwrap().is_empty(),
        "the call after the cancel never ran"
    );

    // Both tool calls are answered (the second synthetically) on ONE tool
    // message, so the persisted history carries no dangling tool_use and no
    // batch split across two messages.
    let persisted = agent.session().load_history().expect("session readable");
    let assistant = persisted
        .iter()
        .position(|m| m.role == Role::Assistant && m.tool_calls().len() == 2)
        .expect("assistant batch persisted");
    let calls = persisted[assistant].tool_calls();
    assert_eq!(persisted[assistant + 1].role, Role::Tool);
    assert_eq!(
        persisted.len(),
        assistant + 2,
        "one message answers the whole batch"
    );
    let results = persisted[assistant + 1].tool_results();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].tool_use_id, calls[0].id);
    assert_eq!(results[1].tool_use_id, calls[1].id);
    assert_eq!(results[1].name, "echo");
    assert!(
        results[1].content.contains("interrupted by user"),
        "{}",
        results[1].content
    );

    // The next turn is not poisoned by the stale cancel request.
    assert!(agent.cancel_handle().is_cancelled());
    agent.cancel.clear();
    assert!(!agent.cancel_handle().is_cancelled());
}

#[tokio::test]
async fn compaction_never_splits_a_tool_call_group() {
    // One scripted response: the summarization call.
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![final_chunk("a terse progress note")]]);
    // Arrange history so the naive cut (len - KEEP_RECENT) would land on
    // a tool result, splitting it from its assistant tool-call message.
    for i in 0..4 {
        agent.history.push(ChatMessage::user(format!("filler {i}")));
    }
    let mut assistant = ChatMessage::assistant("running a tool");
    assistant.push_tool_call(ToolCall::new("execute".to_string(), json!({})));
    agent.history.push(assistant); // index 5
    agent.history.push(ChatMessage::tool_result(
        "call_execute",
        "execute",
        "output",
    )); // index 6
    for i in 0..9 {
        agent.history.push(ChatMessage::user(format!("tail {i}")));
    }
    assert_eq!(agent.history.len(), 16, "naive cut would be index 6");

    let outcome = agent.compact_now().await;
    // Snapped back to the assistant at index 5, not past it onto the user:
    // the tool-call group stays the tail opener and 4 messages went.
    assert_eq!(outcome, CompactOutcome::Summarized(4));
    let assistant = agent
        .history
        .iter()
        .position(|m| !m.tool_calls().is_empty())
        .expect("tool-call message survived");
    assert_eq!(
        agent.history[assistant + 1].role,
        Role::Tool,
        "the tool call kept its result"
    );
}

#[tokio::test]
async fn drain_finished_notifications_reports_and_persists_once() {
    let (mut agent, _provider, _tmp) = test_agent(vec![]);
    agent.ctx.subagents.spawn("worker", "doomed", async {
        crate::tools::subagent_tasks::SubagentRunResult {
            completed: false,
            output: "subagent failed: boom".to_string(),
            steps_used: 0,
            error: Some("boom".to_string()),
        }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while agent.ctx.subagents.pending_count() > 0 {
        assert!(Instant::now() < deadline, "background subagent finished");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let notifications = agent.drain_finished_notifications();
    assert_eq!(notifications.len(), 1);
    match &notifications[0] {
        FinishedNotification::Subagent(task) => {
            assert_eq!(task.error.as_deref(), Some("boom"));
        }
        other => panic!("expected a subagent notification, got {other:?}"),
    }
    let note = agent.history().last().expect("note in history");
    assert_eq!(note.role, Role::System);
    assert!(note.text().contains("failed: boom"), "{}", note.text());

    // Persisted as a system note: a resume replays it.
    let replayed = agent.session().load_history().expect("session readable");
    assert!(
        replayed
            .iter()
            .any(|m| m.role == Role::System && m.text().contains("failed: boom")),
        "note persisted for resume"
    );

    assert!(
        agent.drain_finished_notifications().is_empty(),
        "each finish is reported exactly once"
    );
}

/// Runs do not nest. A subagent's tools are scoped from the registry the spawn
/// tool was built over, which never holds the spawn tool itself, so a subagent
/// that calls it anyway gets an error and starts nothing. A surface therefore
/// never has a run inside a run to draw.
#[tokio::test]
async fn a_subagent_cannot_start_a_subagent() {
    let tmp = TempDir::new();
    let sub_provider = ScriptedProvider::new(vec![
        vec![tool_call_chunk(
            "spawn_subagent",
            json!({"subagent": "worker", "task": "go deeper"}),
        )],
        vec![final_chunk("did it myself")],
    ]);
    let sub_hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        "sub-session".to_string(),
    ));
    let spawn_tool = subagent::SpawnSubagentTool::new(
        subagent::builtin_configs(),
        Arc::clone(&sub_provider) as _,
        Arc::new(ToolRegistry::new()),
        sub_hooks,
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(spawn_tool));
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "spawn_subagent",
                json!({"subagent": "worker", "task": "dig"}),
            )],
            vec![final_chunk("done")],
        ],
        Vec::new(),
        registry,
    );

    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("delegate this", tx).await.expect("turn ok");
    let (mut started, mut reports) = (0, Vec::new());
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::SubagentRunStarted { .. } => started += 1,
            AgentEvent::SubagentRunDone { output, .. } => reports.push(output),
            _ => {}
        }
    }
    assert_eq!(started, 1, "the nested call started no run of its own");
    assert_eq!(reports, ["did it myself"]);
    assert_eq!(
        sub_provider.requests.lock().unwrap().len(),
        2,
        "the subagent was told the call failed and went on"
    );
}

#[tokio::test]
async fn a_subagent_delegates_one_level_under_the_depth_limit() {
    let tmp = TempDir::new();
    // One provider serves the child and the grandchild, in call order.
    let sub_provider = ScriptedProvider::new(vec![
        vec![tool_call_chunk(
            "spawn_subagent",
            json!({"subagent": "worker", "task": "go deeper"}),
        )],
        vec![tool_call_chunk(
            "spawn_subagent",
            json!({"subagent": "worker", "task": "deeper still"}),
        )],
        vec![final_chunk("grandchild did it")],
        vec![final_chunk("child relayed it")],
    ]);
    let sub_hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        "sub-session".to_string(),
    ));
    let spawn_tool = subagent::SpawnSubagentTool::new(
        subagent::builtin_configs(),
        Arc::clone(&sub_provider) as _,
        Arc::new(ToolRegistry::new()),
        sub_hooks,
    )
    .with_max_depth(2);
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(spawn_tool));
    let (mut agent, _provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk(
                "spawn_subagent",
                json!({"subagent": "worker", "task": "dig"}),
            )],
            vec![final_chunk("done")],
        ],
        Vec::new(),
        registry,
    );

    let (tx, _rx) = mpsc::channel(256);
    agent.run_turn("delegate this", tx).await.expect("turn ok");
    let requests = sub_provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4, "child, grandchild twice, child again");
    let child_tools = |i: usize| -> Vec<String> {
        requests[i]
            .tools
            .iter()
            .map(|t| t.function.name.clone())
            .collect()
    };
    assert!(
        child_tools(0).iter().any(|n| n == "spawn_subagent"),
        "the child may delegate"
    );
    assert!(
        !child_tools(1).iter().any(|n| n == "spawn_subagent"),
        "the grandchild sits at the limit"
    );
    let last = format!("{:?}", requests[3].messages);
    assert!(
        last.contains("grandchild did it"),
        "the child got its child's report"
    );
}

/// A tool call during which the user types a message.
struct TypedMeanwhile;

#[async_trait::async_trait]
impl crate::tools::Tool for TypedMeanwhile {
    fn name(&self) -> &str {
        "slow_work"
    }

    fn description(&self) -> &str {
        "Work the user types during (test tool)."
    }

    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }

    async fn execute(
        &self,
        _args: Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, crate::tools::ToolError> {
        ctx.inbox.push(
            crate::tools::subagent_tasks::FROM_USER,
            "also update the docs",
        );
        Ok(ToolOutput::ok("the work's result"))
    }
}

#[tokio::test]
async fn a_message_typed_mid_turn_is_read_at_the_next_step_after_the_tool_result() {
    let tmp = TempDir::new();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(TypedMeanwhile));
    let (mut agent, provider) = test_agent_in(
        &tmp,
        vec![
            vec![tool_call_chunk("slow_work", json!({}))],
            vec![final_chunk("docs too, then")],
        ],
        Vec::new(),
        registry,
    );
    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("fix the bug", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    let mut read = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::UserMessageRead(text) = event {
            read.push(text);
        }
    }
    assert_eq!(
        read,
        ["also update the docs"],
        "said once, when it was read"
    );

    // The second request carries the tool's result and then the message, as
    // the user's own words rather than a note about them.
    let requests = provider.requests.lock().unwrap();
    let last: Vec<(Role, String)> = requests[1]
        .messages
        .iter()
        .rev()
        .take(2)
        .map(|m| (m.role, m.text()))
        .collect();
    assert_eq!(last[0], (Role::User, "also update the docs".to_string()));
    assert_eq!(last[1].0, Role::Tool);
    assert!(last[1].1.contains("the work's result"), "{last:?}");
    assert!(agent.inbox().take_user().is_empty(), "read exactly once");
}

#[tokio::test]
async fn a_message_the_turn_ended_too_soon_to_read_waits_for_the_surface() {
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![final_chunk("done")]]);
    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("hello", tx).await.expect("turn ok");
    // Typed while the last reply streamed: no step is left to read it.
    agent
        .inbox()
        .push(crate::tools::subagent_tasks::FROM_USER, "one more thing");
    let before = agent.history().len();
    assert!(agent.drain_finished_notifications().is_empty());
    assert_eq!(
        agent.history().len(),
        before,
        "the idle drain must not file it as a note with no turn to answer it"
    );
    assert_eq!(agent.inbox().take_user(), ["one more thing"]);
}

#[tokio::test]
async fn monitor_lines_and_agent_mail_reach_history_once() {
    let (mut agent, _provider, _tmp) = test_agent(vec![]);
    let child = tokio::process::Command::new("sh")
        .args(["-c", "echo build ok; echo tests failed"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("sh spawns");
    let id = agent
        .ctx
        .tasks
        .spawn_monitor("ci", "echo", child, Duration::from_secs(10));
    agent.ctx.inbox.push("agent:1 worker", "found the bug");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !agent
        .ctx
        .tasks
        .status(id)
        .is_some_and(|status| status.is_finished())
    {
        assert!(Instant::now() < deadline, "monitor finished");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    agent.drain_finished_notifications();
    let notes: Vec<String> = agent
        .history()
        .iter()
        .filter(|m| m.role == Role::System)
        .map(|m| m.text())
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n == "[message from agent:1 worker] found the bug"),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n == "[monitor #1 'ci']\nbuild ok\ntests failed"),
        "{notes:?}"
    );
    let before = agent.history().len();
    agent.drain_finished_notifications();
    assert_eq!(
        agent.history().len(),
        before,
        "each line, message and exit is reported once"
    );
}

#[tokio::test]
async fn side_question_answers_without_touching_history_or_session() {
    let (agent, provider, _tmp) = test_agent(vec![vec![final_chunk("forty-two")]]);
    let before = agent.history().len();
    let session_bytes_before = std::fs::metadata(agent.session().path())
        .map(|m| m.len())
        .unwrap_or(0);

    let answer = agent
        .answer_side_question("what is 6 * 7?")
        .await
        .expect("side question answers");
    assert_eq!(answer, "forty-two");

    // History and the session file are untouched, that is the whole point.
    assert_eq!(agent.history().len(), before, "history unchanged");
    let session_bytes_after = std::fs::metadata(agent.session().path())
        .map(|m| m.len())
        .unwrap_or(0);
    assert_eq!(
        session_bytes_after, session_bytes_before,
        "session file unchanged"
    );

    // The forked call carried no tools and included the conversation.
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty(), "side questions are tool-less");
    assert!(
        requests[0]
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.text().contains("what is 6 * 7?")),
        "question reached the model"
    );
    assert!(
        requests[0]
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.text().contains("NO tools")),
        "system reminder constrains the model"
    );
}

#[tokio::test]
async fn clear_kills_background_work_and_resets_todos() {
    let (mut agent, _provider, _tmp) = test_agent(vec![]);
    agent
        .ctx
        .todos
        .lock()
        .unwrap()
        .push(crate::tools::todo::TodoItem {
            content: "stale item".to_string(),
            status: crate::tools::todo::TodoStatus::Pending,
            active_form: None,
        });
    agent.ctx.subagents.spawn("worker", "slow", async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        crate::tools::subagent_tasks::SubagentRunResult {
            completed: true,
            output: "never".to_string(),
            steps_used: 1,
            error: None,
        }
    });
    let old_session = agent.session().path().to_path_buf();

    agent.clear().expect("clear ok");
    let new_session_path = agent.session().path().to_path_buf();

    assert_ne!(new_session_path, old_session, "fresh session file");
    assert!(agent.ctx.todos.lock().unwrap().is_empty(), "todos reset");
    assert_eq!(agent.ctx.subagents.pending_count(), 0);
    assert!(
        agent.ctx.subagents.list().is_empty(),
        "old subagents detached"
    );
    assert!(agent.ctx.tasks.list().is_empty(), "old tasks detached");
    assert!(
        agent.drain_finished_notifications().is_empty(),
        "nothing from the old conversation leaks into the new one"
    );
    assert_eq!(
        agent.usage().session_totals(),
        (0, 0),
        "session token counters zeroed with the wiped conversation"
    );
    // context_tokens falls back to an estimate of the remaining system
    // prompt (history was truncated to 1).
    assert!(
        agent.context_tokens() > 0,
        "post-clear meter reflects the system prompt only"
    );

    // The real sessions dir was touched: clean up the empty file.
    let _ = std::fs::remove_file(new_session_path);
}

#[tokio::test]
async fn default_budget_runs_past_the_old_step_ceiling() {
    // 30 tool-calling steps, then a final answer. The default budget is
    // unlimited, so it carries the turn to the end.
    let tmp = TempDir::new();
    let (registry, calls) = recording_registry();
    let mut responses: Vec<Vec<ChatChunk>> = (0..30)
        .map(|_| vec![tool_call_chunk("echo", json!({}))])
        .collect();
    responses.push(vec![final_chunk("done")]);
    let (mut agent, _provider) = test_agent_in(&tmp, responses, Vec::new(), registry);
    assert_eq!(agent.config.max_steps, StepBudget::UNLIMITED);

    let (tx, _rx) = mpsc::channel(256);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");

    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(calls.lock().unwrap().len(), 30, "every step ran");
}

#[tokio::test]
async fn configured_cap_still_ends_the_turn() {
    let tmp = TempDir::new();
    let (registry, calls) = recording_registry();
    // More tool calls than the cap allows: the loop must stop at the cap.
    let responses: Vec<Vec<ChatChunk>> = (0..3)
        .map(|_| vec![tool_call_chunk("echo", json!({}))])
        .collect();
    let (mut agent, _provider) = test_agent_in(&tmp, responses, Vec::new(), registry);
    agent.config.max_steps = StepBudget::new(3);

    let (tx, _rx) = mpsc::channel(256);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");

    assert_eq!(reason, DoneReason::MaxSteps);
    assert_eq!(calls.lock().unwrap().len(), 3, "stopped at the cap");
}

#[tokio::test]
async fn streaming_assembles_split_deltas_and_keeps_thinking_out_of_history() {
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![
        ChatChunk::text("pondering deeply", true),
        ChatChunk::text("Hel", false),
        ChatChunk::text("lo world", false),
        final_chunk(""),
    ]]);

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent.run_turn("hi", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);

    let mut text = String::new();
    let mut thinking = String::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::TextDelta(delta) => text.push_str(&delta),
            AgentEvent::ThinkingDelta(delta) => thinking.push_str(&delta),
            _ => {}
        }
    }
    assert_eq!(text, "Hello world", "split deltas reassemble in order");
    assert_eq!(thinking, "pondering deeply", "reasoning is surfaced");

    let assistant = agent
        .history()
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .expect("assistant message");
    assert_eq!(assistant.text(), "Hello world");
    let persisted = agent.session().load_messages().expect("session readable");
    assert!(
        persisted.iter().all(|m| !m.text().contains("pondering")),
        "thinking never reaches history or disk"
    );
}

#[tokio::test]
async fn a_transient_stream_failure_emits_stream_retrying_then_recovers() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::flaky(1, vec![vec![final_chunk("second try")]]);
    let mut agent = test_agent_with(&tmp, Arc::clone(&provider), Vec::new(), ToolRegistry::new());
    agent.config.retry_base_secs = 0;
    agent.config.retry_max_secs = 0;

    let (tx, mut rx) = mpsc::channel(256);
    let reason = agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(reason, DoneReason::Completed);
    assert_eq!(provider.requests.lock().unwrap().len(), 2, "retried once");

    let mut retrying = 0;
    let mut text = String::new();
    let mut errors = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::StreamRetrying => retrying += 1,
            AgentEvent::TextDelta(delta) => text.push_str(&delta),
            AgentEvent::Error(message) => errors.push(message),
            _ => {}
        }
    }
    assert_eq!(
        retrying, 1,
        "consumers are told to drop their partial buffer exactly once"
    );
    assert_eq!(text, "second try");
    assert!(
        errors.iter().any(|e| e.contains("retrying")),
        "the outage is surfaced: {errors:?}"
    );
    assert!(
        !agent.llm_breaker.is_open(),
        "one flake never trips the breaker"
    );
}

#[tokio::test]
async fn a_failed_summary_falls_back_to_truncating_the_middle() {
    // The summarization call streams an empty reply, which counts as a
    // summary failure, the middle span is dropped instead, and a note in its
    // place says so.
    let (mut agent, _provider, _tmp) = test_agent(vec![vec![final_chunk("")]]);
    let extra = KEEP_RECENT + 5;
    for i in 0..extra {
        agent.history.push(ChatMessage::user(format!("msg {i}")));
    }
    let before = agent.history.len();

    let outcome = agent.compact_now().await;
    match &outcome {
        CompactOutcome::Truncated { count, error } => {
            assert_eq!(*count, before - 1 - KEEP_RECENT);
            assert!(error.contains("empty summary"), "{error}");
        }
        other => panic!("expected truncation, got {other:?}"),
    }
    assert!(outcome.describe().contains("truncation"));

    assert_eq!(agent.history.len(), 2 + KEEP_RECENT);
    let note = agent.history[1].text();
    assert!(
        note.starts_with(
            "[Compacted progress summary]\n[No summary could be written (empty summary)"
        ) && note.contains(&format!(
            "{} earlier messages were dropped",
            before - 1 - KEEP_RECENT
        )),
        "the fallback path marks what it dropped: {note}"
    );
    assert_eq!(agent.history[0].role, Role::System);
    assert_eq!(
        agent.history.last().unwrap().text(),
        format!("msg {}", extra - 1),
        "the recent tail survives verbatim"
    );
    assert_eq!(
        agent.usage().last_prompt_tokens(),
        None,
        "stale prompt size cleared even on the fallback path"
    );
}

#[tokio::test]
async fn rolling_summarization_chains_oversized_spans_through_chunk_summaries() {
    let (mut agent, provider, _tmp) = test_agent(vec![
        vec![final_chunk("summary of part one")],
        vec![final_chunk("summary of everything")],
    ]);
    // One middle message larger than a single summarization chunk (the byte
    // ceiling, with no window known), made of multibyte characters so the
    // split must respect char boundaries.
    agent.history.push(ChatMessage::user("é".repeat(30_000)));
    for i in 0..KEEP_RECENT {
        agent.history.push(ChatMessage::user(format!("tail {i}")));
    }

    let outcome = agent.compact_now().await;
    assert_eq!(outcome, CompactOutcome::Summarized(1));

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one summarization pass per chunk");
    let second_blob = &requests[1].messages[1].text();
    assert!(
        second_blob.contains("[Progress summary of the transcript so far]"),
        "the second pass sees the first pass's summary"
    );
    assert!(second_blob.contains("summary of part one"));
    assert!(second_blob.contains("[Transcript continues]"));
    drop(requests);

    assert!(
        agent.history.iter().any(|m| m
            .text()
            .contains("[Compacted progress summary]\nsummary of everything")),
        "the final rolling summary is what lands in history"
    );
}

#[test]
fn leaving_plan_mode_also_leaves_omakase() {
    let tmp = TempDir::new();
    let (mut agent, _provider) = test_agent_in(&tmp, Vec::new(), Vec::new(), ToolRegistry::new());

    agent.set_omakase(true);
    assert!(agent.plan_mode(), "omakase implies plan mode");
    assert!(agent.omakase());
    assert!(agent.history[0].text().contains("Omakase"));
    assert!(agent.history[0].text().contains("PLAN MODE"));

    agent.set_plan_mode(false);
    assert!(!agent.omakase(), "no omakase without the plan phase");
    assert!(!agent.history[0].text().contains("Omakase"));
    assert!(!agent.history[0].text().contains("PLAN MODE"));
}

/// A one-lens, no-judge ultra engine. One candidate makes the scripted
/// provider's queue deterministic: the pre-phase takes exactly one response
/// (the draft), the main loop the next.
fn ultra_engine() -> Arc<ultra::UltraEngine> {
    Arc::new(ultra::UltraEngine {
        lenses: vec![subagent::SubagentConfig {
            name: "implementer".to_string(),
            description: "drafts".to_string(),
            system_prompt: "draft it".to_string(),
            tool_scope: None,
            max_steps: StepBudget::new(1),
        }],
        judge: ultra::builtin_judge(),
        judges: 0,
        timeout: Duration::from_secs(30),
        max_draft_chars: 6_000,
        // No panel seats: these tests run ultra on its own, which is the
        // council falling back to the session's own client and model.
        seats: Vec::new(),
    })
}

#[tokio::test]
async fn ultra_guidance_lives_for_one_turn_and_is_never_persisted() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::new(vec![
        vec![final_chunk("draft: rename the flag in cli.rs")], // turn 1 candidate
        vec![final_chunk("renamed it")],                       // turn 1 main loop
        vec![final_chunk("draft: and the docs too")],          // turn 2 candidate
        vec![final_chunk("done")],                             // turn 2 main loop
    ]);
    let mut agent = test_agent_with(&tmp, provider.clone(), Vec::new(), ToolRegistry::new());
    agent.set_ultra(Some(ultra_engine()));

    let (tx, mut rx) = mpsc::channel(64);
    agent.run_turn("rename the flag", tx.clone()).await.unwrap();

    // The drafts reached the model that acts on them...
    let main_turn = provider.requests.lock().unwrap()[1].clone();
    let injected: Vec<&ChatMessage> = main_turn
        .messages
        .iter()
        .filter(|message| ultra::is_guidance(message))
        .collect();
    assert_eq!(injected.len(), 1, "exactly one guidance block");
    assert!(injected[0].text().contains("rename the flag in cli.rs"));

    // ...and the surface got them too, or they would be readable nowhere:
    // the candidate's pane retires within seconds and a system message is
    // never rendered in the transcript.
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events.iter().any(|event| matches!(
            event,
            AgentEvent::UltraGuidance { guidance, .. }
                if guidance.contains("rename the flag in cli.rs")
        )),
        "the drafts are surfaced for the user to keep"
    );

    // The turn is over, so the advice about it is over.
    assert!(
        !agent.history.iter().any(ultra::is_guidance),
        "guidance is turn-scoped: left in, one block per ultra turn accumulates in the window \
         and every later turn re-sends drafts about requests that were already answered"
    );
    assert!(
        !agent
            .session()
            .load_messages()
            .expect("session loads")
            .iter()
            .any(ultra::is_guidance),
        "and it is not in the session either, so /resume does not bring it back"
    );

    // A second ultra turn sees its own drafts and none of the last turn's.
    agent.run_turn("now the docs", tx).await.unwrap();
    let second_turn = provider.requests.lock().unwrap()[3].clone();
    let injected: Vec<&ChatMessage> = second_turn
        .messages
        .iter()
        .filter(|message| ultra::is_guidance(message))
        .collect();
    assert_eq!(injected.len(), 1, "still exactly one, not two");
    assert!(injected[0].text().contains("and the docs too"));
    assert!(
        !injected[0].text().contains("rename the flag in cli.rs"),
        "last turn's drafts are gone"
    );
}

/// Provider that raises the parent's cancel handle as soon as it is asked
/// for a completion, and then never answers, the interrupt that arrives
/// while the ultra fan-out is mid-stream, which is when a user is most
/// likely to press Ctrl-C (nothing streams during the pre-phase).
struct CancelOnCallProvider {
    handle: Arc<Mutex<Option<CancelHandle>>>,
}

#[async_trait::async_trait]
impl LlmProvider for CancelOnCallProvider {
    async fn health(&self) -> Result<()> {
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
        Ok(true)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn chat_stream(&self, _request: ChatRequest) -> Result<crate::llm::ChatStream> {
        self.handle
            .lock()
            .unwrap()
            .as_ref()
            .expect("handle bound")
            .cancel();
        // Never answers: the run can only end by being cancelled.
        tokio::time::sleep(Duration::from_secs(3_600)).await;
        unreachable!("the cancelled run is dropped long before this")
    }

    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }

    fn label(&self) -> String {
        "cancel-on-call".to_string()
    }
}

#[tokio::test]
async fn cancelling_the_turn_stops_the_ultra_fanout_and_closes_its_panes() {
    let tmp = TempDir::new();
    let slot = Arc::new(Mutex::new(None));
    let provider = Arc::new(CancelOnCallProvider {
        handle: Arc::clone(&slot),
    });
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider,
        ToolRegistry::new(),
        Config::default(),
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    agent.set_usage_log(None);
    agent.set_ultra(Some(ultra_engine()));
    // Exactly what the TUI does before it hands the agent to the turn task:
    // it keeps this handle, and Ctrl-C raises it (see `AppAction::Interrupt`).
    *slot.lock().unwrap() = Some(agent.cancel_handle());

    let (tx, mut rx) = mpsc::channel(64);
    let reason = agent
        .run_turn("something slow", tx)
        .await
        .expect("no error");
    assert_eq!(
        reason,
        DoneReason::Stopped,
        "the turn ends, and ends stopped"
    );

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    let opened: Vec<u64> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::SubagentRunStarted { run, .. } => Some(*run),
            _ => None,
        })
        .collect();
    assert_eq!(opened.len(), 1, "the candidate's pane opened");
    let closed: Vec<(u64, bool)> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::SubagentRunDone { run, completed, .. } => Some((*run, *completed)),
            _ => None,
        })
        .collect();
    assert_eq!(
        closed,
        [(opened[0], false)],
        "and it was closed out on the way through: a pane the fan-out leaves at 'running' \
         never retires off the rail, because retirement keys off `finished`"
    );
    assert!(
        !agent.history.iter().any(ultra::is_guidance),
        "a cancelled pre-phase injects nothing"
    );
}

#[tokio::test]
async fn ultra_candidates_bill_the_parents_usage_log() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::new(vec![
        vec![usage_chunk("draft: do it", 500, 80)], // the candidate
        vec![usage_chunk("did it", 200, 30)],       // the main loop
    ]);
    let mut agent = test_agent_with(&tmp, provider, Vec::new(), ToolRegistry::new());
    agent.set_ultra(Some(ultra_engine()));

    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("do it", tx).await.unwrap();

    assert_eq!(
        agent.usage().turn_totals(),
        (700, 110),
        "the candidate's tokens are the turn's tokens — an ultra turn that reported only the \
         main agent's spend would understate itself several times over, under a chip that \
         advertises exactly that multiplier"
    );
    let log = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("usage log written");
    assert!(log.contains("\"prompt_tokens\":700"), "{log}");
}

// ---------------------------------------------------------------------------
// The data event: cloning, recording, replay
// ---------------------------------------------------------------------------

/// Every shape the event stream carries has to survive being written down and
/// read back, because that is the whole reason the reply channels moved off it:
/// a recording, a replay and (later) a peer all go through exactly this path.
/// The structured payloads are the ones that break: a tool result, an image
/// reference, a hook outcome, a task status, a gate ticket. Those are what
/// this pins.
/// The report/request split, and specifically the half of it that is easy to
/// get backwards.
///
/// A gate-bearing event *looks* like a request: something is waiting for an
/// answer. It is still a report, because the question is a fact about the
/// sender's turn and a watcher should see it; what a watcher must not get is
/// the ability to answer, and that is taken away by voiding the ticket rather
/// than by refusing to carry the event. Getting this backwards does not fail
/// any other test: it just silently stops peers from seeing plan reviews.
#[test]
fn a_gate_is_a_report_and_a_command_line_is_a_request() {
    let (gate, _verdict) = PlanGate::open();
    let (interview, _answers) = InterviewGate::open();

    assert!(
        AgentEvent::CommandRequested("/model gpt-5.3-codex".into()).is_request(),
        "a slash-command line asks this machine to act"
    );
    assert!(
        !AgentEvent::PlanReady {
            plan: "1. read\n2. write".into(),
            gate,
        }
        .is_request(),
        "a plan review is a fact about the sender's turn"
    );
    assert!(
        !AgentEvent::Interview {
            questions: Vec::new(),
            gate: interview,
        }
        .is_request(),
        "an interview is a fact about the sender's turn"
    );
    assert!(!AgentEvent::TextDelta("hello".into()).is_request());
    assert!(!AgentEvent::StreamRetrying.is_request());
}

#[test]
fn agent_events_round_trip_through_serde() {
    let (gate, _verdict) = PlanGate::open();
    let (interview, _answers) = InterviewGate::open();
    let events = vec![
        AgentEvent::TextDelta("hello".to_string()),
        AgentEvent::ToolStarted {
            name: "execute".to_string(),
            args: json!({ "command": "ls" }),
        },
        AgentEvent::ToolFinished {
            name: "execute".to_string(),
            output: ToolOutput::error("no such file"),
        },
        AgentEvent::Images {
            source: ImageSource::Tool("render_chart".to_string()),
            images: vec![crate::agent::images::ImageRef {
                path: PathBuf::from("/tmp/chart.png"),
                mime: "image/png".to_string(),
                bytes: 4096,
            }],
        },
        AgentEvent::HookFired {
            event: "pre_tool_use".to_string(),
            command: "./check.sh".to_string(),
            outcome: crate::ext::hooks::HookOutcome::Blocked("deploy is frozen".to_string()),
        },
        AgentEvent::TaskFinished {
            id: 3,
            command: "sleep 1".to_string(),
            status: crate::tools::tasks::TaskStatus::Done(0),
        },
        AgentEvent::PlanReady {
            plan: "1. do it".to_string(),
            gate,
        },
        AgentEvent::Interview {
            questions: vec![InterviewQuestion {
                question: "which database?".to_string(),
                options: vec!["sqlite".to_string(), "postgres".to_string()],
            }],
            gate: interview,
        },
        AgentEvent::Done {
            reason: DoneReason::MaxSteps,
        },
    ];

    for event in events {
        let written = serde_json::to_string(&event).expect("event serializes");
        let read_back: AgentEvent = serde_json::from_str(&written).expect("event deserializes");
        assert_eq!(
            serde_json::to_string(&read_back).expect("re-serializes"),
            written,
            "round trip changed the event: {written}"
        );
    }
}

/// Teeing the stream must not tee the answer. Two consumers can hold the same
/// request, which is the point of a clonable event, but the turn is waiting on
/// exactly one verdict, so the first to claim the gate is the one that gives
/// it and the second finds it spent.
#[test]
fn only_one_clone_of_a_plan_event_can_answer_it() {
    let (gate, mut verdict) = PlanGate::open();
    let event = AgentEvent::PlanReady {
        plan: "1. do it".to_string(),
        gate,
    };
    let teed = event.clone();

    let (AgentEvent::PlanReady { gate: first, .. }, AgentEvent::PlanReady { gate: second, .. }) =
        (event, teed)
    else {
        panic!("both copies are plan events");
    };
    assert!(
        first.answer(PlanVerdict::approve()),
        "the consumer that claims first answers"
    );
    assert!(
        !second.answer(PlanVerdict::reject("too big")),
        "the second consumer finds the gate already spent"
    );
    assert!(
        verdict.try_recv().expect("verdict delivered").approved,
        "the turn sees the first answer and only the first"
    );
}

/// Dropping a claimed gate is how a surface that goes away mid-review reports
/// "no verdict": the tool must come back to plan mode rather than park forever.
#[test]
fn a_dropped_claim_leaves_the_gate_unanswered() {
    let (gate, mut verdict) = PlanGate::open();
    drop(gate.claim().expect("the gate is open"));
    assert!(
        verdict.try_recv().is_err(),
        "no verdict was sent, and none can be now"
    );
    assert!(
        !gate.answer(PlanVerdict::approve()),
        "a claimed gate cannot be claimed again"
    );
}

/// Every shared handle the agent hands out has a surface holding it.
///
/// These accessors exist for exactly one reason: a turn takes the `Agent` out
/// of its slot, so anything a surface needs *during* a turn has to be a cloned
/// `Arc` it took beforehand. An accessor of this kind with no caller is not
/// harmless dead code, it is a feature that silently does not work at the one
/// moment it was built for, and it reads as finished because the accessor,
/// the registry and the tests around them are all present and green.
///
/// `task_registry` is the example: if `App` took `subagent_registry` and not
/// this one, `/bashes` would answer "unavailable while a turn is running",
/// during a turn, which is the only time a background task exists to list.
///
/// Grepping is the honest instrument, as it is for the console-ownership test
/// in `trust.rs`: the failure is the *absence* of a call, and no runtime
/// assertion can observe a call that nobody makes.
#[test]
fn every_shared_registry_handle_is_held_by_a_surface() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    // Accessor -> the file that must take it before a turn starts.
    let wiring = [
        ("subagent_registry()", "tui/app/runtime.rs"),
        ("task_registry()", "tui/app/runtime.rs"),
    ];

    for (accessor, expected) in wiring {
        let mut callers: Vec<String> = Vec::new();
        for path in rust_sources(&root) {
            let rel = path
                .strip_prefix(&root)
                .expect("under src")
                .display()
                .to_string();
            // The definition itself lives in agent/mod.rs; a mention there is
            // the signature, not a call.
            if rel == "agent/mod.rs" || rel.ends_with("tests.rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read a source file");
            if source.contains(accessor) {
                callers.push(rel);
            }
        }
        assert!(
            callers.iter().any(|c| c == expected),
            "`Agent::{accessor}` exists so a surface can use it while a turn holds the agent, \
             and {expected} does not take it. Found in: {callers:?}"
        );
    }
}

/// Exactly one function composes a session's tool registry.
///
/// A second copy of `build_tool_registry` (native + scripted + MCP + spawner
/// composition) would mean every tool added to the shared builder has to be
/// remembered in it. A tool missed there works on some surfaces and does
/// nothing on others, with no refusal and no message, and `/reload` would come
/// back through the same copy.
///
/// A test that asserts a tool is registered can only ever check the composer it
/// knows about. This one asserts there is exactly one composer to know about,
/// which closes the "written, documented, green, never registered" defect
/// class at the source rather than one tool at a time. `SpawnSubagentTool::new`
/// is the marker: a registry that has the spawner on top is a session's
/// registry.
#[test]
fn only_one_function_composes_a_sessions_tool_registry() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut composers: Vec<String> = Vec::new();
    for path in rust_sources(&root) {
        let rel = path
            .strip_prefix(&root)
            .expect("under src")
            .display()
            .to_string();
        if rel.ends_with("tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("read a source file");
        // Cut the inline test module off first: those build fixture
        // registries, not sessions.
        let production = source
            .split("\n#[cfg(test)]\nmod tests {")
            .next()
            .unwrap_or_default();
        if production.contains("SpawnSubagentTool::new") {
            composers.push(rel);
        }
    }
    composers.sort();
    assert_eq!(
        composers,
        vec!["agent/mod.rs".to_string()],
        "a surface is composing its own registry again; every tool added to \
         `build_tool_registry` now has to be remembered there too"
    );
}

// -- code mode (`run_code`) -------------------------------------------------

/// Build the registry the way a real session does, for a given config.
async fn code_mode_registry(config: &Config) -> ToolRegistry {
    let tmp = TempDir::new();
    let client: Arc<dyn LlmProvider> = ScriptedProvider::new(Vec::new());
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        "code-mode-test".to_string(),
    ));
    let manager = crate::ext::mcp::McpManager::empty();
    let (registry, _model) = build_tool_registry(config, &client, &hooks, &manager)
        .await
        .expect("build the registry");
    registry
}

fn advertises(registry: &ToolRegistry, name: &str) -> bool {
    registry
        .specs()
        .iter()
        .any(|spec| spec.function.name == name)
}

/// Off by default, and off means absent from *both* rosters.
///
/// `specs()` is the sole input to the native `tools` array and to
/// `render_tool_protocol`, which is the JSON fallback's roster, so there is no
/// second place to remember, but that is a property worth asserting rather
/// than assuming, because a disabled code mode has to be byte-identical to a
/// build without it.
#[tokio::test]
async fn code_mode_is_off_by_default_and_absent_from_every_roster() {
    let config = Config::default();
    assert!(!config.code_mode, "the default must stay off");

    let registry = code_mode_registry(&config).await;
    assert!(
        registry
            .get(crate::tools::code::RUN_CODE_TOOL_NAME)
            .is_none(),
        "not registered"
    );
    assert!(!advertises(&registry, "run_code"), "not in the tools array");
    let protocol = prompts::render_tool_protocol(&registry.specs());
    assert!(
        !protocol.contains("run_code"),
        "and not in the JSON protocol roster either"
    );
}

/// The gate that is the whole requirement rather than belt and braces: a model
/// with no native tool calling never sees `run_code`, whatever the config says.
///
/// `render_tool_protocol` is deliberately full fidelity because it is the only
/// place such a model learns a tool exists, and the argument here is a
/// multi-line Lua program with quotes and backslashes inside a JSON string,
/// hand-emitted by a model `parse_json_tool_call` already assumes misformats
/// two-field calls. The failure is not "the program errors", it is "the JSON
/// does not parse and the turn stalls", on surfaces where nobody is watching.
#[tokio::test]
async fn code_mode_is_absent_on_the_json_protocol() {
    let tmp = TempDir::new();
    let config = Config {
        code_mode: true,
        ..Config::default()
    };
    // Asserted on the agent rather than on `build_tool_registry`, because the
    // agent is where the gate is and the registry is deliberately built with
    // the tool in it (see that function's doc: one gate, so a `/reload` on a
    // fallback model cannot leave a stale snapshot behind).
    let registry = code_mode_registry(&config).await;
    assert!(
        registry
            .get(crate::tools::code::RUN_CODE_TOOL_NAME)
            .is_some(),
        "the builder registers it whenever the config asks for it"
    );

    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let agent = Agent::new(
        ScriptedProvider::new(Vec::new()),
        registry,
        config,
        Vec::new(),
        tmp.0.clone(),
        session,
        false,
        hooks,
    )
    .expect("build agent");
    assert!(
        agent
            .dispatcher
            .registry()
            .get(crate::tools::code::RUN_CODE_TOOL_NAME)
            .is_none(),
        "a fallback model must not be offered a Lua program as an argument"
    );
    let protocol = prompts::render_tool_protocol(&agent.dispatcher.registry().specs());
    assert!(!protocol.contains("run_code"), "{protocol:.400}");
    assert!(
        !agent.history[0].text().contains("run_code"),
        "and the composed prompt must not name it either"
    );
}

/// A `/reload` performed while on a fallback model must not leave the stash
/// holding a snapshot of the tool set the reload replaced.
///
/// The sequence to guard: `/model <fallback>` takes `run_code` out of the
/// registry but keeps the stash, `/reload` hands over a registry built
/// *without* `run_code`, and `/model <native>` must not put the pre-reload
/// tool back, which would leave `wizard.tools()` listing a roster that no
/// longer exists and missing everything the reload added.
#[test]
fn a_reload_on_a_fallback_model_still_refreshes_the_code_mode_snapshot() {
    let tmp = TempDir::new();
    let config = Config {
        code_mode: true,
        ..Config::default()
    };
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));

    let stale = Arc::new(crate::tools::code::RunCodeTool::new(
        Arc::new(ToolRegistry::new()),
        Arc::clone(&hooks),
    ));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::clone(&stale) as Arc<dyn crate::tools::Tool>);
    let mut agent = Agent::new(
        ScriptedProvider::new(Vec::new()),
        registry,
        config,
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks.clone(),
    )
    .expect("build agent");
    agent.set_usage_log(Some(tmp.0.join("usage.jsonl")));

    // `/model` to something that cannot carry it.
    agent.set_model("a-small-local-model".to_string(), false);

    // `/reload`, which now always composes the tool.
    let fresh = Arc::new(crate::tools::code::RunCodeTool::new(
        Arc::new(ToolRegistry::new()),
        Arc::clone(&hooks),
    ));
    let mut reloaded = ToolRegistry::new();
    reloaded.register(Arc::clone(&fresh) as Arc<dyn crate::tools::Tool>);
    agent.set_registry(reloaded);
    let name = crate::tools::code::RUN_CODE_TOOL_NAME;
    assert!(
        agent.dispatcher.registry().get(name).is_none(),
        "still a fallback model, so still not advertised"
    );

    // ... and back.
    agent.set_model("a-model-with-tools".to_string(), true);
    let restored = agent
        .dispatcher
        .registry()
        .get(name)
        .expect("restored on the way back");
    assert!(
        Arc::ptr_eq(
            restored,
            &(Arc::clone(&fresh) as Arc<dyn crate::tools::Tool>)
        ),
        "the reload's tool, not the one it replaced"
    );
}

/// The defect class where a tool is written, documented, green, and never
/// actually registered.
#[tokio::test]
async fn code_mode_registers_when_enabled() {
    let config = Config {
        code_mode: true,
        ..Config::default()
    };
    let registry = code_mode_registry(&config).await;
    let tool = registry
        .get(crate::tools::code::RUN_CODE_TOOL_NAME)
        .expect("registered when the config asks for it and the model can carry it");
    assert_eq!(tool.access(), crate::tools::ToolAccess::Execute);
    assert_eq!(tool.kind(), crate::tools::ToolKind::Native);
    assert!(advertises(&registry, "run_code"));
}

/// A mid-session `/model` switch takes it away and gives it back.
///
/// Without this, switching to a small local model leaves a tool whose argument
/// is a multi-line Lua program advertised on the JSON fallback protocol, which
/// does not fail loudly, it stalls the turn.
#[test]
fn switching_to_a_fallback_model_removes_run_code_and_switching_back_restores_it() {
    let tmp = TempDir::new();
    let config = Config {
        code_mode: true,
        ..Config::default()
    };
    let provider = ScriptedProvider::new(Vec::new());
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tools::code::RunCodeTool::new(
        Arc::new(ToolRegistry::new()),
        Arc::clone(&hooks),
    )));
    let mut agent = Agent::new(
        provider,
        registry,
        config,
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    agent.set_usage_log(Some(tmp.0.join("usage.jsonl")));

    let name = crate::tools::code::RUN_CODE_TOOL_NAME;
    assert!(agent.dispatcher.registry().get(name).is_some());

    agent.set_model("a-small-local-model".to_string(), false);
    assert!(
        agent.dispatcher.registry().get(name).is_none(),
        "a fallback model must not keep it"
    );
    let prompt = agent.history[0].text();
    assert!(
        !prompt.contains("run_code"),
        "and the recomposed JSON protocol section must not name it: {prompt:.400}"
    );

    agent.set_model("a-model-with-tools".to_string(), true);
    assert!(
        agent.dispatcher.registry().get(name).is_some(),
        "and switching back restores it, from the stash rather than a rebuild"
    );
}

/// A finished turn's event channel closes.
///
/// `run_turn` publishes the turn's sender to the process-wide plugin host
/// slot so a plugin's `wizard.ui.notify` lands in *this* turn's transcript.
/// That slot is replaced only by the next bind, so without an explicit
/// release at turn end the clone outlives the turn and the channel never
/// closes. Every caller that collects a turn by draining until the channel
/// ends, like the fleet's planning turn, would then hang rather than fail.
///
/// Asserted with a timeout for that reason: a failure here must show in two
/// seconds, not run until somebody kills the runner.
#[tokio::test]
async fn a_finished_turns_event_channel_closes() {
    let (mut agent, _provider, tmp) = test_agent(vec![vec![final_chunk("done")]]);
    let _ = &tmp;
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(64);
    let collector = tokio::spawn(async move {
        let mut count = 0usize;
        while rx.recv().await.is_some() {
            count += 1;
        }
        count
    });
    agent.run_turn("hello", tx).await.expect("turn runs");
    let events = tokio::time::timeout(std::time::Duration::from_secs(2), collector)
        .await
        .expect("the turn's channel must close when the turn ends")
        .expect("collector did not panic");
    assert!(events > 0, "the turn should have emitted something");
}

// -- chat mode --------------------------------------------------------------

/// A config in chat mode whose one provider is of `kind`.
fn chat_config(kind: crate::llm::registry::ProviderKind) -> Config {
    Config {
        mode: Mode::Chat,
        providers: vec![crate::config::ProviderConfig {
            name: "p".to_string(),
            kind,
            base_url: "https://p.test/v1".to_string(),
            model: "m".to_string(),
            api_key_env: None,
            gguf_path: None,
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        }],
        ..Config::default()
    }
}

/// An agent over the registry a real session builds, under `config`.
async fn agent_over_real_registry(
    tmp: &TempDir,
    client: Arc<dyn LlmProvider>,
    config: Config,
) -> Agent {
    let registry = code_mode_registry(&config).await;
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        client,
        registry,
        config,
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

fn tool_names(registry: &ToolRegistry) -> Vec<String> {
    registry
        .specs()
        .into_iter()
        .map(|spec| spec.function.name)
        .collect()
}

/// Chat mode is the web tools and nothing else. `x_search` rides along only
/// when the active provider is xAI, by key or by sign-in.
#[tokio::test]
async fn chat_mode_offers_only_the_web_tools_and_x_search_only_on_xai() {
    use crate::llm::registry::ProviderKind;
    for (kind, x_search) in [
        (ProviderKind::XAI_OAUTH, true),
        (ProviderKind::XAI, true),
        (ProviderKind::OPENAI, false),
        (ProviderKind::ANTHROPIC, false),
    ] {
        let tmp = TempDir::new();
        let agent = agent_over_real_registry(
            &tmp,
            ScriptedProvider::new(Vec::new()),
            chat_config(kind.clone()),
        )
        .await;
        let mut expected = vec!["web_search", "web_fetch"];
        if x_search {
            expected.push("x_search");
        }
        assert_eq!(tool_names(agent.dispatcher.registry()), expected, "{kind}");
        let prompt = agent.history[0].text();
        assert!(prompt.starts_with(prompts::CHAT_SYSTEM_PROMPT), "{prompt}");
        assert_eq!(prompt.contains("`x_search`"), x_search, "{prompt}");
        assert!(prompt.contains("Today is "), "{prompt}");
        // None of the coding prompt comes along.
        assert!(!prompt.contains("## Memory"), "{prompt}");
        assert!(!prompt.contains("## Environment"), "{prompt}");
    }
}

/// What reaches the provider is what counts: a chat turn's request carries the
/// web tools and no `execute`, file, edit or subagent tool.
#[tokio::test]
async fn a_chat_turn_sends_only_the_web_tools() {
    let tmp = TempDir::new();
    let provider = ScriptedProvider::new(vec![vec![final_chunk("hello")]]);
    let mut agent = agent_over_real_registry(
        &tmp,
        Arc::clone(&provider) as Arc<dyn LlmProvider>,
        chat_config(crate::llm::registry::ProviderKind::OPENAI),
    )
    .await;
    let (tx, _rx) = mpsc::channel(256);
    agent.run_turn("hi there", tx).await.expect("turn ok");

    let requests = provider.requests.lock().unwrap();
    let sent: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|spec| spec.function.name.as_str())
        .collect();
    assert_eq!(sent, ["web_search", "web_fetch"]);
}

/// A call for a tool the turn did not offer is refused, not run: in chat mode
/// the model was told about the web tools only, so `read_file` must not read.
#[tokio::test]
async fn a_tool_the_turn_did_not_offer_is_refused() {
    let tmp = TempDir::new();
    std::fs::write(tmp.0.join("secret.txt"), "SECRET CONTENTS").unwrap();
    let provider = ScriptedProvider::new(vec![
        vec![tool_call_chunk(
            "read_file",
            json!({ "path": "secret.txt" }),
        )],
        vec![final_chunk("done")],
    ]);
    let mut agent = agent_over_real_registry(
        &tmp,
        Arc::clone(&provider) as Arc<dyn LlmProvider>,
        chat_config(crate::llm::registry::ProviderKind::OPENAI),
    )
    .await;
    agent.set_plan_mode(true);
    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn("read it", tx).await.expect("turn ok");

    // the refused call is announced before its result, so a surface can draw it
    let mut seen = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolStarted { name, .. } => seen.push(format!("start {name}")),
            AgentEvent::ToolFinished { name, .. } => seen.push(format!("finish {name}")),
            _ => {}
        }
    }
    assert_eq!(seen, ["start read_file", "finish read_file"]);

    let requests = provider.requests.lock().unwrap();
    let result = requests[1].messages.last().expect("the tool result").text();
    assert!(result.contains("not available in this turn"), "{result}");
    assert!(!result.contains("SECRET"), "{result}");
}

/// `/mode chat` and back: the project tools are set aside, not lost, and a
/// `/reload` while chatting keeps the chat cut.
#[tokio::test]
async fn switching_to_chat_and_back_restores_the_project_tools() {
    let tmp = TempDir::new();
    let config = Config {
        mode: Mode::Genie,
        ..chat_config(crate::llm::registry::ProviderKind::XAI_OAUTH)
    };
    let mut agent =
        agent_over_real_registry(&tmp, ScriptedProvider::new(Vec::new()), config.clone()).await;
    let before = tool_names(agent.dispatcher.registry());
    assert!(before.iter().any(|name| name == "execute"), "{before:?}");

    agent.set_mode(Mode::Chat);
    assert_eq!(
        tool_names(agent.dispatcher.registry()),
        ["web_search", "web_fetch", "x_search"]
    );
    assert!(
        agent.history[0]
            .text()
            .starts_with(prompts::CHAT_SYSTEM_PROMPT)
    );

    agent.set_registry(code_mode_registry(&config).await);
    assert_eq!(
        tool_names(agent.dispatcher.registry()),
        ["web_search", "web_fetch", "x_search"],
        "a rebuilt registry must not bring the project tools back into chat"
    );

    agent.set_mode(Mode::Genie);
    assert_eq!(tool_names(agent.dispatcher.registry()), before);
    assert!(
        !agent.history[0]
            .text()
            .starts_with(prompts::CHAT_SYSTEM_PROMPT)
    );
}

/// Decision model that answers from a fixed table (0.0 for anything not in
/// it) and records what it was asked, or fails when `scores` is `None`.
#[derive(Debug)]
struct FakeDecisions {
    scores: Option<Vec<(&'static str, f64)>>,
    delay: std::time::Duration,
    asked: Mutex<Vec<(String, Vec<crate::agent::decisions::Question>)>>,
}

impl FakeDecisions {
    fn new(scores: Option<Vec<(&'static str, f64)>>) -> Arc<Self> {
        Arc::new(Self {
            scores,
            delay: std::time::Duration::ZERO,
            asked: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait::async_trait]
impl crate::agent::decisions::DecisionProvider for FakeDecisions {
    fn id(&self) -> &str {
        "fake"
    }

    async fn decide(
        &self,
        input: &str,
        questions: &[crate::agent::decisions::Question],
    ) -> Result<crate::agent::decisions::Scores> {
        self.asked
            .lock()
            .unwrap()
            .push((input.to_string(), questions.to_vec()));
        tokio::time::sleep(self.delay).await;
        let Some(scores) = &self.scores else {
            anyhow::bail!("fake decisions: status 500");
        };
        Ok(questions
            .iter()
            .map(|q| {
                let p = scores.iter().find(|(name, _)| *name == q.name);
                (q.name.clone(), p.map_or(0.0, |(_, p)| *p))
            })
            .collect())
    }
}

fn routing_skill(name: &str, body: &str) -> Skill {
    Skill {
        name: name.to_string(),
        path: format!("/skills/{name}/SKILL.md").into(),
        meta: crate::agent::skills::SkillMeta {
            description: Some(format!("{name} work.")),
            ..Default::default()
        },
        body: body.to_string(),
    }
}

/// A sovereign agent with two skills and `decisions` as its decision model,
/// scripted for `turns` one-step turns.
fn routed_agent(
    tmp: &TempDir,
    decisions: Option<Arc<FakeDecisions>>,
    turns: usize,
) -> (Agent, Arc<ScriptedProvider>) {
    let responses = (0..turns)
        .map(|_| {
            vec![ChatChunk {
                prompt_eval_count: Some(10),
                eval_count: Some(5),
                ..final_chunk("done")
            }]
        })
        .collect();
    let (mut agent, provider) = test_agent_in(tmp, responses, Vec::new(), ToolRegistry::new());
    agent.set_mode(Mode::Sovereign);
    agent.set_skills(vec![
        routing_skill("frontend", "- Use the design tokens."),
        routing_skill("release", "- Tag after the changelog."),
    ]);
    agent.set_decisions(decisions.map(|d| d as Arc<dyn crate::agent::decisions::DecisionProvider>));
    (agent, provider)
}

async fn routed_turn(agent: &mut Agent, input: &str) -> Vec<String> {
    let (tx, mut rx) = mpsc::channel(256);
    agent.run_turn(input, tx).await.expect("turn ok");
    drain_events(&mut rx).2
}

#[tokio::test]
async fn without_a_decision_model_every_request_is_what_it_was() {
    crate::config::use_full_prompt();
    let tmp = TempDir::new();
    let (mut agent, provider) = routed_agent(&tmp, None, 2);
    let unrouted = agent.history[0].text();
    assert_eq!(
        unrouted,
        agent.compose_system_prompt().text(),
        "composing is unchanged with routing off"
    );
    assert!(unrouted.starts_with(prompts::SOVEREIGN_SYSTEM_PROMPT));

    let notices = routed_turn(&mut agent, "fix the off-by-one in parse()").await;
    routed_turn(&mut agent, "now start a server").await;
    assert!(notices.iter().all(|n| !n.contains("routed")), "{notices:?}");
    let requests = provider.requests.lock().unwrap();
    for request in requests.iter() {
        assert_eq!(request.messages[0].text(), unrouted);
        assert!(request.messages[1..].iter().all(|m| m.role != Role::System));
    }
    assert!(agent.routing.is_none());
    let usage = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("usage log");
    assert_eq!(usage.lines().count(), 2);
    assert!(!usage.contains("routing"), "{usage}");
}

#[tokio::test]
async fn the_first_prompt_routes_the_system_prompt_and_later_ones_only_append() {
    crate::config::use_full_prompt();
    let tmp = TempDir::new();
    let decisions = FakeDecisions::new(Some(vec![
        ("section_codebase", 0.97),
        ("section_services", 0.1),
        ("skill_0", 0.9),
    ]));
    let (mut agent, provider) = routed_agent(&tmp, Some(Arc::clone(&decisions)), 3);
    let unrouted = agent.history[0].text();

    let notices = routed_turn(&mut agent, "make the pricing page nicer on phones").await;
    let routed = agent.history[0].text();
    assert!(routed.len() < unrouted.len());
    assert!(routed.contains("## Editing"));
    assert!(!routed.contains("## Services and long jobs"));
    assert!(!routed.contains("## Installing from source"));
    assert!(routed.contains("## Skills for this task"));
    assert!(routed.contains("### frontend\n\n- Use the design tokens."));
    assert!(!routed.contains("Tag after the changelog"));
    assert!(
        routed.contains("### release\nrelease work."),
        "the index stays"
    );
    let notice = notices
        .iter()
        .find(|n| n.starts_with("routed in "))
        .unwrap();
    assert!(
        notice.contains(" ms: sections codebase; skills frontend; system prompt ~"),
        "{notice}"
    );
    assert!(notice.ends_with(" unrouted"), "{notice}");
    {
        let asked = decisions.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, "make the pricing page nicer on phones");
        let names: Vec<&str> = asked[0].1.iter().map(|q| q.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "section_codebase",
                "section_deliverables",
                "section_services",
                "section_native-install",
                "section_images",
                "skill_0",
                "skill_1"
            ]
        );
    }

    // A later prompt that needs a section and a skill gets them after the
    // user message; what is already loaded is not asked about again.
    let later = FakeDecisions::new(Some(vec![("section_services", 0.99), ("skill_0", 0.8)]));
    agent.set_decisions(Some(
        Arc::clone(&later) as Arc<dyn crate::agent::decisions::DecisionProvider>
    ));
    let notices = routed_turn(&mut agent, "serve it on port 8099 and leave it up").await;
    assert!(
        notices
            .iter()
            .any(|n| n.starts_with("routed in ") && n.ends_with(" ms: added services, release")),
        "{notices:?}"
    );
    {
        let asked = later.asked.lock().unwrap();
        let names: Vec<&str> = asked[0].1.iter().map(|q| q.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "section_deliverables",
                "section_services",
                "section_native-install",
                "section_images",
                "skill_0"
            ]
        );
    }
    // Nothing new the third time: no note, and services is not asked again.
    let notices = routed_turn(&mut agent, "thanks").await;
    assert!(
        notices.iter().any(|n| n.ends_with(" ms: added none")),
        "{notices:?}"
    );
    assert!(
        later.asked.lock().unwrap()[1]
            .1
            .iter()
            .all(|q| q.name != "section_services")
    );
    // A recomposition (here a model switch) keeps the routed prompt.
    agent.set_model("other".to_string(), true);
    assert_eq!(agent.history[0].text(), routed);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in requests.iter() {
        assert_eq!(request.messages[0].text(), routed, "the prefix never moves");
    }
    let first = &requests[0].messages;
    let second = &requests[1].messages;
    let texts =
        |messages: &[ChatMessage]| messages.iter().map(ChatMessage::text).collect::<Vec<_>>();
    assert_eq!(texts(&second[..first.len()]), texts(first));
    let note = second.last().unwrap();
    assert_eq!(note.role, Role::System);
    assert!(note.text().starts_with("[routing] "));
    assert!(note.text().contains("## Services and long jobs"));
    assert!(
        note.text()
            .contains("### release\n\n- Tag after the changelog.")
    );
    assert_eq!(second[second.len() - 2].role, Role::User);
    let notes = |messages: &[ChatMessage]| {
        messages
            .iter()
            .filter(|m| m.text().starts_with("[routing] "))
            .count()
    };
    assert_eq!(notes(&requests[2].messages), 1);

    let usage = std::fs::read_to_string(tmp.0.join("usage.jsonl")).expect("usage log");
    assert_eq!(
        usage.matches("\"routing\":\"routed in ").count(),
        3,
        "{usage}"
    );
}

#[tokio::test]
async fn a_failed_or_slow_decision_call_leaves_the_prompt_alone_for_good() {
    for slow in [false, true] {
        let tmp = TempDir::new();
        let mut failing = FakeDecisions {
            scores: None,
            delay: std::time::Duration::ZERO,
            asked: Mutex::new(Vec::new()),
        };
        if slow {
            failing.scores = Some(Vec::new());
            failing.delay = std::time::Duration::from_secs(30);
        }
        let (mut agent, provider) = routed_agent(&tmp, Some(Arc::new(failing)), 2);
        agent.config.decisions = Some(crate::config::DecisionsConfig {
            timeout_ms: 20,
            ..Default::default()
        });
        let unrouted = agent.history[0].text();
        let notices = routed_turn(&mut agent, "fix the bug").await;
        assert!(notices.iter().all(|n| !n.contains("routed")), "{notices:?}");

        // The model answers now, but the full prompt has already gone out:
        // sections stay, and only a skill may still be added, as a note.
        agent.set_decisions(Some(FakeDecisions::new(Some(vec![("skill_0", 0.9)]))));
        let notices = routed_turn(&mut agent, "restyle the header").await;
        assert!(
            notices.iter().any(|n| n.ends_with(" ms: added frontend")),
            "{notices:?}"
        );
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests[0].messages[0].text(), unrouted);
        assert_eq!(requests[1].messages[0].text(), unrouted);
        assert!(
            requests[0].messages[1..]
                .iter()
                .all(|m| m.role != Role::System)
        );
    }
}

#[tokio::test]
async fn genie_routes_skills_only_and_chat_is_never_routed() {
    crate::config::use_full_prompt();
    let tmp = TempDir::new();
    let decisions = FakeDecisions::new(Some(vec![("skill_1", 0.9)]));
    let (mut agent, _provider) = routed_agent(&tmp, Some(Arc::clone(&decisions)), 2);
    agent.set_mode(Mode::Chat);
    routed_turn(&mut agent, "hello").await;
    assert!(decisions.asked.lock().unwrap().is_empty());

    agent.set_mode(Mode::Genie);
    let notices = routed_turn(&mut agent, "cut 3.9.0").await;
    let asked = decisions.asked.lock().unwrap();
    let names: Vec<&str> = asked[0].1.iter().map(|q| q.name.as_str()).collect();
    assert_eq!(names, ["skill_0", "skill_1"]);
    assert!(
        notices
            .iter()
            .any(|n| n.contains(" ms: skills release; system prompt ~")),
        "{notices:?}"
    );
    assert!(
        agent.history[0]
            .text()
            .contains("- Tag after the changelog.")
    );
    assert!(
        agent.history[0]
            .text()
            .starts_with(prompts::GENIE_SYSTEM_PROMPT)
    );
}

mod context_limits;
mod served_by;

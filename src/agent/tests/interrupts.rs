//! A reply cut short by the user: what is kept of it, and what is sent next.

use super::*;

/// Streams the given chunks and then raises the turn's cancel handle, the way
/// Esc lands while a reply is half written. Later calls answer "ok".
struct CutOffProvider {
    handle: Arc<Mutex<Option<CancelHandle>>>,
    first: Mutex<Option<Vec<ChatChunk>>>,
    requests: Mutex<Vec<ChatRequest>>,
}

#[async_trait::async_trait]
impl LlmProvider for CutOffProvider {
    async fn health(&self) -> Result<()> {
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
        Ok(true)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn chat_stream(&self, request: ChatRequest) -> Result<crate::llm::ChatStream> {
        use futures_util::StreamExt;
        self.requests.lock().unwrap().push(request);
        let Some(chunks) = self.first.lock().unwrap().take() else {
            let done = ChatChunk {
                done: true,
                ..ChatChunk::text("ok", false)
            };
            return Ok(Box::pin(futures_util::stream::iter([Ok(done)])));
        };
        let handle = self.handle.lock().unwrap().clone().expect("handle bound");
        let cut = futures_util::stream::once(async move {
            handle.cancel();
            std::future::pending::<Result<ChatChunk>>().await
        });
        Ok(Box::pin(
            futures_util::stream::iter(chunks.into_iter().map(Ok)).chain(cut),
        ))
    }

    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }

    fn label(&self) -> String {
        "cut-off".to_string()
    }
}

/// An agent whose first reply is `chunks` and then an interrupt.
async fn cut_off(tmp: &TempDir, chunks: Vec<ChatChunk>) -> (Agent, Arc<CutOffProvider>) {
    let slot = Arc::new(Mutex::new(None));
    let provider = Arc::new(CutOffProvider {
        handle: Arc::clone(&slot),
        first: Mutex::new(Some(chunks)),
        requests: Mutex::new(Vec::new()),
    });
    let session = Session::create(&tmp.0).expect("create session");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let mut agent = Agent::new(
        provider.clone(),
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
    *slot.lock().unwrap() = Some(agent.cancel_handle());
    let (tx, _rx) = mpsc::channel(64);
    let reason = agent.run_turn("list them", tx).await.expect("no error");
    assert_eq!(reason, DoneReason::Stopped);
    (agent, provider)
}

#[tokio::test]
async fn an_interrupted_reply_stays_in_the_conversation() {
    let tmp = TempDir::new();
    let mut replay = ChatMessage::assistant("");
    replay.content = vec![
        ContentBlock::thinking("unsigned", None),
        ContentBlock::thinking("signed", Some("sig".to_string())),
    ];
    let mut call = ChatMessage::assistant("");
    call.push_tool_call(ToolCall {
        id: "call_1".to_string(),
        function: FunctionCall {
            name: "execute".to_string(),
            arguments: json!({}),
        },
    });
    let chunk = |message| ChatChunk {
        message: Some(message),
        ..ChatChunk::default()
    };
    let (mut agent, provider) = cut_off(
        &tmp,
        vec![
            chunk(replay),
            ChatChunk::text("1. one\n2. tw", false),
            chunk(call),
        ],
    )
    .await;

    let saved = agent.session.load_history().expect("load");
    assert_eq!(saved.len(), 3, "{saved:?}");
    assert_eq!(saved[1].role, Role::Assistant);
    assert_eq!(saved[1].text(), "1. one\n2. tw");
    assert!(saved[1].tool_calls().is_empty());
    assert_eq!(saved[1].content.len(), 2, "signed thinking and the text");
    assert_eq!(saved[2].text(), crate::agent::session::INTERRUPTED_REPLY);

    let (tx, _rx) = mpsc::channel(64);
    agent
        .run_turn("what was the second?", tx)
        .await
        .expect("ok");
    let requests = provider.requests.lock().unwrap();
    let sent = &requests[1].messages;
    let roles: Vec<Role> = sent.iter().map(|message| message.role).collect();
    assert_eq!(
        roles,
        [Role::System, Role::User, Role::Assistant, Role::User]
    );
    let last = sent[3].text();
    assert!(
        last.starts_with(crate::agent::session::INTERRUPTED_REPLY),
        "{last}"
    );
    assert!(last.ends_with("\n\nwhat was the second?"), "{last}");
}

#[tokio::test]
async fn a_reply_interrupted_before_saying_anything_leaves_nothing() {
    let tmp = TempDir::new();
    let (agent, _) = cut_off(&tmp, vec![ChatChunk::text("hmm", true)]).await;
    assert_eq!(agent.session.load_history().expect("load").len(), 1);
}

/// Says a word and then nothing more, with no usage report.
struct Trailing;

#[async_trait::async_trait]
impl LlmProvider for Trailing {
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
        let word = ChatChunk {
            message: Some(ChatMessage::assistant("half")),
            ..Default::default()
        };
        Ok(futures_util::StreamExt::boxed(
            futures_util::StreamExt::chain(stream::iter([Ok(word)]), stream::pending()),
        ))
    }
    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }
    fn label(&self) -> String {
        "trailing:test".to_string()
    }
}

#[tokio::test]
async fn an_interrupted_reply_counts_the_time_it_was_waited_for() {
    let tmp = TempDir::new();
    let mut agent = agent_with(&tmp, Arc::new(Trailing), Config::default());
    let cancel = agent.cancel_handle();
    let (tx, mut rx) = mpsc::channel(64);
    let turn = tokio::spawn(async move { agent.run_turn("hello", tx).await });
    let mut waited = None;
    while let Some(event) = rx.recv().await {
        match event {
            AgentEvent::TextDelta(_) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                cancel.cancel();
            }
            AgentEvent::Usage { api_ms, .. } => waited = Some(api_ms),
            _ => {}
        }
    }
    turn.await.unwrap().unwrap();
    assert!(waited.is_some_and(|ms| ms >= 20), "{waited:?}");
}

/// Says what the prompt cost, thinks, starts to answer and then nothing more,
/// as a Claude reply does before its end.
struct Priced;

#[async_trait::async_trait]
impl LlmProvider for Priced {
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
        let opening = ChatChunk {
            opening: Some((500, CacheTokens::default())),
            ..Default::default()
        };
        let chunks = [
            Ok(opening),
            Ok(ChatChunk::text("t".repeat(200), true)),
            Ok(ChatChunk::text("a".repeat(200), false)),
        ];
        Ok(futures_util::StreamExt::boxed(
            futures_util::StreamExt::chain(stream::iter(chunks), stream::pending()),
        ))
    }
    async fn context_window(&self, _model: &str) -> Option<u32> {
        None
    }
    fn label(&self) -> String {
        "priced:test".to_string()
    }
}

#[tokio::test]
async fn an_interrupted_reply_is_billed_for_what_it_had_said() {
    let tmp = TempDir::new();
    let mut agent = agent_with(&tmp, Arc::new(Priced), Config::default());
    let cancel = agent.cancel_handle();
    let (tx, mut rx) = mpsc::channel(64);
    let turn = tokio::spawn(async move {
        agent.run_turn("hello", tx).await.expect("turn");
        agent
    });
    while let Some(event) = rx.recv().await {
        if matches!(event, AgentEvent::TextDelta(_)) {
            cancel.cancel();
        }
    }
    let agent = turn.await.unwrap();
    assert_eq!(agent.usage().session_totals(), (500, 100));
}

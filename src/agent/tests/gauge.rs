//! What the context gauge and `/cost` know of a session the provider has said nothing about.

use super::*;

/// With no prompt size from the provider yet, after a compaction say, the tool definitions that
/// go with every request count too.
#[test]
fn an_estimated_context_counts_the_tool_definitions() {
    let tmp = TempDir::new();
    let registry = ToolRegistry::with_native_tools();
    let agent = test_agent_with(
        &tmp,
        ScriptedProvider::new(Vec::new()),
        Vec::new(),
        registry,
    );
    let tools =
        serde_json::to_string(&agent.dispatcher.registry().advertised_specs()).expect("specs");
    let history = crate::llm::estimate_history_tokens(agent.history());
    assert!(tools.len() > 500, "a real set of tools: {tools}");
    assert_eq!(
        agent.context_tokens(),
        history + crate::llm::estimate_tokens_from_chars(tools.len())
    );
}

#[test]
fn an_agent_over_a_conversation_it_did_not_have_says_it_was_resumed() {
    let tmp = TempDir::new();
    let session = Session::create(&tmp.0).expect("session");
    session.append(&ChatMessage::user("hi")).expect("append");
    session
        .append(&ChatMessage::assistant("hello"))
        .expect("append");
    let hooks = Arc::new(HookEngine::new(
        Vec::new(),
        tmp.0.clone(),
        session.id.clone(),
    ));
    let agent = Agent::new(
        ScriptedProvider::new(Vec::new()),
        ToolRegistry::new(),
        Config::default(),
        Vec::new(),
        tmp.0.clone(),
        session,
        true,
        hooks,
    )
    .expect("build agent");
    assert!(agent.usage().resumed());
    let (fresh, _provider, _tmp) = test_agent(Vec::new());
    assert!(!fresh.usage().resumed());
}

/// A subscription counts about twice what four characters a token gives, so a
/// plain estimate after a compaction or a resume read as half the context, and
/// the next reply put it back.
#[tokio::test]
async fn an_estimate_is_scaled_by_what_the_provider_last_counted() {
    let tmp = TempDir::new();
    // What the first request will be estimated at, to report double of it.
    let mut probe = test_agent_with(
        &tmp,
        ScriptedProvider::new(Vec::new()),
        Vec::new(),
        ToolRegistry::new(),
    );
    probe.push(ChatMessage::user("go"));
    let estimate = probe.estimated_tokens();

    let provider = ScriptedProvider::new(vec![vec![usage_chunk("done", estimate * 2, 5)]]);
    let mut agent = test_agent_with(&tmp, provider, Vec::new(), ToolRegistry::new());
    let (tx, _rx) = mpsc::channel(64);
    agent.run_turn("go", tx).await.expect("turn ok");
    assert_eq!(agent.context_tokens(), estimate * 2);

    // What a compaction leaves: a shorter history and no current count.
    agent.usage.clear_last_prompt();
    let doubled = |agent: &Agent| {
        let plain = agent.estimated_tokens();
        // The request estimated above did not have the working directory note
        // or the reply, so the ratio is close to 2 and not exactly it.
        let ratio = agent.context_tokens() as f64 / plain as f64;
        assert!((1.9..2.1).contains(&ratio), "{ratio}");
    };
    doubled(&agent);

    // A resume has only the session file.
    let resume = |model: &str| {
        let session = Session::open_by_id(&tmp.0, &agent.session().id)
            .expect("open")
            .expect("there");
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            tmp.0.clone(),
            session.id.clone(),
        ));
        let config = Config {
            model: model.to_string(),
            ..Config::default()
        };
        Agent::new(
            ScriptedProvider::new(Vec::new()),
            ToolRegistry::new(),
            config,
            Vec::new(),
            tmp.0.clone(),
            session,
            true,
            hooks,
        )
        .expect("build agent")
    };
    doubled(&resume(&Config::default().model));
    // Another model counts its own way.
    let other = resume("some-other-model");
    assert_eq!(other.context_tokens(), other.estimated_tokens());
}

#[test]
fn a_count_that_cannot_be_of_the_whole_prompt_is_not_scaled_by() {
    let size = |reported| crate::agent::session::PromptSize {
        reported,
        estimate: 10_000,
        model: "p/m".to_string(),
    };
    assert_eq!(size(20_000).scale(1_000, "p/m"), 2_000);
    // Only the uncached part, or a sum over several calls.
    assert_eq!(size(900).scale(1_000, "p/m"), 1_000);
    assert_eq!(size(90_000).scale(1_000, "p/m"), 1_000);
}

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

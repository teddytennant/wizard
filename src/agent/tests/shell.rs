//! `!cmd` from the composer: [`Agent::run_shell`].

use super::*;

fn shell_agent(tmp: &TempDir, config: Config) -> (Agent, Arc<ScriptedProvider>) {
    let provider = ScriptedProvider::new(Vec::new());
    let mut agent = agent_with(tmp, provider.clone(), config);
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tools::shell::ExecuteTool));
    agent.set_registry(registry);
    (agent, provider)
}

async fn run(agent: &mut Agent, command: &str) -> Vec<AgentEvent> {
    let (tx, mut rx) = mpsc::channel(64);
    agent.run_shell(command, tx).await.expect("ran");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

#[cfg(unix)]
#[tokio::test]
async fn a_bang_command_runs_and_its_output_joins_the_conversation() {
    let tmp = TempDir::new();
    let (mut agent, provider) = shell_agent(&tmp, Config::default());
    let events = run(&mut agent, "echo hello from the shell").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolStarted { name, .. } if name == "execute"))
    );
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Done {
            reason: DoneReason::Completed
        })
    ));
    let last = agent.history().last().expect("a message").text();
    assert!(
        last.starts_with("<bash-input>echo hello from the shell</bash-input>\n<bash-output>")
            && last.matches("hello from the shell").count() == 2,
        "{last}"
    );
    assert!(
        provider.requests.lock().unwrap().is_empty(),
        "no model call"
    );
}

#[tokio::test]
async fn a_bang_command_goes_through_the_permission_rules() {
    let tmp = TempDir::new();
    std::fs::write(tmp.0.join("keep.txt"), "x").unwrap();
    let mut config = Config::default();
    config.permissions.deny = vec!["Bash(rm:*)".to_string()];
    let (mut agent, _) = shell_agent(&tmp, config.clone());
    let settings = crate::claude::settings::ClaudeSettings::default();
    agent
        .hooks()
        .set_policy(crate::agent::permissions::build(&config, &settings, &tmp.0));
    run(&mut agent, "rm keep.txt").await;
    assert!(tmp.0.join("keep.txt").exists(), "the deny rule held");
    let last = agent.history().last().expect("a message").text();
    assert!(last.contains("<bash-output>Error:"), "{last}");
}

#[tokio::test]
async fn a_stopped_bang_command_ends_the_turn_as_stopped() {
    let tmp = TempDir::new();
    let (mut agent, _) = shell_agent(&tmp, Config::default());
    let cancel = agent.cancel_handle();
    let stop = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        cancel.cancel();
    });
    let events = run(&mut agent, "sleep 20").await;
    stop.await.unwrap();
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Done {
            reason: DoneReason::Stopped
        })
    ));
}

use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;

use super::*;
use crate::agent::AgentEvent;
use crate::agent::workflow::engine::{AgentOutcome, AgentRequest};
use crate::agent::workflow::runner::SubagentRunner;
use crate::ext::hooks::HookEngine;
use crate::llm::provider::LlmProvider;
use crate::llm::{ChatChunk, ChatMessage, ChatRequest, ChatStream, ToolCall};
use crate::tools::registry::ToolRegistry;

#[derive(Default)]
struct Mock {
    prompts: Mutex<Vec<String>>,
}

#[async_trait]
impl AgentRunner for Mock {
    async fn run(&self, request: AgentRequest) -> Result<AgentOutcome, String> {
        self.prompts.lock().unwrap().push(request.prompt.clone());
        if request.prompt.contains("slow") {
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        if request.prompt.contains("hang") {
            request.cancel.cancelled().await;
        }
        Ok(AgentOutcome::Done(json!(format!("got {}", request.prompt))))
    }
}

fn deps(mock: &Arc<Mock>, ctx: &ToolContext) -> Deps {
    Deps {
        runner: mock.clone(),
        ctx: ctx.clone(),
        limits: Limits {
            max_agents: 50,
            concurrency: 4,
        },
    }
}

fn inline(script: &str) -> Input {
    Input {
        script: Some(script.to_string()),
        ..Input::default()
    }
}

const TWO_AGENTS: &str = "export const meta = {name: 'two', description: 'two agents', phases: [{title: 'Go'}]}\nphase('Go')\nconst a = await agent('first')\nconst b = await agent('second ' + args.tag)\nreturn {a, b}\n";

async fn launched(input: Input, mock: &Arc<Mock>, ctx: &ToolContext) -> Launched {
    let resolved = resolve(&input, &ctx.cwd, None).unwrap();
    validate(&resolved).await.unwrap();
    launch(deps(mock, ctx), &input, resolved).await.unwrap()
}

#[tokio::test]
async fn a_run_completes_records_itself_and_reaches_the_task_registry() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let mut input = inline(TWO_AGENTS);
    input.args = Some(json!({"tag": "x"}));
    let run = launched(input, &mock, &ctx).await;
    assert!(store::valid_run_id(&run.run_id));
    let outcome = run.done.await.unwrap();

    assert_eq!(outcome.status, Status::Completed);
    assert_eq!(
        outcome.result,
        Some(json!({"a": "got first", "b": "got second x"}))
    );
    let record = store::load(&run.run_id).unwrap();
    assert_eq!(record.status, Status::Completed);
    assert_eq!((record.agents, record.name.as_str()), (2, "two"));
    assert!(record.phases.contains(&"Go".to_string()));
    assert_eq!(store::read_journal(&run.run_id).len(), 2);
    assert!(run.dir.join("result.json").exists());
    assert!(!live::is_live(&run.run_id));

    // The task registry shows it finished, with the result as the tail.
    let finished = ctx.tasks.drain_completed();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].id, run.task_id);
    assert_eq!(finished[0].status, TaskStatus::Done(0));
    assert!(
        finished[0].tail.contains("completed in"),
        "{}",
        finished[0].tail
    );
    assert!(finished[0].tail.contains("got second x"));
    let (_, output) = ctx.tasks.output(run.task_id, 10_000).unwrap();
    assert!(output.contains("phase: Go"), "{output}");
    assert!(output.contains("agent 1 [first] done"), "{output}");
}

#[tokio::test]
async fn a_thrown_error_fails_the_run_with_the_message() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let run = launched(
        inline("export const meta = {name: 'bad', description: 'd'}\nthrow new Error('kaput')"),
        &mock,
        &ctx,
    )
    .await;
    let outcome = run.done.await.unwrap();
    assert_eq!(outcome.status, Status::Failed);
    assert!(outcome.error.unwrap().contains("kaput"));
    let finished = ctx.tasks.drain_completed();
    assert_eq!(finished[0].status, TaskStatus::Done(1));
    assert!(finished[0].tail.contains("failed after"));
}

#[tokio::test]
async fn task_stop_stops_the_run_and_the_record_says_stopped() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let run = launched(
        inline("export const meta = {name: 'slow', description: 'd'}\nreturn await agent('hang')"),
        &mock,
        &ctx,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(live::is_live(&run.run_id));
    assert_eq!(ctx.tasks.status(run.task_id), Some(TaskStatus::Running));
    assert!(ctx.tasks.kill(run.task_id));
    let outcome = tokio::time::timeout(Duration::from_secs(5), run.done)
        .await
        .expect("stopped")
        .unwrap();
    assert_eq!(outcome.status, Status::Stopped);
    assert_eq!(store::load(&run.run_id).unwrap().status, Status::Stopped);
    assert_eq!(ctx.tasks.status(run.task_id), Some(TaskStatus::Killed));
    assert!(!live::is_live(&run.run_id));
}

#[tokio::test]
async fn resume_reuses_the_run_and_only_reruns_the_edited_agent() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let first = Arc::new(Mock::default());
    let mut input = inline(TWO_AGENTS);
    input.args = Some(json!({"tag": "x"}));
    let run = launched(input, &first, &ctx).await;
    run.done.await.unwrap();

    let second = Arc::new(Mock::default());
    let mut input = inline(TWO_AGENTS);
    input.args = Some(json!({"tag": "CHANGED"}));
    input.resume_from_run_id = Some(run.run_id.clone());
    let again = launched(input, &second, &ctx).await;
    assert_eq!(again.run_id, run.run_id);
    let outcome = again.done.await.unwrap();
    assert_eq!(
        outcome.result,
        Some(json!({"a": "got first", "b": "got second CHANGED"}))
    );
    assert_eq!(*second.prompts.lock().unwrap(), ["second CHANGED"]);
    let record = store::load(&run.run_id).unwrap();
    assert_eq!((record.agents, record.cached), (2, 1));
    assert_eq!(store::read_journal(&run.run_id).len(), 2);
}

#[tokio::test]
async fn resume_is_refused_for_a_running_run_and_for_a_missing_journal() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let run = launched(
        inline("export const meta = {name: 'slow', description: 'd'}\nreturn await agent('hang')"),
        &mock,
        &ctx,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut input = inline(TWO_AGENTS);
    input.resume_from_run_id = Some(run.run_id.clone());
    let resolved = resolve(&input, &ctx.cwd, None).unwrap();
    let err = launch(deps(&mock, &ctx), &input, resolved)
        .await
        .err()
        .unwrap();
    assert!(err.contains("is still running"), "{err}");
    assert!(err.contains("TaskStop"), "{err}");
    ctx.tasks.kill(run.task_id);
    let _ = run.done.await;

    let mut input = inline(TWO_AGENTS);
    input.resume_from_run_id = Some("wf_00000000-000".to_string());
    let resolved = resolve(&input, &ctx.cwd, None).unwrap();
    let err = launch(deps(&mock, &ctx), &input, resolved)
        .await
        .err()
        .unwrap();
    assert!(err.contains("nothing to resume"), "{err}");
}

#[tokio::test]
async fn resolve_prefers_path_then_name_then_script_and_explains_misses() {
    let dir = std::env::temp_dir().join(format!("wf-resolve-{}", uuid::Uuid::new_v4()));
    let wf = dir.join(".wizard/workflows");
    std::fs::create_dir_all(&wf).unwrap();
    let file = "export const meta = {name: 'saved', description: 'a saved one'}\nreturn 1";
    std::fs::write(wf.join("saved.js"), file).unwrap();

    let by_name = resolve(
        &Input {
            name: Some("saved".into()),
            script: Some("ignored".into()),
            ..Input::default()
        },
        &dir,
        None,
    )
    .unwrap();
    assert_eq!(by_name.source, "name:saved");

    let by_path = resolve(
        &Input {
            script_path: Some(".wizard/workflows/saved.js".into()),
            name: Some("other".into()),
            ..Input::default()
        },
        &dir,
        None,
    )
    .unwrap();
    assert!(by_path.source.starts_with("path:"));

    let missing = resolve(
        &Input {
            name: Some("nope".into()),
            ..Input::default()
        },
        &dir,
        None,
    )
    .unwrap_err();
    assert_eq!(
        missing,
        "Workflow \"nope\" not found. Available: saved, deep-research, code-review, batch"
    );

    let gone = resolve(
        &Input {
            script_path: Some("nope.js".into()),
            ..Input::default()
        },
        &dir,
        None,
    )
    .unwrap_err();
    assert_eq!(gone, "Workflow script file not found: nope.js");

    assert_eq!(
        resolve(&Input::default(), &dir, None).unwrap_err(),
        "Must provide script, name, or scriptPath"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn validate_refuses_a_syntax_error_and_the_clock() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let bad = resolve(
        &inline("export const meta = {name: 'a', description: 'b'}\nconst x: number = 1"),
        &ctx.cwd,
        None,
    )
    .unwrap();
    let err = validate(&bad).await.unwrap_err();
    assert!(
        err.starts_with("Invalid workflow script: Script parse error:"),
        "{err}"
    );
    assert!(err.ends_with("fix the script, and retry."), "{err}");

    let clock = resolve(
        &inline("export const meta = {name: 'a', description: 'b'}\nreturn Date.now()"),
        &ctx.cwd,
        None,
    )
    .unwrap();
    let err = validate(&clock).await.unwrap_err();
    assert!(err.starts_with(script::NONDETERMINISM), "{err}");
    assert!(err.contains("Load the `workflow-authoring` skill"), "{err}");
}

#[tokio::test]
async fn a_run_writes_its_board_and_a_stop_file_stops_it() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let run = launched(
        inline(
            "export const meta = {name: 'panel', description: 'd', phases: [{title: 'Go'}]}\nphase('Go')\nconst a = await agent('quick', {label: 'q', phase: 'Go'})\nreturn await agent('hang', {label: 'h', phase: 'Go'})",
        ),
        &mock,
        &ctx,
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let board = loop {
        if let Some(board) = board::read(&run.run_id)
            && board.agents.len() == 2
            && board.agents[1].state == board::AgentState::Running
        {
            break board;
        }
        assert!(Instant::now() < deadline, "no board written");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(board.phases, ["Go"]);
    assert_eq!(board.agents[0].state, board::AgentState::Done);
    assert_eq!(board.agents[0].outcome.as_deref(), Some("got quick"));
    assert_eq!(board.agents[1].label, "h");
    assert_eq!(board.phase_progress("Go"), (1, 2));

    board::request_stop(&run.run_id).unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(5), run.done)
        .await
        .expect("the stop file ends the run")
        .unwrap();
    assert_eq!(outcome.status, Status::Stopped);
    let after = board::read(&run.run_id).unwrap();
    assert_eq!(after.agents[1].state, board::AgentState::Stopped);
}

#[tokio::test]
async fn a_resumed_run_ignores_the_stop_file_of_the_run_it_resumes() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let run = launched(
        inline("export const meta = {name: 'slow', description: 'd'}\nawait agent('quick')\nreturn await agent('hang')"),
        &mock,
        &ctx,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    board::request_stop(&run.run_id).unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(5), run.done)
        .await
        .expect("the stop file ends the run")
        .unwrap();
    assert_eq!(outcome.status, Status::Stopped);

    let mut input = inline(
        "export const meta = {name: 'slow', description: 'd'}\nawait agent('quick')\nreturn await agent('slow')",
    );
    input.resume_from_run_id = Some(run.run_id.clone());
    let again = launched(input, &mock, &ctx).await;
    let outcome = tokio::time::timeout(Duration::from_secs(10), again.done)
        .await
        .expect("finishes")
        .unwrap();
    assert_eq!(outcome.status, Status::Completed);
}

#[tokio::test]
async fn a_resume_that_dies_early_keeps_the_journal() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let mut input = inline(TWO_AGENTS);
    input.args = Some(json!({"tag": "x"}));
    let run = launched(input, &mock, &ctx).await;
    run.done.await.unwrap();
    assert_eq!(store::read_journal(&run.run_id).len(), 2);

    let mut input =
        inline("export const meta = {name: 'boom', description: 'd'}\nthrow new Error('early')");
    input.resume_from_run_id = Some(run.run_id.clone());
    let again = launched(input, &mock, &ctx).await;
    again.done.await.unwrap();
    assert_eq!(store::read_journal(&run.run_id).len(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn resume_is_refused_while_another_process_runs_it() {
    let ctx = ToolContext::new(std::env::temp_dir());
    let mock = Arc::new(Mock::default());
    let run = launched(inline(TWO_AGENTS), &mock, &ctx).await;
    run.done.await.unwrap();
    // A run record claiming to be running under the parent shell's pid.
    let mut record = store::load(&run.run_id).unwrap();
    record.status = Status::Running;
    record.pid = std::os::unix::process::parent_id();
    store::write_record(&record).unwrap();
    let err = resume_state(&run.run_id).unwrap_err();
    assert!(err.contains("is still running"), "{err}");
}

/// Writes `new.txt` when its task says `dirty`, then never answers again.
struct Stalls {
    wrote: std::sync::atomic::AtomicBool,
    waiting: tokio::sync::Semaphore,
}

#[async_trait]
impl LlmProvider for Stalls {
    async fn health(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> anyhow::Result<bool> {
        Ok(true)
    }

    async fn list_models(&self) -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }

    async fn chat_stream(&self, request: ChatRequest) -> anyhow::Result<ChatStream> {
        let dirty = request.messages.iter().any(|m| m.text().contains("dirty"));
        if dirty && !self.wrote.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let call = ToolCall::new("write_file", json!({"path": "new.txt", "content": "x"}));
            let mut message = ChatMessage::assistant("");
            message.push_tool_call(call);
            let chunk = ChatChunk {
                message: Some(message),
                done: true,
                ..Default::default()
            };
            return Ok(Box::pin(futures_util::stream::once(
                async move { Ok(chunk) },
            )));
        }
        self.waiting.add_permits(1);
        Ok(Box::pin(futures_util::stream::pending()))
    }

    fn label(&self) -> String {
        "stalls".to_string()
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let done = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(done.status.success(), "git {args:?}: {done:?}");
}

/// Stop a run whose one agent sits in a model call in its own worktree. Returns
/// the run's report, what its pane was closed with, and the worktrees left.
async fn stopped_in_a_worktree(prompt: &str) -> (String, Vec<Option<String>>, Vec<PathBuf>) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "-qm", "init", "--allow-empty"]);
    let worktrees = tmp.path().join("worktrees");

    let (tx, mut rx) = tokio::sync::mpsc::channel(256);
    let ctx = ToolContext::new(&repo).with_events(tx);
    let provider = Arc::new(Stalls {
        wrote: false.into(),
        waiting: tokio::sync::Semaphore::new(0),
    });
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tools::file::WriteFileTool));
    let runner = Arc::new(SubagentRunner {
        configs: crate::agent::subagent::builtin_configs(),
        client: provider.clone(),
        registry: Arc::new(registry),
        hooks: Arc::new(HookEngine::new(
            Vec::new(),
            repo.clone(),
            "test".to_string(),
        )),
        binding: Default::default(),
        ctx: ctx.clone(),
        worktrees: worktrees.clone(),
    });
    let deps = Deps {
        runner,
        ctx: ctx.clone(),
        limits: Limits {
            max_agents: 5,
            concurrency: 2,
        },
    };
    let script = format!(
        "export const meta = {{name: 'w', description: 'd'}}\nreturn await agent('{prompt}', {{isolation: 'worktree'}})"
    );
    let input = inline(&script);
    let resolved = resolve(&input, &ctx.cwd, None).unwrap();
    let run = launch(deps, &input, resolved).await.unwrap();

    tokio::time::timeout(Duration::from_secs(20), provider.waiting.acquire())
        .await
        .expect("the agent is in its model call")
        .unwrap()
        .forget();
    assert!(ctx.tasks.kill(run.task_id));
    let outcome = tokio::time::timeout(Duration::from_secs(10), run.done)
        .await
        .expect("stopped")
        .unwrap();
    assert_eq!(outcome.status, Status::Stopped);

    let mut closed = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let AgentEvent::SubagentRunDone { error, .. } = event {
            closed.push(error);
        }
    }
    let left = std::fs::read_dir(&worktrees)
        .map(|entries| entries.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    (outcome.summary, closed, left)
}

#[tokio::test]
async fn stopping_a_run_closes_its_agents_panes_and_removes_clean_worktrees() {
    let (summary, closed, left) = stopped_in_a_worktree("look around").await;
    assert_eq!(closed, vec![Some("cancelled".to_string())], "{summary}");
    assert_eq!(left, Vec::<PathBuf>::new(), "{summary}");
}

#[tokio::test]
async fn stopping_a_run_says_where_an_agents_changes_are() {
    let (summary, closed, left) = stopped_in_a_worktree("make it dirty").await;
    assert_eq!(closed, vec![Some("cancelled".to_string())]);
    assert_eq!(left.len(), 1);
    assert!(
        summary.contains(&left[0].display().to_string()),
        "{summary}"
    );
}

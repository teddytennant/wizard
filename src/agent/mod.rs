//! Agent loop: build messages → stream completion → parse tool calls →
//! execute tools → repeat until the model is done (or a configured `max_steps`
//! cap, the time limit, the circuit breaker, or an interrupt ends the turn).
//!
//! The loop is UI-agnostic: it emits [`AgentEvent`]s over a channel that the
//! Ratatui TUI (genie) or the headless runner (sovereign) consumes.

pub mod advisor;
pub mod breaker;
pub mod budget;
pub mod checkpoint;
pub mod context;
pub mod critic;
pub mod decisions;
pub mod dispatch;
pub mod drafts;
mod event;
pub mod fusion;
pub mod gates;
pub mod images;
pub mod instructions;
pub mod left;
// Written by lab/codegen for speed, not for reading.
#[allow(warnings, clippy::all)]
#[forbid(unsafe_code)]
pub mod kernel;
#[cfg(test)]
#[path = "../../lab/codegen/replay.rs"]
mod kernel_replay;
#[cfg(test)]
mod kernel_tests;
pub mod memory;
pub mod mission;
pub mod permissions;
pub mod prompts;
mod retry;
pub mod routing;
pub mod sample;
pub mod session;
pub mod session_registry;
pub mod skills;
pub mod subagent;
pub mod token_profile;
pub mod transcript;
pub mod turing;
pub(crate) mod turn;
pub mod ultra;
pub mod workflow;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::agent::dispatch::Dispatcher;
use crate::agent::images::{ImageRef, ImageStore};
use crate::agent::skills::Skill;
use crate::config::{Config, Mode, ProviderConfig};
use crate::ext::hooks::HookEngine;
use crate::ext::mcp::{McpConfig, McpManager};
use crate::llm::provider::LlmProvider;
use crate::llm::{
    ChatMessage, ChatOptions, ChatRequest, ContentBlock, FunctionCall, Image, Role, ToolCall,
};
use crate::tools::{CommandDispatch, ToolContext, registry::ToolRegistry};

pub use context::{
    COMPACT_SUMMARY_HEADING, CompactOutcome, ContextPressure, PressureLevel, note_summary,
};
#[cfg(test)]
pub(crate) use context::{KEEP_RECENT, PRESSURE_ELEVATED_FRACTION};
pub use event::{
    AgentEvent, ConsoleGate, ConsoleHost, ConsoleInput, ConsoleWriter, InterviewGate,
    PermissionAnswer, PermissionGate, PlanGate,
};
use session::{Session, SessionEntry};
pub use turn::parse_bash_record;
pub use turn::{NOT_RUN_INTERRUPTED, cut_off, shown_result};

/// Everything a `/btw` side question needs, owned so it can run without
/// borrowing the live [`Agent`]. Surfaces snapshot this before parking the
/// agent in a turn task so a side question can still fire mid-turn.
#[derive(Clone)]
pub struct SideQuestionContext {
    pub client: Arc<dyn LlmProvider>,
    pub model: String,
    /// Conversation the answer is grounded in (system prompt at index 0).
    pub messages: Vec<ChatMessage>,
    /// Reasoning effort forwarded on the forked call, when set.
    pub reasoning_effort: Option<String>,
}

/// What the commands that only look need of an [`Agent`] while a turn holds it: shared handles,
/// not the agent. Take one whenever the agent is in hand and keep it for the turn.
#[derive(Clone)]
pub struct AgentView {
    pub usage: Arc<crate::llm::usage::UsageTracker>,
    pub tasks: Arc<crate::tools::tasks::TaskRegistry>,
    pub subagents: Arc<crate::tools::subagent_tasks::SubagentTaskRegistry>,
    pub todos: Arc<std::sync::Mutex<crate::tools::todo::TodoList>>,
    pub plan: bool,
    pub omakase: bool,
    pub ultra: bool,
    /// The prompt size the provider last reported, or an estimate of the history when it has not.
    pub context_tokens: u64,
    /// The conversation a `/btw` answers from, as it was when the turn began. Copying the
    /// history is not free, so only a view kept across a turn carries it ([`Self::with_side`]).
    pub side: Option<SideQuestionContext>,
}

impl AgentView {
    pub fn with_side(self, side: SideQuestionContext) -> Self {
        Self {
            side: Some(side),
            ..self
        }
    }

    pub fn tasks(&self) -> Vec<crate::tools::tasks::Task> {
        self.tasks.list()
    }

    pub fn running_tasks(&self) -> usize {
        self.tasks()
            .iter()
            .filter(|task| !task.status.is_finished())
            .count()
    }

    pub fn todos(&self) -> Vec<crate::tools::todo::TodoItem> {
        self.todos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Everything a `/fork` side quest needs, owned so it can spawn without
/// borrowing the live [`Agent`]. Surfaces snapshot this before parking the
/// agent in a turn task so a fork can still fire mid-turn, same pattern as
/// [`SideQuestionContext`], but with tools, hooks, and the background-subagent
/// registry so the fork can work and report back.
#[derive(Clone)]
pub struct ForkContext {
    pub client: Arc<dyn LlmProvider>,
    pub model: String,
    /// Snapshot of the parent conversation (system prompt at index 0).
    pub messages: Vec<ChatMessage>,
    /// Parent tool set at snapshot time (shallow `Arc` clone of each tool).
    pub registry: ToolRegistry,
    /// Lifecycle hooks shared with the parent.
    pub hooks: Arc<HookEngine>,
    /// Parent tool context (cwd, tasks, subagents, usage, images, …). The fork
    /// registers on `subagents` so its report drains into the parent history.
    pub ctx: ToolContext,
    /// Restrict the fork to read-only tools (parent was in plan mode).
    pub read_only: bool,
}

/// Write the lines of the calls that were not billed as a turn is.
fn write_apart(tracker: &crate::llm::usage::UsageTracker, path: &Path, project: &Path, mode: Mode) {
    for line in tracker.take_apart() {
        crate::llm::usage::log(
            path,
            project,
            mode,
            &line.billing,
            line.tokens,
            line.billed_usd(),
            None,
        );
    }
}

/// Everything [`Agent::critique_goal`] needs to run an independent critic
/// without borrowing the agent, so a surface can spawn one off the main loop
/// (the same mid-turn pattern as [`ForkContext`] and [`SideQuestionContext`]).
/// Cloned from the live agent before it leaves its slot; the critic runs read-
/// only and never registers on the parent, so it leaves no trace but its
/// verdict.
#[derive(Clone)]
pub struct CritiqueContext {
    client: Arc<dyn LlmProvider>,
    model: String,
    /// What the completion review runs on (see `Config::review_model`).
    review_model: String,
    registry: ToolRegistry,
    hooks: Arc<HookEngine>,
    ctx: ToolContext,
    breaker: breaker::LlmBreaker,
    cancel: Option<CancelHandle>,
    /// [`critic::run_record`] of the run, for the completion review.
    record: String,
    /// The print run's patience with a provider that is failing.
    patience: Option<Duration>,
    /// Where to log what judging cost.
    usage_log: Option<(PathBuf, Mode)>,
}

impl CritiqueContext {
    /// Tell the review which gates the run had to pass.
    pub fn with_gates(mut self, commands: &[String]) -> Self {
        self.record.insert_str(0, &critic::gate_record(commands));
        self
    }

    /// Run a fresh critic over the current artifact and return its verdict on
    /// `claim`. See [`Agent::critique_goal`] for the semantics; this is the
    /// snapshot form for callers that are out of the agent's slot.
    pub async fn critique(&self, claim: critic::Claim<'_>) -> Result<critic::GoalVerdict> {
        let verdict = self.judge(claim).await;
        self.log_usage();
        verdict
    }

    /// The judges run when no turn's line is being written, so their tokens
    /// are logged as soon as they are done.
    fn log_usage(&self) {
        let (Some((path, mode)), Some(tracker)) = (&self.usage_log, &self.ctx.usage) else {
            return;
        };
        write_apart(tracker, path, &self.ctx.cwd, *mode);
    }

    async fn judge(&self, claim: critic::Claim<'_>) -> Result<critic::GoalVerdict> {
        let (config, task) = critic::critic_run(claim, &self.ctx.cwd);
        let output = self
            .run(&self.model, config, task, subagent::RunScope::Inspect, None)
            .await?;
        Ok(critic::parse_verdict(&output).unwrap_or_else(|| {
            critic::GoalVerdict::NotAchieved(
                "the critic did not return a clear ACHIEVED / NOT ACHIEVED verdict, so nothing \
                 has been verified; check every requirement of the goal and run the tests \
                 yourself before claiming it again"
                    .to_string(),
            )
        }))
    }

    /// Run one completion review over `claim` and return its verdict.
    ///
    /// Same independence as the critic and one more capability: the reviewer
    /// gets `execute` as well as the read-only tools, because re-running the
    /// request's own acceptance command is most of what it is for. It also
    /// gets [`critic::run_record`], so a check that already passed after the
    /// last change does not have to be paid for twice. An unclear
    /// reply is `Unclear`, never a pass and never a rework: a reviewer that
    /// names no gap gives the agent nothing to fix.
    pub async fn review(
        &self,
        claim: critic::Claim<'_>,
        budget: Option<Duration>,
    ) -> Result<critic::ReviewVerdict> {
        let verdict = self.reviewed(claim, budget).await;
        self.log_usage();
        verdict
    }

    async fn reviewed(
        &self,
        claim: critic::Claim<'_>,
        budget: Option<Duration>,
    ) -> Result<critic::ReviewVerdict> {
        let (config, task) = critic::review_run(claim, &self.ctx.cwd, &self.record);
        let budget = budget.map_or(critic::REVIEW_MAX_TIME, |left| {
            left.min(critic::REVIEW_MAX_TIME)
        });
        let scope = subagent::RunScope::Inspect;
        let reviewed = self
            .run(
                &self.review_model,
                config.clone(),
                task.clone(),
                scope,
                Some(budget),
            )
            .await;
        // A small model the account does not offer is no reason to leave the
        // claim unchecked. Only a refusal counts: a review that ran out of
        // time on the small model would run out of it on this one too.
        let refused = |err: &anyhow::Error| {
            err.chain()
                .filter_map(|cause| cause.downcast_ref::<crate::llm::ProviderError>())
                .any(|error| {
                    error
                        .status
                        .is_some_and(|status| (400..500).contains(&status))
                })
        };
        let output = match reviewed {
            Err(err) if self.review_model != self.model && refused(&err) => {
                tracing::warn!(
                    "review on {} failed ({err:#}); using {}",
                    self.review_model,
                    self.model
                );
                self.run(&self.model, config, task, scope, Some(budget))
                    .await?
            }
            other => other?,
        };
        Ok(critic::parse_review(&output).unwrap_or(critic::ReviewVerdict::Unclear))
    }

    /// Spawn one fresh judging run and hand back its final text.
    ///
    /// `budget` is what is left of the *caller's* deadline, and it only ever
    /// shortens the run: a judge that outlives the run it is judging has turned
    /// a `--max-hours` contract into a suggestion. `None` keeps the subagent
    /// default.
    async fn run(
        &self,
        model: &str,
        config: subagent::SubagentConfig,
        task: String,
        scope: subagent::RunScope,
        budget: Option<Duration>,
    ) -> Result<String> {
        let default = subagent::DEFAULT_DEADLINE;
        let options = subagent::SpawnOptions {
            model: Some(model.to_string()),
            scope,
            cancel: self.cancel.clone(),
            breaker: self.breaker.clone(),
            deadline: Some(budget.map_or(default, |left| left.min(default))),
            apart: true,
            patience: self.patience,
            heard: true,
            ..Default::default()
        };
        let result = subagent::spawn(
            subagent::next_run_id(),
            &config,
            &task,
            &options,
            &self.client,
            &self.registry,
            &self.hooks,
            &self.ctx,
        )
        .await?;
        Ok(result.output)
    }
}

/// System reminder prepended to a `/btw` user message. Mirrors Claude Code's
/// side-question constraints: one shot, no tools, answer from context only.
const SIDE_QUESTION_REMINDER: &str = "\
This is a side question from the user (\"/btw\"). Answer it directly in a \
single response.\n\
\n\
CRITICAL CONSTRAINTS:\n\
- You have NO tools — you cannot read files, run commands, search, or take \
any actions.\n\
- This is a one-off response — there will be no follow-up turns.\n\
- Answer only from what you already know in the conversation context and \
your own knowledge.\n\
- NEVER say things like \"Let me try…\", \"I'll now…\", \"Let me check…\", \
or promise to take any action.\n\
- If you don't know, say so — do not offer to look it up or investigate.\n\
\n\
Simply answer the question with the information you have.";

impl SideQuestionContext {
    /// Fork a single tool-less completion over a copy of `messages` plus the
    /// side question. The main conversation is never written.
    pub async fn ask(&self, question: &str) -> Result<String> {
        let question = question.trim();
        anyhow::ensure!(!question.is_empty(), "empty side question");

        let mut messages = self.messages.clone();
        messages.push(ChatMessage::user(format!(
            "{SIDE_QUESTION_REMINDER}\n\n{question}"
        )));

        let request = ChatRequest {
            model: self.model.clone(),
            messages,
            tools: Vec::new(),
            stream: true,
            options: Some(ChatOptions {
                // Slightly cooler than a normal turn: side questions are
                // factual asides, not creative work.
                temperature: Some(0.3),
                num_ctx: None,
                reasoning_effort: self.reasoning_effort.clone(),
            }),
        };

        let mut stream = self
            .client
            .chat_stream(request)
            .await
            .context("starting /btw side question")?;
        let mut answer = String::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("reading /btw stream")?;
            if let Some(message) = chunk.message
                && !chunk.thinking
            {
                answer.push_str(&message.text());
            }
            if chunk.done {
                break;
            }
        }
        let answer = answer.trim().to_string();
        if answer.is_empty() {
            anyhow::bail!("empty /btw reply");
        }
        Ok(answer)
    }
}

impl ForkContext {
    /// Detach a `/fork` side quest against this snapshot. Registers on the
    /// parent's background-subagent registry and streams progress through
    /// `events` (when provided) so the surface can open a pane. Returns the
    /// background-registry id immediately; the report lands in the parent
    /// history the next time background subagents are drained.
    ///
    /// `events` should be a channel the surface is already listening on
    /// (turn-forwarded or a dedicated idle collector). When `None`, the fork
    /// still runs and still reports via the registry, it just has no pane.
    pub async fn spawn(self, task: &str, events: Option<mpsc::Sender<AgentEvent>>) -> Result<u32> {
        let task = task.trim();
        anyhow::ensure!(!task.is_empty(), "empty fork task");

        let run = subagent::next_run_id();
        let options = subagent::SpawnOptions {
            model: Some(self.model.clone()),
            scope: if self.read_only {
                subagent::RunScope::ReadOnly
            } else {
                subagent::RunScope::Full
            },
            inherited_history: None, // spawn_fork sets this itself
            // A fork is detached by definition: it runs alongside the main
            // conversation and reports back whenever it is done, so the turn
            // the user pressed Esc on is not the turn the fork belongs to.
            // `/kill` through the subagent registry is how a fork is ended.
            cancel: None,
            ..Default::default()
        };

        let name = subagent::FORK_NAME.to_string();
        let task_owned = task.to_string();
        let client = Arc::clone(&self.client);
        let registry = self.registry;
        let hooks = Arc::clone(&self.hooks);
        let history = self.messages;
        // Carry the surface's event channel into the fork's tool context so
        // SubagentRun* progress streams to the same place the parent does.
        let mut fut_ctx = self.ctx.clone();
        fut_ctx.events = events.clone();
        let fut_options = options;
        let fut_task = task_owned.clone();
        let fut = async move {
            match subagent::spawn_fork(
                run,
                &fut_task,
                history,
                &fut_options,
                &client,
                &registry,
                &hooks,
                &fut_ctx,
            )
            .await
            {
                Ok(result) => crate::tools::subagent_tasks::SubagentRunResult {
                    completed: result.completed,
                    output: result.output,
                    steps_used: result.steps_used,
                    error: None,
                },
                Err(err) => crate::tools::subagent_tasks::SubagentRunResult {
                    completed: false,
                    output: format!("fork failed: {err:#}"),
                    steps_used: 0,
                    error: Some(format!("{err:#}")),
                },
            }
        };

        let id = self.ctx.subagents.reserve(&name, task);
        if let Some(events) = &events {
            emit(
                events,
                AgentEvent::SubagentRunStarted {
                    run,
                    bg: Some(id),
                    name: name.clone(),
                    task: task_owned.clone(),
                },
            )
            .await;
            emit(
                events,
                AgentEvent::SubagentStarted {
                    id,
                    name: name.clone(),
                    task: task_owned.clone(),
                },
            )
            .await;
        }
        self.ctx.subagents.attach(id, fut);
        Ok(id)
    }
}

/// Why an agent turn (or sovereign run) ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneReason {
    /// Model finished without requesting more tools.
    Completed,
    /// A configured `max_steps` cap was exhausted. Never reached on the default
    /// unlimited budget.
    MaxSteps,
    /// `--max-hours` elapsed (sovereign).
    TimeLimit,
    /// Stopped via the loop-control file or user interrupt.
    Stopped,
    /// Circuit breaker: the LLM endpoint breaker tripped (provider down), or
    /// repeated identical failures (sovereign), or too many consecutive
    /// failures of one tool.
    CircuitBreaker,
}

impl DoneReason {
    /// How the run ended, in words, with the flag that would change it.
    pub fn ending(self) -> &'static str {
        match self {
            DoneReason::Completed => "finished",
            DoneReason::MaxSteps => "stopped at the step limit (--max-turns)",
            DoneReason::TimeLimit => "stopped at the time limit (--max-hours)",
            DoneReason::Stopped => "stopped",
            DoneReason::CircuitBreaker => "gave up after repeated failures",
        }
    }
}

/// Process exit code for a finished headless run. Hard errors exit 1 from
/// `main`; a user-requested stop is a success.
pub fn exit_code(reason: DoneReason) -> i32 {
    match reason {
        DoneReason::Completed | DoneReason::Stopped => 0,
        DoneReason::MaxSteps => 2,
        DoneReason::CircuitBreaker => 3,
        DoneReason::TimeLimit => 4,
    }
}

/// Stable snake_case name for a [`DoneReason`] in JSON output.
pub fn reason_str(reason: DoneReason) -> &'static str {
    match reason {
        DoneReason::Completed => "completed",
        DoneReason::MaxSteps => "max_steps",
        DoneReason::TimeLimit => "time_limit",
        DoneReason::Stopped => "stopped",
        DoneReason::CircuitBreaker => "circuit_breaker",
    }
}

/// Verdict on a plan presented via the `exit_plan` tool (plan mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanVerdict {
    /// True when the plan was approved and execution may proceed.
    pub approved: bool,
    /// Reviewer feedback on rejection (empty = a generic rejection).
    pub feedback: String,
}

impl PlanVerdict {
    /// Approve the plan: plan mode ends and the model executes it.
    pub fn approve() -> Self {
        Self {
            approved: true,
            feedback: String::new(),
        }
    }

    /// Reject the plan with `feedback`; plan mode stays on.
    pub fn reject(feedback: impl Into<String>) -> Self {
        Self {
            approved: false,
            feedback: feedback.into(),
        }
    }
}

/// One clarifying question asked via the `interview` tool (plan mode). The
/// surface collects an answer for each; an empty option list means a
/// free-text answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewQuestion {
    /// The question text shown to the user.
    pub question: String,
    /// Suggested answers the user can pick from; empty for free-text only.
    /// The user may always type their own answer instead of picking.
    pub options: Vec<String>,
}

/// Where an image came from, on an [`AgentEvent::Images`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSource {
    /// The model produced it inline in its reply
    /// ([`ChatChunk::images`](crate::llm::ChatChunk::images)).
    Assistant,
    /// A tool returned it ([`ToolOutput::images`](crate::tools::ToolOutput::images));
    /// the name of the tool.
    Tool(String),
}

impl ImageSource {
    /// Stable tag for the structured surfaces (`stream-json`, the GUI's
    /// protocol frames).
    pub fn as_str(&self) -> &'static str {
        match self {
            ImageSource::Assistant => "assistant",
            ImageSource::Tool(_) => "tool",
        }
    }

    /// The tool that produced the image, if a tool did.
    pub fn tool(&self) -> Option<&str> {
        match self {
            ImageSource::Assistant => None,
            ImageSource::Tool(name) => Some(name),
        }
    }
}

/// Sovereign-mode run control, read from `.wizard/loop-control` in the
/// project between steps (see `docs/modes.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopControl {
    /// Graceful shutdown after the current step.
    Stop,
    /// Wait until the file is removed or set to `resume`.
    Pause,
    /// Skip the current sub-task.
    Skip,
}

/// Read and parse `.wizard/loop-control` under `project_root`.
/// `None` when the file is absent, unreadable, or holds `resume`/unknown
/// content.
pub fn read_loop_control(project_root: &Path) -> Option<LoopControl> {
    let path = loop_control_path(project_root);
    let raw = std::fs::read_to_string(path).ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "stop" => Some(LoopControl::Stop),
        "pause" => Some(LoopControl::Pause),
        "skip" => Some(LoopControl::Skip),
        _ => None,
    }
}

fn loop_control_path(project_root: &Path) -> PathBuf {
    project_root.join(".wizard").join("loop-control")
}

/// Remove the loop-control file after consuming a one-shot command
/// (`stop`/`skip`), so it does not re-trigger on the next run.
pub(crate) fn clear_loop_control(project_root: &Path) {
    let path = loop_control_path(project_root);
    if let Err(err) = std::fs::remove_file(&path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("could not remove {}: {err}", path.display());
    }
}

/// Parse a prompt-protocol tool call (`{"tool": ..., "arguments": {...}}`)
/// out of assistant text, for models without native tool calling. Lenient:
/// accepts the whole message, a fenced ```json block, or any line that is a
/// JSON object with a `tool` field.
pub(crate) fn parse_json_tool_call(text: &str) -> Option<ToolCall> {
    #[derive(serde::Deserialize)]
    struct ProtocolCall {
        tool: String,
        #[serde(default)]
        arguments: Value,
    }

    fn try_parse(candidate: &str) -> Option<ToolCall> {
        let call: ProtocolCall = serde_json::from_str(candidate).ok()?;
        let arguments = if call.arguments.is_null() {
            json!({})
        } else {
            call.arguments
        };
        // A JSON-in-text call has no provider id: it never went through a
        // native tool-calling API. One is minted here so the result that
        // answers it can be correlated the same way every other call's is.
        Some(ToolCall {
            id: crate::llm::synthetic_tool_call_id(),
            function: FunctionCall {
                name: call.tool,
                arguments,
            },
        })
    }

    let trimmed = text.trim();
    if let Some(call) = try_parse(trimmed) {
        return Some(call);
    }
    // Fenced ```json block.
    if let Some(start) = trimmed.find("```") {
        let after = &trimmed[start + 3..];
        let after = after.strip_prefix("json").unwrap_or(after);
        if let Some(end) = after.find("```")
            && let Some(call) = try_parse(after[..end].trim())
        {
            return Some(call);
        }
    }
    // Any single line that is a JSON object.
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('{')
            && let Some(call) = try_parse(line)
        {
            return Some(call);
        }
    }
    None
}

/// Normalize model-provided tool arguments to a JSON object: `null` becomes
/// `{}`, and stringified JSON (some models double-encode) is parsed.
pub(crate) fn normalize_args(args: &Value) -> Value {
    match args {
        Value::Null => json!({}),
        Value::String(raw) => serde_json::from_str(raw).unwrap_or_else(|_| args.clone()),
        other => other.clone(),
    }
}

/// Turn a quoted scalar (`"5"`, `"true"`) into the number or boolean the tool's
/// schema asks for. `schema` is only built when some argument could be one.
pub(crate) fn coerce_scalars(args: &mut Value, schema: impl FnOnce() -> Value) {
    let Some(object) = args.as_object_mut() else {
        return;
    };
    let quoted = |text: &str| text.parse::<bool>().is_ok() || text.trim().parse::<f64>().is_ok();
    if !object
        .values()
        .any(|value| value.as_str().is_some_and(quoted))
    {
        return;
    }
    let schema = schema();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (key, value) in object.iter_mut() {
        if let (Some(text), Some(property)) = (value.as_str(), properties.get(key))
            && let Some(coerced) = coerce_scalar(text, property)
        {
            *value = coerced;
        }
    }
}

fn coerce_scalar(text: &str, property: &Value) -> Option<Value> {
    let allows = |kind: &str| match property.get("type") {
        Some(Value::String(only)) => only == kind,
        Some(Value::Array(kinds)) => kinds.iter().any(|one| one == kind),
        _ => false,
    };
    if allows("string") {
        return None;
    }
    let text = text.trim();
    if allows("boolean")
        && let Ok(flag) = text.parse::<bool>()
    {
        return Some(Value::Bool(flag));
    }
    if (allows("integer") || allows("number"))
        && let Ok(whole) = text.parse::<i64>()
    {
        return Some(whole.into());
    }
    if allows("number") {
        return serde_json::Number::from_f64(text.parse().ok()?).map(Value::Number);
    }
    None
}

/// Send an event, reporting whether the receiver is still listening.
pub(crate) async fn emit(events: &mpsc::Sender<AgentEvent>, event: AgentEvent) -> bool {
    events.send(event).await.is_ok()
}

/// Take custody of images produced during a turn, the one seam every image
/// passes through, from either direction: a tool's
/// [`ToolOutput::images`](crate::tools::ToolOutput::images) or the model's own
/// [`ChatChunk::images`](crate::llm::ChatChunk::images).
///
/// Images over [`crate::llm::MAX_IMAGE_BYTES`] are dropped here with a notice:
/// an absurd image must not reach history, where it would melt the context
/// window and bloat the session file. The rest are written to the session's
/// image store and announced to the surfaces as `announce(refs)`, an event
/// carrying paths, never base64. Persistence is best-effort (see
/// [`ImageStore::save_all`]); the model's copy is the base64 this returns, for
/// the caller to attach to the message it is about to push.
pub(crate) async fn absorb_images(
    images: Vec<Image>,
    store: Option<&Arc<ImageStore>>,
    events: Option<&mpsc::Sender<AgentEvent>>,
    announce: impl FnOnce(Vec<ImageRef>) -> AgentEvent,
) -> Vec<Image> {
    if images.is_empty() {
        return images;
    }
    let (kept, dropped) = crate::agent::images::split_oversized(images);
    if !dropped.is_empty() {
        let notice = crate::agent::images::oversized_notice(&dropped);
        tracing::warn!("{notice}");
        if let Some(events) = events {
            emit(events, AgentEvent::Notice(notice)).await;
        }
    }
    let Some(store) = store else {
        // No store (a registry driven directly, outside an agent): the images
        // still reach the model, they just land nowhere for the surfaces.
        return kept;
    };
    // Each surviving image comes back tagged with its path, so the session file
    // records where it went and a replayed transcript needs no re-derivation.
    let (kept, saved) = store.save_all(kept);
    if !saved.is_empty()
        && let Some(events) = events
    {
        emit(events, announce(saved)).await;
    }
    kept
}

pub(crate) use crate::llm::error_is_transient;

/// Cooperative cancellation handle for a running turn. Cloneable and
/// thread-safe: the surface keeps a clone (see [`Agent::cancel_handle`]) and
/// calls [`CancelHandle::cancel`] (e.g. on Esc); the run loop observes it in
/// the stream loop and between tool calls, synthesizes results for the tool
/// calls it skips, and ends the turn with [`DoneReason::Stopped`], without
/// the agent (or its background tasks) being torn down. The flag auto-resets
/// at the start of the next turn.
#[derive(Clone, Default)]
pub struct CancelHandle(Arc<CancelState>);

impl std::fmt::Debug for CancelHandle {
    /// A handle is a flag and a notify list; neither is worth printing, and
    /// the flag would be stale by the time anyone read it. What a `{:?}` of a
    /// struct holding one needs is that the field is there at all.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelHandle")
    }
}

#[derive(Default)]
struct CancelState {
    flag: std::sync::atomic::AtomicBool,
    notify: tokio::sync::Notify,
    /// Raised by [`CancelHandle::background`]; only commands waiting right now hear it.
    background: tokio::sync::Notify,
}

impl CancelHandle {
    /// Request cancellation of the turn currently running (if any).
    pub fn cancel(&self) {
        self.0.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    /// Whether cancellation has been requested for the current turn.
    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Resolves once cancellation is requested (immediately if it already
    /// was).
    pub async fn cancelled(&self) {
        loop {
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            // Register interest before checking the flag so a concurrent
            // `cancel` cannot slip between the check and the await.
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    /// Ask every foreground command the turn is waiting on to move to the background and let the
    /// turn go on. A request with nothing waiting is dropped, so it cannot background the next one.
    pub fn background(&self) {
        self.0.background.notify_waiters();
    }

    /// Arm for a new turn (a stale request must not cancel it).
    fn clear(&self) {
        self.0
            .flag
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Resolves when the turn is cancelled, and never when there is no handle.
///
/// A future that never resolves rather than a second copy of every `select!`
/// for each combination of "has a handle" and "has whatever else": an arm that
/// is always pending is exactly what "this cannot be cancelled" means, and it
/// costs one poll.
pub(crate) async fn cancelled(handle: Option<&CancelHandle>) {
    match handle {
        Some(handle) => handle.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

/// Resolves when the user asks to background what is running, and never when there is no handle.
pub(crate) async fn background_requested(handle: Option<&CancelHandle>) {
    match handle {
        Some(handle) => handle.0.background.notified().await,
        None => std::future::pending::<()>().await,
    }
}

/// A background completion surfaced to the model, returned by
/// [`Agent::drain_finished_notifications`] so surfaces can render it.
#[derive(Debug)]
pub enum FinishedNotification {
    /// A background shell task (`execute` with `run_in_background`).
    Task(crate::tools::tasks::FinishedTask),
    /// A backgrounded subagent (`spawn_subagent` with `background: true`).
    Subagent(crate::tools::subagent_tasks::SubagentTaskResult),
}

/// History/system note announcing a finished background task.
fn task_note(task: &crate::tools::tasks::FinishedTask) -> String {
    // The command's first line names it; the whole script went out with the
    // call that started it.
    let line = task.command.lines().next().unwrap_or_default();
    let name = match line.char_indices().nth(80) {
        Some((cut, _)) => format!("{}...", &line[..cut]),
        None if task.command.contains('\n') => format!("{line} ..."),
        None => line.to_string(),
    };
    let mut note = format!(
        "[background task #{} finished ({})] {name}",
        task.id,
        task.status.describe(),
    );
    let tail = task.tail.trim();
    if !tail.is_empty() {
        note.push('\n');
        note.push_str(tail);
    }
    note
}

/// History/system note carrying the lines a `Monitor` printed since the last
/// step.
fn monitor_note(batch: &crate::tools::tasks::MonitorBatch) -> String {
    let mut note = format!("[monitor #{} '{}']", batch.id, batch.description);
    for line in &batch.lines {
        note.push('\n');
        note.push_str(line);
    }
    if batch.dropped > 0 {
        note.push_str(&format!(
            "\n[{} more line(s) dropped; the filter is too loose]",
            batch.dropped
        ));
    }
    if batch.flooded {
        note.push_str("\n[monitor stopped: too many events. Re-arm it with a tighter filter]");
    }
    note
}

/// History/system note announcing a finished background subagent.
fn subagent_note(task: &crate::tools::subagent_tasks::SubagentTaskResult) -> String {
    let status = match &task.error {
        Some(error) => format!("failed: {error}"),
        None if task.completed => "completed".to_string(),
        None => "hit its step budget".to_string(),
    };
    // `/fork` side quests share the background-subagent drain path; label them
    // so the main model (and the user reading the transcript) can tell a
    // user-spawned fork from a `spawn_subagent` delegation at a glance.
    let kind = if task.name == subagent::FORK_NAME {
        "fork"
    } else {
        "background subagent"
    };
    format!(
        "[{kind} #{} '{}' {} after {} step(s)] {}\n\n{}",
        task.id, task.name, status, task.steps_used, task.task, task.output
    )
}

/// The tool-calling agent. Owns the conversation history, the model client,
/// the tool dispatcher, and session persistence.
pub struct Agent {
    client: Arc<dyn LlmProvider>,
    /// The window the last step measured against, `0` until one has: the
    /// provider's, capped by `max_context_tokens`. Shared out so a surface
    /// can show it while a turn holds the agent.
    context_window: Arc<std::sync::atomic::AtomicU32>,
    /// Circuit breaker over the model endpoint (see [`breaker`]): bounds the
    /// streaming retry loop when a provider is down instead of retrying it
    /// forever, and recovers on its own. Reset on a provider switch.
    llm_breaker: breaker::LlmBreaker,
    /// See [`Agent::set_retry_limit`].
    retry_limit: Option<u32>,
    /// The last prompt the provider put a size on, kept over a compaction and
    /// read back on a resume. See [`Agent::context_tokens`].
    prompt_size: std::sync::Mutex<Option<session::PromptSize>>,
    /// Active model tag (from `config.active().model`); switched by
    /// [`Agent::set_model`].
    model: String,
    /// The model that last answered in place of `model`, if one did.
    served_by: Option<String>,
    /// What the turn's latest call was billed as, which is what its line in
    /// the usage log says.
    /// Behind a lock: the retry ladder bills an attempt through `&Agent`.
    turn_billing: std::sync::Mutex<Option<crate::llm::usage::Billing>>,
    /// Tool-call pipeline; owns the registry and the failure breakers.
    dispatcher: Dispatcher,
    /// Lifecycle hooks; the dispatcher and the subagent spawner share it.
    hooks: Arc<HookEngine>,
    /// Each MCP server this agent's tools were built from and whether it
    /// connected, for the headless init line.
    mcp_servers: Vec<(String, bool)>,
    config: Config,
    mode: Mode,
    /// Full conversation including the system prompt at index 0.
    history: Vec<ChatMessage>,
    session: Session,
    ctx: ToolContext,
    /// Whether the model supports native tool calling; when false the loop
    /// uses the prompt-based JSON tool protocol.
    native_tools: bool,
    /// Skills baked into the system prompt (kept for `/mode` rebuilds).
    skills: Vec<Skill>,
    /// Assembled instruction hierarchy (`WIZARD.md` / `AGENTS.md` /
    /// `CLAUDE.md` from the project root up, plus `~/.wizard/WIZARD.md`,
    /// see [`crate::agent::instructions`]), if any file exists.
    agents_md: Option<String>,
    /// Persistent memory index (MEMORY.md) for this project, if any
    /// memories are saved. Re-read on every system prompt refresh so
    /// `/reload` picks up changes.
    memory_index: Option<String>,
    /// Name of the palette the front end draws in, for the environment
    /// section. Only a terminal front end has one; see [`Self::set_ui_theme`].
    ui_theme: String,
    /// Wall-clock deadline for sovereign runs (`--max-hours`), derived from
    /// [`Self::time_budget`] and cached here because the loop checks it
    /// between every step and inside every wait.
    deadline: Option<Instant>,
    /// The same deadline with what the model is told about it: how much is
    /// left, and which of the task's named outputs are still not on disk.
    time_budget: Option<budget::TimeBudget>,
    /// Nobody is watching this run ([`Self::set_unattended`]).
    unattended: bool,
    /// The process exits when the run does, and its background work with it
    /// ([`Self::set_print`]).
    print: bool,
    /// Warning from session resume (corrupt/unreadable file), emitted on
    /// the next turn so the UI can surface it.
    load_warning: Option<String>,
    /// Plan-mode flag, shared with the dispatcher (read-only gate) and the
    /// `exit_plan` tool (cleared on approval).
    plan_mode: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the plan-mode instruction block is currently baked into the
    /// system prompt; [`Agent::sync_plan_prompt`] refreshes on mismatch.
    plan_prompt_on: bool,
    /// Omakase (chef's-choice) flag, shared with the `exit_plan` and
    /// `interview` tools. While set, `exit_plan` auto-approves the plan and
    /// `interview` declines to ask, the agent decides and proceeds.
    /// Implies plan mode (the read-only exploration phase).
    omakase: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the omakase instruction block is currently baked into the
    /// system prompt; refreshed on mismatch alongside the plan block.
    omakase_prompt_on: bool,
    /// The standing mission of a continuous run, pinned verbatim into the
    /// system prompt. See [`Agent::pin_mission`].
    mission: Option<String>,
    /// Token counters fed from `ChatChunk` eval counts during streaming.
    /// Shared into the tool context (`ToolContext::usage`) so a subagent's
    /// model calls, `spawn_subagent`, and every `/ultra` candidate and judge,
    /// bill this agent instead of vanishing from the totals.
    usage: Arc<crate::llm::usage::UsageTracker>,
    /// Where per-turn usage records are appended
    /// (`~/.wizard/usage.jsonl`); `None` disables the log.
    usage_log: Option<PathBuf>,
    /// Per-file checkpoint store (`.wizard/checkpoints/` in the project).
    /// Shared with the tool context so the dispatcher and subagents snapshot
    /// `Edit`-class targets into it; `/rewind` and perpetual rollback
    /// restore from it.
    checkpoints: Arc<crate::agent::checkpoint::CheckpointStore>,
    /// Cooperative cancellation of the running turn (see
    /// [`Agent::cancel_handle`]). Cleared at the start of every turn.
    cancel: CancelHandle,
    /// The spawn tool's shared model slot, when bound
    /// ([`Agent::bind_subagent_model`]): `/model` switches write through so
    /// subagents run on the parent's active model.
    subagent_model: Option<subagent::SharedActiveModel>,
    /// The `/ultra` engine while mixture-of-agents mode is on: each turn first
    /// fans candidate subagents out on *this* client and model, has judges
    /// compare their drafts, and injects the verdict, then runs normally.
    /// `None` (the default, and what every non-TUI surface gets) is an ordinary
    /// turn.
    ///
    /// Session state, not config: a rebuilt agent (`/model`, a provider switch,
    /// `/resume`) starts without it, so every rebuild path must re-arm it.
    ultra: Option<Arc<ultra::UltraEngine>>,
    /// The decision model behind [`routing`], when `[decisions]` names one and
    /// its key resolves. `None` is an agent that never asks.
    decisions: Option<Arc<dyn crate::agent::decisions::DecisionProvider>>,
    /// What routing put in the system prompt at the session's first prompt.
    routing: Option<routing::Routing>,
    /// This turn's routing notice, for the usage log.
    turn_routing: Option<String>,
    /// The registered `run_code` tool, stashed so a `/model` switch can take it
    /// away and give it back without rebuilding the whole registry.
    ///
    /// Never cleared to `None` by a registry that lacks it: the stash has to
    /// survive its own removal, or switching to a fallback model and back would
    /// lose the tool for the rest of the session.
    code: Option<Arc<dyn crate::tools::Tool>>,
    /// The full tool registry, set aside while the agent is in chat mode.
    /// `Some` exactly while [`Mode::Chat`] is active; the dispatcher then holds
    /// only [`chat_registry`]'s cut of it, and leaving chat puts this back.
    chat_stash: Option<ToolRegistry>,
}

/// The tools chat mode keeps, in the order they are advertised. `x_search`
/// is further conditional, see [`chat_registry`].
pub const CHAT_TOOLS: &[&str] = &["web_search", "web_fetch", "x_search"];

/// Whether `config`'s active provider is xAI, by API key or account sign-in.
/// Chat mode offers `x_search` only then.
pub fn provider_is_xai(config: &Config) -> bool {
    let kind = config.active().kind;
    kind == crate::llm::registry::ProviderKind::XAI
        || kind == crate::llm::registry::ProviderKind::XAI_OAUTH
}

/// The registry chat mode runs with: [`CHAT_TOOLS`] out of `full`, and
/// nothing else. No file, shell, edit, subagent or computer tool, and no
/// `exit_plan`, `interview` or `tool_search` either, so the model is not even
/// told they exist. `x_search` stays only when `x_search` is true (the active
/// provider is xAI). A tool the registry lacks is simply absent.
pub fn chat_registry(full: &ToolRegistry, x_search: bool) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for name in CHAT_TOOLS {
        if *name == "x_search" && !x_search {
            continue;
        }
        if let Some(tool) = full.get(name) {
            registry.register(Arc::clone(tool));
        }
    }
    registry
}

/// What `/rewind <turn>` puts back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RewindWhat {
    /// The files and the conversation, as `/rewind <turn>` always did.
    #[default]
    Both,
    Code,
    Conversation,
    /// The conversation from that turn on, replaced by a short summary.
    Summary,
}

impl RewindWhat {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "both" => Some(Self::Both),
            "code" | "files" => Some(Self::Code),
            "conversation" | "chat" => Some(Self::Conversation),
            "summary" | "summarize" => Some(Self::Summary),
            _ => None,
        }
    }
}

/// One row of the `/rewind` picker: a turn, the prompt that started it, and
/// the files its tool calls snapshotted.
#[derive(Debug, Clone)]
pub struct RewindCandidate {
    pub turn: u64,
    /// First line of the turn's user prompt (empty when unknown).
    pub prompt: String,
    /// Files the turn snapshotted before editing.
    pub files: Vec<PathBuf>,
}

/// Prefix of the system note carrying `session_start` hook output.
///
/// The note is context for the model, not conversation: surfaces that replay a
/// session from disk (the GUI transcript) match on this to drop it, the way the
/// TUI drops every system message when it reloads a transcript. Hook *events*
/// are still reported, as one-line [`AgentEvent::HookFired`] notices.
pub const SESSION_START_HOOK_NOTE: &str = "[session_start hook]";

/// User-role nudge injected (in memory only) when a completion comes back
/// with no visible text and no tool calls.
const EMPTY_COMPLETION_NUDGE: &str = "(continue: reply to the user with your findings)";

/// User-role nudge injected (in memory only) after the provider cut a reply off
/// at its output-token ceiling while the model was still writing a tool call.
///
/// The `{tool}` placeholder is filled with the name of the call that was cut
/// off, because that is the only part of it that survived decoding and it is
/// usually enough for the model to recognize what it was in the middle of.
///
/// Naming a concrete way to be smaller matters more than it looks. Told only
/// "that was too long", a model tends to re-emit the same call with the same
/// arguments and get cut off at the same byte; told to split the write or
/// narrow the hunk, it produces something that fits.
const TRUNCATED_TOOL_CALL_NUDGE: &str = "\
(your previous reply hit the output-token limit while you were still writing the arguments for \
`{tool}`, so it was discarded and never ran — nothing you asked for has happened)\n\
Send that step again, smaller: one tool call, with the least argument text that still does the \
job. Write a long file in successive appends rather than one call; edit a narrow hunk rather than \
a whole file; run a short command rather than a long script. Do not repeat the explanation you \
already gave.";

/// User-role nudge injected (in memory only) after a reply was cut off because
/// the *conversation* no longer fit the context window, rather than because the
/// reply hit its own output ceiling.
///
/// Deliberately says nothing about writing smaller tool calls, which is the
/// advice the other cutoff wants and is actively misleading here: the reply's
/// length was never the problem, and a model that acts on it spends the next
/// request being wrong in a smaller way. By the time this is sent the history
/// has already been compacted, so what the model needs is to know its last step
/// did not happen and that the transcript behind it has changed shape.
const CONTEXT_OVERFLOW_NUDGE: &str = "\
(your previous reply was cut off because the conversation had outgrown the model's context \
window, so it was discarded and the tool call in it never ran — nothing you asked for has \
happened)\n\
The history above has just been compacted, so older detail is now a summary. Re-read what is \
there, then carry on from where you were.";

/// True when a completed assistant message has neither visible content nor
/// tool calls (e.g. a reasoning model that thought and then just stopped).
pub(crate) fn completion_is_empty(content: &str, tool_calls: &[ToolCall]) -> bool {
    content.trim().is_empty() && tool_calls.is_empty()
}

impl Agent {
    /// Build an agent: compose the system prompt from `mode`, `skills`, and
    /// any project `AGENTS.md`; seed history from `session` (resumed
    /// sessions replay their persisted messages under a fresh system
    /// prompt). `hooks` is loaded by the builders (`crate::ext::hooks::engine_for`)
    /// and injected so tests can supply their own definitions.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Arc<dyn LlmProvider>,
        registry: ToolRegistry,
        config: Config,
        skills: Vec<Skill>,
        project_root: PathBuf,
        mut session: Session,
        native_tools: bool,
        hooks: Arc<HookEngine>,
    ) -> Result<Self> {
        session.hold();
        let agents_md = crate::agent::instructions::load_with_style(&project_root, &hooks);
        let memory_index = read_memory_index(&project_root);
        let model = config.active().model;
        let mut load_warning = None;
        // load_history replays persisted system notes, drops stale system
        // prompts, and repairs dangling tool calls from interrupted runs.
        let prior = session.load_history().unwrap_or_else(|err| {
            tracing::warn!("could not load session {}: {err}", session.path().display());
            load_warning = Some(format!(
                "previous session {} could not be read ({err}); starting fresh",
                session.path().display()
            ));
            Vec::new()
        });

        // Plan mode: one flag shared by the dispatcher (read-only gate) and
        // the always-registered exit_plan tool (cleared on approval).
        let plan_mode = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Omakase: chef's-choice flavor of plan mode, shared with exit_plan
        // (auto-approve) and interview (decline to ask).
        let omakase = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let web = config.web.clone();
        let shell = config.shell.clone();

        // Checkpoints: per-file snapshots of everything this agent edits.
        // Old turns are garbage-collected once per session, here.
        let checkpoints = Arc::new(crate::agent::checkpoint::CheckpointStore::open(
            &project_root,
            config.checkpoints.keep_turns,
        ));
        // A turn that edited nothing leaves no index entry, only its marker
        // here. Numbering on from the index alone would repeat a turn id in
        // this file, and a rewind to it would cut at the older one.
        if let Some(last) = session
            .turn_markers()
            .ok()
            .and_then(|markers| markers.iter().map(|m| m.turn).max())
        {
            checkpoints.continue_after(last);
        }
        match checkpoints.gc() {
            Ok(dropped) if dropped > 0 => {
                tracing::debug!("checkpoint gc dropped {dropped} old turn(s)");
            }
            Ok(_) => {}
            Err(err) => tracing::warn!("checkpoint gc failed: {err:#}"),
        }

        let mut registry = registry;
        registry.register(Arc::new(crate::tools::plan::ExitPlanTool::new(
            Arc::clone(&plan_mode),
            Arc::clone(&omakase),
        )));
        registry.register(Arc::new(crate::tools::interview::InterviewTool::new(
            Arc::clone(&omakase),
        )));
        apply_tool_deferral(&mut registry, None, Arc::clone(&plan_mode), native_tools);
        if let Some(deferral) = registry.deferral() {
            deferral.suspend(client.fixed_tools() && !prompts::fast());
        }

        // The agent's token counters, shared into the tool context so a
        // subagent's model calls bill the parent (see `ToolContext::usage`).
        let usage = Arc::new(crate::llm::usage::UsageTracker::new());
        if prior.iter().any(|message| message.role == Role::Assistant) {
            usage.set_resumed();
        }

        // Images produced this session (by a tool or by the model) land under
        // `~/.wizard/images/<session>/`, so every surface has a real file to
        // render or link to.
        // One cancel handle, shared between the run loop and the tool context.
        // The loop checks it between calls; a tool that can park on a human
        // (`execute` with a claimed console) checks it while it is parked, so
        // Ctrl-C reaches the child's process group instead of waiting for the
        // turn task to be aborted around it.
        let cancel = CancelHandle::default();
        let mut ctx = ToolContext::new(project_root)
            .with_web(web)
            .with_shell(shell)
            .with_vision(config.active().vision.unwrap_or(true))
            .with_checkpoints(Arc::clone(&checkpoints))
            .with_usage(Arc::clone(&usage))
            .with_env(hooks.env())
            // Oversized tool output spills to a file this session owns, so the
            // model can `read` or `grep` the part that did not fit instead of
            // rerunning the command that produced it.
            .with_spill(crate::tools::spill::SpillSink::for_session(&session.id))
            .with_cancel(cancel.clone());
        if let Ok(mut todos) = ctx.todos.lock() {
            *todos = crate::tools::todo::last_written(&prior);
        }
        if let Some(images) = open_image_store(&session.id) {
            ctx = ctx.with_images(images);
        }
        if let Some(drafts) = open_draft_store(&session.id) {
            ctx = ctx.with_drafts(drafts);
        }

        let prompt_size = std::sync::Mutex::new(session.last_prompt_size());
        let mut agent = Self {
            prompt_size,
            client,
            context_window: Arc::default(),
            llm_breaker: breaker::LlmBreaker::new(),
            retry_limit: None,
            model,
            served_by: None,
            turn_billing: std::sync::Mutex::new(None),
            dispatcher: Dispatcher::new(
                registry,
                config.mode,
                Arc::clone(&hooks),
                Arc::clone(&plan_mode),
            ),
            hooks,
            mcp_servers: Vec::new(),
            mode: config.mode,
            decisions: crate::agent::decisions::from_config(config.decisions.as_ref()),
            routing: None,
            turn_routing: None,
            config,
            history: Vec::new(),
            session,
            ctx,
            native_tools,
            skills,
            agents_md,
            memory_index,
            ui_theme: prompts::DEFAULT_UI_THEME.to_string(),
            deadline: None,
            time_budget: None,
            unattended: false,
            print: false,
            load_warning,
            plan_mode,
            plan_prompt_on: false,
            omakase,
            omakase_prompt_on: false,
            mission: None,
            usage,
            usage_log: crate::llm::usage::default_log_path(),
            checkpoints,
            cancel,
            subagent_model: None,
            ultra: None,
            code: None,
            chat_stash: None,
        };
        agent.code = agent
            .dispatcher
            .registry()
            .get(crate::tools::code::RUN_CODE_TOOL_NAME)
            .cloned();
        // Inline rather than `sync_code_mode`, which recomposes the system
        // prompt, there is no prompt yet, and the one pushed two lines down is
        // composed from the registry this leaves behind.
        if agent.code.is_some() && !(agent.native_tools && agent.config.code_mode) {
            let mut registry = agent.dispatcher.registry().snapshot();
            registry.remove(crate::tools::code::RUN_CODE_TOOL_NAME);
            agent.dispatcher.set_registry(registry);
        }
        agent.sync_chat_tools();
        agent.history.push(agent.compose_system_prompt());
        agent.history.extend(prior);
        agent.bind_host(None);
        Ok(agent)
    }

    /// Publish this agent to the process's plugin host bridge, so a Lua
    /// plugin's `wizard.model`, `wizard.agent` and `wizard.ui` have something
    /// to reach.
    ///
    /// Here rather than in each surface for the same reason
    /// [`crate::ext::plugins::boot`] is called from `crate::run`: every
    /// agent-bearing surface builds an `Agent`, and the surfaces that would be
    /// forgotten are the headless ones nobody watches start up. Called again
    /// whenever the published half changes, `/model`, `/fusion`, and the top
    /// of every turn, which is when the event channel is known.
    ///
    /// A no-op in a process whose kernel carries some other bridge, which is
    /// every kernel a test builds for itself.
    fn bind_host(&self, events: Option<&mpsc::Sender<AgentEvent>>) {
        let mut ctx = self.ctx.clone();
        if let Some(events) = events {
            ctx.events = Some(events.clone());
        }
        crate::ext::plugins::host::bind(crate::ext::plugins::host::Binding {
            ctx,
            client: Arc::clone(&self.client),
            model: self.model.clone(),
            spawn: self
                .dispatcher
                .registry()
                .get(subagent::SPAWN_SUBAGENT_TOOL_NAME)
                .cloned(),
        });
    }

    /// Current personality mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Switch mode mid-session (`/mode`): swaps the system prompt and
    /// circuit-breaker behavior for subsequent turns.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.config.mode = mode;
        self.dispatcher.set_mode(mode);
        self.sync_chat_tools();
        self.sync_code_mode();
        self.refresh_system_prompt();
    }

    /// Swap the dispatcher's registry to match the mode: chat mode's cut
    /// ([`chat_registry`]) while in chat, with the full registry stashed, and
    /// the full one back once the mode is anything else. Idempotent, so every
    /// path that can change the mode or the registry just calls it.
    fn sync_chat_tools(&mut self) {
        if self.mode == Mode::Chat {
            let full = match self.chat_stash.take() {
                Some(full) => full,
                None => self.dispatcher.registry().snapshot(),
            };
            let chat = chat_registry(&full, provider_is_xai(&self.config));
            self.chat_stash = Some(full);
            self.dispatcher.set_registry(chat);
        } else if let Some(full) = self.chat_stash.take() {
            self.dispatcher.set_registry(full);
        }
    }

    /// Point `web_search` at another backend (`auto`, `grok`, `duckduckgo`,
    /// ...) for the rest of this session. The tools read the backend from the
    /// tool context on every call, so the next search uses it.
    pub fn set_search_backend(&mut self, backend: &str) {
        self.config.web.search_backend = backend.to_string();
        let mut web = (*self.ctx.web).clone();
        web.search_backend = backend.to_string();
        self.ctx.web = Arc::new(web);
    }

    /// Set the reasoning effort (`/effort`) forwarded on subsequent turns.
    /// `None` leaves the provider default. Only reaches models that accept a
    /// `reasoning_effort` request field; others ignore it.
    pub fn reasoning_effort(&self) -> Option<crate::config::ReasoningEffort> {
        self.config.reasoning_effort
    }

    pub fn set_reasoning_effort(&mut self, effort: Option<crate::config::ReasoningEffort>) {
        self.config.reasoning_effort = effort;
    }

    /// Declare which slash commands the surface behind this agent will run when
    /// the agent queues one via `run_command` (see [`CommandDispatch`]). Only a
    /// surface that drains the queue makes the tool useful; headless and gateway
    /// runs leave it at `None` so the tool refuses rather than report success for
    /// a command nothing applies. Preserved across per-turn context clones
    /// (`ToolContext::with_events`).
    pub fn set_command_dispatch(&mut self, dispatch: CommandDispatch) {
        self.ctx.command_dispatch = dispatch;
    }

    /// Declare whether a human is watching this agent and can answer a shell
    /// command that prompts on stdin (see
    /// [`ConsoleAccess`](crate::tools::ConsoleAccess)).
    ///
    /// Only the interactive TUI says yes. Everything else leaves it at
    /// `None`, which keeps `/dev/null` on every child's fd 0, the behaviour
    /// every surface had before consoles existed, and the only honest one when
    /// there is nobody to type an answer. Preserved across per-turn context
    /// clones (`ToolContext::with_events`).
    pub fn set_console_access(&mut self, console: crate::tools::ConsoleAccess) {
        self.ctx.console = console;
    }

    /// Conversation history (system prompt included).
    pub fn history(&self) -> &[ChatMessage] {
        &self.history
    }

    /// Tokens that will load into the next model call: the backend's last
    /// reported prompt size when known, otherwise an estimate of the current
    /// history and the tools sent beside it (used right after a compaction or
    /// a resume, when the real count is stale), scaled by the last
    /// [`session::PromptSize`]. This is the number the TUI status bar shows,
    /// *not* the session-lifetime sum of every past prompt. When to compact is
    /// decided by [`Agent::context_pressure`], not by this.
    pub fn context_tokens(&self) -> u64 {
        if let Some(reported) = self.usage.last_prompt_tokens() {
            return reported;
        }
        let estimate = self.estimated_tokens();
        match self.prompt_size().as_ref() {
            Some(size) => size.scale(estimate, &self.sized_model()),
            None => estimate,
        }
    }

    /// The next prompt at four characters a token.
    fn estimated_tokens(&self) -> u64 {
        crate::llm::estimate_history_tokens(&self.history) + self.tool_tokens()
    }

    /// Note what the provider counted for the request the history now holds.
    fn note_prompt_size(&self, reported: u64) {
        let estimate = self.estimated_tokens();
        if reported > 0 && estimate > 0 {
            *self.prompt_size() = Some(session::PromptSize {
                reported,
                estimate,
                model: self.sized_model(),
            });
        }
    }

    fn prompt_size(&self) -> std::sync::MutexGuard<'_, Option<session::PromptSize>> {
        self.prompt_size.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sized_model(&self) -> String {
        let billing = self.billing();
        format!("{}/{}", billing.provider, billing.model)
    }

    /// The definitions of the tools a request carries, at the same estimate. Without native
    /// tool calls they are written into the system prompt, and counted with it.
    fn tool_tokens(&self) -> u64 {
        let specs = match self.native_tools {
            true => self.dispatcher.registry().advertised_specs(),
            false => Vec::new(),
        };
        if specs.is_empty() {
            return 0;
        }
        let chars = serde_json::to_string(&specs).map_or(0, |json| json.len());
        crate::llm::estimate_tokens_from_chars(chars)
    }

    /// Live fill of the next model call against the provider window, measured
    /// by [`context::pressure`], the same reading a subagent takes of its own
    /// history, from the same numbers.
    pub async fn context_pressure(&self) -> ContextPressure {
        context::measure(
            &self.history,
            self.usage.last_prompt_tokens(),
            context::effective_window(
                self.client.context_window(&self.model).await,
                self.config.max_context_tokens,
            ),
            self.config.compact_threshold_bytes,
        )
    }

    /// Session this agent persists to.
    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The per-file checkpoint store (snapshots powering `/rewind` and
    /// perpetual rollback).
    pub fn checkpoints(&self) -> &Arc<crate::agent::checkpoint::CheckpointStore> {
        &self.checkpoints
    }

    /// Recent turns `/rewind` can return to, newest first: this session's
    /// turn markers (prompt snippets) joined with the checkpoint store's
    /// per-turn file lists. Turns from before this session are listed only
    /// when the session has no markers at all (old-format resume), since
    /// only marked turns can also truncate the conversation.
    pub fn rewind_candidates(&self, limit: usize) -> Vec<RewindCandidate> {
        let markers = self.session.turn_markers().unwrap_or_default();
        let first_marked = markers.first().map(|marker| marker.turn);
        let mut by_turn: std::collections::BTreeMap<u64, RewindCandidate> = markers
            .into_iter()
            .map(|marker| {
                (
                    marker.turn,
                    RewindCandidate {
                        turn: marker.turn,
                        prompt: marker.prompt,
                        files: Vec::new(),
                    },
                )
            })
            .collect();
        for turn_files in self.checkpoints.recent_turns(usize::MAX) {
            if first_marked.is_some_and(|first| turn_files.turn < first) {
                continue;
            }
            by_turn
                .entry(turn_files.turn)
                .or_insert_with(|| RewindCandidate {
                    turn: turn_files.turn,
                    prompt: String::new(),
                    files: Vec::new(),
                })
                .files = turn_files.files;
        }
        by_turn.into_values().rev().take(limit).collect()
    }

    /// `/rewind`: restore every file snapshot from `turn` onward, drop the
    /// rewound turns from the session file, and reload the in-memory
    /// conversation to match. Returns the restored file paths.
    pub fn rewind_to(&mut self, turn: u64) -> Result<Vec<PathBuf>> {
        let restored = self.rewind_code(turn)?;
        self.rewind_conversation(turn)?;
        Ok(restored)
    }

    /// `/rewind <turn> code`: the files go back, the conversation stays.
    pub fn rewind_code(&mut self, turn: u64) -> Result<Vec<PathBuf>> {
        self.checkpoints
            .restore_turns_from(turn)
            .context("restoring checkpoints")
    }

    /// `/rewind <turn> conversation`: the session file and the history lose
    /// everything from `turn` on; the files stay as they are.
    pub fn rewind_conversation(&mut self, turn: u64) -> Result<()> {
        self.session
            .truncate_after(turn)
            .context("truncating session history")?;
        let prior: Vec<ChatMessage> = self
            .session
            .load_history()
            .context("reloading session history")?;
        self.history.truncate(1);
        self.history.extend(prior);
        self.dispatcher.reset_failures();
        Ok(())
    }

    /// `/rewind <turn> summary`: everything from `turn` on becomes one note the
    /// model writes. The conversation before it and the files stay. Returns how
    /// many messages the note stands for.
    pub async fn summarize_from(&mut self, turn: u64) -> Result<usize> {
        let span: Vec<ChatMessage> = self
            .session
            .entries()?
            .into_iter()
            .skip_while(|entry| !matches!(entry, SessionEntry::Marker(m) if m.turn >= turn))
            .filter_map(|entry| match entry {
                SessionEntry::Message(record) => Some(record.message),
                _ => None,
            })
            .collect();
        anyhow::ensure!(!span.is_empty(), "nothing to summarize from turn {turn}");
        let budget = context::Budget {
            window: context::effective_window(
                self.client.context_window(&self.model).await,
                self.config.max_context_tokens,
            ),
            byte_threshold: self.config.compact_threshold_bytes,
        };
        self.cancel.clear();
        let pass = context::Pass {
            anchor: context::Anchor::Conversation,
            budget,
            client: &self.client,
            model: &self.model,
            backoff: (self.config.retry_base_secs, self.config.retry_max_secs),
            pinned: None,
            todos: None,
            refused: None,
            cancel: Some(&self.cancel),
            report: &|_, _| {},
        };
        let (summary, usage) = context::summarize(&span, &pass).await;
        self.record_compaction_usage(&usage);
        let summary = summary?;
        self.rewind_conversation(turn)?;
        self.push(ChatMessage::system(format!(
            "[Summary of the conversation from here, which was rewound]\n{summary}"
        )));
        Ok(span.len())
    }

    /// `/rewind <turn> [what]`, in one line a surface can show.
    pub async fn rewind(&mut self, turn: u64, what: RewindWhat) -> Result<String> {
        let restored = |files: &[PathBuf]| match files.is_empty() {
            true => "no files needed restoring".to_string(),
            false => format!(
                "restored {}",
                files
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        Ok(match what {
            RewindWhat::Both => {
                let files = self.rewind_to(turn)?;
                format!(
                    "rewound to before turn {turn}: {}; conversation truncated",
                    restored(&files)
                )
            }
            RewindWhat::Code => {
                let files = self.rewind_code(turn)?;
                format!(
                    "rewound the code to before turn {turn}: {}",
                    restored(&files)
                )
            }
            RewindWhat::Conversation => {
                self.rewind_conversation(turn)?;
                format!("rewound the conversation to before turn {turn}")
            }
            RewindWhat::Summary => {
                let count = self.summarize_from(turn).await?;
                format!("summarized {count} messages from turn {turn} on")
            }
        })
    }

    /// Set (or clear) this run's wall-clock budget (`--max-hours`, or a
    /// schedule entry's `max_hours`).
    ///
    /// One setter rather than two: the deadline the loop enforces and the
    /// number the model is shown are the same fact, and a run given one
    /// without the other would enforce a limit the model cannot see.
    pub fn set_time_budget(&mut self, budget: Option<budget::TimeBudget>) {
        self.deadline = budget.as_ref().map(budget::TimeBudget::deadline);
        self.time_budget = budget;
    }

    /// Mark this as a headless run nobody is watching: sovereign mode, a
    /// continuous mission, or any run given a deadline. Not a plain
    /// `--print`, and not a chat somebody is reading.
    ///
    /// Two things follow. A provider outage is waited out the way a
    /// continuous mission waits (bounded by the deadline and by the ladder's
    /// own patience) instead of ending the run after six retries.
    pub fn set_unattended(&mut self, unattended: bool) {
        self.unattended = unattended;
    }

    /// Backoff one model call may spend before giving up, when somebody is
    /// waiting on a `-p` answer. See [`retry::Ladder::patience`].
    fn retry_patience(&self) -> Option<Duration> {
        (self.print && !self.config.continuous && !self.unattended)
            .then_some(turn::PRINT_RETRY_PATIENCE)
    }

    /// Cap the retries of each model call in the turns that follow, for a
    /// caller with something else to try, which also reports the error such a
    /// turn returns: the turn itself does not. `None` is the usual ladder.
    pub fn set_retry_limit(&mut self, limit: Option<u32>) {
        self.retry_limit = limit;
    }

    /// Forget the failures counted against the model so far.
    pub fn reset_breaker(&mut self) {
        self.llm_breaker = breaker::LlmBreaker::new();
    }

    /// Mark this as a `-p` run, whose process exits when the run does. A
    /// reply that finishes over background work still running then waits for
    /// it instead of ending the run, the way `claude -p` does.
    pub fn set_print(&mut self, print: bool) {
        self.print = print;
    }

    /// Kill the background commands and subagents this agent started and
    /// wait, briefly, until they are gone.
    ///
    /// Dropping the agent only asks for the kill. A headless run exits right
    /// after, so without this wait the commands would carry on with nothing
    /// left to read them.
    pub async fn stop_background(&self) {
        let grace = Duration::from_secs(2);
        tokio::join!(
            self.ctx.subagents.stop_all(grace),
            self.ctx.tasks.stop_all(grace),
        );
    }

    /// Before an exit: save the note of each background command that ended by itself and was
    /// not read yet, so a resume does not count it among those the exit ended. One that died
    /// to a signal may be the exit's own doing, and is left to the resume to name.
    pub fn save_finished_tasks(&mut self) {
        let by_itself = |status| matches!(status, crate::tools::tasks::TaskStatus::Done(0..=127));
        for task in self.ctx.tasks.drain_completed_if(by_itself) {
            self.push(ChatMessage::system(task_note(&task)));
        }
    }

    /// This agent is done with its session, and what it runs in the background ends with
    /// it: save that in the session, for whoever else has it open or opens it next.
    pub fn leave_background(&mut self) {
        self.save_finished_tasks();
        if let Err(err) = left::end(&self.session, &self.ctx.tasks, &self.ctx.subagents) {
            tracing::warn!("saving what the session left running: {err:#}");
        }
    }

    /// Take over what `old` runs in the background, so replacing it ends none of it.
    pub fn take_background(&mut self, old: &mut Agent) {
        std::mem::swap(&mut self.ctx.tasks, &mut old.ctx.tasks);
        std::mem::swap(&mut self.ctx.subagents, &mut old.ctx.subagents);
    }

    /// `/clear`: drop everything but the system prompt and start a fresh
    /// session file. Background work from the old conversation is killed
    /// and detached (fresh registries; late monitors hold the old ones, so
    /// their notes can never reach the new conversation) and the todo list
    /// is reset. Session token counters go to zero with the history so the
    /// TUI context meter and `/cost` do not keep the wiped conversation.
    pub fn clear(&mut self) -> Result<()> {
        self.leave_background();
        self.ctx.tasks.kill_all();
        self.ctx.subagents.kill_all();
        crate::llm::providers::close_idle_children();
        self.ctx.tasks = Arc::new(crate::tools::tasks::TaskRegistry::new());
        self.ctx.subagents = Arc::new(crate::tools::subagent_tasks::SubagentTaskRegistry::new());
        self.ctx.todos = Arc::new(std::sync::Mutex::new(Vec::new()));
        self.session = Session::create(&Config::sessions_dir()?)?;
        self.session.hold();
        // Images follow the session: the fresh conversation writes into its own
        // directory, and the old one's files stay where its transcript points.
        self.ctx.images = open_image_store(&self.session.id);
        self.ctx.drafts = open_draft_store(&self.session.id);
        self.ctx = self
            .ctx
            .clone()
            .with_spill(crate::tools::spill::SpillSink::for_session(
                &self.session.id,
            ));
        self.hooks.set_session_id(self.session.id.clone());
        crate::ext::pi::ext::set_session(&self.session.id);
        self.history.truncate(1);
        self.dispatcher.reset_failures();
        self.usage.clear_session();
        *self.prompt_size() = None;
        Ok(())
    }

    /// Handle for cancelling the running turn cooperatively. The surface
    /// clones it before spawning `run_turn` and calls
    /// [`CancelHandle::cancel`] to interrupt: the turn stops at the next
    /// stream chunk or tool boundary, answers skipped tool calls with
    /// "(not executed — interrupted by user)", emits
    /// [`AgentEvent::Done`] with [`DoneReason::Stopped`], and returns,
    /// no task aborts, no agent rebuild, background work keeps running.
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// Where a surface leaves what the user typed while a turn holds the
    /// agent (`push` with [`FROM_USER`](crate::tools::subagent_tasks::FROM_USER)).
    /// The turn reads it at the top of its next step and says so with
    /// [`AgentEvent::UserMessageRead`]; what it ended too soon to read stays
    /// here for the surface to take back and send as the next turn.
    pub fn inbox(&self) -> Arc<crate::tools::subagent_tasks::Inbox> {
        Arc::clone(&self.ctx.inbox)
    }

    /// Shared handle on the background-shell-task registry, so a surface can
    /// read it while a turn holds the agent, same pattern as
    /// [`Self::subagent_registry`], and taken by `App::tasks` so `/bashes`
    /// answers mid-turn, which is the only time there is anything to list.
    ///
    /// Read, specifically. The registry can also kill (`TaskRegistry::kill`),
    /// and this accessor claimed a surface used it for that; none does. The
    /// only kill paths today are the model's own `task_kill` tool and
    /// `kill_all` on teardown, so a human cannot stop a backgrounded command
    /// from any surface. That gap is real and is not closed here.
    pub fn task_registry(&self) -> Arc<crate::tools::tasks::TaskRegistry> {
        Arc::clone(&self.ctx.tasks)
    }

    /// Bind the spawn tool's shared slot (see
    /// [`subagent::SpawnSubagentTool::model_handle`]) to this agent: subagents
    /// run on its active model, including after `/model` switches, and a
    /// foreground subagent ends when the user interrupts the turn it is
    /// running inside.
    ///
    /// The name is older than what it binds. It stayed because every surface's
    /// registry builder hands the slot back through it, and renaming the entry
    /// point would touch each of them for nothing.
    pub fn bind_subagent_model(&mut self, handle: subagent::SharedActiveModel) {
        handle.bind(
            self.model.clone(),
            self.cancel.clone(),
            self.llm_breaker.clone(),
        );
        self.subagent_model = Some(handle);
    }

    /// The context its tools run in: command environment, spill sink.
    pub fn tool_context(&self) -> &ToolContext {
        &self.ctx
    }

    /// The lifecycle-hook engine this agent fires (shared for `/reload`
    /// registry rebuilds).
    pub fn hooks(&self) -> &Arc<HookEngine> {
        &self.hooks
    }

    /// Names of the tools this agent can call, for the stream-json init line:
    /// the ones every request carries, then those available on demand, even
    /// when Fast omits their names from the system prompt. Claude
    /// Code's init lists its deferred tools the same way.
    pub fn tool_names(&self) -> Vec<String> {
        let registry = self.dispatcher.registry();
        let mut names: Vec<String> = registry
            .advertised_specs()
            .into_iter()
            .map(|spec| spec.function.name)
            .collect();
        for name in registry.deferrable_names() {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// The MCP servers this agent was built with, and whether each connected.
    pub fn mcp_servers(&self) -> &[(String, bool)] {
        &self.mcp_servers
    }

    pub(crate) fn set_mcp_servers(&mut self, servers: Vec<(String, bool)>) {
        self.mcp_servers = servers;
    }

    /// Fire the `session_start` hooks. Hook stdout is appended to the
    /// session as system context, visible to the model on every turn.
    pub async fn fire_session_start(&mut self, events: &mpsc::Sender<AgentEvent>) {
        if let Some(extra) = self.hooks.session_start(self.mode, Some(events)).await {
            self.push(ChatMessage::system(format!(
                "{SESSION_START_HOOK_NOTE}\n{extra}"
            )));
        }
    }

    /// Fire the `session_end` hooks. `events` is `None` when the surface is
    /// already torn down (e.g. the TUI terminal was restored).
    pub async fn fire_session_end(&self, events: Option<&mpsc::Sender<AgentEvent>>) {
        self.hooks.session_end(self.mode, events).await;
    }

    /// Swap the tool registry (after `/reload` or `/evolve`). Re-registers
    /// the always-present `exit_plan` and `interview` tools (sharing this
    /// agent's plan-mode and omakase flags) and refreshes the system prompt so
    /// the JSON tool protocol's tool list stays current.
    pub fn set_registry(&mut self, mut registry: ToolRegistry) {
        registry.register(Arc::new(crate::tools::plan::ExitPlanTool::new(
            Arc::clone(&self.plan_mode),
            Arc::clone(&self.omakase),
        )));
        registry.register(Arc::new(crate::tools::interview::InterviewTool::new(
            Arc::clone(&self.omakase),
        )));
        apply_tool_deferral(
            &mut registry,
            self.dispatcher.registry().deferral().cloned(),
            Arc::clone(&self.plan_mode),
            self.native_tools,
        );
        if let Some(deferral) = registry.deferral() {
            deferral.suspend(self.client.fixed_tools() && !prompts::fast());
        }
        // Stash `run_code` if this registry has one, and keep the old stash if
        // it does not: a registry built without code mode legitimately omits it,
        // and forgetting it there would mean `/model` back to a native-tool
        // model never restored it. `build_tool_registry` puts it in whenever the
        // config asks for it, model capability included or not, so a rebuild
        // always refreshes the stash rather than leaving a snapshot of a tool
        // set the rebuild has already replaced.
        if let Some(tool) = registry.get(crate::tools::code::RUN_CODE_TOOL_NAME) {
            self.code = Some(Arc::clone(tool));
        }
        self.dispatcher.set_registry(registry);
        // A rebuilt registry in chat mode is the new full set: stash it and
        // hand the dispatcher chat's cut again.
        self.chat_stash = None;
        self.sync_chat_tools();
        // The model's half of the gate, and the only place it is enforced: a
        // fallback model must not be offered a tool whose argument is a Lua
        // program. Runs before `refresh_system_prompt` composes the JSON
        // protocol roster, which is what would otherwise name it.
        self.sync_code_mode();
        self.refresh_system_prompt();
    }

    /// Session token counters (prompt/completion totals, last prompt size).
    pub fn usage(&self) -> &crate::llm::usage::UsageTracker {
        &self.usage
    }

    /// Number of background tasks (`execute` with `run_in_background`)
    /// still running, for `/status`.
    pub fn running_tasks(&self) -> usize {
        self.ctx
            .tasks
            .list()
            .iter()
            .filter(|task| !task.status.is_finished())
            .count()
    }

    /// Number of background subagent runs (`spawn_subagent` with
    /// `background: true`, and `/fork`s) still in flight.
    pub fn running_subagents(&self) -> usize {
        self.ctx.subagents.pending_count()
    }

    /// Snapshot of every background task this session has spawned (running
    /// and finished), oldest first, for `/bashes`.
    pub fn tasks(&self) -> Vec<crate::tools::tasks::Task> {
        self.ctx.tasks.list()
    }

    /// The agent's working todo list, for `/status` on a surface that does not
    /// mirror the `TodoUpdated` events itself.
    pub fn todos(&self) -> Vec<crate::tools::todo::TodoItem> {
        // Poison is recovered, not propagated, for the same reason
        // `GateDesk::lock` recovers it: the list is owned data that nothing
        // reads while the lock is held, so a panic elsewhere cannot have left
        // it half-written. Swallowing a poisoned lock as an *empty* todo list
        // would read on the status bar as "the agent has no work left", a
        // wrong answer where the honest one is available.
        self.ctx
            .todos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The model client this agent talks to. A surface rebuilding the tool
    /// registry (`/reload`) has to hand the subagent spawner the same client
    /// the parent runs on, or its subagents answer from a different model than
    /// the one `/model` and `/fusion` last set.
    pub fn client(&self) -> &Arc<dyn LlmProvider> {
        &self.client
    }

    /// The provider this agent is set to, to say what to do when it refuses.
    pub fn active_provider(&self) -> crate::config::ProviderConfig {
        self.config.active()
    }

    /// Active model tag (what the next completion will call).
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The handles the looking commands use while a turn holds this agent.
    pub fn view(&self) -> AgentView {
        AgentView {
            usage: Arc::clone(&self.usage),
            tasks: Arc::clone(&self.ctx.tasks),
            subagents: Arc::clone(&self.ctx.subagents),
            todos: Arc::clone(&self.ctx.todos),
            plan: self.plan_mode(),
            omakase: self.omakase(),
            ultra: self.ultra(),
            context_tokens: self.context_tokens(),
            side: None,
        }
    }

    /// Snapshot of everything a [`SideQuestionContext`] needs to answer a
    /// `/btw` without borrowing the agent. Surfaces clone this before parking
    /// the agent in a turn task so a side question can run *while* the turn is
    /// in flight, the whole point of `/btw`.
    pub fn side_question_context(&self) -> SideQuestionContext {
        SideQuestionContext {
            client: Arc::clone(&self.client),
            model: self.model.clone(),
            messages: self.history.clone(),
            reasoning_effort: self
                .config
                .reasoning_effort
                .map(|effort| effort.as_str().to_string()),
        }
    }

    /// Snapshot of everything a [`ForkContext`] needs to spawn a `/fork` side
    /// quest without borrowing the agent. Same mid-turn pattern as
    /// [`Self::side_question_context`]: surfaces clone this before the agent
    /// leaves its slot so a fork can still fire while a turn is running.
    pub fn fork_context(&self) -> ForkContext {
        ForkContext {
            client: Arc::clone(&self.client),
            model: self.model.clone(),
            messages: self.history.clone(),
            registry: self.dispatcher.registry().snapshot(),
            hooks: Arc::clone(&self.hooks),
            ctx: ToolContext {
                billing: Some(Arc::new(self.billing())),
                ..self.ctx.clone()
            },
            read_only: self.plan_mode(),
        }
    }

    /// Answer a one-shot side question (`/btw`) against the live history. Does
    /// **not** push the exchange into history or the session file, that is
    /// the feature. Prefer [`SideQuestionContext`] when the agent is out of
    /// its slot mid-turn.
    pub async fn answer_side_question(&self, question: &str) -> Result<String> {
        self.side_question_context().ask(question).await
    }

    /// Spawn a `/fork` side quest against the live history. Detaches into the
    /// background-subagent registry and returns its id immediately; the report
    /// is injected into history the next time background subagents drain.
    /// Prefer [`ForkContext`] when the agent is out of its slot mid-turn.
    pub async fn spawn_fork(
        &self,
        task: &str,
        events: Option<mpsc::Sender<AgentEvent>>,
    ) -> Result<u32> {
        self.fork_context().spawn(task, events).await
    }

    /// Run a fresh, independent critic over the current artifact and return its
    /// binary verdict on `claim`: the standing goal, or on a continuous cycle
    /// the report that cycle ended with.
    ///
    /// The critic is spawned with no inherited history, so it cannot see the
    /// builder's turn: the independence the verdict rests on is structural, not
    /// a promise in a prompt. It can read and run commands (the build, the
    /// tests) but has no tool that writes. An unclear reply is
    /// [`critic::GoalVerdict::NotAchieved`], never a pass, so a critic that
    /// mumbles cannot wave work through.
    pub async fn critique_goal(&self, claim: critic::Claim<'_>) -> Result<critic::GoalVerdict> {
        self.critique_context(None).critique(claim).await
    }

    /// Run one completion review over `claim`, the request this run was given
    /// or a continuous cycle's report, and return its verdict.
    ///
    /// The claim under review is the agent's own "done", so the reviewer is
    /// spawned with none of its history: it reads the request, the machine and
    /// Wizard's record of what ran, and nothing the agent said about any of
    /// them. See [`crate::agent::critic`].
    /// `budget` is what is left of the run's own deadline, so the review cannot
    /// outlive the run it is reviewing.
    pub async fn review_completion(
        &self,
        claim: critic::Claim<'_>,
        budget: Option<Duration>,
    ) -> Result<critic::ReviewVerdict> {
        self.critique_context(None).review(claim, budget).await
    }

    /// Tool calls this session has made that wrote a file or ran a command.
    ///
    /// Read-only calls do not count and neither does a call that could not be
    /// carried out. It is what answers "did this turn do anything worth
    /// reviewing?" without guessing from the transcript: a turn that only read
    /// and then said it was finished has nothing for a reviewer to check, and
    /// reviewing it anyway is a model call spent on an unchanged tree.
    pub fn effects(&self) -> u64 {
        self.dispatcher.effects()
    }

    /// Whether the run's last effect was a check that passed (see
    /// [`critic::ends_checked`]).
    pub fn ends_checked(&self) -> bool {
        let registry = self.dispatcher.registry();
        critic::ends_checked(self.history(), |name| {
            registry.get(name).map(|tool| tool.access())
        })
    }

    /// Snapshot for running the critic or the completion review without
    /// borrowing the agent. Pass `events` to stream the run's panes to a
    /// surface, or `None` for a silent run whose only output is the returned
    /// verdict. Same mid-turn pattern as [`Self::fork_context`].
    pub fn critique_context(&self, events: Option<mpsc::Sender<AgentEvent>>) -> CritiqueContext {
        let mut ctx = self.ctx.clone();
        ctx.events = events;
        ctx.billing = Some(Arc::new(self.billing()));
        let registry = self.dispatcher.registry();
        let review_model = self.config.review_model.clone();
        let review_model = review_model.or_else(|| self.client.small_model(&self.model));
        CritiqueContext {
            client: Arc::clone(&self.client),
            review_model: review_model.unwrap_or_else(|| self.model.clone()),
            model: self.model.clone(),
            record: critic::run_record(self.history(), |name| {
                registry.get(name).map(|tool| tool.access())
            }),
            registry: registry.snapshot(),
            hooks: Arc::clone(&self.hooks),
            ctx,
            breaker: self.llm_breaker.clone(),
            cancel: Some(self.cancel.clone()),
            patience: self.retry_patience(),
            usage_log: self.usage_log.clone().map(|path| (path, self.mode)),
        }
    }

    /// Swap the model client mid-session (`/fusion`: the panel answers every
    /// turn; toggling back restores the configured provider). The conversation
    /// and the session file are untouched, on a surface whose chat *is* its
    /// session file (the GUI), rotating either to change what answers would
    /// strand the page on a session nothing writes to any more.
    ///
    /// The caller must also rebuild the tool registry against the new client
    /// ([`build_tool_registry`]), or subagents keep spawning on the old one.
    pub fn set_client(&mut self, client: Arc<dyn LlmProvider>, native_tools: bool) {
        // In chat mode the registry with the deferral is the stashed one.
        let stashed = self.chat_stash.as_ref().and_then(ToolRegistry::deferral);
        if let Some(deferral) = self.dispatcher.registry().deferral().or(stashed) {
            deferral.suspend(client.fixed_tools() && !prompts::fast());
        }
        self.client = client;
        self.set_tool_protocol(native_tools);
        // A new endpoint starts with a clean breaker, not the previous
        // provider's failure count.
        self.reset_breaker();
        self.refresh_system_prompt();
        self.sync_code_mode();
        self.bind_host(None);
    }

    /// Shared handle on the background-subagent registry, so a surface can
    /// kill a detached run. Cloned out rather than borrowed through the agent
    /// because the TUI parks the whole `Agent` elsewhere while a turn is in
    /// flight, which is exactly when you want to kill a runaway subagent.
    pub fn subagent_registry(&self) -> Arc<crate::tools::subagent_tasks::SubagentTaskRegistry> {
        Arc::clone(&self.ctx.subagents)
    }

    /// The window the context meter reads; see the field.
    pub fn context_window(&self) -> Arc<std::sync::atomic::AtomicU32> {
        Arc::clone(&self.context_window)
    }

    /// Redirect (or disable) the per-turn usage JSONL log. Defaults to
    /// `~/.wizard/usage.jsonl`; tests point it into a temp dir.
    #[cfg(test)]
    pub fn set_usage_log(&mut self, path: Option<PathBuf>) {
        self.usage_log = path;
    }

    /// Replace the decision model [`routing`] asks. `None` turns routing off.
    pub fn set_decisions(
        &mut self,
        provider: Option<Arc<dyn crate::agent::decisions::DecisionProvider>>,
    ) {
        self.decisions = provider;
    }

    /// Whether plan mode is active.
    pub fn plan_mode(&self) -> bool {
        self.plan_mode.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Turn plan mode on or off (`/plan`, `--plan`, `plan_each_cycle`).
    /// While on, the dispatcher blocks every non-read-only tool except
    /// `exit_plan`, and the system prompt instructs the model to plan.
    pub fn set_plan_mode(&mut self, on: bool) {
        self.plan_mode
            .store(on, std::sync::atomic::Ordering::SeqCst);
        // Leaving plan mode also leaves omakase (omakase is a flavor of plan
        // mode; there is no omakase without the read-only exploration phase).
        if !on {
            self.omakase
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        self.sync_plan_prompt();
    }

    /// Whether omakase (chef's-choice) mode is active.
    pub fn omakase(&self) -> bool {
        self.omakase.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Turn omakase mode on or off (`/omakase`, `--omakase`). Omakase implies
    /// plan mode, so enabling it enables plan mode too; the agent explores
    /// read-only, then auto-approves its own plan and proceeds.
    pub fn set_omakase(&mut self, on: bool) {
        self.omakase.store(on, std::sync::atomic::Ordering::SeqCst);
        if on {
            self.plan_mode
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.sync_plan_prompt();
    }

    /// Turn `/ultra` on with a built engine, or off. Unlike `/fusion` this swaps
    /// neither the client nor the registry, the candidates run on this agent's
    /// own client and model, so the toggle is instant and the conversation
    /// survives it.
    pub fn set_ultra(&mut self, engine: Option<Arc<ultra::UltraEngine>>) {
        self.ultra = engine;
    }

    /// Whether `/ultra` is on for this session.
    pub fn ultra(&self) -> bool {
        self.ultra.is_some()
    }

    /// Pin a continuous run's mission into the system prompt, verbatim.
    ///
    /// The mission arrives as the first user message, and compaction folds
    /// everything after the system prompt into a model-written summary, the
    /// mission included. A months-long run compacts dozens of times, and each
    /// pass loses a little of the wording, until the rules the mission set are
    /// a paraphrase the builder goes looking for elsewhere. The system prompt
    /// is the one message compaction never touches.
    pub fn pin_mission(&mut self, mission: &str) {
        self.mission = Some(mission.to_string());
        self.refresh_system_prompt();
    }

    /// Re-compose the system prompt when the plan-mode or omakase flag changed
    /// since it was last baked in. Either flag can flip mid-turn (exit_plan
    /// approval clears plan mode), so the turn loop calls this before every
    /// completion.
    fn sync_plan_prompt(&mut self) {
        let plan = self.plan_mode();
        let omakase = self.omakase();
        if plan != self.plan_prompt_on || omakase != self.omakase_prompt_on {
            self.plan_prompt_on = plan;
            self.omakase_prompt_on = omakase;
            self.refresh_system_prompt();
        }
    }

    /// Add or remove `run_code` to match the current model and config.
    ///
    /// `/model` can flip `native_tools` mid-session, and without this a switch
    /// to a small local model would leave a tool whose argument is a multi-line
    /// Lua program advertised on the JSON fallback protocol, where it does not
    /// fail loudly, it stalls the turn. In the shape of [`Self::sync_plan_prompt`]
    /// and for the same reason: the flag it mirrors can change without the
    /// registry being rebuilt.
    fn sync_code_mode(&mut self) {
        let Some(tool) = self.code.clone() else {
            return;
        };
        let name = crate::tools::code::RUN_CODE_TOOL_NAME;
        let present = self.dispatcher.registry().get(name).is_some();
        let wanted = self.native_tools && self.config.code_mode && self.mode != Mode::Chat;
        if present == wanted {
            return;
        }
        let mut registry = self.dispatcher.registry().snapshot();
        if wanted {
            registry.register(tool);
        } else {
            registry.remove(name);
        }
        self.dispatcher.set_registry(registry);
        self.refresh_system_prompt();
    }

    // A switch to the JSON fallback must restore inline search results,
    // including when the coding registry is parked during chat.
    fn set_tool_protocol(&mut self, native_tools: bool) {
        if self.native_tools != native_tools && prompts::fast() {
            let update = |registry: &mut ToolRegistry| {
                if let Some(deferral) = registry.deferral().cloned() {
                    registry.register(Arc::new(crate::tools::tool_search::ToolSearchTool::fast(
                        deferral,
                        native_tools,
                    )));
                }
            };
            if let Some(registry) = &mut self.chat_stash {
                update(registry);
            } else {
                let mut registry = self.dispatcher.registry().snapshot();
                update(&mut registry);
                self.dispatcher.set_registry(registry);
            }
        }
        self.native_tools = native_tools;
    }

    /// Switch models mid-session (`/model`) without resetting conversation
    /// context. `native_tools` is the new model's tool-calling capability
    /// (probe with `OllamaClient::supports_native_tools`); the system
    /// prompt is recomposed so the JSON tool protocol section matches.
    pub fn set_model(&mut self, model: String, native_tools: bool) {
        // Hooks hear about the switch but cannot refuse it: this is the one
        // synchronous seam every surface goes through.
        let switch = serde_json::json!({
            "from_model": self.model,
            "to_model": model,
            "requested_model": model,
            "source": "command",
        });
        self.hooks.emit_detached(
            crate::ext::hooks::event::HookEvent::PreModelSwitch,
            Some(model.clone()),
            switch.clone(),
        );
        self.hooks.emit_detached(
            crate::ext::hooks::event::HookEvent::PostModelSwitch,
            Some(model.clone()),
            switch,
        );
        self.config.model = model.clone();
        if let Some(handle) = &self.subagent_model {
            handle.set_model(model.clone());
        }
        self.model = model;
        self.set_tool_protocol(native_tools);
        self.refresh_system_prompt();
        self.sync_code_mode();
        self.bind_host(None);
    }

    /// Replace the skill set mid-session (`/reload`) and rebuild the system
    /// prompt so the new skills apply to subsequent turns.
    pub fn set_skills(&mut self, skills: Vec<Skill>) {
        self.skills = skills;
        self.refresh_system_prompt();
    }

    /// Tell the prompt which palette the user sees, and recompose it when that
    /// changed. Front ends that draw nothing never call this.
    pub fn set_ui_theme(&mut self, name: &str) {
        if self.ui_theme != name {
            self.ui_theme = name.to_string();
            self.refresh_system_prompt();
        }
    }

    fn compose_system_prompt(&self) -> ChatMessage {
        if self.mode == Mode::Chat {
            return ChatMessage::system(self.compose_chat_prompt());
        }
        let mut sections = prompts::system_prompt_sections(
            self.mode,
            &self.skills,
            self.agents_md.as_deref(),
            self.memory_index.as_deref(),
            &self.ui_theme,
        );
        if let Some(routing) = &self.routing {
            routing::apply(&mut sections, &self.skills, routing);
        }
        // Keep the project boundary while we still have section names. Leave
        // separators in the policy blocks so text() exactly matches join_sections,
        // even if a skill or the project itself contains lookalike headings.
        let fast = prompts::fast();
        let mut content = Vec::new();
        let mut prompt = String::new();
        for (index, section) in sections.into_iter().enumerate() {
            if index > 0 {
                prompt.push_str(prompts::SECTION_SEPARATOR);
            }
            if fast
                && section.name == "instructions"
                && section.bytes() >= crate::llm::PROJECT_CACHE_MIN_BYTES
            {
                content.push(ContentBlock::text(std::mem::take(&mut prompt)));
                content.push(ContentBlock::project_text(section.text));
            } else {
                prompt.push_str(&section.text);
            }
        }
        if !self.native_tools {
            prompt.push_str("\n\n");
            prompt.push_str(&prompts::render_tool_protocol(
                &self.dispatcher.registry().advertised_specs(),
            ));
        }
        let registry = self.dispatcher.registry();
        if fast {
            if registry.deferral().is_some()
                && registry.get(subagent::SPAWN_SUBAGENT_TOOL_NAME).is_some()
            {
                prompt
                    .push_str("\n\nFor delegation use `tool_search` with `select:spawn_subagent`.");
            }
        } else {
            let deferrable = deferred_tool_listing(registry);
            if !deferrable.is_empty() {
                prompt.push_str(
                    "\n\n## More tools\n\nCall these by name, or fetch a schema first with `tool_search` (`select:name`, or keywords): ",
                );
                prompt.push_str(&deferrable.join(", "));
                prompt.push('.');
            }
        }
        let min = crate::agent::token_profile::current().min();
        let fast = prompts::fast();
        if !min
            && !fast
            && self
                .dispatcher
                .registry()
                .get(crate::tools::todo::TODO_TOOL_NAME)
                .is_some()
        {
            prompt.push_str("\n\n");
            prompt.push_str(prompts::TODO_PROMPT);
        }
        // Always teach context stewardship: auto-compaction + session JSONL
        // are always on, and the agent should compact / reset deliberately
        // rather than wait for the window to overflow.
        prompt.push_str("\n\n");
        prompt.push_str(if fast {
            prompts::FAST_CONTEXT
        } else if min {
            prompts::MIN_CONTEXT_PROMPT
        } else {
            prompts::CONTEXT_PROMPT
        });
        if let Some(mission) = &self.mission {
            prompt.push_str("\n\n");
            prompt.push_str(&prompts::mission_section(mission));
        }
        if self.plan_mode() {
            prompt.push_str("\n\n");
            prompt.push_str(prompts::PLAN_MODE_PROMPT);
            if self.omakase() {
                prompt.push_str("\n\n");
                prompt.push_str(prompts::OMAKASE_PROMPT);
            }
        }
        content.push(ContentBlock::text(prompt));
        ChatMessage::new(Role::System, content)
    }

    /// Chat mode's whole system prompt: the conversational personality, the
    /// search rules for the tools actually present, the date, and the JSON
    /// tool protocol when the model has no native tool calling. Nothing from
    /// the coding prompt (charter, skills, memory, todo, plan mode) applies.
    fn compose_chat_prompt(&self) -> String {
        let registry = self.dispatcher.registry();
        let today = chrono::Local::now().format("%A, %B %-d, %Y").to_string();
        let mut prompt = prompts::chat_system_prompt(registry.get("x_search").is_some(), &today);
        if !self.native_tools && !registry.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&prompts::render_tool_protocol(&registry.advertised_specs()));
        }
        prompt
    }

    fn refresh_system_prompt(&mut self) {
        self.memory_index = read_memory_index(&self.ctx.cwd);
        let prompt = self.compose_system_prompt();
        match self.history.first_mut() {
            Some(first) if first.role == Role::System => *first = prompt,
            _ => self.history.insert(0, prompt),
        }
    }

    /// Append to history and persist. Injected system messages (background
    /// notes, subagent reports, hook context) persist as flagged system
    /// notes that replay on resume; the system prompt itself is never
    /// pushed (it lives at history\[0\] and is recomposed fresh).
    fn push(&mut self, message: ChatMessage) {
        let _timed = crate::platform::logging::timing::scope(
            crate::platform::logging::timing::Kind::SessionWrite,
            "",
        );
        let result = if message.role == Role::System {
            self.session.append_system_note(&message)
        } else if message.role == Role::Assistant {
            let sized = self.prompt_size().clone();
            self.session.append_reply(&message, sized)
        } else {
            self.session.append(&message)
        };
        if let Err(err) = result {
            tracing::warn!("session append failed: {err}");
        }
        self.history.push(message);
    }

    /// Drop the guidance `/ultra` injected for the turn that just ended.
    ///
    /// Guidance is turn-scoped by nature: it is N drafts and a verdict about
    /// *one* request, and that request has now been answered. Left in history it
    /// would be re-sent on every subsequent turn and accumulate one block per
    /// ultra turn, tens of KB each, until it filled a large fraction of the
    /// window with stale advice, and (because a guidance block sits immediately
    /// after its user message) it would also stall the compactor, whose kept
    /// tail must start at a `Role::User` message.
    ///
    /// It is only ever in `self.history`, never in the session file, so nothing
    /// has to be un-persisted. Compaction may have folded it into a summary
    /// mid-turn, in which case there is nothing left to find and this is a
    /// no-op, as it is on every turn of the ordinary single-agent path, which
    /// is why this is unconditional rather than gated on the ultra flag: the
    /// flag can be turned off between turns, and the block it left behind still
    /// has to go.
    fn drop_ultra_guidance(&mut self) {
        self.history.retain(|message| !ultra::is_guidance(message));
    }

    fn turn_billing(&self) -> std::sync::MutexGuard<'_, Option<crate::llm::usage::Billing>> {
        self.turn_billing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What a call of this agent's own is billed as.
    fn billing(&self) -> crate::llm::usage::Billing {
        crate::llm::usage::Billing::new(&self.config.active(), &self.model)
    }

    /// Append this turn's token usage to the JSONL log. Compaction is not
    /// part of it: it bills itself through
    /// [`record_compaction_usage`](Self::record_compaction_usage).
    fn record_turn_usage(&self) {
        let (prompt_tokens, completion_tokens) = self.usage.turn_totals();
        let cache = self.usage.turn_cache_totals();
        if let Some(path) = &self.usage_log {
            write_apart(&self.usage, path, &self.ctx.cwd, self.mode);
        }
        self.append_usage_record(
            crate::llm::usage::TurnTokens {
                prompt: prompt_tokens,
                completion: completion_tokens,
                cache_read: cache.read,
                cache_write: cache.write,
                cache_write_1h: cache.write_1h,
                reasoning: self.usage.turn_reasoning_tokens(),
            },
            self.usage.turn_billed_usd(),
            self.turn_billing()
                .clone()
                .unwrap_or_else(|| self.billing()),
            self.turn_routing.clone(),
        );
    }

    /// Bill one compaction pass ([`context::compact`]'s summarization calls).
    ///
    /// Its own line in the log rather than a share of the turn's, because a
    /// pass does not always happen inside a turn: `/compact` between turns is
    /// a model call like any other, and the per-turn counters are reset at the
    /// top of the next turn, so anything parked in them would simply vanish.
    /// Writing the line here also keeps the two paths from double-counting,
    /// which is why the tracker is told
    /// [`record_side_call`](crate::llm::usage::UsageTracker::record_side_call)
    /// rather than the turn totals: the session counters behind `/cost` see
    /// the tokens, the turn record does not.
    fn record_compaction_usage(&self, usage: &context::CompactUsage) {
        if !usage.reported() {
            return;
        }
        let billing = self.compaction_billing(usage);
        if usage.fast {
            // the session's `/cost` has to price it as what it was
            self.usage
                .record_apart(billing, usage.tokens(), usage.billed_ticks());
            if let Some(path) = &self.usage_log {
                write_apart(&self.usage, path, &self.ctx.cwd, self.mode);
            }
            return;
        }
        self.usage.record_side_call(
            usage.prompt,
            usage.completion,
            usage.cache(),
            usage.reasoning,
        );
        self.append_usage_record(
            usage.tokens(),
            usage
                .billed_ticks()
                .map(|ticks| ticks as f64 * crate::llm::USD_PER_TICK),
            billing,
            None,
        );
    }

    fn compaction_billing(&self, usage: &context::CompactUsage) -> crate::llm::usage::Billing {
        let billing = self.billing();
        if !usage.fast {
            return billing;
        }
        let fast = format!("{}{}", billing.model, crate::llm::usage::FAST_SUFFIX);
        billing.with_model(&fast)
    }

    /// Append one priced record to the JSONL usage log (when the backend
    /// reported counts and the log is enabled). `billed_usd` is the
    /// provider's own bill, when it sent one, and is recorded in place of an
    /// estimate. Best-effort: failures are logged, never surfaced.
    fn append_usage_record(
        &self,
        tokens: crate::llm::usage::TurnTokens,
        billed_usd: Option<f64>,
        billing: crate::llm::usage::Billing,
        routing: Option<String>,
    ) {
        let Some(path) = &self.usage_log else {
            return;
        };
        crate::llm::usage::log(
            path,
            &self.ctx.cwd,
            self.mode,
            &billing,
            tokens,
            billed_usd,
            routing,
        );
    }

    /// Compact the conversation unconditionally, the `/compact` command's
    /// force path, the `compact` tool, and the shared core of
    /// the step loop's own pass. The cut itself is [`context::compact`]'s, under
    /// [`context::Anchor::Conversation`]; what is added here is the part that
    /// needs an [`Agent`]: persisting the note, and invalidating the reading
    /// that triggered the pass.
    ///
    /// The note is appended to the session with the number of messages kept
    /// after it, so a resume starts from the note
    /// ([`Session::load_history`]). Nothing is removed from the file: the full
    /// pre-compact transcript remains earlier in the JSONL.
    pub async fn compact_now(&mut self) -> CompactOutcome {
        // Between turns a raised flag is left over from the last one.
        self.cancel.clear();
        self.compact_with(&|_, _| {}, "auto", None).await.0
    }

    /// `compact_now` with a chunk counter. `report(done, total)` runs before
    /// the first summary call and after each chunk, on the task that owns the
    /// agent, so the TUI can fill a bar without polling.
    pub async fn compact_reporting(
        &mut self,
        report: &(dyn Fn(u32, u32) + Sync),
    ) -> CompactOutcome {
        self.cancel.clear();
        self.compact_with(report, "manual", None).await.0
    }

    /// The shared core: `PreCompact` hooks may cancel the pass, and
    /// `PostCompact` hooks hear about one that cut something. `trigger` is
    /// Claude Code's `manual` or `auto`. `refused` is
    /// [`context::Pass::refused`]. Also returns what the summary calls used,
    /// for a caller inside a run to report.
    async fn compact_with(
        &mut self,
        report: &(dyn Fn(u32, u32) + Sync),
        trigger: &str,
        refused: Option<u64>,
    ) -> (
        CompactOutcome,
        Option<(crate::llm::usage::TurnTokens, crate::llm::usage::Billing)>,
    ) {
        if let Some(reason) = self.hooks.pre_compact(trigger, None, self.mode, None).await {
            tracing::info!("compaction cancelled by a PreCompact hook: {reason}");
            return (CompactOutcome::Nothing, None);
        }
        let budget = context::Budget {
            window: context::effective_window(
                self.client.context_window(&self.model).await,
                self.config.max_context_tokens,
            ),
            byte_threshold: self.config.compact_threshold_bytes,
        };
        let todos = self.todos();
        let compacted = context::compact(
            &mut self.history,
            context::Pass {
                anchor: context::Anchor::Conversation,
                budget,
                client: &self.client,
                model: &self.model,
                backoff: (self.config.retry_base_secs, self.config.retry_max_secs),
                pinned: self.mission.as_deref(),
                todos: (!todos.is_empty()).then(|| crate::tools::todo::render(&todos)),
                refused,
                cancel: Some(&self.cancel),
                report,
            },
        )
        .await;
        self.record_compaction_usage(&compacted.usage);
        // Persist the note with how much of the history is still behind it, so
        // a resume starts here. The note sits at index 1, and everything after
        // it is the kept tail.
        if let Some(note) = &compacted.note
            && let Err(err) = self
                .session
                .append_compaction(note, self.history.len().saturating_sub(2))
        {
            tracing::warn!("session append failed for compact note: {err}");
        }
        if !matches!(
            compacted.outcome,
            CompactOutcome::Nothing | CompactOutcome::Cancelled
        ) {
            // The history just shrank: the last reported prompt size is stale
            // and must not re-trigger compaction on the next step. A pass that
            // cut nothing leaves it alone, the reading is still true, and
            // dropping it would put the status bar back on an estimate.
            self.usage.clear_last_prompt();
            let summary = compacted
                .note
                .as_ref()
                .map(ChatMessage::text)
                .unwrap_or_default();
            self.hooks
                .post_compact(trigger, &summary, self.mode, None)
                .await;
        }
        let used = compacted.usage.reported().then(|| {
            (
                compacted.usage.tokens(),
                self.compaction_billing(&compacted.usage),
            )
        });
        (compacted.outcome, used)
    }

    /// Drain background tasks and subagents that finished since the last check
    /// (each reported exactly once): inject a notification into history so the
    /// model sees it on its next completion, and emit the matching event for
    /// the surfaces.
    ///
    /// The same drain the loop runs at the top of every step (it *is* that
    /// drain, see [`turn::drain_background`]), exposed for the perpetual
    /// runner, which has to surface finished work between cycles too.
    pub(crate) async fn drain_background(&mut self, events: &mpsc::Sender<AgentEvent>) {
        let sink = turn::Sink::Turn(events.clone());
        let mut host = turn::TurnHost { agent: self };
        turn::drain_background(&mut host, &sink).await;
    }

    /// Collect background tasks and subagents that finished since the last
    /// check, injecting each note into history (persisted, exactly once) and
    /// returning the batch. For surfaces to poll on their idle tick, the
    /// same drain the turn loop runs at the top of every step, so finished
    /// work surfaces while the agent sits between turns. Cheap when nothing
    /// finished (two mutex-guarded scans, no I/O).
    pub fn drain_finished_notifications(&mut self) -> Vec<FinishedNotification> {
        let mut notifications = Vec::new();
        for message in self.ctx.inbox.take_agents() {
            self.push(ChatMessage::system(format!(
                "[message from {}] {}",
                message.from, message.text
            )));
        }
        for batch in self.ctx.tasks.drain_monitor_events() {
            self.push(ChatMessage::system(monitor_note(&batch)));
        }
        for task in self.ctx.tasks.drain_completed() {
            self.push(ChatMessage::system(task_note(&task)));
            notifications.push(FinishedNotification::Task(task));
        }
        for task in self.ctx.subagents.drain_completed() {
            self.push(ChatMessage::system(subagent_note(&task)));
            notifications.push(FinishedNotification::Subagent(task));
        }
        notifications
    }
}

impl Drop for Agent {
    /// Kill everything this agent detached: background shell tasks, and
    /// background subagent runs.
    ///
    /// Both, and the second one was missing. A shell task's child carries
    /// `kill_on_drop`, so killing the registry is mostly making the teardown
    /// explicit and immediate. A background subagent has no such backstop: its
    /// driver is a detached `tokio::spawn` holding its own `Arc` clones of the
    /// client, the registry and the tool context, so dropping the agent freed
    /// none of it. The run kept calling the provider, kept billing the user's
    /// key, and kept writing into a registry nothing would ever drain, once for
    /// every rebuild of the agent, which is every `/model`, every provider
    /// switch, every `/fusion` toggle and every `/reload`.
    fn drop(&mut self) {
        // before the kill, which would read as each one ending by itself
        self.leave_background();
        self.ctx.tasks.kill_all();
        self.ctx.subagents.kill_all();
    }
}

/// The image store for session `id` (`~/.wizard/images/<id>/`). A store that
/// cannot be opened (no home directory) costs the surfaces their copy of an
/// image, never the turn, the model still gets the base64, so the failure is
/// logged, not fatal.
fn open_image_store(id: &str) -> Option<Arc<ImageStore>> {
    match ImageStore::open(id) {
        Ok(store) => Some(Arc::new(store)),
        Err(err) => {
            tracing::warn!("could not open the session image store: {err:#}");
            None
        }
    }
}

/// The draft store for session `id` (`~/.wizard/drafts/<id>/`). A store that
/// cannot be opened costs the model a file it can copy, never the turn, so the
/// failure is logged and the step carries on.
fn open_draft_store(id: &str) -> Option<Arc<drafts::DraftStore>> {
    match drafts::DraftStore::open(id) {
        Ok(store) => Some(Arc::new(store)),
        Err(err) => {
            tracing::warn!("could not open the session draft store: {err:#}");
            None
        }
    }
}

/// Read the persistent memory index (MEMORY.md) for `project_root`, if any
/// memories are saved. Failures are logged, not fatal, memory is an
/// enhancement, never a reason a session cannot start.
fn read_memory_index(project_root: &Path) -> Option<String> {
    let store = match crate::agent::memory::MemoryStore::open_auto(project_root) {
        Ok(store) => store,
        Err(err) => {
            tracing::info!("memory index not loaded: {err:#}");
            return None;
        }
    };
    match store.index() {
        Ok(index) => index,
        Err(err) => {
            tracing::warn!("could not read memory index: {err:#}");
            None
        }
    }
}

/// Build an [`Agent`] for a surface with no client of its own (headless runs,
/// fleet workers): build and health-check the active provider, probe native
/// tool support, open the session, connect MCP, then [`assemble_agent`].
/// `resume` reopens the latest session instead of starting a new one.
pub async fn build_headless_agent(
    config: &Config,
    project_root: &Path,
    resume: bool,
) -> Result<Agent> {
    build_headless_agent_inner(config, project_root, resume, None, None, true).await
}

/// [`build_headless_agent`] on a session the caller chose (ACP, the gateway,
/// the GUI). `mcp` is the caller's connected manager: a process that builds
/// many agents connects its servers once, or every agent would run its own
/// copy of each server. `None` connects one for this agent alone.
pub async fn build_headless_agent_for_session(
    config: &Config,
    project_root: &Path,
    session: Session,
    mcp: Option<&McpManager>,
) -> Result<Agent> {
    build_headless_agent_inner(config, project_root, false, Some(session), mcp, true).await
}

/// [`build_headless_agent_for_session`] for a surface with its own
/// `/provider`. With `must_answer` off, a provider that fails its health
/// check still gets its agent: the first turn reports what is wrong, and the
/// session is there to switch providers from.
pub async fn build_agent_for_session(
    config: &Config,
    project_root: &Path,
    session: Session,
    mcp: &McpManager,
    must_answer: bool,
) -> Result<Agent> {
    build_headless_agent_inner(
        config,
        project_root,
        false,
        Some(session),
        Some(mcp),
        must_answer,
    )
    .await
}

/// The agent's whole tool set: native, scripted (`~/.wizard/tools`), the MCP
/// tools `manager` is connected to, plugin tools, the subagent spawner,
/// workflows, `evolve`, and `run_code` when `config.code_mode` is on. A build
/// and `/reload` both come here, so a reloaded session has exactly the tools a
/// fresh one does.
///
/// Returns the registry and the spawn tool's model slot, which the caller must
/// hand to [`Agent::bind_subagent_model`] or subagents ignore `/model`.
///
/// Whether the model sees `run_code` is [`Agent::sync_code_mode`]'s call, not
/// this function's: a model without native tool calling would have to write a
/// Lua program inside a JSON string, and a second gate here left a stale tool
/// behind after `/reload` on a fallback model.
pub async fn build_tool_registry(
    config: &Config,
    client: &Arc<dyn LlmProvider>,
    hooks: &Arc<HookEngine>,
    manager: &McpManager,
) -> Result<(ToolRegistry, subagent::SharedActiveModel)> {
    let mut base = ToolRegistry::with_native_tools();
    // Before the scripted tools load, so a configured `computer` keeps its
    // name the way every native tool does.
    crate::tools::computer::configure(&mut base, &config.computer);
    match Config::scripted_tools_dir() {
        Ok(dir) => {
            if let Err(err) = base.load_scripted(&dir) {
                tracing::warn!("loading scripted tools failed: {err}");
            }
        }
        Err(err) => tracing::warn!("scripted tools dir unavailable: {err}"),
    }
    if let Err(err) = base.attach_mcp(manager).await {
        tracing::warn!("attaching MCP tools failed: {err}");
    }
    // Plugin tools come last, so a plugin may take over a name as a scripted
    // tool can, and go into `base`, so subagents and `run_code` see them too.
    // Bundled script plugins load here as well as in `boot`, because a test
    // binary never calls `boot`.
    crate::ext::plugins::bundled::ensure().await;
    // Installed pi extensions start here, the first time a session needs
    // tools, and `/reload` comes back through to start or stop changed ones.
    let _ = crate::ext::pi::ext::ensure().await;
    crate::ext::plugins::install_tools_into(&mut base);
    base.apply_harness_overrides();

    let subagents_dir = Config::subagents_dir()?;
    let subagent_configs = subagent::available_configs_with_claude(&subagents_dir);
    let base = Arc::new(base);
    let mut registry = subagent::scoped_registry(&base, None);
    let workflow_configs = subagent_configs.clone();
    let spawn_tool = Arc::new(
        subagent::SpawnSubagentTool::new(
            subagent_configs,
            Arc::clone(client),
            Arc::clone(&base),
            Arc::clone(hooks),
        )
        .with_max_depth(config.subagent_max_depth),
    );
    let subagent_model = spawn_tool.model_handle();
    registry.register(spawn_tool);
    // Over `base`, like the spawn tool, so a workflow's agents cannot start
    // workflows. Deferred behind `tool_search`, so under `stock` (which defers
    // nothing) it is left out rather than paid for in full on every request.
    if crate::agent::token_profile::current().safe()
        && !crate::tools::workflow::disabled_by_env(&|name| std::env::var(name).ok())
        && !workflows_disabled_in_settings()
    {
        registry.register(Arc::new(
            crate::tools::workflow::WorkflowTool::new(
                workflow_configs,
                Arc::clone(client),
                Arc::clone(&base),
                Arc::clone(hooks),
                Arc::clone(&subagent_model),
            )
            .with_size_guideline(workflow_size_guideline()),
        ));
    }
    registry.register(Arc::new(crate::tools::evolve::EvolveTool::new(
        config.clone(),
    )));
    // Over `base`, so a program reaches every native, scripted, MCP and
    // plugin tool but not the spawner, `evolve`, `exit_plan`, `interview` or
    // `run_code` itself: programs cannot nest.
    if config.code_mode {
        registry.register(Arc::new(crate::tools::code::RunCodeTool::new(
            Arc::clone(&base),
            Arc::clone(hooks),
        )));
    }
    Ok((registry, subagent_model))
}

/// The deferred tools as the system prompt lists them. Native, scripted and
/// plugin tools by name; MCP tools grouped by the prefix before their first
/// `_` (`browser_*: 25 MCP tools`), since a server's tools share one and a
/// keyword search on it finds them.
fn deferred_tool_listing(registry: &ToolRegistry) -> Vec<String> {
    let mut listing = Vec::new();
    let mut groups: Vec<(String, usize)> = Vec::new();
    for name in registry.deferrable_names() {
        let is_mcp = registry
            .get(&name)
            .is_some_and(|tool| tool.kind() == crate::tools::ToolKind::Mcp);
        if !is_mcp {
            listing.push(name);
            continue;
        }
        let prefix = name
            .split_once('_')
            .map_or(name.as_str(), |(p, _)| p)
            .to_string();
        match groups.iter_mut().find(|(p, _)| *p == prefix) {
            Some((_, count)) => *count += 1,
            None => groups.push((prefix, 1)),
        }
    }
    listing.extend(groups.into_iter().map(|(prefix, count)| match count {
        1 => format!("{prefix} (MCP)"),
        n => format!("{prefix}_* ({n} MCP tools)"),
    }));
    listing
}

/// Only the token profile enables compatibility tools. Fast changes their
/// visibility, not permissions. `existing` carries loaded tools across a `/reload`.
/// Fast opts into deferral even under stock and on fixed-tool providers
/// (a lookup there can start a new child with the expanded tool set).
fn apply_tool_deferral(
    registry: &mut ToolRegistry,
    existing: Option<Arc<crate::tools::registry::Deferral>>,
    plan_mode: Arc<std::sync::atomic::AtomicBool>,
    native_tools: bool,
) {
    use crate::tools::tool_search::{self, ToolSearchTool};
    crate::tools::compat::install(registry, plan_mode);
    if prompts::fast() {
        let deferral = existing.unwrap_or_else(|| Arc::new(tool_search::fast_deferral()));
        registry.register(Arc::new(ToolSearchTool::fast(
            Arc::clone(&deferral),
            native_tools,
        )));
        // An explicit --tools list can exclude tool_search. Do not make the
        // permitted tools invisible when there is no way to load them.
        if registry.get(tool_search::TOOL_SEARCH_TOOL_NAME).is_some() {
            registry.set_deferral(deferral);
        }
        return;
    }
    let profile = crate::agent::token_profile::current();
    if !profile.safe() {
        return;
    }
    if !profile.lean() {
        // `safe` defers MCP tools only, and only when a server brought some:
        // one server can cost more than every native tool together.
        if !registry.has_mcp_tools() && !registry.has_default_deferred() {
            return;
        }
    }
    let deferral = existing.unwrap_or_else(|| {
        Arc::new(if !profile.lean() {
            crate::tools::registry::Deferral::mcp_only()
        } else if profile.min() {
            crate::tools::registry::Deferral::new(
                tool_search::MIN_CORE,
                tool_search::terse_core_specs(),
            )
        } else {
            crate::tools::registry::Deferral::new(tool_search::LEAN_CORE, Vec::new())
        })
    });
    registry.register(Arc::new(ToolSearchTool::new(Arc::clone(&deferral))));
    registry.set_deferral(deferral);
}

/// Skills from the repo/bundled roots plus `~/.wizard/skills` (user shadowing).
/// A skill tree that will not load costs its skills, never the session.
pub fn load_skills() -> Vec<Skill> {
    let roots = crate::agent::skills::default_roots();
    let skills = crate::agent::skills::load_skills(&roots).unwrap_or_else(|err| {
        tracing::warn!("loading skills failed: {err}");
        Vec::new()
    });
    match std::env::current_dir() {
        Ok(root) => crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused)
            .apply_skill_overrides(skills),
        Err(_) => skills,
    }
}

/// Connect every server in `~/.wizard/mcp.toml`. Never hard-fails: a missing or
/// broken config, or a server that will not come up, costs its tools, not the
/// session.
pub async fn connect_mcp() -> McpManager {
    let mut config = match Config::mcp_config_path().and_then(|path| McpConfig::load(&path)) {
        Ok(config) => config,
        Err(err) => {
            tracing::warn!("could not load mcp.toml: {err:#}");
            return McpManager::empty();
        }
    };
    // `.mcp.json` and plugin servers, after the ones the user configured here.
    if let Ok(project) = std::env::current_dir() {
        config = crate::claude::dir::mcp::overlay(config, &project);
    }
    match McpManager::connect_all(&config).await {
        Ok(manager) => manager,
        Err(err) => {
            tracing::warn!("MCP startup failed: {err:#}");
            McpManager::empty()
        }
    }
}

/// Build `provider`'s client and make it answer: whatever the backend needs
/// first (llama.cpp starts its server, Ollama pulls the model), then its
/// health check.
pub async fn ready_client(provider: &ProviderConfig) -> Result<Arc<dyn LlmProvider>> {
    let client = provider
        .build()
        .with_context(|| format!("building provider '{}'", provider.name))?;
    prepare(provider).await?;
    client
        .health()
        .await
        .with_context(|| format!("LLM health check failed for {}", client.label()))?;
    Ok(client)
}

/// [`ProviderConfig::prepare`], which can be minutes of download. Whoever is watching can stop
/// it, and is told how it failed when a session opens all the same.
async fn prepare(provider: &ProviderConfig) -> Result<()> {
    let Some(watcher) = crate::platform::progress::watcher() else {
        return provider.prepare(&provider.model).await;
    };
    // dropping the wait keeps what a download has, and the next one goes on from there
    let done = tokio::select! {
        biased;
        () = watcher.stop.notified() => Err(anyhow::anyhow!(match watcher.opening {
            true => "stopped getting the local model ready. What was downloaded is kept; \
                     starting wizard again goes on from there, and /provider picks another model",
            false => "stopped getting the local model ready. What was downloaded is kept, and \
                      picking it again goes on from there",
        })),
        done = provider.prepare(&provider.model) => done,
    };
    if let Err(err) = &done {
        if watcher.opening {
            (watcher.report)(&format!("{err:#}"), true);
        }
        (watcher.report)("", false);
    }
    done
}

async fn build_headless_agent_inner(
    config: &Config,
    project_root: &Path,
    resume: bool,
    session: Option<Session>,
    mcp: Option<&McpManager>,
    must_answer: bool,
) -> Result<Agent> {
    use crate::platform::logging::timing::{Kind, scope};
    let mut boot = scope(Kind::Startup, "health");
    let active = config.active();
    let model = active.model.clone();
    let client = match ready_client(&active).await {
        Ok(client) => client,
        Err(err) if !must_answer => {
            tracing::warn!("starting on a provider that is not answering: {err:#}");
            active.build()?
        }
        Err(err) => return Err(err),
    };

    boot.advance(Kind::Startup, "probe");
    let native_tools = crate::llm::provider::probe_native_tools(client.as_ref(), &model).await;
    if !native_tools {
        // Never `println!`. Every surface reaches this path, and two of them
        // own stdout as a protocol transport: the ACP server frames JSON-RPC
        // on it (`wizard acp`) and `--output-format json` frames the run
        // there. A bare line on stdout corrupts both, so the notice goes to
        // stderr, which no surface parses.
        crate::platform::stdio::eprint_line(&format!("using the JSON tool protocol for '{model}'"));
    }

    // Session first: the hook engine carries its id in every payload. An
    // explicit session (GUI) wins; otherwise resolve latest-or-new here.
    let session = match session {
        Some(session) => session,
        None => {
            let sessions_dir = Config::sessions_dir()?;
            if resume {
                match Session::open_latest(&sessions_dir)? {
                    Some(session) => session,
                    None => Session::create(&sessions_dir)?,
                }
            } else {
                Session::create(&sessions_dir)?
            }
        }
    };

    boot.advance(Kind::Startup, "mcp");
    let connected;
    let manager = match mcp {
        Some(manager) => manager,
        None => {
            connected = connect_mcp().await;
            &connected
        }
    };
    boot.advance(Kind::Startup, "tools");
    let skills = load_skills();
    assemble_agent(
        client,
        config,
        project_root,
        session,
        manager,
        skills,
        native_tools,
    )
    .await
}

/// Build an [`Agent`] around a client and a session. Every surface ends here:
/// the hook engine (shared by the dispatcher and the subagent spawner, so a
/// subagent's tool calls fire the same hooks), the tool registry, the hooks'
/// model backend, and the agent itself. `native_tools` is the caller's probe of
/// `client`.
pub async fn assemble_agent(
    client: Arc<dyn LlmProvider>,
    config: &Config,
    project_root: &Path,
    session: Session,
    mcp: &McpManager,
    skills: Vec<Skill>,
    native_tools: bool,
) -> Result<Agent> {
    let hooks = Arc::new(crate::ext::hooks::engine_for(
        config,
        project_root,
        session.id.clone(),
    ));
    crate::ext::hooks::register(&hooks);
    crate::ext::pi::ext::set_session(&session.id);
    let (registry, subagent_model) = build_tool_registry(config, &client, &hooks, mcp).await?;
    crate::ext::hooks::backend::attach(
        &hooks,
        &client,
        config.active().model.clone(),
        mcp,
        project_root,
    )
    .await;
    let mut agent = Agent::new(
        client,
        registry,
        config.clone(),
        skills,
        project_root.to_path_buf(),
        session,
        native_tools,
        hooks,
    )?;
    agent.bind_subagent_model(subagent_model);
    agent.set_mcp_servers(mcp.server_status());
    Ok(agent)
}

/// `disableWorkflows: true` or `enableWorkflows: false` in a settings file.
/// Any file may turn them off, trusted project or not, because that only takes
/// a tool away.
fn workflows_disabled_in_settings() -> bool {
    std::env::current_dir().is_ok_and(|root| {
        let settings =
            crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused);
        settings.disable_workflows == Some(true) || settings.enable_workflows == Some(false)
    })
}

/// The guideline `workflowSizeGuideline` asks the model to keep to. Read from
/// the same layers as the rest of the settings; a project's own file counts
/// because it can only make the model more careful or less so, not run
/// anything.
fn workflow_size_guideline() -> Option<String> {
    let setting = std::env::current_dir().ok().and_then(|root| {
        crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused)
            .workflow_size_guideline
    });
    crate::tools::workflow::size_guideline(setting.as_deref())
}

#[cfg(test)]
mod tests;

/// Teardown: what a dropped [`Agent`] takes with it.
///
/// Its own module rather than a case in [`tests`], because the thing under
/// test is a `Drop` impl and every assertion has to happen *after* the value
/// is gone, which means the harness is a scope and not a fixture.
#[cfg(test)]
mod teardown_tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::llm::ChatStream;

    /// A provider that is never called; the agent under test only has to
    /// exist.
    struct IdleProvider;

    #[async_trait]
    impl LlmProvider for IdleProvider {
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
            anyhow::bail!("the teardown tests never talk to a model")
        }

        fn label(&self) -> String {
            "idle:test".to_string()
        }
    }

    /// A background subagent must not outlive the agent that spawned it.
    ///
    /// `Drop` must kill the subagent registry as well as the shell-task one.
    /// Otherwise every rebuild of the agent (`/model`, a provider switch, a
    /// `/fusion` toggle, `/reload`) leaves the previous agent's detached runs
    /// calling the provider on a key nobody is watching, writing into a
    /// registry nothing will ever drain.
    #[tokio::test]
    async fn dropping_the_agent_kills_its_background_subagents() {
        let dir = std::env::temp_dir().join(format!("wizard-teardown-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let session = Session::create(&dir).expect("create session");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), session.id.clone()));

        // Set by the detached run if it is ever allowed to finish.
        let survived = Arc::new(AtomicBool::new(false));
        let registry = {
            let agent = Agent::new(
                Arc::new(IdleProvider),
                ToolRegistry::new(),
                Config::default(),
                Vec::new(),
                dir.clone(),
                session,
                true,
                hooks,
            )
            .expect("build agent");

            let registry = agent.subagent_registry();
            let flag = Arc::clone(&survived);
            registry.spawn("worker", "outlive my parent", async move {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                flag.store(true, Ordering::SeqCst);
                crate::tools::subagent_tasks::SubagentRunResult {
                    completed: true,
                    output: "still here".to_string(),
                    steps_used: 1,
                    error: None,
                }
            });
            assert_eq!(registry.pending_count(), 1, "the run is detached and live");
            registry
        };

        // Give the aborted driver a chance to be scheduled, so a failure here
        // is "it kept running", not "it had not started yet".
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            registry.pending_count(),
            0,
            "the agent went away and its detached runs went with it"
        );
        assert!(
            !survived.load(Ordering::SeqCst),
            "the run was aborted, not merely marked as finished"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

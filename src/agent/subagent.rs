//! Subagents: isolated sub-contexts for parallel or decomposed work.
//!
//! Each subagent gets its own message history and tool scope. The result
//! returns to the parent as a single tool result, so a multi-step sub-task
//! costs the parent one turn of context.
//!
//! # What ends a run
//!
//! A sub-loop with *no* step ceiling, no deadline and no cancellation could
//! not be ended by anything in the process: a subagent that talked itself into
//! re-reading the same file forever would spend the API budget until the
//! operator killed Wizard, and a foreground one could not be interrupted at
//! all: Esc would reach the parent's turn and stop nothing.
//!
//! So a run ends on whichever of these comes first:
//!
//! - the model stops calling tools (the ordinary end),
//! - [`SubagentConfig::max_steps`], when a definition sets one (the default
//!   is unlimited; a background run checks in with its parent every
//!   [`CHECK_IN_EVERY`](crate::tools::subagent_tasks::CHECK_IN_EVERY) steps instead, see [`CheckIn`]),
//! - [`SpawnOptions::deadline`], defaulting to [`DEFAULT_DEADLINE`],
//! - [`SpawnOptions::cancel`], the turn's [`CancelHandle`], when the caller is
//!   a foreground run that the user can interrupt,
//! - [`SpawnOptions::breaker`], the endpoint's circuit breaker, when the
//!   provider is down.
//!
//! The last three are enforced by [`spawn`] itself and not by its callers.
//! That is deliberate: if callers wrapped each run in their own biased
//! `select!`, the knowledge of how to abort a run and how to close out its
//! pane would live in whichever caller happened to need it. A caller that
//! forgot would leave a run nothing can stop.
//!
//! # What it shares with the parent turn
//!
//! Everything that is not sub-loop-specific, and by construction rather than
//! by resemblance. A sub-run climbs the parent's retry ladder over the
//! parent's breaker ([`crate::agent::retry`]) and steers by the same context
//! reading and the same compactor ([`crate::agent::context`]); what differs is
//! passed *in*, a scoped registry, a step budget, no user to interview, no
//! slash commands, no session file, rather than reimplemented here. A
//! capability this loop lacked would be one bug; `/ultra` and `/fusion` fan
//! N of these out per turn, which makes each one N.
//!
//! Shell tasks and nested subagent runs are not shared. The parent drains
//! those registries itself, so a child that registered a background command
//! on the parent's registry would land in the parent's transcript even with
//! `events: None`. A sub-run gets a fresh pair.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::dispatch::{DispatchOutcome, Dispatcher};
use crate::config::{Config, ProviderConfig, StepBudget};
use crate::ext::hooks::HookEngine;
use crate::llm::CacheTokens;
use crate::llm::provider::LlmProvider;
use crate::llm::usage::Billing;
use crate::llm::{ChatMessage, Role, ToolCall, ToolSpec};
use crate::tools::subagent_tasks::{CheckIn, SubagentRunResult};
use crate::tools::{
    CommandDispatch, Tool, ToolAccess, ToolContext, ToolError, ToolOutput, registry::ToolRegistry,
};

use super::turn::{self, CallOutcome, Host, Policy, Sink, StepUsage};
use super::{CancelHandle, breaker, cancelled, context, prompts};

/// Advertised name of the spawn tool, referenced by the dispatcher's
/// plan-mode gate.
pub const SPAWN_SUBAGENT_TOOL_NAME: &str = "spawn_subagent";

/// Step ceiling a definition gets when it does not set one: none.
///
/// A fixed ceiling cut real work off mid-task and still said nothing to the
/// parent until it fired. A long run is now visible instead of capped: a
/// background run leaves a check-in in its parent's inbox every
/// [`CHECK_IN_EVERY`](crate::tools::subagent_tasks::CHECK_IN_EVERY) steps, and the parent steers, kills or mutes it.
/// [`DEFAULT_DEADLINE`] still bounds every run in time. A specialist that
/// wants a hard cap sets `max_steps` in its TOML.
pub const DEFAULT_MAX_STEPS: StepBudget = StepBudget::UNLIMITED;

/// Wall-clock cap on one run when the caller names none.
///
/// A step budget alone does not bound a run in *time*: a throttled provider
/// parks each step inside the retry ladder below (six attempts, `retry_base`
/// doubling to `retry_max`, over five minutes of sleeping at the shipped
/// defaults), so fifty steps against a rate-limited endpoint is hours during
/// which the run has produced nothing and will keep producing nothing.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// What a subagent reports when its loop ended without any final text, it
/// only ever called tools, or the model returned nothing. Not an error, but
/// not an answer either, which is why a caller that *judges* subagent output
/// ([`crate::agent::ultra`]) has to be able to tell the two apart.
pub const NO_FINAL_TEXT: &str = "(subagent produced no final text)";

/// Session-unique id for one subagent run. Every `AgentEvent::SubagentRun*`
/// event carries it, so a surface can demux concurrent runs, including two
/// runs of the same subagent, into separate panes.
pub fn next_run_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The parent agent's live state that a `spawn_subagent` call has to read when
/// it *runs* rather than when the tool was built: the model `/model` last
/// switched to, the [`CancelHandle`] of the turn the call is happening inside,
/// and the circuit breaker over the endpoint the parent is dialing.
///
/// One slot holding all three, rather than three slots, because they are bound
/// by the same call at the same moment
/// ([`crate::agent::Agent::bind_subagent_model`]) and a tool holding one but
/// not another is a specific bug each time: without the model, subagents
/// answer from the model the session started on however many times `/model`
/// has been used since; without the handle, an interrupted turn leaves its
/// foreground subagent running; without the breaker, a delegated run keeps
/// dialing a provider the parent has already given up on.
///
/// All three are `Option` because the tool is built before the agent that
/// binds it exists. Unbound, a run falls back to the configured model, cannot
/// be interrupted, and carries a breaker of its own, which is what every
/// surface that never binds already gets.
#[derive(Debug, Default)]
pub struct SubagentBinding {
    model: std::sync::RwLock<Option<String>>,
    cancel: std::sync::RwLock<Option<CancelHandle>>,
    breaker: std::sync::RwLock<Option<breaker::LlmBreaker>>,
}

impl SubagentBinding {
    /// Point this slot at a parent agent: the model it is live on, the handle
    /// its surface raises on Esc, and the breaker over its endpoint.
    pub fn bind(&self, model: String, cancel: CancelHandle, breaker: breaker::LlmBreaker) {
        self.set_model(model);
        if let Ok(mut slot) = self.cancel.write() {
            *slot = Some(cancel);
        }
        if let Ok(mut slot) = self.breaker.write() {
            *slot = Some(breaker);
        }
    }

    /// Write a mid-session `/model` switch through, so the next subagent runs
    /// on the model the user just chose.
    pub fn set_model(&self, model: String) {
        if let Ok(mut slot) = self.model.write() {
            *slot = Some(model);
        }
    }

    /// The parent's active model; `None` until bound.
    pub fn model(&self) -> Option<String> {
        self.model.read().ok().and_then(|model| model.clone())
    }

    /// The running turn's cancel handle; `None` until bound.
    pub fn cancel(&self) -> Option<CancelHandle> {
        self.cancel.read().ok().and_then(|cancel| cancel.clone())
    }

    /// The parent's endpoint breaker; `None` until bound.
    pub fn breaker(&self) -> Option<breaker::LlmBreaker> {
        self.breaker.read().ok().and_then(|breaker| breaker.clone())
    }
}

/// The shared [`SubagentBinding`] a surface hands from
/// [`SpawnSubagentTool::model_handle`] to
/// [`crate::agent::Agent::bind_subagent_model`].
///
/// The name is older than the contents (it held only the model once) and is
/// kept because it is what every surface's registry builder returns.
pub type SharedActiveModel = Arc<SubagentBinding>;

/// A named, reusable subagent definition. Built-in defaults exist
/// (a general-purpose worker); `/evolve` can add more as TOML files under
/// `~/.wizard/subagents/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentConfig {
    /// Unique name the parent refers to (e.g. `"reviewer"`).
    pub name: String,
    /// What this subagent is for (shown to the parent model).
    pub description: String,
    /// System prompt for the isolated context.
    pub system_prompt: String,
    /// Tool names this subagent may call. `None` = the parent's full set.
    #[serde(default)]
    pub tool_scope: Option<Vec<String>>,
    /// Step ceiling for the sub-loop, defaulting to [`DEFAULT_MAX_STEPS`]
    /// (unlimited). Set it when a specialist should be cut off hard at some
    /// count rather than checking in.
    #[serde(default = "SubagentConfig::default_max_steps")]
    pub max_steps: StepBudget,
}

impl SubagentConfig {
    fn default_max_steps() -> StepBudget {
        DEFAULT_MAX_STEPS
    }
}

/// Why a run ended before its loop did.
///
/// Returned as [`spawn`]'s error rather than folded into its `Ok` value, so a
/// caller that must tell an *interrupted* run from a *broken* one (the
/// council fans several out and one Ctrl-C has to end the whole sitting, not
/// contribute one dead candidate to it) can ask, in the same way the turn
/// loop already asks about [`crate::llm::TruncatedToolCall`]:
///
/// ```ignore
/// match err.downcast_ref::<SubagentStop>() {
///     Some(SubagentStop::Cancelled { .. }) => …,
///     _ => …,
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentStop {
    /// The user interrupted: [`SpawnOptions::cancel`] was raised.
    Cancelled { steps_used: u32 },
    /// The run outlived [`SpawnOptions::deadline`].
    DeadlineExceeded { after: Duration, steps_used: u32 },
}

impl SubagentStop {
    /// Steps the loop had entered before it was dropped. Zero only when the
    /// run never reached a step, not when the counter died with the future.
    pub fn steps_used(self) -> u32 {
        match self {
            Self::Cancelled { steps_used } | Self::DeadlineExceeded { steps_used, .. } => {
                steps_used
            }
        }
    }
}

impl std::fmt::Display for SubagentStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled { .. } => f.write_str("cancelled"),
            Self::DeadlineExceeded { after, .. } => write!(f, "timed out after {after:?}"),
        }
    }
}

impl std::error::Error for SubagentStop {}

/// Outcome of a subagent run, summarized for the parent.
#[derive(Debug, Clone)]
pub struct SubagentResult {
    pub name: String,
    /// The subagent's final answer text.
    pub output: String,
    pub steps_used: u32,
    /// False when the sub-loop hit an optional step budget or errored out.
    pub completed: bool,
}

/// Built-in subagent definitions available on every install.
pub fn builtin_configs() -> Vec<SubagentConfig> {
    vec![SubagentConfig {
        name: "worker".to_string(),
        description: "General-purpose worker for self-contained sub-tasks: \
                      investigate, edit, run commands, and report back."
            .to_string(),
        system_prompt: "You are a focused subagent of Wizard, a local agent. Complete \
                        the given sub-task end-to-end using the provided tools, then reply \
                        with a concise final report of what you found or changed. Do not ask \
                        questions; make reasonable decisions and note them in your report."
            .to_string(),
        tool_scope: None,
        max_steps: SubagentConfig::default_max_steps(),
    }]
}

/// Load `/evolve`-authored subagent definitions (`*.toml`) from `dir`.
/// Missing directory yields an empty vec.
pub fn load_dir(dir: &Path) -> Result<Vec<SubagentConfig>> {
    let mut configs = Vec::new();
    if !dir.is_dir() {
        return Ok(configs);
    }
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    paths.sort();
    for path in paths {
        let parsed = std::fs::read_to_string(&path)
            .map_err(anyhow::Error::from)
            .and_then(|raw| toml::from_str::<SubagentConfig>(&raw).map_err(anyhow::Error::from));
        match parsed {
            Ok(config) => configs.push(config),
            Err(err) => {
                tracing::warn!("skipping subagent manifest {}: {err}", path.display());
            }
        }
    }
    Ok(configs)
}

/// Built-in subagents plus any user-defined ones from `dir`, plus the active
/// harness bundle's `subagents/` (if any); later sources shadow earlier ones
/// by name, so bundle definitions win over user definitions win over
/// built-ins.
pub fn available_configs(dir: &Path) -> Vec<SubagentConfig> {
    available_configs_with(dir, Vec::new())
}

/// [`available_configs`] plus Claude Code's `.claude/agents` for the current
/// project (and those of active plugins and `--agents`), read in place.
/// Wizard's own definitions shadow these by name. What a session's spawn tool
/// and the `/agents` roster use; [`available_configs`] stays a pure function of
/// `dir`.
pub fn available_configs_with_claude(dir: &Path) -> Vec<SubagentConfig> {
    let claude = std::env::current_dir()
        .map(|project| crate::claude::dir::agents::available(&project))
        .unwrap_or_default();
    available_configs_with(dir, claude)
}

fn available_configs_with(dir: &Path, claude: Vec<SubagentConfig>) -> Vec<SubagentConfig> {
    let mut configs = builtin_configs();
    for config in claude {
        configs.retain(|existing| existing.name != config.name);
        configs.push(config);
    }
    let mut merge_from = |dir: &Path| {
        let loaded = load_dir(dir).unwrap_or_else(|err| {
            tracing::warn!("loading subagents from {} failed: {err}", dir.display());
            Vec::new()
        });
        for config in loaded {
            configs.retain(|existing| existing.name != config.name);
            configs.push(config);
        }
    };
    merge_from(dir);
    if let Some(harness) = crate::config::Config::harness_dir() {
        let bundle = harness.join("subagents");
        if bundle.is_dir() {
            merge_from(&bundle);
        }
    }
    configs
}

/// Build a registry containing the tools of `parent` named in `scope`
/// (`None` = all of them). Unknown names are skipped with a warning.
pub fn scoped_registry(parent: &ToolRegistry, scope: Option<&[String]>) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    match scope {
        None => {
            for spec in parent.specs() {
                if let Some(tool) = parent.get(&spec.function.name) {
                    registry.register(Arc::clone(tool));
                }
            }
        }
        Some(names) => {
            for name in names {
                match parent.get(name) {
                    Some(tool) => registry.register(Arc::clone(tool)),
                    None => tracing::warn!("subagent tool scope names unknown tool '{name}'"),
                }
            }
        }
    }
    registry
}

/// Keep only the read-only tools of `parent` (plan-mode delegation: the
/// subagent may explore but not act).
pub fn read_only_registry(parent: &ToolRegistry) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for spec in parent.specs() {
        if let Some(tool) = parent.get(&spec.function.name)
            && tool.access() == ToolAccess::ReadOnly
        {
            registry.register(Arc::clone(tool));
        }
    }
    registry
}

/// Keep the read-only tools of `parent` plus `execute`: a run that may look at
/// the machine and run commands on it, and has no tool that writes a file.
///
/// What a reviewer needs. It has to be able to run the acceptance command the
/// request states, and it must not be able to rewrite the thing it is judging.
/// Not a sandbox: `execute` can redirect into a file like any shell, which is
/// why the reviewer's prompt tells it to judge and not build. This narrowing
/// removes the accident, not the ability.
pub fn inspect_registry(parent: &ToolRegistry) -> ToolRegistry {
    let mut registry = read_only_registry(parent);
    if let Some(tool) = parent.get(EXECUTE_TOOL_NAME) {
        registry.register(Arc::clone(tool));
    }
    registry
}

/// Name of the shell tool [`RunScope::Inspect`] keeps.
const EXECUTE_TOOL_NAME: &str = "execute";

/// How much of the parent's tool set a delegated run gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunScope {
    /// Everything the definition's `tool_scope` allows.
    #[default]
    Full,
    /// Read-only tools only: the run may look, not touch. Plan-mode
    /// delegation.
    ReadOnly,
    /// Read-only tools plus `execute` (see [`inspect_registry`]).
    Inspect,
}

/// Per-run overrides for [`spawn`].
#[derive(Debug, Clone)]
pub struct SpawnOptions {
    /// Model to run the subagent on; `None` falls back to the configured
    /// active model. The parent passes its live model so `/model` switches
    /// apply.
    pub model: Option<String>,
    /// How much of the parent's tool set this run gets (see [`RunScope`]).
    pub scope: RunScope,
    /// When set, seed the run from the parent conversation instead of a fresh
    /// system prompt + bare task. Used by [`spawn_fork`] (`/fork`): the side
    /// quest inherits history, tools, and prompt, then appends its brief.
    pub inherited_history: Option<Vec<ChatMessage>>,
    /// The turn this run belongs to, so a user interrupt ends it.
    ///
    /// `None`, the default, is an *uninterruptible* run, and that is the
    /// right answer for exactly one caller: a backgrounded subagent outlives
    /// the turn that spawned it by design, so wiring the turn's handle into it
    /// would kill the user's detached work the moment they pressed Esc on
    /// something unrelated. Background runs are ended through
    /// [`crate::tools::subagent_tasks::SubagentTaskRegistry::kill`] instead.
    /// Every foreground caller passes a handle.
    pub cancel: Option<CancelHandle>,
    /// Wall-clock cap on the whole run, defaulting to [`DEFAULT_DEADLINE`].
    /// `None` removes the cap, which only a caller enforcing its own should
    /// do.
    pub deadline: Option<Duration>,
    /// Backoff one model call of the run may spend before giving up. `None`
    /// is the whole retry ladder.
    pub patience: Option<Duration>,
    /// Say the run's errors and retries on the event channel.
    pub heard: bool,
    /// Circuit breaker over the endpoint this run will dial.
    ///
    /// Not `Option`, unlike everything above it: a run without a breaker is
    /// the defect this field closes, so the question a caller answers is
    /// *whose* breaker, never whether. A caller that has the parent's passes
    /// it, and then an outage the parent already hit is one its N delegated
    /// runs do not each have to prove; a caller that has none gets a fresh
    /// one, which still bounds that run on its own.
    pub breaker: breaker::LlmBreaker,
    /// Where `SendMessage` leaves mail for this run. Set for a background
    /// run, whose id is how it is addressed; a foreground run has none.
    pub inbox: Option<Arc<crate::tools::subagent_tasks::Inbox>>,
    /// Step check-ins to the parent's inbox. Set for a background run; a
    /// foreground run holds the parent's turn, so nobody could read them.
    pub check_in: Option<CheckIn>,
    /// The provider the run was given, when it is not the parent's.
    pub provider: Option<Arc<ProviderConfig>>,
    /// Log the run's calls on lines of their own even when they are billed as
    /// the parent's are: a review runs after the turn's line is written.
    pub apart: bool,
}

impl Default for SpawnOptions {
    /// Note that this is *not* `#[derive]`-shaped: `deadline` defaults to
    /// [`DEFAULT_DEADLINE`] and not to `None`. A derived default would make
    /// "the caller said nothing" mean "no deadline", which is the exact
    /// failure this field exists to close.
    fn default() -> Self {
        Self {
            model: None,
            scope: RunScope::Full,
            inherited_history: None,
            cancel: None,
            deadline: Some(DEFAULT_DEADLINE),
            breaker: breaker::LlmBreaker::new(),
            inbox: None,
            check_in: None,
            provider: None,
            patience: None,
            heard: false,
            apart: false,
        }
    }
}

/// Built-in name for a `/fork` side-quest run (shown on the subagent rail and
/// in the background-subagent report injected into the parent).
pub const FORK_NAME: &str = "fork";

/// Tools a fork must never call: nesting another spawn would recurse forever,
/// and interactive / surface-bound tools have no user attached to answer them.
const FORK_TOOL_DENYLIST: &[&str] = &[
    SPAWN_SUBAGENT_TOOL_NAME,
    "run_command",
    "exit_plan",
    "interview",
    // The Claude Code names for the same four, which `compat` registers on
    // top of the tools above.
    "Agent",
    "Workflow",
    "ExitPlanMode",
    "EnterPlanMode",
    "AskUserQuestion",
    // Compact is parent-loop only; a fork calling it just gets an error.
    crate::tools::compact::COMPACT_TOOL_NAME,
];

/// System reminder appended as the user message that launches a `/fork`
/// side quest. The parent conversation stays untouched; this brief is only
/// in the fork's own history.
const FORK_BRIEF: &str = "\
This is a forked side quest from the user (\"/fork\"). You inherit the full \
conversation above — history, tools, and system prompt — and run in parallel \
with the main session.\n\
\n\
CRITICAL CONSTRAINTS:\n\
- Complete the side quest end-to-end using your tools, then reply with a \
concise final report of what you found or changed.\n\
- Do not ask the user questions; make reasonable decisions and note them in \
your report.\n\
- Do not try to steer the main conversation or wait on it — you are a \
detached worker. Your report is injected back into the main session when \
you finish.\n\
- Stay focused on the side quest below; ignore unrelated open work unless it \
blocks you.";

/// Parent tool set with the tools a fork must never call stripped (see
/// [`FORK_TOOL_DENYLIST`]).
pub fn fork_registry(parent: &ToolRegistry) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    for spec in parent.specs() {
        let name = spec.function.name.as_str();
        if FORK_TOOL_DENYLIST.contains(&name) {
            continue;
        }
        if let Some(tool) = parent.get(name) {
            registry.register(Arc::clone(tool));
        }
    }
    registry
}

/// Config used by every `/fork` run: general-purpose worker, full remaining
/// tool set, no step ceiling.
pub fn fork_config() -> SubagentConfig {
    SubagentConfig {
        name: FORK_NAME.to_string(),
        description: "User-spawned side quest that inherits the full conversation \
                      context and reports back when finished."
            .to_string(),
        // Unused when `inherited_history` is set, the parent's system prompt
        // already sits at history[0]. Kept as a safe fallback if a caller
        // ever spawns a fork without history.
        system_prompt: "You are a focused fork of Wizard. Complete the given side \
                        quest end-to-end, then reply with a concise final report."
            .to_string(),
        tool_scope: None,
        max_steps: SubagentConfig::default_max_steps(),
    }
}

/// Run a `/fork` side quest: same loop as [`spawn`], but seeded with the
/// parent's conversation and a stripped tool set. Streams progress as
/// `SubagentRun*` events and returns one final report for the parent.
#[allow(clippy::too_many_arguments)]
pub async fn spawn_fork(
    run: u64,
    task: &str,
    history: Vec<ChatMessage>,
    options: &SpawnOptions,
    client: &Arc<dyn LlmProvider>,
    registry: &ToolRegistry,
    hooks: &Arc<HookEngine>,
    ctx: &ToolContext,
) -> Result<SubagentResult> {
    let config = fork_config();
    let mut options = options.clone();
    options.inherited_history = Some(history);
    // Forks always scope down from a denylisted snapshot so a parent that
    // still has `spawn_subagent` registered cannot recurse through the fork.
    let scoped = fork_registry(registry);
    spawn(run, &config, task, &options, client, &scoped, hooks, ctx).await
}

/// The run's event channel: where a subagent's progress (and its spend) is
/// streamed for the surface to render as its pane.
type Progress = tokio::sync::mpsc::Sender<crate::agent::AgentEvent>;

/// A run's own background commands and subagents, stopped when the run ends
/// however it ends: finished, failed, interrupted or past its deadline, when
/// its future is dropped. Nothing reads them after the run has reported.
struct OwnedWork(
    Arc<crate::tools::tasks::TaskRegistry>,
    Arc<crate::tools::subagent_tasks::SubagentTaskRegistry>,
);

impl Drop for OwnedWork {
    fn drop(&mut self) {
        self.0.kill_all();
        self.1.kill_all();
    }
}

/// Run `task` in an isolated context defined by `config`: fresh history,
/// scoped registry, step budget, deadline, and the caller's cancellation.
/// The parent's lifecycle `hooks` apply to the subagent's tool calls too.
///
/// The subagent reports back to the parent model as one tool result, but its
/// step-by-step activity streams to the surface as `AgentEvent::SubagentRun*`
/// events scoped to `run` (see [`next_run_id`]), which the TUI renders as that
/// subagent's own pane. The caller emits `SubagentRunStarted` (it knows the
/// background id); this function emits everything after it, including the
/// terminal `SubagentRunDone`, **on every path**, including the two where the
/// loop never gets to finish, so no pane is ever left sitting at "running".
///
/// # Why the interrupt is here and not around the call
///
/// `biased` checks cancellation before anything else on every poll, so a
/// Ctrl-C is honored mid-stream (the TUI raises the parent's [`CancelHandle`]
/// before it resorts to aborting the turn's task) rather than at the next step
/// boundary. Dropping [`run_loop`]'s future is a clean abort: it holds its own
/// history and nothing else.
///
/// A caller cannot do this for itself correctly. Wrapping the whole thing in
/// its own `select!` leaves that caller unable to know whether this function
/// had already closed the pane out before its future was dropped, so it would
/// guess, and a second `SubagentRunDone` flips a pane from `Done` to
/// `Failed`. Inside, the question does not arise: the same
/// function that emits the terminal event decides the run is over.
#[allow(clippy::too_many_arguments)]
pub async fn spawn(
    run: u64,
    config: &SubagentConfig,
    task: &str,
    options: &SpawnOptions,
    client: &Arc<dyn LlmProvider>,
    registry: &ToolRegistry,
    hooks: &Arc<HookEngine>,
    ctx: &ToolContext,
) -> Result<SubagentResult> {
    // The loop's stack counter dies when this select drops the future. The
    // loop writes `steps` as it enters each step, so a deadline or an
    // interrupt can still say how far the run got. Zero means the run never
    // reached a step, not that the counter was thrown away.
    let steps = Arc::new(AtomicU32::new(0));
    // Likewise the last thing it said, so a run that is stopped hands back
    // what it had found instead of nothing.
    let said = Arc::new(std::sync::Mutex::new(String::new()));
    let timed = crate::platform::logging::timing::span(
        crate::platform::logging::timing::Kind::Subagent,
        &config.name,
    );
    let stop = tokio::select! {
        biased;
        () = cancelled(options.cancel.as_ref()) => SubagentStop::Cancelled {
            steps_used: steps.load(Ordering::Relaxed),
        },
        () = elapsed(options.deadline) => {
            // `elapsed` only resolves when there *is* a deadline.
            SubagentStop::DeadlineExceeded {
                after: options.deadline.unwrap_or_default(),
                steps_used: steps.load(Ordering::Relaxed),
            }
        }
        result = run_loop(
            run,
            config,
            task,
            options,
            client,
            registry,
            hooks,
            ctx,
            Arc::clone(&steps),
            Arc::clone(&said),
        ) => {
            timed.end(result.is_ok());
            return result;
        }
    };

    // The loop's future has just been dropped mid-run, so it never reached its
    // own terminal event. Close the pane out here or it sits at "running" for
    // the rest of the session. The count is in `steps`, which outlived the drop.
    close_pane(&ctx.events, run, stop.steps_used(), &stop.to_string()).await;
    // The stop stays the error's own type, which callers downcast to; the
    // partial report rides behind it as the cause.
    match partial_report(&said) {
        Some(partial) => Err(anyhow::anyhow!(partial).context(stop)),
        None => Err(anyhow::Error::new(stop)),
    }
}

/// How much of a stopped run's last message goes back to its parent.
const PARTIAL_REPORT_BYTES: usize = 2_000;

/// The end of what a run that did not finish last said, if it said anything.
fn partial_report(said: &std::sync::Mutex<String>) -> Option<String> {
    let said = said.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if said.trim().is_empty() {
        return None;
    }
    let tail = said.len().saturating_sub(PARTIAL_REPORT_BYTES);
    let tail = (tail..=said.len())
        .find(|at| said.is_char_boundary(*at))
        .unwrap_or(said.len());
    Some(format!(
        "the last thing it reported was:\n{}",
        &said[tail..]
    ))
}

/// Context on the error of a run its own loop failed, so the caller still knows
/// how far it got. The cause stays downcastable underneath.
#[derive(Debug)]
struct RunFailed {
    name: String,
    steps_used: u32,
    partial: Option<String>,
}

impl std::fmt::Display for RunFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "subagent '{}' chat failed", self.name)
    }
}

/// A failed run's error as its parent reads it: the causes, then whatever the
/// run had found.
fn failure_text(err: &anyhow::Error) -> String {
    match err
        .downcast_ref::<RunFailed>()
        .and_then(|failed| failed.partial.as_deref())
    {
        Some(partial) => format!("{err:#}\n{partial}"),
        None => format!("{err:#}"),
    }
}

/// Emit the terminal `SubagentRunDone` for a run that ended badly.
///
/// One function because there are five ways for a run to end early, the
/// interrupt, the deadline, a permanent provider error, an exhausted retry
/// ladder, an open breaker, and a pane left at "running" is indistinguishable
/// from a run still working, so the failure mode of forgetting one is a rail
/// that never empties.
async fn close_pane(events: &Option<Progress>, run: u64, steps_used: u32, error: &str) {
    if let Some(events) = events {
        super::emit(
            events,
            crate::agent::AgentEvent::SubagentRunDone {
                run,
                completed: false,
                output: String::new(),
                steps_used,
                error: Some(error.to_string()),
            },
        )
        .await;
    }
}

/// Resolves when `deadline` elapses, and never when there is none. See
/// [`cancelled`](super::cancelled).
async fn elapsed(deadline: Option<Duration>) {
    match deadline {
        Some(deadline) => tokio::time::sleep(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

/// One delegated run, as the step loop sees it.
///
/// Everything here that differs from a turn's [`TurnHost`](super::turn) is a
/// thing that genuinely needs the owner of the history: there is no session to
/// persist to, the compactor cuts under a different anchor, and the tokens are
/// billed as delegated. What the run merely *chooses*, what bounds it, which
/// of the turn's gates it keeps, is [`Policy::sub_run`], not code in here.
struct SubRun<'a> {
    client: &'a Arc<dyn LlmProvider>,
    /// The context nested tools run in. Todos, the checkpoint store and the
    /// image store may be the parent's; the task and subagent registries are
    /// not (see [`run_loop`]). The surface is deliberately unwired.
    ctx: ToolContext,
    /// Steps entered so far. Outlives this future, so [`spawn`]'s deadline
    /// and cancel arms can read it after the loop is dropped.
    steps: Arc<AtomicU32>,
    /// The last text the model produced, kept for the same reason.
    said: Arc<std::sync::Mutex<String>>,
    /// This run's tool pipeline, over its scoped registry. The same
    /// [`Dispatcher`] a turn uses, built for a sub-run.
    dispatcher: Dispatcher,
    history: Vec<ChatMessage>,
    model: String,
    /// The subagent's name and run id, for `SubagentStop` hooks.
    agent_name: String,
    run_id: String,
    hooks: Arc<HookEngine>,
    /// Serialized-history ceiling compaction falls back to when the provider
    /// names no context window, carried from the same config key the parent
    /// reads ([`crate::config::Config::compact_threshold_bytes`]).
    byte_threshold: usize,
    /// Cap on the window this run compacts against, from the same config key
    /// the parent reads ([`crate::config::Config::max_context_tokens`]).
    max_context_tokens: u32,
    /// `retry_base_secs` and `retry_max_secs`, for a compaction summary that
    /// has to be asked for again.
    backoff: (u64, u64),
    /// The sub-loop's own last reported prompt size, which is what decides
    /// when it compacts.
    ///
    /// It cannot come from `ctx.usage`: a subagent's tokens are recorded there
    /// as *delegated* precisely so they never become the parent's
    /// `last_prompt` (see [`Host::record_usage`]), and the parent's window has
    /// nothing to do with how full this run's context is. Behind a lock
    /// because the retry ladder bills an attempt through `&self`.
    last_prompt: std::sync::Mutex<Option<u64>>,
    /// Set for a background run: who to tell, every [`CHECK_IN_EVERY`](crate::tools::subagent_tasks::CHECK_IN_EVERY)
    /// steps, that it is still going.
    check_in: Option<CheckIn>,
    /// See [`SpawnOptions::provider`] and [`SpawnOptions::apart`].
    provider: Option<Arc<ProviderConfig>>,
    apart: bool,
}

impl SubRun<'_> {
    /// Put one call on the parent's account and report it. A call billed as
    /// the parent's own goes in the turn's line of the usage log; any other
    /// waits for a line of its own.
    async fn bill(
        &self,
        tokens: crate::llm::usage::TurnTokens,
        cache: CacheTokens,
        billed_ticks: Option<u64>,
        reply: Option<&str>,
        api_ms: u64,
        sink: &Sink,
    ) {
        let parent = self.ctx.billing.as_deref();
        let billing = match &self.provider {
            Some(provider) => Some(Billing::new(provider, &self.model)),
            None => parent.map(|parent| parent.with_model(&self.model)),
        };
        let apart = self.apart || billing.as_ref().is_some_and(|b| parent != Some(b));
        let billing = billing.map(|billing| billing.answered(reply));
        let apart = apart
            || billing
                .as_ref()
                .is_some_and(|b| crate::llm::usage::fast_of(&b.model).is_some());
        if let Some(tracker) = &self.ctx.usage {
            match &billing {
                Some(billing) if apart => {
                    tracker.record_apart(billing.clone(), tokens, billed_ticks);
                }
                _ => {
                    tracker.record_delegated(tokens.prompt, tokens.completion);
                    tracker.record_cache(cache);
                    tracker.record_reasoning(tokens.reasoning);
                    if let Some(ticks) = billed_ticks {
                        tracker.record_billed(ticks);
                    }
                }
            }
        }
        sink.usage(tokens, billing, api_ms).await;
    }

    /// Read the reading, tolerating a poisoned lock: a number describing how
    /// full a prompt was is not worth failing a run over.
    fn reading(&self) -> std::sync::MutexGuard<'_, Option<u64>> {
        self.last_prompt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl Host for SubRun<'_> {
    fn client(&self) -> &Arc<dyn LlmProvider> {
        self.client
    }

    fn ctx(&self) -> &ToolContext {
        &self.ctx
    }

    fn note_step(&self, step: u32) {
        self.steps.store(step, Ordering::Relaxed);
        let (Some(check_in), Some(parent)) = (&self.check_in, &self.ctx.parent_inbox) else {
            return;
        };
        let said = self
            .said
            .lock()
            .map(|said| said.clone())
            .unwrap_or_default();
        if let Some(note) = check_in.due(step, &said) {
            parent.push(format!("agent:{} {}", check_in.id, self.agent_name), note);
        }
    }

    fn note_text(&self, text: &str) {
        if let Ok(mut said) = self.said.lock() {
            text.clone_into(&mut said);
        }
    }

    async fn stop_feedback(
        &mut self,
        last_text: &str,
        stop_hook_active: bool,
        _sink: &Sink,
    ) -> Option<String> {
        if !self
            .hooks
            .listens(crate::ext::hooks::event::HookEvent::SubagentStop)
        {
            return None;
        }
        self.hooks
            .subagent_stop(
                &self.agent_name,
                &self.run_id,
                last_text,
                stop_hook_active,
                crate::config::Mode::default(),
                None,
            )
            .await
    }

    fn tool_specs(&self) -> Vec<ToolSpec> {
        self.dispatcher.registry().specs()
    }

    fn history(&self) -> &[ChatMessage] {
        &self.history
    }

    fn history_mut(&mut self) -> &mut Vec<ChatMessage> {
        &mut self.history
    }

    /// In memory and nowhere else: a sub-run has no session file, and its
    /// record is the one report it hands back. That is the whole economy of
    /// delegation, a multi-step sub-task costs the parent one turn of context.
    fn push(&mut self, message: ChatMessage) {
        self.history.push(message);
    }

    fn last_prompt(&self) -> Option<u64> {
        *self.reading()
    }

    /// A sub-run's tokens are the parent's, one bill, one status bar, and a
    /// council makes N candidate runs the price of every turn, but they are
    /// recorded as *delegated*: they belong on the totals and must never
    /// become the parent's `last_prompt`, which is what decides when the
    /// parent compacts. This run's own reading is kept here instead.
    async fn record_usage(&self, usage: &StepUsage, model: Option<String>, sink: &Sink) {
        if !usage.reported() {
            return;
        }
        if usage.prompt.is_some() {
            *self.reading() = usage.prompt;
        }
        self.bill(
            usage.tokens(),
            usage.cache,
            usage.billed_ticks,
            model.as_deref(),
            usage.waited_ms,
            sink,
        )
        .await;
    }

    /// The same cut a turn makes, under [`context::Anchor::SubLoop`], a
    /// sub-loop's history has exactly one user message, so the conversation
    /// anchor would walk the boundary all the way back onto it and find
    /// nothing it was allowed to cut, and a run that outgrew its window simply
    /// failed.
    ///
    /// The pass is logged rather than announced. There is no run-scoped event
    /// for "the context was managed", and borrowing one that renders as the
    /// subagent's own words would put a sentence it never said into the
    /// transcript the council reads back, which is exactly what [`Sink`] does
    /// with a notice on this arm.
    async fn compact(&mut self, sink: &Sink, refused: Option<u64>) {
        let budget = context::Budget {
            window: context::effective_window(
                self.client.context_window(&self.model).await,
                self.max_context_tokens,
            ),
            byte_threshold: self.byte_threshold,
        };
        let todos = self
            .ctx
            .todos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let began = std::time::Instant::now();
        let compacted = context::compact(
            &mut self.history,
            context::Pass {
                anchor: context::Anchor::SubLoop,
                budget,
                client: self.client,
                model: &self.model,
                backoff: self.backoff,
                pinned: None,
                todos: (!todos.is_empty()).then(|| crate::tools::todo::render(&todos)),
                refused,
                cancel: self.ctx.cancel.as_ref(),
                report: &|_, _| {},
            },
        )
        .await;
        // The summarizer's tokens are the parent's, like every other token a
        // sub-run spends: delegated, so they land on the totals without ever
        // becoming anyone's `last_prompt`. A sub-run has no usage log of its
        // own, so this rides the parent turn's record rather than writing a
        // line the way `Agent::compact_now` does.
        if compacted.usage.reported() {
            let usage = &compacted.usage;
            self.bill(
                usage.tokens(),
                usage.cache(),
                usage.billed_ticks(),
                None,
                u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                sink,
            )
            .await;
        }
        if matches!(
            compacted.outcome,
            context::CompactOutcome::Nothing | context::CompactOutcome::Cancelled
        ) {
            return;
        }
        // The history just shrank: the last reported prompt size describes a
        // prompt that no longer exists and must not re-trigger a pass with
        // nothing left to cut.
        *self.reading() = None;
        sink.notice(compacted.outcome.describe()).await;
    }

    async fn dispatch(&mut self, call: &ToolCall, sink: &Sink) -> DispatchOutcome {
        self.dispatcher.dispatch(call, &self.ctx, sink).await
    }

    /// Nothing. The one tool a turn answers itself is `compact`, which is
    /// parent-loop only: it is not in a sub-run's scope, and a fork's denylist
    /// strips it outright.
    async fn intercept(&mut self, _call: &ToolCall, _sink: &Sink) -> Option<CallOutcome> {
        None
    }
}

/// Put `scoped` where `parent`'s tool protocol stands in an inherited system
/// message. Two lists would disagree about what can be called. A message that
/// does not hold exactly that list gets `scoped` appended instead.
fn rescope_tool_protocol(system: &mut ChatMessage, parent: &str, scoped: &str) {
    for block in &mut system.content {
        let crate::llm::ContentBlock::Text(block) = block else {
            continue;
        };
        let found = block.text.find(parent).filter(|at| {
            // More entries behind it mean this is not the whole list.
            !block.text[at + parent.len()..].starts_with("\n- `")
        });
        if let Some(at) = found {
            block.text.replace_range(at..at + parent.len(), scoped);
            return;
        }
    }
    system
        .content
        .push(crate::llm::ContentBlock::text(format!("\n\n{scoped}")));
}

/// The sub-loop proper: everything [`spawn`] does once it is running, minus
/// the interrupt and the deadline that can end it early.
///
/// Which is to say: the setup, [`turn::run`], and the report. The loop itself
/// is the parent's, see [`super::turn`].
#[allow(clippy::too_many_arguments)]
async fn run_loop(
    run: u64,
    config: &SubagentConfig,
    task: &str,
    options: &SpawnOptions,
    client: &Arc<dyn LlmProvider>,
    registry: &ToolRegistry,
    hooks: &Arc<HookEngine>,
    ctx: &ToolContext,
    steps: Arc<AtomicU32>,
    said: Arc<std::sync::Mutex<String>>,
) -> Result<SubagentResult> {
    let loaded = Config::load().unwrap_or_default();
    let model = options
        .model
        .clone()
        .unwrap_or_else(|| loaded.active().model);
    let mut scoped = scoped_registry(registry, config.tool_scope.as_deref());
    match options.scope {
        RunScope::Full => {}
        RunScope::ReadOnly => scoped = read_only_registry(&scoped),
        RunScope::Inspect => scoped = inspect_registry(&scoped),
    }
    let native_tools = crate::llm::provider::probe_native_tools(client.as_ref(), &model).await;
    if !native_tools {
        // The same gate `Agent::sync_code_mode` applies to a session, applied to
        // a run that has no `Agent` to apply it. A subagent re-probes against
        // its own model and `probe_native_tools` answers `false` on any error,
        // so a `/fork` of a code-mode session could hit a transient probe
        // failure and then have `run_code` written into its system prompt by
        // `render_tool_protocol` below, a multi-line Lua program as a
        // hand-emitted JSON string field, which is the exact outcome
        // `build_tool_registry` exists to prevent.
        scoped.remove(crate::tools::code::RUN_CODE_TOOL_NAME);
    }

    let mut history = match &options.inherited_history {
        // `/fork`: seed from the parent's conversation, then append the
        // side-quest brief. The parent's system prompt (and any mid-session
        // notes) stay at the front; we only add the fork instruction + task.
        Some(parent_history) => {
            let mut history = parent_history.clone();
            // When the parent is on the JSON tool protocol, its tool list
            // becomes this run's, so the fork doesn't advertise tools we
            // stripped (spawn_subagent, exit_plan, …).
            if !native_tools
                && let Some(system) = history.first_mut()
                && system.role == Role::System
            {
                rescope_tool_protocol(
                    system,
                    &prompts::render_tool_protocol(&registry.advertised_specs()),
                    &prompts::render_tool_protocol(&scoped.specs()),
                );
            }
            history.push(ChatMessage::user(format!("{FORK_BRIEF}\n\n{task}")));
            history
        }
        None => {
            let mut system_prompt = config.system_prompt.clone();
            if !native_tools {
                system_prompt.push_str("\n\n");
                system_prompt.push_str(&prompts::render_tool_protocol(&scoped.specs()));
            }
            vec![
                ChatMessage::system(system_prompt),
                ChatMessage::user(task.to_string()),
            ]
        }
    };

    // The subagent reports back to the parent model as one tool result, but its
    // step-by-step activity streams to the surface as run-scoped events so the
    // user can open its pane and watch it work. Nested tools run with
    // `events: None` so they don't double-emit (todos, background tasks) or
    // leak into the parent's transcript; the run's own pair goes out on the
    // [`Sink`] below.
    let progress = ctx.events.clone();
    // Forks keep the parent's todo list (shared work, shared status bar);
    // ordinary subagents get a fresh one so their scratch todos never leak.
    let todos = if options.inherited_history.is_some() {
        Arc::clone(&ctx.todos)
    } else {
        Arc::new(std::sync::Mutex::new(crate::tools::todo::TodoList::new()))
    };
    let ctx = ToolContext {
        todos,
        events: None,
        // The run's tools watch the interrupt the run itself is under and no
        // other. A background run has none, so the parent's Esc (or a flag
        // left raised by its last turn) must not reach its commands.
        cancel: options.cancel.clone(),
        // A child's shell tasks are its own. Sharing the parent's registry
        // is how a backgrounded execute landed in the parent's transcript:
        // the parent drains that registry directly, and `events: None` does
        // not stop it. Nested subagent runs are the same shape, so those
        // stay off the parent's registry too.
        tasks: Arc::new(crate::tools::tasks::TaskRegistry::new()),
        subagents: Arc::new(crate::tools::subagent_tasks::SubagentTaskRegistry::new()),
        // A subagent has no surface to drive; it must never dispatch the
        // parent's slash commands even if the parent's ctx enabled it.
        command_dispatch: CommandDispatch::None,
        // Nor does it have a human. A subagent's `execute` must keep
        // `/dev/null` on fd 0: its prompt would be announced on a stream the
        // parent's composer is not bound to, and the only party in a position
        // to answer it would be the model that asked. `events: None` above
        // already means nothing is announced; this says why, and holds even if
        // a later change starts forwarding a subagent's raw events.
        console: crate::tools::ConsoleAccess::None,
        // Its own mail, and a way to reach whoever started it. A fork shares
        // the parent's task board the way it shares the todo list.
        inbox: options.inbox.clone().unwrap_or_default(),
        parent_inbox: Some(Arc::clone(&ctx.inbox)),
        board: if options.inherited_history.is_some() {
            Arc::clone(&ctx.board)
        } else {
            Arc::default()
        },
        // A child cannot ExitWorktree out from under its parent. Its `cwd` is
        // already the worktree, which is all it needs.
        worktree: Arc::default(),
        handback: Arc::default(),
        ..ctx.clone()
    };
    let handback = Arc::clone(&ctx.handback);
    let _owned = OwnedWork(Arc::clone(&ctx.tasks), Arc::clone(&ctx.subagents));

    let sink = Sink::Run {
        run,
        name: config.name.clone(),
        events: progress.clone(),
        heard: options.heard,
    };
    let mut policy = Policy::sub_run(
        config.max_steps.last_step(),
        model.clone(),
        native_tools,
        loaded
            .reasoning_effort
            .map(|effort| effort.as_str().to_string()),
        // The parent's breaker when it shared one: an outage it already hit is
        // one this run does not have to prove again.
        options.breaker.clone(),
        loaded.retry_base_secs,
        loaded.retry_max_secs,
        loaded.compact_threshold_bytes,
        loaded.max_context_tokens,
        loaded.prune_after_tokens,
    );
    policy.retry_patience = options.patience;
    let run_id = format!("agent-{run}");
    if let Some(extra) = hooks
        .subagent_start(&config.name, &run_id, crate::config::Mode::default(), None)
        .await
    {
        history.push(ChatMessage::user(format!("[subagent_start hook]\n{extra}")));
    }
    let mut host = SubRun {
        client,
        dispatcher: Dispatcher::sub_run(scoped, Arc::clone(hooks)),
        ctx,
        steps: Arc::clone(&steps),
        said: Arc::clone(&said),
        history,
        model,
        agent_name: config.name.clone(),
        run_id,
        hooks: Arc::clone(hooks),
        byte_threshold: loaded.compact_threshold_bytes,
        max_context_tokens: loaded.max_context_tokens,
        backoff: (loaded.retry_base_secs, loaded.retry_max_secs),
        last_prompt: std::sync::Mutex::new(None),
        check_in: options.check_in.clone(),
        provider: options.provider.clone(),
        apart: options.apart,
    };

    let ran = match turn::run(&mut host, &policy, &sink).await {
        Ok(ran) => ran,
        Err(err) => {
            // The count is the one the loop published as it entered each step.
            let steps_used = steps.load(Ordering::Relaxed);
            let err = err.context(RunFailed {
                name: config.name.clone(),
                steps_used,
                partial: partial_report(&said),
            });
            // Close the pane out, or it sits at "running" forever.
            close_pane(&progress, run, steps_used, &format!("{err:#}")).await;
            return Err(err);
        }
    };
    // Unreachable in practice, this run's policy carries no interrupt, because
    // `spawn` races the whole loop against one — but a `spawn` that grows a
    // per-step interrupt later must not silently turn it into a completed run.
    if ran.reason == crate::agent::DoneReason::Stopped {
        close_pane(
            &progress,
            run,
            ran.steps_used,
            &SubagentStop::Cancelled {
                steps_used: ran.steps_used,
            }
            .to_string(),
        )
        .await;
        return Err(anyhow::Error::new(SubagentStop::Cancelled {
            steps_used: ran.steps_used,
        }));
    }

    let completed = ran.reason == crate::agent::DoneReason::Completed;
    let handed_back = handback
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    let output = if let Some(report) = handed_back {
        report
    } else if ran.last_text.trim().is_empty() {
        NO_FINAL_TEXT.to_string()
    } else {
        ran.last_text
    };
    if let Some(events) = &progress {
        super::emit(
            events,
            crate::agent::AgentEvent::SubagentRunDone {
                run,
                completed,
                output: output.clone(),
                steps_used: ran.steps_used,
                error: None,
            },
        )
        .await;
    }

    Ok(SubagentResult {
        name: config.name.clone(),
        output,
        steps_used: ran.steps_used,
        completed,
    })
}

/// `spawn_subagent`, the tool the parent model calls to fan out work.
pub struct SpawnSubagentTool {
    /// Available subagent definitions, by name.
    pub configs: Vec<SubagentConfig>,
    /// Model client shared with the parent loop.
    client: Arc<dyn LlmProvider>,
    /// Parent tool set subagents scope down from. Built without the spawn
    /// tool itself; a run that may nest gets a copy of this tool one level
    /// deeper on top (see [`Self::run_registry`]).
    registry: Arc<ToolRegistry>,
    /// How deep the runs this tool starts sit: 1 for the session's own tool,
    /// one more for each nested copy. Compared with `max_depth`.
    depth: u32,
    /// `subagent_max_depth` from the session's config. `1` (what [`Self::new`]
    /// sets) means runs started here cannot delegate.
    max_depth: u32,
    /// The parent's lifecycle hooks, applied to subagent tool calls too.
    hooks: Arc<HookEngine>,
    /// Tool description, including the roster of available subagents.
    description: String,
    /// The parent's live model and cancel handle (bound via
    /// [`Self::model_handle`] + `Agent::bind_subagent_model`). Unbound, runs
    /// read the configured model and cannot be interrupted.
    binding: SharedActiveModel,
}

/// The first sentence of a subagent description, capped at 90 characters,
/// for the one-line roster.
fn first_clause(description: &str) -> String {
    let line = description.lines().next().unwrap_or("").trim();
    let end = line.find(". ").map(|i| i + 1).unwrap_or(line.len());
    let sentence = &line[..end];
    if sentence.chars().count() <= 90 {
        return sentence.to_string();
    }
    let cut: String = sentence.chars().take(89).collect();
    format!("{}…", cut.trim_end())
}

/// Where a `model` argument to `spawn_subagent` sends the run.
#[derive(Debug, PartialEq)]
enum ModelTarget {
    /// A tag for the parent's own provider.
    Tag(String),
    /// A configured provider (by index into the roster) and the tag to ask it for.
    Provider(usize, String),
}

/// Read a `model` argument against the configured providers.
///
/// `name:tag` and a bare `name` pick a configured provider (the bare name runs
/// its configured model). Anything else is a tag for the parent's provider.
/// The prefix only counts when it names a provider, because Ollama tags like
/// `llama3:8b` carry a colon of their own.
fn resolve_model_spec(spec: &str, providers: &[ProviderConfig]) -> ModelTarget {
    let spec = spec.trim();
    let find = |name: &str| providers.iter().position(|p| p.name == name);
    if let Some((name, tag)) = spec.split_once(':')
        && let Some(idx) = find(name.trim())
    {
        let tag = tag.trim();
        let tag = if tag.is_empty() {
            providers[idx].model.clone()
        } else {
            tag.to_string()
        };
        return ModelTarget::Provider(idx, tag);
    }
    if let Some(idx) = find(spec) {
        return ModelTarget::Provider(idx, providers[idx].model.clone());
    }
    ModelTarget::Tag(spec.to_string())
}

impl SpawnSubagentTool {
    pub fn new(
        configs: Vec<SubagentConfig>,
        client: Arc<dyn LlmProvider>,
        registry: Arc<ToolRegistry>,
        hooks: Arc<HookEngine>,
    ) -> Self {
        let short = crate::agent::token_profile::current().safe();
        let roster = configs
            .iter()
            .map(|c| {
                if short {
                    return format!("\n  - `{}`: {}", c.name, first_clause(&c.description));
                }
                let scope = match &c.tool_scope {
                    None => "all tools".to_string(),
                    Some(names) => names.join(", "),
                };
                format!(
                    "\n  - `{}` — {} (tools: {}; {})",
                    c.name, c.description, scope, c.max_steps
                )
            })
            .collect::<String>();
        let description = format!(
            "Delegate a self-contained sub-task to an isolated subagent. It runs its own \
             loop with a fresh context and scoped tools, then returns one final report — \
             intermediate steps never enter your context.\n\n\
             Pass `background: true` unless you need the report in this same turn: the \
             call returns at once, the user sees the progress, and the report is added to \
             your context when the subagent finishes. With nothing else to do until then, \
             call `subagent_status` with `wait: true`; don't sleep and check. To steer \
             or correct a background run mid-flight, use `subagent_message`. Without \
             `background` the call blocks until the report is back. Don't delegate trivial \
             one-tool actions, work that needs the user mid-flight, or a task you can't \
             fully describe.\n\n\
             `task` is the ONLY context the subagent gets besides its own prompt — goal, \
             paths, constraints, and exactly what to report back. One well-scoped task \
             beats a chain of follow-ups.\n\n\
             Available subagents:{roster}"
        );
        let description = if short {
            format!(
                "{description}\n\nFor one subagent's full description, tools and step budget, \
                 call this with that `subagent` and `task` set to `describe`."
            )
        } else {
            description
        };
        Self {
            configs,
            client,
            registry,
            hooks,
            description,
            binding: Arc::new(SubagentBinding::default()),
            depth: 1,
            max_depth: 1,
        }
    }

    /// Let runs nest up to `max` levels below the session (`subagent_max_depth`).
    #[must_use]
    pub fn with_max_depth(mut self, max: u32) -> Self {
        self.max_depth = max.max(1);
        self
    }

    /// The tool set one run gets: the parent's, plus a spawn tool one level
    /// deeper when `subagent_max_depth` leaves room below it. A read-only or
    /// inspect run never nests, and neither does a run whose own tool list
    /// leaves `spawn_subagent` out. The nested tool inherits the run's model,
    /// interrupt and breaker, so a foreground grandchild dies with its parent's
    /// Esc and does not retry an endpoint the family already gave up on.
    fn run_registry(
        &self,
        config: &SubagentConfig,
        client: &Arc<dyn LlmProvider>,
        options: &SpawnOptions,
    ) -> Arc<ToolRegistry> {
        let Some(nested) = self.nested(config, client, options) else {
            return Arc::clone(&self.registry);
        };
        let mut registry = scoped_registry(&self.registry, None);
        registry.register(Arc::new(nested));
        Arc::new(registry)
    }

    /// The spawn tool one run gets, or `None` when it may not delegate.
    fn nested(
        &self,
        config: &SubagentConfig,
        client: &Arc<dyn LlmProvider>,
        options: &SpawnOptions,
    ) -> Option<Self> {
        let wants = config
            .tool_scope
            .as_ref()
            .is_none_or(|names| names.iter().any(|n| n == SPAWN_SUBAGENT_TOOL_NAME));
        let max = self.max_depth;
        if self.depth >= max || options.scope != RunScope::Full || !wants {
            return None;
        }
        let binding = SubagentBinding::default();
        if let Some(model) = options.model.clone().or_else(|| self.active_model()) {
            binding.set_model(model);
        }
        if let Ok(mut slot) = binding.cancel.write() {
            slot.clone_from(&options.cancel);
        }
        if let Ok(mut slot) = binding.breaker.write() {
            *slot = Some(options.breaker.clone());
        }
        let depth = self.depth + 1;
        let limit = if max == crate::config::UNLIMITED_SUBAGENT_DEPTH {
            ", with no depth limit".to_string()
        } else if max == depth {
            format!(" of {max}, and cannot delegate further")
        } else {
            format!(" of {max} and may delegate {} more level(s)", max - depth)
        };
        Some(Self {
            configs: self.configs.clone(),
            client: Arc::clone(client),
            registry: Arc::clone(&self.registry),
            hooks: Arc::clone(&self.hooks),
            description: format!(
                "{}\n\nYou are yourself a subagent. Runs you start sit at depth \
                 {depth}{limit}. Your background runs are killed when you finish, so wait \
                 for them with subagent_status before your final report.",
                self.description,
            ),
            binding: Arc::new(binding),
            depth,
            max_depth: max,
        })
    }

    /// Handle the parent agent binds (see `Agent::bind_subagent_model`) so
    /// mid-session `/model` switches and user interrupts reach subagent runs.
    /// Unbound, runs fall back to the configured active model and cannot be
    /// cancelled.
    pub fn model_handle(&self) -> SharedActiveModel {
        Arc::clone(&self.binding)
    }

    fn active_model(&self) -> Option<String> {
        self.binding.model()
    }

    /// The client and model a run asked for with `model`, or the parent's
    /// own when it did not ask. The provider comes back when the
    /// run leaves the parent's, in which case it must not share its breaker.
    async fn client_for(
        &self,
        spec: Option<&str>,
    ) -> Result<
        (
            Arc<dyn LlmProvider>,
            Option<String>,
            Option<Arc<ProviderConfig>>,
        ),
        ToolError,
    > {
        let fail = |message: String| ToolError::InvalidArgs {
            tool: SPAWN_SUBAGENT_TOOL_NAME.to_string(),
            message,
        };
        let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok((Arc::clone(&self.client), self.active_model(), None));
        };
        let loaded = Config::load().unwrap_or_default();
        match resolve_model_spec(spec, &loaded.providers) {
            ModelTarget::Tag(tag) => Ok((Arc::clone(&self.client), Some(tag), None)),
            ModelTarget::Provider(idx, tag) => {
                let provider = &loaded.providers[idx];
                if tag.is_empty() {
                    return Err(fail(format!(
                        "provider '{}' has no model configured; pass '{}:<model>'",
                        provider.name, provider.name
                    )));
                }
                provider
                    .prepare(&tag)
                    .await
                    .map_err(|err| fail(format!("provider '{}': {err:#}", provider.name)))?;
                let client = provider
                    .build()
                    .map_err(|err| fail(format!("provider '{}': {err:#}", provider.name)))?;
                Ok((client, Some(tag), Some(Arc::new(provider.clone()))))
            }
        }
    }
}

#[async_trait]
impl Tool for SpawnSubagentTool {
    fn name(&self) -> &str {
        SPAWN_SUBAGENT_TOOL_NAME
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "subagent": { "type": "string", "description": "Name of the subagent to use" },
                "task": { "type": "string", "description": "Self-contained task description with all needed context" },
                "model": {
                    "type": "string",
                    "description": "Optional model for this run. A bare tag (`grok-4.7`) runs on \
                        your current provider; `<provider>:<model>` or a configured provider \
                        name runs on that provider. Omit to use your own model. Pick a cheaper \
                        model for routine work and a stronger one for hard reasoning."
                },
                "background": {
                    "type": "boolean",
                    "description": "true: return at once; the report is added to your \
                        context when the subagent finishes. false or omitted: block until \
                        the report is back."
                }
            },
            "required": ["subagent", "task"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Args {
            subagent: String,
            task: String,
            #[serde(default)]
            model: Option<String>,
            #[serde(default)]
            background: bool,
            /// Injected by the dispatcher while plan mode is on (not
            /// advertised in the schema): the subagent runs read-only.
            #[serde(default)]
            plan_mode: bool,
        }
        let args: Args = serde_json::from_value(args).map_err(|err| ToolError::InvalidArgs {
            tool: SPAWN_SUBAGENT_TOOL_NAME.to_string(),
            message: err.to_string(),
        })?;
        if crate::agent::token_profile::current().safe() && args.task.trim() == "describe" {
            return Ok(
                match self.configs.iter().find(|c| c.name == args.subagent) {
                    Some(c) => ToolOutput::ok(format!(
                        "`{}`: {}\ntools: {}\nmax steps: {}",
                        c.name,
                        c.description,
                        c.tool_scope
                            .as_ref()
                            .map_or_else(|| "all tools".to_string(), |names| names.join(", ")),
                        c.max_steps
                    )),
                    None => ToolOutput::error(format!("no subagent named {:?}", args.subagent)),
                },
            );
        }
        // A foreground run happens *inside* the parent's turn, so Esc must end
        // it; a background one outlives that turn on purpose and is killed
        // through the subagent registry instead. Deciding here rather than in
        // `spawn` is what keeps that distinction visible at the place it is
        // actually made.
        let (client, model, provider) = self.client_for(args.model.as_deref()).await?;
        let options = SpawnOptions {
            model: model.clone(),
            scope: if args.plan_mode {
                RunScope::ReadOnly
            } else {
                RunScope::Full
            },
            cancel: if args.background {
                None
            } else {
                self.binding.cancel()
            },
            // The breaker, unlike the cancel handle, is shared by background
            // runs too: detaching a run from the *turn* is not detaching it
            // from the endpoint, and an outage is an outage whoever noticed.
            // A run on another provider gets its own: that endpoint's outage
            // is not the parent's.
            breaker: if provider.is_some() {
                Default::default()
            } else {
                self.binding.breaker().unwrap_or_default()
            },
            provider,
            ..Default::default()
        };

        let config = self
            .configs
            .iter()
            .find(|c| c.name == args.subagent)
            .ok_or_else(|| ToolError::InvalidArgs {
                tool: SPAWN_SUBAGENT_TOOL_NAME.to_string(),
                message: format!(
                    "unknown subagent '{}'; available: {}",
                    args.subagent,
                    self.configs
                        .iter()
                        .map(|c| c.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            })?;

        let run = next_run_id();

        if args.background {
            let name = config.name.clone();
            let config = config.clone();
            let task = args.task.clone();
            let client = Arc::clone(&client);
            let registry = self.run_registry(&config, &client, &options);
            let hooks = Arc::clone(&self.hooks);
            let fut_ctx = ctx.clone();
            // Reserved before the future is built so the run can be handed the
            // inbox its id is addressed by.
            let id = ctx.subagents.reserve(&name, &args.task);
            let mut fut_options = options.clone();
            fut_options.inbox = ctx.subagents.inbox_of(id);
            fut_options.check_in = ctx.subagents.check_in(id);
            let fut = async move {
                as_run_result(
                    run_owned(
                        run,
                        config,
                        task,
                        fut_options,
                        client,
                        registry,
                        hooks,
                        fut_ctx,
                    )
                    .await,
                )
            };
            // Announce the run *before* attaching the driver, so the pane
            // exists by the time the subagent's first event lands in it.
            if let Some(events) = &ctx.events {
                super::emit(
                    events,
                    crate::agent::AgentEvent::SubagentRunStarted {
                        run,
                        bg: Some(id),
                        name: name.clone(),
                        task: args.task.clone(),
                    },
                )
                .await;
                super::emit(
                    events,
                    crate::agent::AgentEvent::SubagentStarted {
                        id,
                        name: name.clone(),
                        task: args.task.clone(),
                    },
                )
                .await;
            }
            ctx.subagents.attach(id, fut);
            let on = args
                .model
                .as_ref()
                .and(model.as_ref())
                .map(|m| format!(" on {m}"))
                .unwrap_or_default();
            return Ok(ToolOutput::ok(format!(
                "Delegated to subagent '{name}' (#{id}){on}: {}.\nRunning in the background. Its \
                 report is added to your context when it finishes. To wait for it, call \
                 subagent_status with id {id} and wait: true; to steer it, subagent_message.",
                args.task
            )));
        }

        if let Some(events) = &ctx.events {
            super::emit(
                events,
                crate::agent::AgentEvent::SubagentRunStarted {
                    run,
                    bg: None,
                    name: config.name.clone(),
                    task: args.task.clone(),
                },
            )
            .await;
        }

        // The run goes on a task of its own so that Ctrl+B can hand it to the background registry
        // while it works, as it hands a command to the task registry. Dropped, it is aborted.
        let fut = run_owned(
            run,
            config.clone(),
            args.task.clone(),
            options.clone(),
            Arc::clone(&client),
            self.run_registry(config, &client, &options),
            Arc::clone(&self.hooks),
            ctx.clone(),
        );
        let mut running = AbortOnDrop(Some(tokio::spawn(fut)));
        let backgroundable = self.binding.cancel();
        let ended = tokio::select! {
            ended = running.join() => ended,
            () = crate::agent::background_requested(backgroundable.as_ref()) => {
                let id = ctx.subagents.reserve(&config.name, &args.task);
                let moved = running.0.take();
                ctx.subagents.attach(id, async move {
                    match moved {
                        Some(task) => task.await.map_or_else(
                            |_| SubagentRunResult::killed(),
                            as_run_result,
                        ),
                        None => SubagentRunResult::killed(),
                    }
                });
                let moved = if ctx.inbox.urged() {
                    format!(
                        "The user sent a message, so subagent '{}' was moved to the background as \
                         #{id} for you to read it now.",
                        config.name
                    )
                } else {
                    format!(
                        "The user moved subagent '{}' to the background (ctrl+b) as #{id}.",
                        config.name
                    )
                };
                return Ok(ToolOutput::ok(format!(
                    "{moved} Its report is added to your context when it finishes. To wait for \
                     it, call subagent_status with id {id} and wait: true."
                )));
            }
        };
        let result = ended
            .map_err(anyhow::Error::from)
            .and_then(|ran| ran)
            .map_err(|err| match err.downcast_ref::<RunFailed>() {
                Some(failed) if failed.partial.is_some() => anyhow::anyhow!(failure_text(&err)),
                _ => err,
            })
            .map_err(|err| ToolError::Execution {
                tool: SPAWN_SUBAGENT_TOOL_NAME.to_string(),
                source: err,
            })?;

        let summary = format!(
            "Subagent '{}' {} after {} step(s).\n\n{}",
            result.name,
            if result.completed {
                "completed"
            } else {
                "hit its step budget"
            },
            result.steps_used,
            result.output
        );
        Ok(if result.completed {
            ToolOutput::ok(summary)
        } else {
            ToolOutput::error(summary)
        })
    }
}

/// [`spawn`] over what it needs owned, so that the run can go on a task of its own.
#[allow(clippy::too_many_arguments)]
async fn run_owned(
    run: u64,
    config: SubagentConfig,
    task: String,
    options: SpawnOptions,
    client: Arc<dyn LlmProvider>,
    registry: Arc<ToolRegistry>,
    hooks: Arc<HookEngine>,
    ctx: ToolContext,
) -> Result<SubagentResult> {
    spawn(
        run, &config, &task, &options, &client, &registry, &hooks, &ctx,
    )
    .await
}

/// A run's end as the registry keeps it: a failure is a result with its error.
fn as_run_result(ended: Result<SubagentResult>) -> SubagentRunResult {
    match ended {
        Ok(result) => SubagentRunResult {
            completed: result.completed,
            output: result.output,
            steps_used: result.steps_used,
            error: None,
        },
        Err(err) => {
            let steps_used = err
                .downcast_ref::<SubagentStop>()
                .map(|stop| stop.steps_used())
                .or_else(|| err.downcast_ref::<RunFailed>().map(|run| run.steps_used))
                .unwrap_or(0);
            let why = failure_text(&err);
            SubagentRunResult {
                completed: false,
                output: format!("subagent failed: {why}"),
                steps_used,
                error: Some(why),
            }
        }
    }
}

/// A foreground run's task, aborted if the call that waits on it goes away.
struct AbortOnDrop(Option<tokio::task::JoinHandle<Result<SubagentResult>>>);

impl AbortOnDrop {
    async fn join(&mut self) -> Result<Result<SubagentResult>, tokio::task::JoinError> {
        match self.0.as_mut() {
            Some(task) => task.await,
            None => std::future::pending().await,
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use futures_util::stream;

    use super::*;
    use crate::llm::{CacheTokens, ChatChunk, ChatRequest, ChatStream, Image};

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

    /// Provider that replays canned chunk sequences (or scripted failures)
    /// and records the requests it received.
    struct ScriptedProvider {
        responses: Mutex<VecDeque<Vec<ChatChunk>>>,
        requests: Mutex<Vec<ChatRequest>>,
        /// Upcoming chat_stream calls that fail with `fail_status` before the
        /// scripted responses resume; `u32::MAX` fails every call.
        fail: Mutex<u32>,
        fail_status: u16,
        /// `Retry-After` the scripted failures carry, as a real provider
        /// attaches it (under the `ProviderError`, not on it).
        fail_retry_after: Option<std::time::Duration>,
        /// What `supports_native_tools` reports.
        native_tools: bool,
        /// What `context_window` reports, which is what the pressure bands,
        /// and therefore compaction, are measured against.
        window: Option<u32>,
        /// Leading calls that hang forever before the scripted responses
        /// start, so a test can interrupt a run mid-call and still have the
        /// provider answer the *next* one.
        stall: Mutex<u32>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
            Self::build(responses, 0, 0, true)
        }

        fn failing(status: u16) -> Arc<Self> {
            Self::build(Vec::new(), u32::MAX, status, true)
        }

        fn flaky(status: u16, failures: u32, responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
            Self::build(responses, failures, status, true)
        }

        fn without_native_tools(responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
            Self::build(responses, 0, 0, false)
        }

        fn build(
            responses: Vec<Vec<ChatChunk>>,
            fail: u32,
            fail_status: u16,
            native_tools: bool,
        ) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
                fail: Mutex::new(fail),
                fail_status,
                fail_retry_after: None,
                native_tools,
                window: None,
                stall: Mutex::new(0),
            })
        }

        /// Serves `responses` under a provider that reports `window` tokens of
        /// context, which is the only way a sub-run can know it is too full.
        fn windowed(window: u32, responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
            let mut built = Self::build(responses, 0, 0, true);
            Arc::get_mut(&mut built).expect("sole owner").window = Some(window);
            built
        }

        /// Hangs on the first `calls` requests, then serves `responses`.
        fn stalling(calls: u32, responses: Vec<Vec<ChatChunk>>) -> Arc<Self> {
            let built = Self::build(responses, 0, 0, true);
            *built.stall.lock().unwrap() = calls;
            built
        }

        /// Fails `failures` times with `status` **and** a server-stated
        /// `Retry-After`, then serves `responses`.
        fn rate_limited(
            failures: u32,
            retry_after: std::time::Duration,
            responses: Vec<Vec<ChatChunk>>,
        ) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
                fail: Mutex::new(failures),
                fail_status: 429,
                fail_retry_after: Some(retry_after),
                native_tools: true,
                window: None,
                stall: Mutex::new(0),
            })
        }
    }

    #[async_trait]
    impl LlmProvider for ScriptedProvider {
        async fn health(&self) -> Result<()> {
            Ok(())
        }

        async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
            Ok(self.native_tools)
        }

        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        async fn chat_stream(&self, request: ChatRequest) -> Result<ChatStream> {
            self.requests.lock().unwrap().push(request);
            {
                let stall = {
                    let mut stall = self.stall.lock().unwrap();
                    let hang = *stall > 0;
                    *stall = stall.saturating_sub(1);
                    hang
                };
                if stall {
                    // Longer than any test's patience: a stalled run must end
                    // on its own terms, never on the provider relenting.
                    tokio::time::sleep(Duration::from_secs(3_600)).await;
                    unreachable!("the stall outlasts the test");
                }
            }
            {
                let mut fail = self.fail.lock().unwrap();
                if *fail > 0 {
                    if *fail != u32::MAX {
                        *fail -= 1;
                    }
                    return Err(crate::llm::http_error_with_retry_after(
                        self.fail_status,
                        "scripted failure",
                        self.fail_retry_after,
                    ));
                }
            }
            let next = self.responses.lock().unwrap().pop_front();
            let Some(chunks) = next else {
                assert_ne!(self.fail_status, 0, "scripted response available");
                return Err(crate::llm::http_error_with_retry_after(
                    self.fail_status,
                    "scripted failure",
                    None,
                ));
            };
            Ok(futures_util::StreamExt::boxed(stream::iter(
                chunks.into_iter().map(Ok),
            )))
        }

        async fn context_window(&self, _model: &str) -> Option<u32> {
            self.window
        }

        fn label(&self) -> String {
            "scripted:test".to_string()
        }
    }

    fn chunk(content: &str, thinking: bool, done: bool) -> ChatChunk {
        ChatChunk {
            message: Some(ChatMessage::assistant(content)),
            thinking,
            done,
            ..Default::default()
        }
    }

    /// Minimal tool with a configurable access class.
    struct FakeTool {
        name: &'static str,
        access: ToolAccess,
    }

    #[async_trait]
    impl Tool for FakeTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "fake tool for subagent tests"
        }

        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }

        fn access(&self) -> ToolAccess {
            self.access
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::ok("ok"))
        }
    }

    fn worker() -> SubagentConfig {
        builtin_configs()
            .into_iter()
            .next()
            .expect("builtin worker")
    }

    /// A session's spawn tool with `subagent_max_depth = max` over a parent
    /// registry holding one read-only `probe` tool.
    fn spawner_at(tmp: &TempDir, max: u32) -> SpawnSubagentTool {
        let client: Arc<dyn LlmProvider> = ScriptedProvider::new(Vec::new());
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        SpawnSubagentTool::new(vec![worker()], client, Arc::new(parent), test_hooks(tmp))
            .with_max_depth(max)
    }

    /// The description of the spawn tool a run gets, if it gets one.
    fn nested_spawner(tool: &SpawnSubagentTool, options: &SpawnOptions) -> Option<String> {
        let registry = tool.run_registry(&worker(), &tool.client, options);
        let spawn = registry.get(SPAWN_SUBAGENT_TOOL_NAME)?;
        Some(spawn.spec().function.description)
    }

    #[test]
    fn subagents_nest_up_to_the_depth_limit() {
        let tmp = TempDir::new();
        let full = SpawnOptions::default();

        assert_eq!(
            nested_spawner(&spawner_at(&tmp, 1), &full),
            None,
            "depth 1 is the old flat behaviour"
        );
        let unset = SpawnSubagentTool::new(
            vec![worker()],
            ScriptedProvider::new(Vec::new()),
            Arc::new(ToolRegistry::new()),
            test_hooks(&tmp),
        );
        assert_eq!(
            nested_spawner(&unset, &full),
            None,
            "new() alone stays flat"
        );

        let two = nested_spawner(&spawner_at(&tmp, 2), &full).expect("a child may spawn at 2");
        assert!(two.contains("You are yourself a subagent"), "{two}");
        assert!(
            two.contains("depth 2 of 2, and cannot delegate further"),
            "{two}"
        );
        let three = nested_spawner(&spawner_at(&tmp, 3), &full).expect("a child may spawn at 3");
        assert!(
            three.contains("depth 2 of 3 and may delegate 1 more level(s)"),
            "{three}"
        );

        let tool = spawner_at(&tmp, 3);
        let registry = tool.run_registry(&worker(), &tool.client, &full);
        assert!(
            registry.get("probe").is_some(),
            "the nested run keeps the parent's tools"
        );

        let read_only = SpawnOptions {
            scope: RunScope::ReadOnly,
            ..Default::default()
        };
        assert_eq!(
            nested_spawner(&tool, &read_only),
            None,
            "plan-mode runs never delegate"
        );

        let mut scoped = worker();
        scoped.tool_scope = Some(vec!["probe".to_string()]);
        let registry = tool.run_registry(&scoped, &tool.client, &full);
        assert!(
            registry.get(SPAWN_SUBAGENT_TOOL_NAME).is_none(),
            "a tool list without spawn_subagent opts the run out"
        );
    }

    #[test]
    fn an_unlimited_depth_never_runs_out_of_levels() {
        let tmp = TempDir::new();
        let full = SpawnOptions::default();
        let mut tool = spawner_at(&tmp, crate::config::UNLIMITED_SUBAGENT_DEPTH);
        for level in 2..=40 {
            tool = tool
                .nested(&worker(), &tool.client, &full)
                .unwrap_or_else(|| panic!("level {level} may still nest"));
            assert_eq!(tool.depth, level);
        }
        let deep = nested_spawner(&tool, &full).expect("still delegates at 40");
        assert!(deep.contains("depth 41, with no depth limit"), "{deep}");
    }

    #[test]
    fn a_nested_spawner_is_one_level_deeper_on_the_run_model() {
        let tmp = TempDir::new();
        let tool = spawner_at(&tmp, 3);
        let options = SpawnOptions {
            model: Some("child-model".to_string()),
            ..Default::default()
        };
        let child = tool
            .nested(&worker(), &tool.client, &options)
            .expect("depth 1 of 3 may nest");
        assert_eq!((child.depth, child.max_depth), (2, 3));
        assert_eq!(
            child.active_model().as_deref(),
            Some("child-model"),
            "a grandchild defaults to its parent's model"
        );
        let grandchild = child
            .nested(&worker(), &tool.client, &SpawnOptions::default())
            .expect("depth 2 of 3 may nest");
        assert_eq!(grandchild.depth, 3);
        assert!(
            grandchild
                .nested(&worker(), &tool.client, &SpawnOptions::default())
                .is_none(),
            "nothing past the limit"
        );
    }

    #[test]
    fn read_only_registry_keeps_only_read_only_tools() {
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        parent.register(Arc::new(FakeTool {
            name: "mutate",
            access: ToolAccess::Edit,
        }));
        parent.register(Arc::new(FakeTool {
            name: "run",
            access: ToolAccess::Execute,
        }));

        let filtered = read_only_registry(&parent);
        assert!(filtered.get("probe").is_some());
        assert!(filtered.get("mutate").is_none());
        assert!(filtered.get("run").is_none());
        assert_eq!(filtered.len(), 1);
    }

    #[test]
    fn inspect_registry_keeps_the_read_only_tools_and_execute() {
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        parent.register(Arc::new(FakeTool {
            name: "mutate",
            access: ToolAccess::Edit,
        }));
        parent.register(Arc::new(FakeTool {
            name: EXECUTE_TOOL_NAME,
            access: ToolAccess::Execute,
        }));
        parent.register(Arc::new(FakeTool {
            name: "other_side_effect",
            access: ToolAccess::Execute,
        }));

        // A reviewer has to be able to run the request's own check, and must
        // have no tool that rewrites what it is judging.
        let filtered = inspect_registry(&parent);
        assert!(filtered.get("probe").is_some());
        assert!(filtered.get(EXECUTE_TOOL_NAME).is_some());
        assert!(filtered.get("mutate").is_none());
        assert!(filtered.get("other_side_effect").is_none());
        assert_eq!(filtered.len(), 2);
    }

    #[test]
    fn inspect_registry_without_execute_is_just_the_read_only_set() {
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        assert_eq!(inspect_registry(&parent).len(), 1);
    }

    #[test]
    fn scoped_registry_selects_named_tools_and_skips_unknown() {
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        parent.register(Arc::new(FakeTool {
            name: "run",
            access: ToolAccess::Execute,
        }));

        let all = scoped_registry(&parent, None);
        assert_eq!(all.len(), 2);
        let scoped = scoped_registry(&parent, Some(&["probe".to_string(), "missing".to_string()]));
        assert!(scoped.get("probe").is_some());
        assert!(scoped.get("missing").is_none());
        assert_eq!(scoped.len(), 1);
    }

    #[test]
    fn user_configs_shadow_builtins_by_name() {
        let tmp = TempDir::new();
        std::fs::write(
            tmp.0.join("worker.toml"),
            "name = \"worker\"\ndescription = \"custom\"\nsystem_prompt = \"be custom\"\n",
        )
        .unwrap();
        let configs = available_configs(&tmp.0);
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].description, "custom");
    }

    /// The spawn tool reads the parent's live model out of the slot handed to
    /// `Agent::bind_subagent_model`. A surface that builds the tool and drops
    /// the handle strands its subagents on the *configured* model, silently
    /// ignoring `/model`, which is what the TUI did until its registry was
    /// made to hand the handle back.
    #[tokio::test]
    async fn a_bound_model_handle_is_what_subagents_run_on() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![vec![chunk("done", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let tool = SpawnSubagentTool::new(
            vec![worker()],
            Arc::clone(&client),
            Arc::new(ToolRegistry::new()),
            Arc::new(HookEngine::new(Vec::new(), tmp.0.clone(), "test".into())),
        );

        // Nothing bound: the slot is empty and the sub-loop falls back to the
        // configured model.
        assert!(tool.active_model().is_none());

        // Bound, then written through by a `/model` switch.
        let handle = tool.model_handle();
        handle.set_model("switched-model".to_string());

        tool.execute(
            serde_json::json!({ "subagent": worker().name, "task": "report" }),
            &ToolContext::new(&tmp.0),
        )
        .await
        .expect("spawn ok");

        let requests = provider.requests.lock().unwrap();
        assert_eq!(
            requests[0].model, "switched-model",
            "the subagent ran on the parent's switched model, not the configured one"
        );
    }

    fn provider(name: &str, model: &str) -> ProviderConfig {
        ProviderConfig {
            name: name.to_string(),
            model: model.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn model_spec_picks_a_provider_only_when_the_prefix_names_one() {
        let roster = [provider("xai", "grok-4.7"), provider("ollama", "llama3:8b")];
        assert_eq!(
            resolve_model_spec("xai:grok-4.6", &roster),
            ModelTarget::Provider(0, "grok-4.6".into())
        );
        // A bare provider name runs that provider's configured model.
        assert_eq!(
            resolve_model_spec("ollama", &roster),
            ModelTarget::Provider(1, "llama3:8b".into())
        );
        assert_eq!(
            resolve_model_spec(" xai: ", &roster),
            ModelTarget::Provider(0, "grok-4.7".into())
        );
        // An Ollama tag's own colon is not a provider prefix.
        assert_eq!(
            resolve_model_spec("qwen3:32b", &roster),
            ModelTarget::Tag("qwen3:32b".into())
        );
        assert_eq!(
            resolve_model_spec("claude-sonnet-5", &roster),
            ModelTarget::Tag("claude-sonnet-5".into())
        );
    }

    /// A bare `model` tag runs the subagent on the parent's client with that tag,
    /// over whatever the parent itself is on.
    #[tokio::test]
    async fn a_model_argument_overrides_the_parent_model() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![vec![chunk("done", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let tool = SpawnSubagentTool::new(
            vec![worker()],
            Arc::clone(&client),
            Arc::new(ToolRegistry::new()),
            Arc::new(HookEngine::new(Vec::new(), tmp.0.clone(), "test".into())),
        );
        tool.model_handle().set_model("parent-model".to_string());

        tool.execute(
            serde_json::json!({
                "subagent": worker().name,
                "task": "report",
                "model": "cheap-subagent-tag-not-a-provider",
            }),
            &ToolContext::new(&tmp.0),
        )
        .await
        .expect("spawn ok");

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests[0].model, "cheap-subagent-tag-not-a-provider");
    }

    #[tokio::test]
    async fn spawn_skips_thinking_chunks_and_uses_the_model_override() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![vec![
            chunk("secret reasoning", true, false),
            chunk("the actual report", false, true),
        ]]);
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            tmp.0.clone(),
            "test".to_string(),
        ));
        let ctx = ToolContext::new(&tmp.0);
        let client: Arc<dyn LlmProvider> = provider.clone();

        let options = SpawnOptions {
            model: Some("parent-active-model".to_string()),
            scope: RunScope::Full,
            ..Default::default()
        };
        let result = spawn(
            next_run_id(),
            &worker(),
            "report",
            &options,
            &client,
            &ToolRegistry::new(),
            &hooks,
            &ctx,
        )
        .await
        .expect("spawn ok");

        assert!(result.completed);
        assert_eq!(result.output, "the actual report", "thinking never leaks");
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests[0].model, "parent-active-model");
    }

    #[tokio::test]
    async fn images_inside_a_subagent_run_are_persisted_and_announced_on_the_run() {
        // A tool inside a run returns an image: it must reach the subagent's
        // model (following user message), land in the session's image store,
        // and be announced on the run's own events, not lost between panes.
        struct ShotTool;
        #[async_trait]
        impl Tool for ShotTool {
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
                _ctx: &ToolContext,
            ) -> Result<ToolOutput, ToolError> {
                let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
                bytes.extend_from_slice(b"pixels");
                Ok(ToolOutput::ok_with_images(
                    "rendered",
                    vec![Image::from_bytes(&bytes).expect("a PNG")],
                ))
            }
        }

        let tmp = TempDir::new();
        let mut call = ChatMessage::assistant("");
        call.push_tool_call(ToolCall::new("generate_image".to_string(), json!({})));
        let provider = ScriptedProvider::new(vec![
            vec![ChatChunk {
                message: Some(call),
                done: true,
                ..Default::default()
            }],
            vec![chunk("done", false, true)],
        ]);
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            tmp.0.clone(),
            "test".to_string(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0)
            .with_images(Arc::new(crate::agent::images::ImageStore::in_dir(
                tmp.0.join("images"),
            )))
            .with_events(tx);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ShotTool));

        let run = next_run_id();
        let result = spawn(
            run,
            &worker(),
            "make a picture",
            &SpawnOptions::default(),
            &client,
            &registry,
            &hooks,
            &ctx,
        )
        .await
        .expect("spawn ok");
        assert!(result.completed);

        // The image reached the subagent's model on a following user message.
        let second = provider.requests.lock().unwrap()[1].messages.clone();
        let carried = second
            .iter()
            .find(|message| !message.images().is_empty())
            .expect("a message carrying the image");
        assert_eq!(carried.role, crate::llm::Role::User);
        assert_eq!(carried.images()[0].mime, "image/png");

        // And it was announced on this run, with a path on disk.
        let mut announced = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let crate::agent::AgentEvent::SubagentRunImages {
                run: id,
                source,
                images,
            } = event
            {
                assert_eq!(id, run, "scoped to the run that produced it");
                announced.push((source, images));
            }
        }
        assert_eq!(announced.len(), 1);
        assert_eq!(
            announced[0].0,
            crate::agent::ImageSource::Tool("generate_image".to_string())
        );
        assert!(announced[0].1[0].path.is_file(), "written to disk");
    }

    #[tokio::test]
    async fn a_subagents_tokens_bill_the_parent_and_reach_the_surface() {
        let tmp = TempDir::new();
        // Two model calls: one that asks for a tool, then the report. Both
        // report counts, and both have to be accounted for, an ultra turn is
        // N of these runs, and the status bar shows one number.
        //
        // Both also report a cache split, which is the shape that actually
        // occurs: the second call re-sends the first one's prefix, so a
        // subagent's steps are cache hits almost by construction, and `/ultra`
        // multiplies that by the size of its roster. A run whose split never
        // reaches the parent bills that prefix at the full input rate every
        // time.
        let provider = ScriptedProvider::new(vec![
            vec![ChatChunk {
                message: Some(ChatMessage::assistant_turn(
                    "",
                    Vec::new(),
                    vec![ToolCall::new("probe".to_string(), json!({}))],
                )),
                prompt_eval_count: Some(100),
                cache: CacheTokens {
                    read: 0,
                    write: 80,
                    write_1h: 0,
                },
                eval_count: Some(20),
                ..chunk("", false, true)
            }],
            vec![ChatChunk {
                prompt_eval_count: Some(300),
                cache: CacheTokens {
                    read: 240,
                    write: 0,
                    write_1h: 0,
                },
                eval_count: Some(40),
                ..chunk("the report", false, true)
            }],
        ]);
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            tmp.0.clone(),
            "test".to_string(),
        ));
        let usage = Arc::new(crate::llm::usage::UsageTracker::new());
        let (events, mut drain) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0)
            .with_usage(Arc::clone(&usage))
            .with_events(events);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));

        let result = spawn(
            next_run_id(),
            &worker(),
            "report",
            &SpawnOptions::default(),
            &client,
            &registry,
            &hooks,
            &ctx,
        )
        .await
        .expect("spawn ok");
        assert_eq!(result.output, "the report");

        assert_eq!(
            usage.session_totals(),
            (400, 60),
            "the parent paid for both of the subagent's model calls, so both land on its totals \
             (and therefore in /cost)"
        );
        assert_eq!(
            usage.last_prompt_tokens(),
            None,
            "but never on last_prompt: that is the parent's own prompt size, and it decides when \
             to compact"
        );
        assert_eq!(
            usage.session_cache_totals(),
            CacheTokens {
                read: 240,
                write: 80,
                write_1h: 0
            },
            "the cache split is delegated the same way the counts are: it lands on the parent's \
             record, which is where the turn is priced. Without it the 240 cached tokens bill at \
             the full input rate and the saving disappears from the cost column"
        );

        // What that is worth. The second figure is the same turn with the
        // split dropped, which is what this priced before the threading.
        let (prompt, completion) = usage.session_totals();
        let CacheTokens {
            read: cache_read,
            write: cache_write,
            ..
        } = usage.session_cache_totals();
        let inputs = crate::llm::usage::PriceInputs {
            model: "claude-opus-5",
            endpoint: "https://api.anthropic.com",
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            self_hosted: false,
        };
        let billed = crate::llm::usage::estimate_cost(
            crate::llm::usage::TurnTokens {
                prompt,
                completion,
                cache_read,
                cache_write,
                reasoning: 0,
                cache_write_1h: 0,
            },
            &inputs,
        );
        let as_all_fresh = crate::llm::usage::estimate_cost(
            crate::llm::usage::TurnTokens {
                prompt,
                completion,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                cache_write_1h: 0,
            },
            &inputs,
        );
        assert!(
            billed.usd < as_all_fresh.usd,
            "a delegated cache hit has to move the number it is supposed to move: \
             {billed:?} vs {as_all_fresh:?}"
        );

        let mut reported = Vec::new();
        while let Ok(event) = drain.try_recv() {
            if let crate::agent::AgentEvent::Usage {
                prompt_tokens,
                completion_tokens,
                ..
            } = event
            {
                reported.push((prompt_tokens, completion_tokens));
            }
        }
        assert_eq!(
            reported,
            [(100, 20), (300, 40)],
            "one Usage event per model call, so the status bar counts the fan-out it advertises"
        );
    }

    /// A subagent runs the same models through the same providers as its
    /// parent, so it cannot answer a parallel batch in a shape Anthropic
    /// rejects either: all of a turn's results go back on ONE message, and
    /// the images a tool returned ride after the whole batch rather than
    /// between two results.
    #[tokio::test]
    async fn a_subagent_answers_a_parallel_batch_on_one_message() {
        /// First call of the batch, so a per-call image push would land its
        /// user message in the middle of the results.
        struct ShotTool;
        #[async_trait]
        impl Tool for ShotTool {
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
                _ctx: &ToolContext,
            ) -> Result<ToolOutput, ToolError> {
                let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
                bytes.extend_from_slice(b"pixels");
                Ok(ToolOutput::ok_with_images(
                    "rendered",
                    vec![Image::from_bytes(&bytes).expect("a PNG")],
                ))
            }
        }

        let tmp = TempDir::new();
        let mut batch = ChatMessage::assistant("");
        batch.push_tool_call(ToolCall::new("generate_image", json!({})));
        batch.push_tool_call(ToolCall::new("probe", json!({ "n": 2 })));
        let ids: Vec<String> = batch
            .tool_calls()
            .iter()
            .map(|call| call.id.clone())
            .collect();
        let provider = ScriptedProvider::new(vec![
            vec![ChatChunk {
                message: Some(batch),
                ..chunk("", false, true)
            }],
            vec![chunk("the report", false, true)],
        ]);
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            tmp.0.clone(),
            "test".to_string(),
        ));
        let ctx = ToolContext::new(&tmp.0).with_images(Arc::new(
            crate::agent::images::ImageStore::in_dir(tmp.0.join("images")),
        ));
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ShotTool));
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));

        spawn(
            next_run_id(),
            &worker(),
            "draw and probe",
            &SpawnOptions::default(),
            &client,
            &registry,
            &hooks,
            &ctx,
        )
        .await
        .expect("spawn ok");

        // The second request carries the answered batch.
        let second = provider.requests.lock().unwrap()[1].messages.clone();
        let answered = second
            .iter()
            .position(|message| message.role == Role::Tool)
            .expect("the batch was answered");
        assert_eq!(
            second
                .iter()
                .filter(|message| message.role == Role::Tool)
                .count(),
            1,
            "one message answers the whole batch"
        );
        let blocks = second[answered].tool_results();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].tool_use_id, ids[0]);
        assert_eq!(blocks[1].tool_use_id, ids[1]);

        // The images payload follows the batch, never splits it.
        let follow_up = &second[answered + 1];
        assert_eq!(follow_up.role, Role::User);
        assert!(follow_up.text().contains("generate_image"));
        assert_eq!(follow_up.images().len(), 1);
    }

    #[tokio::test]
    async fn spawn_fails_fast_on_permanent_provider_errors() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::failing(401);
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            tmp.0.clone(),
            "test".to_string(),
        ));
        let ctx = ToolContext::new(&tmp.0);
        let client: Arc<dyn LlmProvider> = provider.clone();

        let err = spawn(
            next_run_id(),
            &worker(),
            "report",
            &SpawnOptions::default(),
            &client,
            &ToolRegistry::new(),
            &hooks,
            &ctx,
        )
        .await
        .expect_err("permanent error fails the run");
        assert!(format!("{err:#}").contains("scripted failure"), "{err:#}");
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            1,
            "a 401 is never retried"
        );
    }

    fn test_hooks(tmp: &TempDir) -> Arc<HookEngine> {
        Arc::new(HookEngine::new(Vec::new(), tmp.0.clone(), "test".into()))
    }

    /// A tool that counts how often it was actually dispatched.
    struct CountingTool(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &str {
            "probe"
        }

        fn description(&self) -> &str {
            "counts its dispatches"
        }

        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": { "path": { "type": "string" } } })
        }

        fn access(&self) -> ToolAccess {
            ToolAccess::ReadOnly
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(ToolOutput::ok("ok"))
        }
    }

    #[tokio::test]
    async fn a_truncated_tool_call_is_refused_by_a_subagent_too() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // What a provider emits when the output-token ceiling lands in the
        // middle of the *second* call's arguments: both names made it out,
        // the truncated arguments decoded to `{}`, and the finish reason says
        // why. The parent turn refuses this batch whole; a subagent running
        // the same dispatcher and the same hook pipeline must too, and it
        // must refuse the complete first call along with it, or the model's
        // own message is left half-answered.
        let mut message = ChatMessage::assistant("");
        for _ in 0..2 {
            message.push_tool_call(ToolCall::new("probe".to_string(), json!({})));
        }
        let provider = ScriptedProvider::new(vec![vec![ChatChunk {
            message: Some(message),
            done: true,
            done_reason: Some("length".to_string()),
            ..Default::default()
        }]]);
        let client: Arc<dyn LlmProvider> = provider.clone();

        let tmp = TempDir::new();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(Arc::clone(&dispatches))));
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(tx);
        let run = next_run_id();

        let err = spawn(
            run,
            &worker(),
            "delete the temp files",
            &SpawnOptions::default(),
            &client,
            &registry,
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect_err("a truncated tool call fails the run");
        let chain = format!("{err:#}");
        assert!(chain.contains("output-token limit"), "got: {chain}");
        assert!(chain.contains("probe"), "got: {chain}");

        assert_eq!(
            dispatches.load(Ordering::SeqCst),
            0,
            "neither call in the batch runs with the arguments that survived truncation"
        );
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            1,
            "a truncated reply is not an outage: retrying re-bills the prompt for the same cut"
        );

        // The pane is closed out rather than left at "running" forever.
        let mut done = None;
        while let Ok(event) = rx.try_recv() {
            if let crate::agent::AgentEvent::SubagentRunDone { run: id, error, .. } = event {
                done = Some((id, error));
            }
        }
        let (id, error) = done.expect("the pane is closed out");
        assert_eq!(id, run);
        assert!(
            error
                .expect("error carried on the terminal event")
                .contains("output-token limit")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_subagent_waits_the_server_stated_retry_after() {
        // `/ultra` fans N candidates at one endpoint; on a shared 429 they
        // must not all sleep an identical `retry_base * 2^attempt` and
        // re-storm it in lockstep, ignoring the deadline the endpoint just
        // named. The shipped ladder's first rung is 5s, so a wait past 30s can
        // only have come from the header.
        let tmp = TempDir::new();
        let provider = ScriptedProvider::rate_limited(
            1,
            std::time::Duration::from_secs(30),
            vec![vec![chunk("recovered", false, true)]],
        );
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let ctx = ToolContext::new(&tmp.0);

        let started = tokio::time::Instant::now();
        let result = spawn(
            next_run_id(),
            &worker(),
            "report",
            &SpawnOptions::default(),
            &client,
            &ToolRegistry::new(),
            &hooks,
            &ctx,
        )
        .await
        .expect("the run recovers after honouring the wait");
        let waited = started.elapsed();

        assert!(result.completed);
        assert_eq!(result.output, "recovered");
        assert_eq!(provider.requests.lock().unwrap().len(), 2);
        assert!(
            waited >= std::time::Duration::from_secs(30),
            "the subagent retried before the server's own deadline: {waited:?}"
        );
    }

    /// `done: true` chunk carrying one tool call alongside `content`.
    fn tool_call_chunk(name: &str, content: &str) -> ChatChunk {
        let mut message = ChatMessage::assistant(content);
        message.push_tool_call(ToolCall::new(name.to_string(), json!({})));
        ChatChunk {
            message: Some(message),
            done: true,
            ..Default::default()
        }
    }

    fn tool_call_with(name: &str, arguments: serde_json::Value) -> ChatChunk {
        let mut message = ChatMessage::assistant("");
        message.push_tool_call(ToolCall::new(name.to_string(), arguments));
        ChatChunk {
            message: Some(message),
            done: true,
            ..Default::default()
        }
    }

    #[test]
    fn invalid_manifests_are_skipped_and_the_rest_load() {
        let tmp = TempDir::new();
        std::fs::write(tmp.0.join("bad.toml"), "name = \"broken").unwrap();
        std::fs::write(
            tmp.0.join("good.toml"),
            "name = \"helper\"\ndescription = \"d\"\nsystem_prompt = \"p\"\n",
        )
        .unwrap();
        std::fs::write(tmp.0.join("ignored.txt"), "not toml").unwrap();

        let configs = load_dir(&tmp.0).expect("load ok");
        assert_eq!(configs.len(), 1, "the bad manifest costs itself only");
        assert_eq!(configs[0].name, "helper");
        assert_eq!(
            configs[0].max_steps, DEFAULT_MAX_STEPS,
            "an omitted budget is the default: no ceiling, check-ins instead"
        );
    }

    #[tokio::test]
    async fn unknown_subagent_is_rejected_with_the_roster() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(Vec::new());
        let client: Arc<dyn LlmProvider> = provider.clone();
        let tool = SpawnSubagentTool::new(
            vec![worker()],
            client,
            Arc::new(ToolRegistry::new()),
            test_hooks(&tmp),
        );

        let err = tool
            .execute(
                json!({ "subagent": "nope", "task": "anything" }),
                &ToolContext::new(&tmp.0),
            )
            .await
            .expect_err("unknown name is invalid args");
        let message = err.to_string();
        assert!(message.contains("unknown subagent 'nope'"), "{message}");
        assert!(
            message.contains("worker"),
            "the roster is listed: {message}"
        );
        assert!(
            provider.requests.lock().unwrap().is_empty(),
            "no model call for a bad name"
        );
    }

    #[tokio::test]
    async fn a_run_that_exhausts_its_step_budget_reports_an_error_summary() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![
            vec![tool_call_chunk("probe", "")],
            vec![tool_call_chunk("probe", "still digging")],
        ]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        let mut config = worker();
        config.max_steps = crate::config::StepBudget::new(2);
        let tool =
            SpawnSubagentTool::new(vec![config], client, Arc::new(registry), test_hooks(&tmp));

        let output = tool
            .execute(
                json!({ "subagent": "worker", "task": "dig" }),
                &ToolContext::new(&tmp.0),
            )
            .await
            .expect("tool output");
        assert!(output.is_error, "a budget stop is an error result");
        assert!(
            output.content.contains("hit its step budget"),
            "{}",
            output.content
        );
        assert!(output.content.contains("2 step(s)"), "{}", output.content);
        assert!(
            output.content.contains("still digging"),
            "the last text the subagent produced is the report: {}",
            output.content
        );
    }

    #[tokio::test(start_paused = true)]
    async fn transient_errors_back_off_and_retry_until_the_stream_recovers() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::flaky(429, 2, vec![vec![chunk("recovered", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let ctx = ToolContext::new(&tmp.0);

        let result = spawn(
            next_run_id(),
            &worker(),
            "report",
            &SpawnOptions::default(),
            &client,
            &ToolRegistry::new(),
            &hooks,
            &ctx,
        )
        .await
        .expect("run recovers");
        assert!(result.completed);
        assert_eq!(result.output, "recovered");
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            3,
            "two transient failures, then the success"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_retry_budget_bounds_transient_failures_and_closes_the_pane() {
        use crate::agent::AgentEvent;

        let tmp = TempDir::new();
        let provider = ScriptedProvider::failing(503);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(tx);

        let run = next_run_id();
        let err = spawn(
            run,
            &worker(),
            "report",
            &SpawnOptions::default(),
            &client,
            &ToolRegistry::new(),
            &hooks,
            &ctx,
        )
        .await
        .expect_err("the budget bounds a persistent outage");
        assert!(format!("{err:#}").contains("chat failed"), "{err:#}");
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            (turn::RETRY_ATTEMPTS + 1) as usize,
            "initial attempt plus the retry budget"
        );

        let mut done = None;
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::SubagentRunDone {
                run: id,
                completed,
                error,
                ..
            } = event
            {
                done = Some((id, completed, error));
            }
        }
        let (id, completed, error) = done.expect("the pane is closed out");
        assert_eq!(id, run);
        assert!(!completed);
        assert!(
            error
                .expect("error carried on the terminal event")
                .contains("scripted failure")
        );
    }

    #[tokio::test]
    async fn plan_mode_restricts_a_spawned_run_to_read_only_tools() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![
            vec![tool_call_chunk("mutate", "")],
            vec![chunk("gave up on writing", false, true)],
        ]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        registry.register(Arc::new(FakeTool {
            name: "mutate",
            access: ToolAccess::Edit,
        }));
        let tool =
            SpawnSubagentTool::new(vec![worker()], client, Arc::new(registry), test_hooks(&tmp));

        let output = tool
            .execute(
                json!({ "subagent": "worker", "task": "explore", "plan_mode": true }),
                &ToolContext::new(&tmp.0),
            )
            .await
            .expect("tool output");
        assert!(!output.is_error);

        let requests = provider.requests.lock().unwrap();
        let advertised: Vec<&str> = requests[0]
            .tools
            .iter()
            .map(|spec| spec.function.name.as_str())
            .collect();
        assert_eq!(advertised, ["probe"], "only read-only tools are offered");
        let feedback = requests[1]
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::Tool)
            .expect("tool feedback");
        assert!(
            feedback.text().contains("unknown tool: mutate"),
            "the write tool does not exist inside the run: {}",
            feedback.text()
        );
    }

    #[tokio::test]
    async fn a_run_a_provider_error_ends_keeps_its_steps_and_what_it_said() {
        let tmp = TempDir::new();
        let mut call = chunk("found the bug in parser.rs", false, true);
        if let Some(message) = &mut call.message {
            message.push_tool_call(crate::llm::ToolCall::new("probe", json!({})));
        }
        // One scripted step, then a 400 on the next call.
        let provider = ScriptedProvider::build(vec![vec![call]], 0, 400, true);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));

        let ended = spawn(
            next_run_id(),
            &worker(),
            "look around",
            &SpawnOptions::default(),
            &client,
            &registry,
            &test_hooks(&tmp),
            &ToolContext::new(&tmp.0),
        )
        .await;
        assert!(
            ended
                .as_ref()
                .is_err_and(|err| err.downcast_ref::<crate::llm::ProviderError>().is_some()),
            "the cause is still typed"
        );

        // What a background run files in the registry.
        let result = as_run_result(ended);
        assert_eq!(result.steps_used, 2);
        for text in [result.output, result.error.unwrap_or_default()] {
            assert!(text.contains("chat failed"), "{text}");
            assert!(text.contains("found the bug in parser.rs"), "{text}");
        }
    }

    #[tokio::test]
    async fn a_fork_replaces_the_parents_tool_list_with_its_own() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::without_native_tools(vec![vec![chunk("ok", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        for name in ["probe", "stripped"] {
            registry.register(Arc::new(FakeTool {
                name,
                access: ToolAccess::ReadOnly,
            }));
        }
        let parent = format!(
            "you are wizard\n\n{}\n\nstay terse",
            prompts::render_tool_protocol(&registry.advertised_specs())
        );
        let mut config = worker();
        config.tool_scope = Some(vec!["probe".to_string()]);

        spawn(
            next_run_id(),
            &config,
            "look around",
            &SpawnOptions {
                inherited_history: Some(vec![ChatMessage::system(parent.clone())]),
                ..Default::default()
            },
            &client,
            &registry,
            &test_hooks(&tmp),
            &ToolContext::new(&tmp.0),
        )
        .await
        .expect("spawn ok");

        let system = provider.requests.lock().unwrap()[0].messages[0].text();
        assert_eq!(system.matches("## Available tools").count(), 1, "{system}");
        assert!(!system.contains("`stripped`"), "{system}");
        assert!(system.contains("`probe`"), "{system}");
        assert!(system.ends_with("stay terse"), "the rest stays: {system}");
    }

    #[tokio::test]
    async fn json_protocol_runs_tools_for_models_without_native_calling() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::without_native_tools(vec![
            vec![chunk(r#"{"tool": "probe", "arguments": {}}"#, false, true)],
            vec![chunk("all done", false, true)],
        ]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let ctx = ToolContext::new(&tmp.0);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));

        let result = spawn(
            next_run_id(),
            &worker(),
            "look around",
            &SpawnOptions::default(),
            &client,
            &registry,
            &hooks,
            &ctx,
        )
        .await
        .expect("spawn ok");
        assert!(result.completed);
        assert_eq!(result.output, "all done");
        assert_eq!(result.steps_used, 2);

        let requests = provider.requests.lock().unwrap();
        assert!(requests[0].tools.is_empty(), "no native tool specs sent");
        let system = requests[0].messages[0].text();
        assert!(
            system.contains("do not have native function calling"),
            "the JSON protocol is taught: {system}"
        );
        assert!(
            system.contains("`probe`"),
            "the roster is rendered: {system}"
        );
        let feedback = requests[1]
            .messages
            .last()
            .expect("second request has messages");
        assert_eq!(feedback.role, Role::User, "results ride user messages");
        assert!(
            feedback.text().contains("Tool result for `probe`"),
            "{}",
            feedback.text()
        );
    }

    #[tokio::test]
    async fn a_foreground_run_streams_run_scoped_events_in_order() {
        use crate::agent::AgentEvent;

        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![
            vec![tool_call_chunk("probe", "scouting")],
            vec![chunk("the report", false, true)],
        ]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(tx);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));

        let run = next_run_id();
        let result = spawn(
            run,
            &worker(),
            "scout",
            &SpawnOptions::default(),
            &client,
            &registry,
            &hooks,
            &ctx,
        )
        .await
        .expect("spawn ok");
        assert!(result.completed);
        assert_eq!(result.steps_used, 2);

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        assert_eq!(events.len(), 5, "run-scoped events only: {events:?}");
        assert!(matches!(
            &events[0],
            AgentEvent::SubagentRunText { run: id, text } if *id == run && text == "scouting"
        ));
        assert!(matches!(
            &events[1],
            AgentEvent::SubagentRunToolStarted { run: id, name, .. }
                if *id == run && name == "probe"
        ));
        assert!(matches!(
            &events[2],
            AgentEvent::SubagentRunToolFinished { run: id, name, output }
                if *id == run && name == "probe" && !output.is_error
        ));
        assert!(matches!(
            &events[3],
            AgentEvent::SubagentRunStep { run: id, step: 1 } if *id == run
        ));
        assert!(matches!(
            &events[4],
            AgentEvent::SubagentRunDone { run: id, completed: true, steps_used: 2, error: None, output }
                if *id == run && output == "the report"
        ));
    }

    #[tokio::test]
    async fn spawn_fork_inherits_parent_history_and_strips_nested_spawn() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::new(vec![vec![chunk("forked report", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let ctx = ToolContext::new(&tmp.0);

        // Parent tool set includes spawn_subagent and a normal tool; the fork
        // must keep the normal one and drop spawn.
        let mut parent_registry = ToolRegistry::new();
        parent_registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        parent_registry.register(Arc::new(SpawnSubagentTool::new(
            builtin_configs(),
            Arc::clone(&client),
            Arc::new(ToolRegistry::new()),
            Arc::clone(&hooks),
        )));

        let parent_history = vec![
            ChatMessage::system("you are the parent".to_string()),
            ChatMessage::user("we were discussing auth".to_string()),
            ChatMessage::assistant("right, the login flow"),
        ];

        let result = spawn_fork(
            next_run_id(),
            "summarize the auth discussion",
            parent_history.clone(),
            &SpawnOptions::default(),
            &client,
            &parent_registry,
            &hooks,
            &ctx,
        )
        .await
        .expect("fork ok");
        assert!(result.completed);
        assert_eq!(result.name, FORK_NAME);
        assert_eq!(result.output, "forked report");

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "one model call");
        let messages = &requests[0].messages;
        // Parent system + user + assistant + fork brief.
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].text(), "you are the parent");
        assert!(
            messages[3].text().contains("summarize the auth discussion"),
            "fork brief carries the task: {}",
            messages[3].text()
        );
        assert!(
            messages[3].text().contains("/fork"),
            "fork brief identifies itself: {}",
            messages[3].text()
        );
        // Tools advertised to the fork must exclude spawn_subagent.
        let tool_names: Vec<_> = requests[0]
            .tools
            .iter()
            .map(|t| t.function.name.as_str())
            .collect();
        assert!(
            tool_names.contains(&"probe"),
            "parent tools kept: {tool_names:?}"
        );
        assert!(
            !tool_names.contains(&SPAWN_SUBAGENT_TOOL_NAME),
            "spawn stripped: {tool_names:?}"
        );
    }

    #[test]
    fn fork_registry_strips_the_denylist() {
        let mut parent = ToolRegistry::new();
        parent.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        parent.register(Arc::new(FakeTool {
            name: "run_command",
            access: ToolAccess::Execute,
        }));
        parent.register(Arc::new(FakeTool {
            name: "exit_plan",
            access: ToolAccess::Execute,
        }));
        parent.register(Arc::new(FakeTool {
            name: "interview",
            access: ToolAccess::ReadOnly,
        }));
        parent.register(Arc::new(FakeTool {
            name: SPAWN_SUBAGENT_TOOL_NAME,
            access: ToolAccess::Execute,
        }));

        let scoped = fork_registry(&parent);
        let names: Vec<_> = scoped
            .specs()
            .into_iter()
            .map(|s| s.function.name)
            .collect();
        assert_eq!(names, vec!["probe".to_string()]);
    }

    /// A provider that never answers, so the only thing that can end a run
    /// against it is the run's own interrupt or its deadline.
    struct StallingProvider;

    #[async_trait]
    impl LlmProvider for StallingProvider {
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
            // Longer than any test's patience: a stalled run must die on its
            // own terms, never on the provider relenting.
            tokio::time::sleep(Duration::from_secs(3_600)).await;
            unreachable!("the stall outlasts the test")
        }

        fn label(&self) -> String {
            "stalling:test".to_string()
        }
    }

    /// Every `SubagentRunDone` on `events`, drained without waiting for the
    /// channel to close (the sender is still alive).
    fn done_events(rx: &mut tokio::sync::mpsc::Receiver<crate::agent::AgentEvent>) -> Vec<String> {
        let mut closed = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let crate::agent::AgentEvent::SubagentRunDone { error, .. } = event {
                closed.push(error.unwrap_or_default());
            }
        }
        closed
    }

    /// An interrupt ends a foreground run *while it is inside a model call*,
    /// not at the next step boundary, and closes its pane on the way out.
    /// Before the interrupt lived in `spawn`, Esc reached the parent's turn and
    /// left the subagent it was blocked on running.
    #[tokio::test]
    async fn a_cancelled_run_ends_at_once_and_closes_its_pane() {
        let tmp = TempDir::new();
        let client: Arc<dyn LlmProvider> = Arc::new(StallingProvider);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(tx);
        let cancel = CancelHandle::default();

        let options = SpawnOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let raised = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            raised.cancel();
        });

        let started = std::time::Instant::now();
        let err = spawn(
            next_run_id(),
            &worker(),
            "stall forever",
            &options,
            &client,
            &ToolRegistry::new(),
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect_err("a cancelled run is not a result");

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the interrupt ends the run, not the provider"
        );
        assert!(
            matches!(
                err.downcast_ref::<SubagentStop>(),
                Some(SubagentStop::Cancelled { .. })
            ),
            "and says so in a way a fan-out can tell from a dead candidate: {err:#}"
        );
        assert_eq!(
            done_events(&mut rx),
            vec!["cancelled".to_string()],
            "exactly one terminal event, or the pane is left running"
        );
    }

    /// The deadline is `spawn`'s own, so a caller that passed one does not have
    /// to wrap the call to get it, and the pane is closed out by the same
    /// function that opened everything else on it.
    #[tokio::test]
    async fn a_run_past_its_deadline_is_ended_and_named() {
        let tmp = TempDir::new();
        let client: Arc<dyn LlmProvider> = Arc::new(StallingProvider);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(tx);

        let options = SpawnOptions {
            deadline: Some(Duration::from_millis(50)),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let err = spawn(
            next_run_id(),
            &worker(),
            "stall forever",
            &options,
            &client,
            &ToolRegistry::new(),
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect_err("a run past its deadline is not a result");

        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(
                err.downcast_ref::<SubagentStop>(),
                Some(SubagentStop::DeadlineExceeded { .. })
            ),
            "{err:#}"
        );
        let closed = done_events(&mut rx);
        assert_eq!(closed.len(), 1);
        assert!(closed[0].contains("timed out"), "{}", closed[0]);
    }

    /// A tool that never returns.
    struct HangingTool;

    #[async_trait]
    impl Tool for HangingTool {
        fn name(&self) -> &str {
            "wait"
        }
        fn description(&self) -> &str {
            "Never returns (test tool)."
        }
        fn parameters(&self) -> serde_json::Value {
            json!({ "type": "object", "properties": {} })
        }
        async fn execute(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, ToolError> {
            std::future::pending().await
        }
    }

    /// Ctrl+B: the foreground subagent the turn waits on becomes a background run, the call
    /// returns at once, and the run goes on and reports through the registry.
    #[tokio::test]
    async fn ctrl_b_moves_a_foreground_subagent_to_the_background() {
        let tmp = TempDir::new();
        let ctx = ToolContext::new(&tmp.0);
        let client: Arc<dyn LlmProvider> =
            ScriptedProvider::new(vec![vec![tool_call_chunk("wait", "working on it")]]);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(HangingTool));
        let tool =
            SpawnSubagentTool::new(vec![worker()], client, Arc::new(registry), test_hooks(&tmp));
        let cancel = CancelHandle::default();
        tool.binding
            .bind("m".into(), cancel.clone(), breaker::LlmBreaker::new());

        let press = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.background();
        };
        let (out, ()) = tokio::join!(
            tool.execute(
                json!({ "subagent": worker().name, "task": "find the leak" }),
                &ctx
            ),
            press
        );
        let out = out.expect("the call returns");
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("moved subagent") && out.content.contains("(ctrl+b)"),
            "{}",
            out.content
        );
        assert_eq!(ctx.subagents.pending_count(), 1, "the run keeps going");
        ctx.subagents.kill_all();
    }

    /// A run stopped at its deadline hands back more than "timed out",
    /// however much it had found by then.
    #[tokio::test]
    async fn a_stopped_run_hands_back_the_last_thing_it_reported() {
        let tmp = TempDir::new();
        let ctx = ToolContext::new(&tmp.0);
        let client: Arc<dyn LlmProvider> = ScriptedProvider::new(vec![vec![tool_call_chunk(
            "wait",
            "The leak is in cache.rs; confirming it now.",
        )]]);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(HangingTool));

        let err = spawn(
            next_run_id(),
            &worker(),
            "find the leak",
            &SpawnOptions {
                deadline: Some(Duration::from_millis(300)),
                ..SpawnOptions::default()
            },
            &client,
            &registry,
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect_err("a deadline is a stop");

        assert!(
            matches!(
                err.downcast_ref::<SubagentStop>(),
                Some(SubagentStop::DeadlineExceeded { steps_used: 1, .. })
            ),
            "callers still downcast to the stop: {err:#}"
        );
        let text = format!("{err:#}");
        assert!(text.starts_with("timed out after"), "{text}");
        assert!(text.contains("The leak is in cache.rs"), "{text}");
    }

    /// A background run does not watch the parent turn's Esc. It is stopped
    /// through its registry: `kill` (the `kill_subagent` tool) and `kill_all`,
    /// which is what quitting Wizard and the end of a headless run call. Both
    /// have to take the command the run is in the middle of, and whatever
    /// that command forked.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stopping_a_background_run_stops_the_commands_it_started() {
        for quit in [false, true] {
            let tmp = TempDir::new();
            let ctx = ToolContext::new(&tmp.0);
            let client: Arc<dyn LlmProvider> = ScriptedProvider::new(vec![vec![tool_call_with(
                "execute",
                json!({ "command": "sleep 300 & echo $! > child.pid; wait", "timeout_secs": 600 }),
            )]]);
            let mut tools = ToolRegistry::new();
            tools.register(Arc::new(crate::tools::shell::ExecuteTool));
            let hooks = test_hooks(&tmp);
            let registry = Arc::new(crate::tools::subagent_tasks::SubagentTaskRegistry::new());
            let run_ctx = ctx.clone();
            let id = registry.spawn("worker", "run the build", async move {
                let ran = spawn(
                    next_run_id(),
                    &worker(),
                    "run the build",
                    &SpawnOptions::default(),
                    &client,
                    &tools,
                    &hooks,
                    &run_ctx,
                )
                .await;
                SubagentRunResult {
                    completed: ran.is_ok(),
                    output: String::new(),
                    steps_used: 0,
                    error: None,
                }
            });

            let pid_file = tmp.0.join("child.pid");
            let mut child = None;
            for _ in 0..500 {
                child = std::fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<i32>().ok());
                if child.is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let child = child.expect("the run started its command");
            let running = |pid: i32| {
                std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").starts_with(" Z"))
            };
            assert!(running(child));

            if quit {
                registry.kill_all();
            } else {
                assert!(registry.kill(id));
            }
            for _ in 0..300 {
                if !running(child) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                !running(child),
                "quit={quit}: the forked sleep is still running"
            );
        }
    }

    /// A deadline drops the loop future. The step count has to survive that
    /// drop, or a run that wrote files and then hung reports "0 step(s)".
    #[tokio::test]
    async fn a_deadline_reports_steps_the_dropped_loop_had_entered() {
        let tmp = TempDir::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        let mut ctx = ToolContext::new(&tmp.0);
        ctx.events = Some(tx);

        // Hangs on the first call, after the loop has entered step 1 and
        // published the count. Reporting 0 here would be indistinguishable
        // from a run that never started.
        let provider = ScriptedProvider::stalling(1, Vec::new());
        let client: Arc<dyn LlmProvider> = provider;
        let started = std::time::Instant::now();

        let err = spawn(
            next_run_id(),
            &worker(),
            "hang after entering a step",
            &SpawnOptions {
                deadline: Some(Duration::from_millis(1000)),
                ..SpawnOptions::default()
            },
            &client,
            &ToolRegistry::new(),
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect_err("a deadline is a stop");

        assert!(started.elapsed() < Duration::from_secs(5));
        match err.downcast_ref::<SubagentStop>() {
            Some(SubagentStop::DeadlineExceeded { steps_used: 1, .. }) => {}
            other => panic!("the count has to survive the drop, got {other:?} ({err:#})"),
        }

        let mut saw = false;
        while let Ok(event) = rx.try_recv() {
            if let crate::agent::AgentEvent::SubagentRunDone {
                steps_used, error, ..
            } = event
            {
                assert_eq!(steps_used, 1, "the pane must not say 0 either");
                assert!(error.as_deref().is_some_and(|e| e.contains("timed out")));
                saw = true;
            }
        }
        assert!(saw, "the pane has to close");
    }

    /// A child's background command is the child's, and nothing reads it
    /// once the child has reported. With no time limit on background tasks,
    /// a reviewer's queued build would otherwise run on for the rest of the
    /// session.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_stops_its_background_commands_when_it_ends() {
        let tmp = TempDir::new();
        let ctx = ToolContext::new(&tmp.0);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(crate::tools::shell::ExecuteTool));
        let call = tool_call_with(
            "execute",
            json!({ "command": "echo $$ > child.pid; exec sleep 30", "run_in_background": true }),
        );
        let started = tool_call_with(
            "execute",
            json!({ "command": "until [ -s child.pid ]; do sleep 0.05; done" }),
        );
        let provider = ScriptedProvider::new(vec![
            vec![call],
            vec![started],
            vec![chunk("done", false, true)],
        ]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        spawn(
            next_run_id(),
            &worker(),
            "background a command",
            &SpawnOptions::default(),
            &client,
            &registry,
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect("the child finishes");

        let pid = std::fs::read_to_string(tmp.0.join("child.pid")).expect("the command ran");
        let alive = || {
            std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
                .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").starts_with(" Z"))
        };
        for _ in 0..300 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the child's background command outlived it");
    }

    /// A backgrounded `execute` belongs to the child. The parent drains its
    /// own registry straight into the transcript, so sharing that registry
    /// would make a child's shell task show up there.
    #[tokio::test]
    async fn a_child_shell_task_does_not_land_in_the_parent_registry() {
        let tmp = TempDir::new();
        let ctx = ToolContext::new(&tmp.0);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(crate::tools::shell::ExecuteTool));

        let call = tool_call_with(
            "execute",
            json!({
                "command": "true",
                "run_in_background": true
            }),
        );
        let provider = ScriptedProvider::new(vec![vec![call], vec![chunk("done", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();

        let result = spawn(
            next_run_id(),
            &worker(),
            "background a shell command",
            &SpawnOptions::default(),
            &client,
            &registry,
            &test_hooks(&tmp),
            &ctx,
        )
        .await
        .expect("the child finishes");
        assert!(result.completed, "{}", result.output);

        let leaked = ctx.tasks.list();
        let finished = ctx.tasks.drain_completed();
        assert!(
            leaked.is_empty() && finished.is_empty(),
            "a backgrounded execute must not register on the parent: running {leaked:?}, finished {finished:?}"
        );

        let requests = provider.requests.lock().unwrap();
        let saw_task = requests.iter().any(|req| {
            req.messages.iter().any(|message| {
                message.content.iter().any(|block| match block {
                    crate::llm::ContentBlock::ToolResult(result) => {
                        result.content.contains("Background task")
                    }
                    _ => false,
                })
            })
        });
        assert!(
            saw_task,
            "execute has to have run, or an empty parent registry proves nothing"
        );
    }

    /// A run that outgrows its window compacts, exactly as the parent turn
    /// does, rather than climbing until the provider refuses the prompt.
    ///
    /// This is the case a fifty-step budget makes *likelier*, not rarer:
    /// fifty round trips of tool output is precisely what fills a window, so
    /// the sub-loop shares the parent's compactor to give some of it back.
    #[tokio::test]
    async fn a_sub_run_that_outgrows_its_window_compacts_instead_of_failing() {
        let tmp = TempDir::new();
        // Twenty messages of inherited conversation (`/fork`'s shape), which
        // is a history whose only user message is at index 1, the shape the
        // conversation anchor could never find a cut in.
        let mut inherited = vec![
            ChatMessage::system("you are the parent"),
            ChatMessage::user("the original request"),
        ];
        for step in 0..9 {
            let mut assistant = ChatMessage::assistant(format!("parent step {step}"));
            assistant.push_tool_call(ToolCall::new("probe", json!({})));
            inherited.push(assistant);
            inherited.push(ChatMessage::tool_result("id", "probe", "some tool output"));
        }

        // Step one reports a prompt filling 90% of a 1,000-token window, which
        // is past the auto-compact trigger; the summary lands next; then the
        // report.
        let provider = ScriptedProvider::windowed(
            1_000,
            vec![
                vec![ChatChunk {
                    prompt_eval_count: Some(900),
                    cache: CacheTokens::NONE,
                    ..tool_call_chunk("probe", "still working")
                }],
                vec![chunk("a terse progress note", false, true)],
                vec![chunk("the report", false, true)],
            ],
        );
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
        }));
        let options = SpawnOptions {
            inherited_history: Some(inherited),
            ..Default::default()
        };

        let result = spawn(
            next_run_id(),
            &worker(),
            "carry on",
            &options,
            &client,
            &registry,
            &test_hooks(&tmp),
            &ToolContext::new(&tmp.0),
        )
        .await
        .expect("the run survives its own context");
        assert!(result.completed);
        assert_eq!(result.output, "the report");

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "the step, the summary, the step");
        assert!(
            requests[1].tools.is_empty(),
            "the summarization pass is a bare completion"
        );
        assert!(
            requests[1].messages[1].text().contains("parent step 0"),
            "the span handed to the summarizer is the middle of the history"
        );

        let (before, after) = (&requests[0].messages, &requests[2].messages);
        assert!(
            after.len() < before.len(),
            "the history shrank: {} -> {}",
            before.len(),
            after.len()
        );
        let note = after
            .iter()
            .find(|message| {
                message
                    .text()
                    .contains(crate::agent::COMPACT_SUMMARY_HEADING)
            })
            .expect("the summary replaced the span");
        assert!(note.text().contains("a terse progress note"));
        assert_eq!(
            note.role,
            Role::User,
            "a sub-loop's tail starts on an assistant turn, so a system note would leave the \
             request opening on one — which Anthropic rejects outright"
        );
        assert_eq!(
            after
                .iter()
                .find(|message| message.role != Role::System)
                .map(|message| message.role),
            Some(Role::User),
            "and the request still opens on a user message"
        );
    }

    /// A sub-run whose prompt the provider refuses as too long compacts and
    /// asks again, as a turn does: the recovery is in the loop they share.
    /// The error must not come back to the parent as a failed `spawn_subagent`.
    #[tokio::test]
    async fn a_sub_run_whose_prompt_is_refused_compacts_and_asks_again() {
        let tmp = TempDir::new();
        let mut inherited = vec![
            ChatMessage::system("you are the parent"),
            ChatMessage::user("the original request"),
        ];
        for step in 0..9 {
            let call = ToolCall::new("probe", json!({}));
            let output = format!("output {step} {}", "x".repeat(2_000));
            let result = ChatMessage::tool_result(&call.id, "probe", output);
            let mut assistant = ChatMessage::assistant(format!("parent step {step}"));
            assistant.push_tool_call(call);
            inherited.push(assistant);
            inherited.push(result);
        }
        // The first request is refused with a 413; then the summary, then the
        // report.
        let provider = ScriptedProvider::flaky(
            413,
            1,
            vec![
                vec![chunk("a terse progress note", false, true)],
                vec![chunk("the report", false, true)],
            ],
        );
        let client: Arc<dyn LlmProvider> = provider.clone();
        let options = SpawnOptions {
            inherited_history: Some(inherited),
            ..Default::default()
        };

        let result = spawn(
            next_run_id(),
            &worker(),
            "carry on",
            &options,
            &client,
            &ToolRegistry::new(),
            &test_hooks(&tmp),
            &ToolContext::new(&tmp.0),
        )
        .await
        .expect("a refused prompt is compacted, not handed back as an error");
        assert!(result.completed);
        assert_eq!(result.output, "the report");

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "the refused step, the summary, the step");
        let size = |request: &ChatRequest| crate::llm::estimate_history_tokens(&request.messages);
        assert!(
            size(&requests[2]) < size(&requests[0]) / 2,
            "the retry is half the size or less: {} -> {}",
            size(&requests[0]),
            size(&requests[2])
        );
        assert!(
            requests[2]
                .messages
                .iter()
                .any(|message| message.text().contains("the original request")),
            "and still carries the request"
        );
    }

    /// The breaker a parent shares is the breaker its delegated runs answer
    /// to, so an outage is proved once rather than N times, which is the
    /// difference between a council noticing a dead endpoint and a council
    /// spending N × 7 requests on it.
    #[tokio::test(start_paused = true)]
    async fn a_shared_breaker_ends_a_subagents_run_and_refuses_the_next_one() {
        let tmp = TempDir::new();
        let provider = ScriptedProvider::failing(503);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let hooks = test_hooks(&tmp);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(tx);
        let shared = breaker::LlmBreaker::new();
        let options = SpawnOptions {
            breaker: shared.clone(),
            ..Default::default()
        };
        let registry = ToolRegistry::new();
        // An `async fn` rather than a closure: the future borrows `options`,
        // and a closure has no way to say its return type outlives its own
        // parameter.
        async fn run(
            options: &SpawnOptions,
            client: &Arc<dyn LlmProvider>,
            registry: &ToolRegistry,
            hooks: &Arc<HookEngine>,
            ctx: &ToolContext,
        ) -> Result<SubagentResult> {
            spawn(
                next_run_id(),
                &worker(),
                "report",
                options,
                client,
                registry,
                hooks,
                ctx,
            )
            .await
        }

        // One run's retry budget is seven attempts, which is under the trip
        // threshold: it ends on the provider's own error, as it always did.
        let err = run(&options, &client, &registry, &hooks, &ctx)
            .await
            .expect_err("the outage fails the run");
        assert!(
            !err.is::<breaker::LlmBreakerOpen>(),
            "one run's worth of failures is not yet an outage: {err:#}"
        );
        assert_eq!(provider.requests.lock().unwrap().len(), 7);
        assert!(!shared.is_open());

        // The next run inherits that streak instead of starting a fresh one,
        // so its very first attempt trips the breaker and ends it.
        let err = run(&options, &client, &registry, &hooks, &ctx)
            .await
            .expect_err("the breaker ends the run");
        assert!(err.is::<breaker::LlmBreakerOpen>(), "{err:#}");
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            8,
            "one more attempt, then the trip"
        );

        // And once open it refuses without dialing at all.
        let err = run(&options, &client, &registry, &hooks, &ctx)
            .await
            .expect_err("an open breaker refuses");
        assert!(err.is::<breaker::LlmBreakerOpen>(), "{err:#}");
        assert_eq!(
            provider.requests.lock().unwrap().len(),
            8,
            "a run against an open breaker costs the endpoint nothing"
        );

        // A run without the shared breaker is unaffected: the field is about
        // *whose* breaker, never whether there is one.
        let err = run(&SpawnOptions::default(), &client, &registry, &hooks, &ctx)
            .await
            .expect_err("a fresh breaker still lets the run try");
        assert!(!err.is::<breaker::LlmBreakerOpen>(), "{err:#}");
        assert_eq!(provider.requests.lock().unwrap().len(), 15);

        assert_eq!(
            done_events(&mut rx).len(),
            4,
            "every one of those runs closed its pane, including the two that never dialed"
        );
    }

    /// Interrupting a foreground run ends that run and nothing else: the
    /// parent is free to delegate again on the same tool and the same context,
    /// and the endpoint's breaker has not been told an outage happened.
    ///
    /// The second half is the part worth stating. An interrupt that counted as
    /// a provider failure would mean a user who presses Esc eight times has
    /// taken their own endpoint offline for thirty seconds.
    #[tokio::test]
    async fn a_cancelled_run_leaves_the_parent_free_to_delegate_again() {
        let tmp = TempDir::new();
        // The first call hangs; the second answers. So only the interrupt can
        // end run one, and only a genuinely unwedged parent gets run two.
        let provider = ScriptedProvider::stalling(1, vec![vec![chunk("the report", false, true)]]);
        let client: Arc<dyn LlmProvider> = provider.clone();
        let tool = SpawnSubagentTool::new(
            vec![worker()],
            client,
            Arc::new(ToolRegistry::new()),
            test_hooks(&tmp),
        );
        let ctx = ToolContext::new(&tmp.0);
        let shared = breaker::LlmBreaker::new();

        let cancel = CancelHandle::default();
        let handle = tool.model_handle();
        handle.bind("a-model".to_string(), cancel.clone(), shared.clone());
        let raised = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            raised.cancel();
        });

        let started = std::time::Instant::now();
        let err = tool
            .execute(
                json!({ "subagent": "worker", "task": "stall forever" }),
                &ctx,
            )
            .await
            .expect_err("a cancelled run is not a tool result");
        let ToolError::Execution { source, .. } = &err else {
            panic!("a cancelled run is an execution failure, not bad arguments: {err}");
        };
        assert!(
            matches!(
                source.downcast_ref::<SubagentStop>(),
                Some(SubagentStop::Cancelled { .. })
            ),
            "and the parent can tell an interrupt from a broken run: {source:#}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the interrupt ends the run, not the provider"
        );
        assert_eq!(
            shared.state(),
            breaker::BreakerState::Closed,
            "an interrupt is the user's decision, not the provider's"
        );

        // A new turn arms a fresh handle, exactly as `run_turn` does, and the
        // very next delegation runs to completion through the same tool.
        handle.bind(
            "a-model".to_string(),
            CancelHandle::default(),
            shared.clone(),
        );
        let output = tool
            .execute(json!({ "subagent": "worker", "task": "carry on" }), &ctx)
            .await
            .expect("the parent delegates again");
        assert!(!output.is_error, "{}", output.content);
        assert!(output.content.contains("the report"), "{}", output.content);
    }

    /// The default is a run that *can* be ended: unlimited steps plus no
    /// deadline would be a run nothing in the process could stop.
    #[test]
    fn the_default_run_is_bounded_in_time_not_steps() {
        assert_eq!(SubagentConfig::default_max_steps().cap(), None);
        assert_eq!(SpawnOptions::default().deadline, Some(DEFAULT_DEADLINE));
        assert!(
            SpawnOptions::default().cancel.is_none(),
            "cancellation is opt-in: a backgrounded run outlives the turn that spawned it"
        );
    }
}

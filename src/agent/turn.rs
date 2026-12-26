//! The one step loop, top to bottom: stream a completion, report it, execute
//! the tool calls it made, feed the results back, until the model stops
//! calling tools, or a step cap, the time limit, a circuit breaker or an
//! interrupt ends the run.
//!
//! # One loop, two kinds of run
//!
//! Both things in this process that talk to a model in a cycle run [`run`]: the
//! user's turn ([`Agent::run_turn`]) and every delegated sub-run
//! ([`subagent::spawn`](super::subagent::spawn) — `spawn_subagent`, `/fork`,
//! and each of `/ultra`'s candidates and judges). A second loop would drift
//! from the first: compaction, the circuit breaker, the deadline and
//! interruption would each need fixing twice, and a council fans N sub-runs
//! out per turn.
//!
//! What differs between the two is [`Policy`], data, decided by the caller,
//! read by the loop, and the few operations that need whatever owns the
//! history, which is [`Host`]. Everything else, including the tool-execution
//! block (`Dispatcher::dispatch`), is the same code running twice. A
//! capability a sub-run does not want is a field on the policy set to `false`
//! with the reason written next to it, not a branch missing from a second copy
//! of the body; `steps_do_not_fork` in the tests below is what keeps it that
//! way.
//!
//! Only the loop and its immediate drivers live here. The machinery it calls,
//! prompt assembly, the compactor, the tool registry, usage recording, stays
//! in [`super`] and its siblings.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::agent::dispatch::DispatchOutcome;
use crate::agent::images::ImageStore;
use crate::agent::session::Session;
use crate::ext::hooks::PromptSubmit;
use crate::llm::provider::LlmProvider;
use crate::llm::refusal::is_refusal;
use crate::llm::{
    CONTEXT_PRESSURE_HEADING, CacheTokens, ChatMessage, ChatOptions, ChatRequest, ContentBlock,
    Image, Role, TIME_BUDGET_HEADING, TOOL_IMAGES_PREFIX, ThinkingBlock, ToolCall, ToolResultBlock,
    ToolSpec, TruncatedToolCall, is_length_cutoff,
};
use crate::platform::logging::timing::{self, Kind};
use crate::tools::{ToolContext, ToolOutput};

use super::budget::TimeBudget;
use super::{
    Agent, AgentEvent, DoneReason, EMPTY_COMPLETION_NUDGE, ImageSource, LoopControl, PressureLevel,
    absorb_images, breaker, clear_loop_control, completion_is_empty, context, drafts, emit,
    parse_json_tool_call, read_loop_control, retry, sample, ultra,
};

/// Where a running loop reports what it is doing.
///
/// Two shapes, and they are not interchangeable. A turn's progress *is* the
/// session: the user is watching it stream and the surface renders every
/// character. A sub-run's belongs to its own pane, keyed by a run id, and there
/// may be no pane at all (a background subagent on a surface with no rail),
/// which is why the channel is optional on that arm and mandatory on this one.
///
/// Anything with no run-scoped shape (a finished background task, a retry
/// notice) is a turn event and nothing else. Putting the split here rather than
/// at each call site is what stops N candidates' backoff notices from landing
/// in the transcript of a turn that has not produced a word yet.
#[derive(Debug, Clone)]
pub(crate) enum Sink {
    /// The user's turn: every event goes on the channel the surface reads.
    Turn(mpsc::Sender<AgentEvent>),
    /// One delegated run, named for the log lines it writes instead of the
    /// events it has no shape for.
    Run {
        run: u64,
        name: String,
        events: Option<mpsc::Sender<AgentEvent>>,
        /// Whether its errors and retries are told on `events`, as notices.
        /// Nobody else would say why a run being waited on has gone quiet.
        heard: bool,
    },
    /// One `wizard sample` request: only the reply's deltas and the waits
    /// between attempts have anywhere to go.
    Sample(mpsc::UnboundedSender<sample::Update>),
}

impl Sink {
    /// The channel, when there is one. For the two places that need it
    /// directly: [`absorb_images`], and the context a dispatched tool runs
    /// under.
    pub(crate) fn channel(&self) -> Option<&mpsc::Sender<AgentEvent>> {
        match self {
            Sink::Turn(events) => Some(events),
            Sink::Run { events, .. } => events.as_ref(),
            Sink::Sample(_) => None,
        }
    }

    /// The ladder is about to sit out `delay` because of `err`.
    pub(super) fn retrying(&self, delay: Duration, err: String) {
        if let Sink::Sample(updates) = self {
            let _ = updates.send(sample::Update::Retry {
                in_secs: delay.as_secs_f64(),
                error: err,
            });
        }
    }

    /// Emit a turn event, and report whether anyone is still listening.
    ///
    /// A turn whose receiver is gone has nowhere to put the rest of itself, so
    /// every caller of this treats `false` as the end of the run. A *run* whose
    /// pane is gone is in no such position: its answer travels back to the
    /// parent model as a tool result, which is not on this channel at all, so a
    /// closed pane costs a rendering and never a step.
    async fn emit(&self, event: AgentEvent) -> bool {
        match self {
            Sink::Turn(events) => emit(events, event).await,
            Sink::Run { events, .. } => {
                if let Some(events) = events {
                    emit(events, event).await;
                }
                true
            }
            Sink::Sample(_) => true,
        }
    }

    /// An event only a turn produces (a finished background task, the context
    /// size after a compaction). A run reaches none of these, the policy that
    /// would have to be on for it to try is off, so there is nothing to
    /// translate.
    pub(super) async fn turn_event(&self, event: AgentEvent) -> bool {
        match self {
            Sink::Turn(events) => emit(events, event).await,
            Sink::Run { .. } => true,
            Sink::Sample(updates) => {
                let update = match event {
                    AgentEvent::TextDelta(text) => sample::Update::Text(text),
                    AgentEvent::ThinkingDelta(text) => sample::Update::Thinking(text),
                    _ => return true,
                };
                updates.send(update).is_ok()
            }
        }
    }

    /// One chunk of the model's visible reply, as it arrives.
    async fn text_delta(&self, delta: String) -> bool {
        self.turn_event(AgentEvent::TextDelta(delta)).await
    }

    /// One chunk of the model's reasoning. Surfaced dimmed, never kept.
    async fn thinking_delta(&self, delta: String) -> bool {
        self.turn_event(AgentEvent::ThinkingDelta(delta)).await
    }

    /// The whole visible message a step produced, once it is complete.
    ///
    /// A run's pane gets its text this way rather than as deltas, and the loop
    /// only offers it for a step that went on to call tools. The *final*
    /// message of a run is its report, and that reaches the surface on
    /// `SubagentRunDone` and the parent model as the tool result; streaming it
    /// here as well would render a council's answer twice per candidate. A turn
    /// has already streamed every character of it, so this is where it does
    /// nothing.
    async fn step_text(&self, text: &str) -> bool {
        match self {
            Sink::Turn(_) | Sink::Sample(_) => true,
            Sink::Run { run, .. } => {
                self.emit(AgentEvent::SubagentRunText {
                    run: *run,
                    text: text.to_string(),
                })
                .await
            }
        }
    }

    /// A tool call is about to run.
    pub(crate) async fn tool_started(&self, name: &str, args: &Value) -> bool {
        match self {
            Sink::Sample(_) => true,
            Sink::Turn(_) => {
                self.emit(AgentEvent::ToolStarted {
                    name: name.to_string(),
                    args: args.clone(),
                })
                .await
            }
            Sink::Run { run, .. } => {
                self.emit(AgentEvent::SubagentRunToolStarted {
                    run: *run,
                    name: name.to_string(),
                    args: args.clone(),
                })
                .await
            }
        }
    }

    /// A tool call that policy refused, between its start and its answer.
    /// A sub-run's refusals stay in its own pane: nothing there has a shape
    /// for them.
    pub(crate) async fn tool_denied(&self, name: &str, args: &Value) -> bool {
        self.turn_event(AgentEvent::ToolDenied {
            name: name.to_string(),
            args: args.clone(),
        })
        .await
    }

    /// A tool call answered.
    pub(crate) async fn tool_finished(&self, name: &str, output: &ToolOutput) -> bool {
        match self {
            Sink::Sample(_) => true,
            Sink::Turn(_) => {
                self.emit(AgentEvent::ToolFinished {
                    name: name.to_string(),
                    output: output.clone(),
                })
                .await
            }
            Sink::Run { run, .. } => {
                self.emit(AgentEvent::SubagentRunToolFinished {
                    run: *run,
                    name: name.to_string(),
                    output: output.clone(),
                })
                .await
            }
        }
    }

    /// One step is over.
    async fn step_completed(&self, step: u32) -> bool {
        match self {
            Sink::Sample(_) => true,
            Sink::Turn(_) => self.emit(AgentEvent::StepCompleted { step }).await,
            Sink::Run { run, .. } => {
                self.emit(AgentEvent::SubagentRunStep { run: *run, step })
                    .await
            }
        }
    }

    /// Tokens this call was billed for. A run reports them on the same event a
    /// turn does, they bill the same parent, and the status bar has to add
    /// them up, rather than on a run-scoped one.
    pub(super) async fn usage(
        &self,
        tokens: crate::llm::usage::TurnTokens,
        billed_by: Option<crate::llm::usage::Billing>,
        api_ms: u64,
    ) -> bool {
        let billed_by = billed_by.map(Box::new);
        let reasoning = (tokens.reasoning > 0).then(|| AgentEvent::Reasoning {
            tokens: tokens.reasoning,
            billed_by: billed_by.clone(),
        });
        let heard = self
            .emit(AgentEvent::Usage {
                prompt_tokens: tokens.prompt,
                completion_tokens: tokens.completion,
                cache_read_tokens: tokens.cache_read,
                cache_write_tokens: tokens.cache_write,
                cache_write_1h_tokens: tokens.cache_write_1h,
                billed_by,
                api_ms,
            })
            .await;
        match reasoning {
            Some(reasoning) => self.emit(reasoning).await,
            None => heard,
        }
    }

    /// Something worth telling the user, which for a run is a log line: the
    /// only run-scoped shapes are the ones its pane renders, and a sentence
    /// injected among them would read as something the subagent said.
    pub(crate) async fn notice(&self, text: String) {
        match self {
            Sink::Turn(events) => {
                emit(events, AgentEvent::Notice(text)).await;
            }
            Sink::Run { name, .. } => tracing::info!("subagent '{name}': {text}"),
            Sink::Sample(_) => tracing::info!("sample: {text}"),
        }
    }

    /// Something that went wrong, on the same terms as [`Self::notice`].
    pub(crate) async fn error(&self, text: String) {
        match self {
            Sink::Turn(events) => {
                emit(events, AgentEvent::Error(text)).await;
            }
            Sink::Run {
                name,
                events,
                heard,
                ..
            } => {
                tracing::warn!("subagent '{name}': {text}");
                if let (true, Some(events)) = (heard, events) {
                    emit(events, AgentEvent::Notice(text)).await;
                }
            }
            Sink::Sample(_) => tracing::warn!("sample: {text}"),
        }
    }

    /// Take custody of images this run produced and announce them where they
    /// belong, see [`absorb_images`], which does the keeping; this decides
    /// which event carries the news.
    pub(super) async fn absorb(
        &self,
        images: Vec<Image>,
        store: Option<&Arc<ImageStore>>,
        source: ImageSource,
    ) -> Vec<Image> {
        match self {
            Sink::Sample(_) => {
                absorb_images(images, store, None, |images| AgentEvent::Images {
                    source,
                    images,
                })
                .await
            }
            Sink::Turn(events) => {
                absorb_images(images, store, Some(events), |images| AgentEvent::Images {
                    source,
                    images,
                })
                .await
            }
            Sink::Run { run, events, .. } => {
                let run = *run;
                absorb_images(images, store, events.as_ref(), |images| {
                    AgentEvent::SubagentRunImages {
                        run,
                        source,
                        images,
                    }
                })
                .await
            }
        }
    }
}

/// Everything about a run the loop decides by reading rather than by asking:
/// what bounds it, what it dials, and which of the turn's gates it keeps.
///
/// This is where a sub-run's differences from a turn live, all of them, in one
/// readable place. Each `false` below is a capability declined on purpose and
/// for a reason that is written down beside it, which is the difference
/// between a sub-run that does not honour operator control and a sub-run that
/// *forgot* to, and the whole reason there is a policy here instead of a second
/// copy of the loop with a few blocks missing.
///
/// Deliberately not `Clone`-and-mutate: each constructor spells every field, so
/// a capability added to the loop cannot be silently absent from one of them.
pub(super) struct Policy {
    /// Last step number the loop will run (see
    /// [`StepBudget::last_step`](crate::config::StepBudget::last_step)).
    pub max_steps: u32,
    /// Wall-clock cap, checked between steps and raced against the model
    /// stream.
    pub deadline: Option<Instant>,
    /// The same cap as something to say: the per-step time note, when this run
    /// has a deadline. `None` leaves every request exactly as it was.
    pub time_budget: Option<TimeBudget>,
    /// The interrupt this run observes, between tool calls and inside the
    /// retry ladder's waits.
    pub cancel: Option<super::CancelHandle>,
    /// Model tag every request in this run carries.
    pub model: String,
    /// Whether the model has native tool calling; when it does not, the loop
    /// falls back to the prompt-based JSON protocol on both ends (no tool
    /// specs out, [`parse_json_tool_call`] on the way back, results as prose).
    pub native_tools: bool,
    pub temperature: f32,
    pub reasoning_effort: Option<String>,
    /// Circuit breaker over the endpoint. Shared, so an outage one run proves
    /// is one its siblings do not each have to prove again.
    pub breaker: breaker::LlmBreaker,
    /// Retries allowed per model call after the first attempt; `None` climbs
    /// for as long as the breaker permits.
    pub retry_budget: Option<u32>,
    /// Most backoff a run somebody is waiting on spends on one call before it
    /// gives up. See [`retry::Ladder::patience`].
    pub retry_patience: Option<Duration>,
    /// Whether a tripped endpoint breaker is an outage this run waits out
    /// rather than one it ends on. See [`retry::Ladder::wait_out_outage`].
    pub wait_out_outage: bool,
    /// Whether a reply cut off mid tool call is re-asked once
    /// ([`recover_truncated`]) or ends the run.
    pub recover_truncation: bool,
    pub retry_base_secs: u64,
    pub retry_max_secs: u64,
    /// Serialized-history ceiling the pressure reading falls back to when the
    /// provider names no context window.
    pub byte_threshold: usize,
    /// Cap on the context window this run manages itself against
    /// ([`context::effective_window`]).
    pub max_context_tokens: u32,
    /// Prompt size past which old tool results are shrunk between compactions
    /// (`0` turns it off).
    pub prune_after_tokens: u64,
    /// Whether a full prompt is compacted before the next request
    /// (`autoCompactEnabled`). A reply cut off by an overflow is still compacted.
    pub auto_compact: bool,
    /// Whether background tasks and subagents that finished are drained into
    /// history at the top of each step.
    pub background_drain: bool,
    /// Whether `.wizard/loop-control` is honoured between steps.
    pub operator_control: bool,
    /// Whether the ephemeral context-pressure note rides each completion.
    pub pressure_signal: bool,
    /// Whether the run is told when it reaches its last step. A sub-run's
    /// output is its last text, so one that spends its final step on a tool
    /// call hands its parent a half-sentence instead of an answer.
    pub last_step_notice: bool,
    /// Whether finishing ends the process, and with it every background
    /// command and subagent: a headless run. A reply that finishes over
    /// running work then waits for it (see [`background_news`]).
    pub finish_ends_background: bool,
}

impl Policy {
    /// The user's turn: every gate on.
    pub(super) fn turn(agent: &Agent) -> Self {
        Self {
            // Unlimited by default: the turn runs until the model stops
            // calling tools. Everything else here can still end it.
            max_steps: agent.config.max_steps.last_step(),
            deadline: agent.deadline,
            time_budget: agent.time_budget.clone(),
            cancel: Some(agent.cancel.clone()),
            model: agent.model.clone(),
            native_tools: agent.native_tools,
            temperature: agent.mode.temperature(),
            reasoning_effort: agent
                .config
                .reasoning_effort
                .map(|effort| effort.as_str().to_string()),
            breaker: agent.llm_breaker.clone(),
            // In continuous mode the breaker is the *only* thing that shapes
            // the ladder, which is why the budget is `None` there. The same
            // goes for any other run nobody is watching.
            retry_budget: if let Some(limit) = agent.retry_limit {
                Some(limit)
            } else if agent.config.continuous || agent.unattended {
                None
            } else {
                Some(RETRY_ATTEMPTS)
            },
            // `wizard -p` is a script or a person waiting on one answer. A dead
            // server should fail it in about the time pi takes (three tries,
            // 14s), not in the four minutes the whole ladder adds up to. The
            // other bar retries ten times from 0.5s doubling to 32s, about 2.5
            // minutes, silently. 30s is two or three tries at the shipped 5s
            // base, and `Retry-After` waits are not counted, so a 429 that
            // names its deadline is still waited out.
            retry_patience: agent.retry_patience(),
            // A standing mission outlives any one outage: the breaker's job
            // there is to space the retries out, not to end the run. So does
            // a one-shot run started by a timer or a script, which would
            // otherwise lose hours of work to a seven-minute rate limit. An
            // interactive turn does the opposite, somebody is waiting, and
            // being told the provider is down beats a silent quarter-hour.
            wait_out_outage: agent.config.continuous || agent.unattended,
            // A turn is the last thing that will catch a cutoff: nothing above
            // it is positioned to try again, and in sovereign mode the failure
            // is the end of the run.
            recover_truncation: true,
            retry_base_secs: agent.config.retry_base_secs,
            retry_max_secs: agent.config.retry_max_secs,
            byte_threshold: agent.config.compact_threshold_bytes,
            max_context_tokens: agent.config.max_context_tokens,
            prune_after_tokens: agent.config.prune_after_tokens,
            auto_compact: agent.config.auto_compact,
            background_drain: true,
            operator_control: agent.mode == crate::config::Mode::Sovereign,
            pressure_signal: true,
            last_step_notice: false,
            finish_ends_background: agent.print,
        }
    }

    /// One delegated sub-run, and everything it declines.
    ///
    /// `deadline` and `cancel` are `None` not because a sub-run has neither but
    /// because both are enforced *around* the loop rather than inside it:
    /// [`spawn`](super::subagent::spawn) races the whole thing against them, so
    /// a run parked inside a model call ends at once, where a between-steps
    /// check would not fire until the call returned. Observing them again in
    /// here would only reach the same conclusion a step later.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sub_run(
        max_steps: u32,
        model: String,
        native_tools: bool,
        reasoning_effort: Option<String>,
        breaker: breaker::LlmBreaker,
        retry_base_secs: u64,
        retry_max_secs: u64,
        byte_threshold: usize,
        max_context_tokens: u32,
        prune_after_tokens: u64,
    ) -> Self {
        Self {
            max_steps,
            deadline: None,
            // Declined with the deadline above: a sub-run is raced against its
            // own timeout from the outside, and a clock the parent owns is not
            // a clock this run can act on.
            time_budget: None,
            cancel: None,
            model,
            native_tools,
            // A delegated run is autonomous by construction, whatever the
            // parent's mode is.
            temperature: crate::config::Mode::Sovereign.temperature(),
            reasoning_effort,
            breaker,
            retry_budget: Some(RETRY_ATTEMPTS),
            retry_patience: None,
            // Declined: a sub-run is one tool call of a turn that is itself
            // waiting, and it is raced against a deadline from the outside
            // ([`spawn`](super::subagent::spawn)). Parking it in a cooldown
            // would spend the parent's patience on a call the parent can no
            // longer see; the parent's own next model call is where the outage
            // gets waited out.
            wait_out_outage: false,
            // Declined: a sub-run's failure is not the end of anything.
            // `spawn` hands it back to the parent as the result of the
            // `spawn_subagent` call, and the parent, which has the whole
            // picture, and is where the recovery is on, decides whether to
            // ask again and how. Spending a second full prompt inside each of
            // `/ultra`'s N candidates to work around a cutoff the parent is
            // going to hear about regardless is N times the cost for a
            // judgement somebody better placed is about to make anyway.
            recover_truncation: false,
            retry_base_secs,
            retry_max_secs,
            byte_threshold,
            max_context_tokens,
            prune_after_tokens,
            auto_compact: true,
            // A sub-run has its own task and subagent registries (see
            // `run_loop`), not the parent's, so a drain here cannot steal
            // notifications the parent still has to inject. The child is the
            // only one who should hear about its own shell tasks. The run sink
            // drops the surface event; the note lands in the child's history,
            // not the parent's transcript.
            background_drain: true,
            // Declined: `.wizard/loop-control` is the operator's handle on the
            // session's sovereign run. A `skip` written for the parent would be
            // eaten by whichever of N concurrent sub-runs happened to look
            // first, and the parent would never see it.
            operator_control: false,
            // Declined: the note's whole content is advice to call `compact`,
            // and `compact` is parent-loop only, it is not in a sub-run's
            // scope, and a fork's denylist strips it outright. The compactor
            // still runs on every step (see [`Host::compact`]); what a sub-run
            // does without is being *told* about the pressure it cannot act on.
            pressure_signal: false,
            last_step_notice: true,
            // Declined: a sub-run's background work is its own registry's,
            // and its parent is still there when it finishes.
            finish_ends_background: false,
        }
    }
}

/// Retries allowed after the first attempt at one model call, outside
/// continuous mode.
pub(super) const RETRY_ATTEMPTS: u32 = 6;

/// Backoff a print-mode run spends on one model call before giving up.
pub(super) const PRINT_RETRY_PATIENCE: Duration = Duration::from_secs(30);

/// How long a completion stream may produce *nothing at all* before the loop gives up on
/// it and lets the retry ladder open a fresh one.
///
/// A response body that never ends (a proxy that dropped the connection without a FIN, a
/// load balancer that idled the socket out) makes `stream.next()` neither resolve nor
/// error, and the turn parks there for as long as the process lives. Hosted clients carry a
/// five-minute `read_timeout` (see [`client_read_timeout_for`](crate::llm)); local ones
/// deliberately do not, because a large model prefilling on CPU can be silent for a long
/// time. So this is the only timeout a BYOM run has, one layer up where every provider
/// passes through. Ten minutes: above the cloud timeout and any sane prefill. The timeout
/// is a transport failure, which is transient, so the ladder redials.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// What one model call was billed for.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct StepUsage {
    pub prompt: Option<u64>,
    pub completion: Option<u64>,
    /// How the prompt split between the provider's cache and fresh input. A
    /// subset of `prompt`, so it is carried beside it rather than added to it.
    pub cache: CacheTokens,
    /// How much of `completion` the model spent reasoning. Also a subset, for
    /// the same reason.
    pub reasoning: Option<u64>,
    /// What the provider billed for the call, when it says. See
    /// [`crate::llm::ChatChunk::billed_ticks`].
    pub billed_ticks: Option<u64>,
    /// From the request to the end of the reply.
    pub waited_ms: u64,
}

impl StepUsage {
    /// Whether the backend reported anything at all.
    pub(super) fn reported(&self) -> bool {
        self.prompt.is_some() || self.completion.is_some()
    }

    pub(super) fn tokens(&self) -> crate::llm::usage::TurnTokens {
        crate::llm::usage::TurnTokens {
            prompt: self.prompt.unwrap_or(0),
            completion: self.completion.unwrap_or(0),
            cache_read: self.cache.read,
            cache_write: self.cache.write,
            cache_write_1h: self.cache.write_1h,
            reasoning: self.reasoning.unwrap_or(0),
        }
    }
}

/// Whatever owns the history the loop is running over.
///
/// Every method here is an operation the loop genuinely cannot do for itself,
/// because it needs the owner: a turn persists each message to a session file
/// and a sub-run has none; a turn's compaction note is announced and persisted
/// and a sub-run's is a log line under a different anchor; a turn's tokens are
/// its own and a sub-run's are delegated. Everything a run merely *chooses* is
/// in [`Policy`] instead, which is why this trait has no `bool` on it.
#[async_trait]
pub(super) trait Host: Send {
    /// The endpoint this run dials.
    fn client(&self) -> &Arc<dyn LlmProvider>;

    /// The context tools run in. The loop reads the image store, the task
    /// registries and the project root off it.
    fn ctx(&self) -> &ToolContext;

    /// Tool specs advertised on each request (empty under the JSON protocol,
    /// the loop applies that rule, not the host).
    fn tool_specs(&self) -> Vec<ToolSpec>;

    fn history(&self) -> &[ChatMessage];

    /// The history for in-memory edits that must never be persisted: the
    /// pressure note and the empty-completion nudge, both pushed and popped
    /// within one step, and the shrinking of old tool results, which changes
    /// what is sent and never what was recorded (the session file is
    /// append-only and still holds every result whole).
    fn history_mut(&mut self) -> &mut Vec<ChatMessage>;

    /// Append a message that is part of the record.
    fn push(&mut self, message: ChatMessage);

    /// The file [`Host::push`] writes to, for a reply that is dropped with the turn.
    fn record(&self) -> Option<&Session> {
        None
    }

    /// The last prompt size the backend *reported*, which is what decides when
    /// this run compacts.
    fn last_prompt(&self) -> Option<u64>;

    /// Account for one model call. Takes `&self` because it is called from
    /// inside the retry ladder, which bills an attempt before judging it.
    /// `model` is the one the reply names, when it does.
    async fn record_usage(&self, usage: &StepUsage, model: Option<String>, sink: &Sink);

    /// Cut the history down, unconditionally, the loop has already decided
    /// that it is time. The anchor, the note, and who is told all belong to
    /// the owner (see [`context::Anchor`]). `refused` is the estimated size of
    /// a prompt the provider just refused as too long
    /// ([`context::Pass::refused`]).
    async fn compact(&mut self, sink: &Sink, refused: Option<u64>);

    /// Run one tool call through `Dispatcher::dispatch`, the same pipeline
    /// for both hosts, under the [`Pipeline`](crate::agent::dispatch) each was built
    /// with.
    async fn dispatch(&mut self, call: &ToolCall, sink: &Sink) -> DispatchOutcome;

    /// The calls of one model response are about to be dispatched. The
    /// failure breaker counts a tool once per response.
    fn begin_step(&mut self) {}

    /// The window this step was measured against.
    fn note_window(&self, _window: Option<u32>) {}

    /// The model finished and the run is about to end. A `Stop` hook may ask
    /// for more: `Some(feedback)` becomes the next instruction.
    async fn stop_feedback(
        &mut self,
        _last_text: &str,
        _stop_hook_active: bool,
        _sink: &Sink,
    ) -> Option<String> {
        None
    }

    /// Every call of one model response has resolved. `PostToolBatch` hooks
    /// may add context for the next request or end the turn.
    async fn batch_resolved(
        &mut self,
        _calls: &[ToolCall],
        _results: &[ToolResultBlock],
        _sink: &Sink,
    ) -> Option<crate::ext::hooks::lifecycle::BatchVerdict> {
        None
    }

    /// A call the owner answers itself instead of dispatching, or `None` to
    /// dispatch it. Exactly one tool needs this: `compact`, which mutates the
    /// history the loop is standing on.
    async fn intercept(&mut self, call: &ToolCall, sink: &Sink) -> Option<CallOutcome>;

    /// Publish the step the loop just entered.
    ///
    /// A sub-run writes a counter that outlives the future, so a deadline or
    /// an interrupt can still say how far the run got after the future is
    /// dropped. A turn has no such caller; the default does nothing.
    fn note_step(&self, _step: u32) {}

    /// Which model answered this step in place of the one asked for, if one
    /// did. A turn passes a change on to its surface.
    async fn note_served_by(&mut self, _model: Option<String>, _sink: &Sink) {}

    /// Publish what the model just said on its way to calling a tool, for the
    /// same reason: a stopped sub-run can still hand back what it had found.
    fn note_text(&self, _text: &str) {}
}

/// Claude Code's `StopFailure` matcher value for an error message.
fn stop_failure_kind(detail: &str) -> &'static str {
    let lower = detail.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if has(&["429", "rate limit", "rate_limit", "too many requests"]) {
        "rate_limit"
    } else if has(&["overloaded", "529"]) {
        "overloaded"
    } else if has(&[
        "401",
        "403",
        "unauthorized",
        "authentication",
        "invalid api key",
    ]) {
        "authentication_failed"
    } else if has(&["billing", "quota", "insufficient", "spending limit", "402"]) {
        "billing_error"
    } else if has(&["context length", "context window", "too long", "400"]) {
        "invalid_request"
    } else if has(&["404", "model not found", "unknown model"]) {
        "model_not_found"
    } else if has(&["500", "502", "503", "504", "server error"]) {
        "server_error"
    } else {
        "unknown"
    }
}

/// What [`run`] produced.
pub(super) struct Ran {
    pub reason: DoneReason,
    /// Steps actually taken, which a sub-run reports to its parent.
    pub steps_used: u32,
    /// The last visible text the model produced, which is a sub-run's report.
    /// A turn's has already been streamed and persisted.
    pub last_text: String,
}

impl Ran {
    fn ended(reason: DoneReason, steps_used: u32, last_text: String) -> Self {
        Self {
            reason,
            steps_used,
            last_text,
        }
    }
}

const PROMISE_NUDGE: &str = "You stopped on what you are about to do, not on a result. Nobody \
    is watching to say go on. Do it now, or if the work is finished, say what was done.";

/// Opens the note a reply that finishes over running work gets first.
const STILL_RUNNING_PREFIX: &str = "Still running in the background: ";

/// The background commands and subagents still running, one line each.
fn running_work(ctx: &ToolContext) -> Vec<String> {
    let mut running: Vec<String> = ctx
        .tasks
        .list()
        .into_iter()
        .filter(|task| !task.status.is_finished())
        .map(|task| format!("task #{} `{}`", task.id, task.command))
        .collect();
    running.extend(
        ctx.subagents
            .list()
            .into_iter()
            .filter(|run| run.result.is_none())
            .map(|run| format!("subagent #{} ({})", run.id, run.name)),
    );
    running
}

/// Sleep until background work has something for the model: a command or
/// subagent finished, a monitor printed, or the user wrote. The next step's
/// drain hands it over.
async fn background_news(ctx: &ToolContext) {
    loop {
        let tasks = ctx.tasks.changed();
        let subagents = ctx.subagents.changed();
        tokio::pin!(tasks, subagents);
        tasks.as_mut().enable();
        subagents.as_mut().enable();
        if ctx.tasks.has_news() || ctx.subagents.has_news() {
            return;
        }
        tokio::select! {
            // a command that only started is nothing to wake for
            () = tasks => if !ctx.tasks.any_running() {
                return;
            },
            () = subagents => return,
            () = ctx.inbox.user_wrote() => return,
        }
    }
}

/// What the model reads for a call the interrupt kept from starting.
pub const NOT_RUN_INTERRUPTED: &str = "(not executed — interrupted by user)";

/// What the model reads for a call never started, and what the screen says.
pub(super) const INTERRUPTED_SKIP: [&str; 2] = [NOT_RUN_INTERRUPTED, "not run: interrupted"];
const ENDED_SKIP: [&str; 2] = [
    "(not executed — turn ended early)",
    "not run: the turn ended",
];
const CUT_IN_SHOWN: &str = "not run: your message went first";

/// Whether a failed result says the user's interrupt, or the end of the run, cut the call off
/// rather than that it went wrong. Built from the texts those are written with, so a live call
/// and a replayed one say the same.
pub fn cut_off(tool: &str, content: &str) -> bool {
    let content = content.strip_prefix("Error: ").unwrap_or(content);
    let stopped_run = || {
        let stopped = super::subagent::SubagentStop::Cancelled { steps_used: 0 };
        content
            .strip_prefix(&format!("tool '{tool}' failed: {stopped}"))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
    };
    INTERRUPTED_SKIP.contains(&content)
        || content == super::session::INTERRUPTED_TOOL_RESULT
        || content.starts_with(&format!(
            "tool '{tool}' failed: {}",
            crate::tools::shell::INTERRUPTED
        ))
        || (tool == "spawn_subagent" && stopped_run())
}

/// A stored call result as it read while the turn ran, for a surface replaying
/// the conversation.
pub fn shown_result(content: &str, failed: bool) -> &str {
    if !failed {
        return content;
    }
    for [told, shown] in [INTERRUPTED_SKIP, ENDED_SKIP, [CUT_IN_RESULT, CUT_IN_SHOWN]] {
        if content.strip_prefix("Error: ").unwrap_or(content) == told {
            return shown;
        }
    }
    match content.strip_prefix("Error: ") {
        Some(rest) if super::permissions::denial(rest).is_some() => rest,
        _ => content,
    }
}

/// The result of a call left unstarted because the user cut in.
const CUT_IN_RESULT: &str = "(not executed: the user sent a message and asked for it to be read \
    now; call this again if it is still wanted)";

const SKIP_NOTICE: &str = "Operator control: skip the current sub-task and move on to the next \
    part of the task.";

/// Opens the user message a `Stop` hook's feedback rides on.
const STOP_HOOK_PREFIX: &str = "Stop hook feedback: ";

/// Opens each tool result under the JSON tool protocol ([`tool_feedback`]).
const TOOL_RESULT_PREFIX: &str = "Tool result for `";

/// Whether `text`, found on a user-role message, is something this loop wrote
/// rather than something the user said: a nudge, or tool output riding the
/// user role. Compaction repeats the user's words in its note
/// ([`context::compact`]) and must not take these for them.
pub(super) fn is_loop_text(text: &str) -> bool {
    [
        PROMISE_NUDGE,
        CUT_OFF_NUDGE,
        NO_CALL_NUDGE,
        LAST_STEP_NOTICE,
        SKIP_NOTICE,
    ]
    .contains(&text)
        || [
            STOP_HOOK_PREFIX,
            TOOL_RESULT_PREFIX,
            TOOL_IMAGES_PREFIX,
            STILL_RUNNING_PREFIX,
            super::session::INTERRUPTED_REPLY,
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

/// Times one turn is told to go on after stopping on a promise.
const PROMISE_NUDGE_LIMIT: u32 = 3;

/// Whether a reply's last sentence announces work instead of reporting it.
fn ends_on_a_promise(reply: &str) -> bool {
    let last = reply.lines().rev().find(|line| !line.trim().is_empty());
    let Some(last) = last else { return false };
    let last = last.trim().to_ascii_lowercase().replace('\u{2019}', "'");
    let last = last.rsplit(". ").next().unwrap_or(&last).trim_start();
    [
        "i'll ",
        "i will ",
        "i'm going to ",
        "i am going to ",
        "let me ",
        "next, i'll ",
        "next i'll ",
        "now i'll ",
    ]
    .iter()
    .any(|opening| last.starts_with(opening))
}

const CUT_OFF_NUDGE: &str = "Your reply hit the output-token limit and was cut off. Go on \
    from where it stopped without repeating it. If it stopped inside a tool call, send that call \
    again whole.";

const NO_CALL_NUDGE: &str = "Your reply ended to call a tool, but no tool call arrived, so \
    nothing ran. Send the call again.";

/// Times one turn is told to go on after a reply that stopped unfinished.
const CONTINUE_LIMIT: u32 = 3;

/// The nudge for a reply with no tool call whose finish reason says it was not
/// done: cut off at the output ceiling, or stopped to call a tool that never
/// arrived. A context overflow is left out, since asking again sends the same
/// history that did not fit.
fn unfinished_nudge(done_reason: Option<&str>) -> Option<&'static str> {
    let reason = done_reason?;
    if is_length_cutoff(reason) && !crate::llm::is_context_overflow(reason) {
        return Some(CUT_OFF_NUDGE);
    }
    matches!(
        reason.trim().to_ascii_lowercase().as_str(),
        "tool_calls" | "tool_use"
    )
    .then_some(NO_CALL_NUDGE)
}

/// Times one step re-asks after an empty completion. With one, a second empty
/// reply in a row ended the turn, and a headless run with it.
const EMPTY_RETRY_LIMIT: u32 = 3;

const LAST_STEP_NOTICE: &str = "This is your last step. Do not call a tool. Reply now with \
    your final answer, in the format you were asked for, from what you have already found.";

/// **The loop.** Stream a completion, report it, run the tool calls it made,
/// feed the results back, repeat.
///
/// There is exactly one of these in the tree and the test
/// `steps_do_not_fork` fails if a second appears. See the module header for
/// why that matters more than it sounds like it should.
pub(super) async fn run(host: &mut impl Host, policy: &Policy, sink: &Sink) -> Result<Ran> {
    let mut steps_used = 0;
    let mut last_text = String::new();
    let mut promise_nudges = 0;
    let mut continuations = 0;
    let mut stop_continuations = 0u32;
    let mut background_noted = false;

    for step in 1..=policy.max_steps {
        steps_used = step;
        host.note_step(step);

        // Surface background work that finished since the last step.
        if policy.background_drain {
            drain_background(host, sink).await;
        }
        if let Some(deadline) = policy.deadline
            && Instant::now() >= deadline
        {
            return Ok(Ran::ended(DoneReason::TimeLimit, steps_used, last_text));
        }
        if policy.operator_control
            && let Some(reason) = honor_loop_control(host, policy).await
        {
            return Ok(Ran::ended(reason, steps_used, last_text));
        }
        if policy.last_step_notice && step == policy.max_steps && step > 1 {
            host.push(ChatMessage::user(LAST_STEP_NOTICE));
        }

        // One reading of how full the next call's prompt is, and both things
        // that are done about it. Taken before the request rather than after
        // the step, so a reading from the previous call is acted on before the
        // next one is billed, and so a `/fork` that inherited an already-full
        // parent history is cut before it sends anything.
        let mut reading = measure(host, policy).await;
        if reading.level == PressureLevel::Critical && policy.auto_compact {
            host.compact(sink, None).await;
            reading = measure(host, policy).await;
        } else if policy.prune_after_tokens > 0 && reading.tokens >= policy.prune_after_tokens {
            // Long before the window is full, and for free: the oldest tool
            // results stop being sent whole. A compaction pass does this too,
            // but it waits for a trigger a working session mostly never
            // reaches, and every `cargo test` run and file read would
            // otherwise ride along in the prompt whole. This
            // rewrites nothing unless it reclaims enough to pay for the cached
            // prefix it costs, so a step with nothing worth cutting is a scan
            // and no change at all.
            context::shrink_old_results(
                host.history_mut(),
                context::KEEP_WHOLE_RESULTS,
                context::MIN_RECLAIM_CHARS,
            );
        }
        let notes = attach_notes(host, policy, &reading);

        let completion = completion(host, policy, sink).await;
        detach_notes(host, notes);
        let completion = match completion {
            Err(err) if crate::llm::error_is_context_overflow(&err) => {
                recover_overflow(host, policy, sink, err).await
            }
            other => other,
        };

        let streamed = match completion {
            Ok(retry::Climbed::Cancelled(partial)) => {
                keep_interrupted(host, partial);
                return Ok(Ran::ended(cancelled_reason(policy), steps_used, last_text));
            }
            Ok(retry::Climbed::Done(streamed)) => streamed,
            // A reply cut off mid tool call: recover once rather than ending
            // the run, where the policy says this run is the one that catches
            // it. See [`recover_truncated`].
            Err(err) => {
                let truncated = match err.downcast::<TruncatedToolCall>() {
                    Ok(truncated) if policy.recover_truncation => truncated,
                    // A run whose parent will catch this, and every other
                    // error, come back out as they arrived.
                    Ok(truncated) => return Err(truncated.into()),
                    Err(err) => return Err(err),
                };
                match recover_truncated(host, policy, sink, &truncated).await? {
                    retry::Climbed::Done(retried) => retried,
                    retry::Climbed::Cancelled(partial) => {
                        keep_interrupted(host, partial);
                        return Ok(Ran::ended(cancelled_reason(policy), steps_used, last_text));
                    }
                }
            }
        };

        // Some reasoning models (xAI grok-4.3 after tool results) emit only
        // reasoning and stop, leaving the visible message empty. Nudge up to
        // EMPTY_RETRY_LIMIT times; if it stays empty, say so rather than
        // ending silently. A reply that produced an image but no text is not
        // empty: it said what it had to say in pixels.
        let mut streamed = streamed;
        let mut empty_retries = 0;
        while empty_retries < EMPTY_RETRY_LIMIT
            && streamed.images.is_empty()
            && completion_is_empty(&streamed.content, &streamed.tool_calls)
            // Asked again, a flagged request is only flagged again.
            && !is_refusal(streamed.done_reason.as_deref())
        {
            empty_retries += 1;
            match nudge_once(host, policy, sink).await? {
                retry::Climbed::Done(retried) => streamed = retried,
                retry::Climbed::Cancelled(partial) => {
                    keep_interrupted(host, partial);
                    return Ok(Ran::ended(cancelled_reason(policy), steps_used, last_text));
                }
            }
        }

        host.note_served_by(streamed.served_by.take(), sink).await;

        let Streamed {
            content,
            mut tool_calls,
            images,
            reasoning,
            done_reason,
            ..
        } = streamed;
        if images.is_empty() && completion_is_empty(&content, &tool_calls) {
            // A sub-run that ends on nothing is reported to its parent as
            // having no final text. A turn has nobody above it to say so, and
            // "Completed" here would make a headless run exit 0 on no answer.
            if matches!(sink, Sink::Turn(_)) {
                if is_refusal(done_reason.as_deref()) {
                    anyhow::bail!(
                        "the model declined the request; rephrase it or switch with /model"
                    );
                }
                anyhow::bail!(
                    "the model returned an empty response {} times in a row",
                    EMPTY_RETRY_LIMIT + 1
                );
            }
            sink.error("model returned an empty response".to_string())
                .await;
            return Ok(Ran::ended(DoneReason::Completed, steps_used, last_text));
        }

        // Long code blocks the model wrote out while thinking, scanned before
        // the reasoning is folded into the assistant message below. Which of
        // them are worth saving is not known until the step's calls are (see
        // `save_drafts`); this is only the scan, and on a step with no fenced
        // block in it that is one pass over text already in hand.
        let drafted = if host.ctx().drafts.is_some() {
            drafts::blocks(
                reasoning
                    .iter()
                    .map(|block| block.thinking.as_str())
                    .chain(std::iter::once(content.as_str())),
            )
        } else {
            Vec::new()
        };

        // Images the model generated: persisted and announced before the
        // assistant message lands, so what history carries is exactly what the
        // surfaces were told about.
        let images = sink
            .absorb(images, host.ctx().images.as_ref(), ImageSource::Assistant)
            .await;

        host.push(assistant_message(
            content.clone(),
            images,
            tool_calls.clone(),
            reasoning,
        ));

        // A call written out as JSON is not something the model said, so only
        // the prose in front of it goes on to a pane or a report.
        let content = if !policy.native_tools
            && tool_calls.is_empty()
            && let Some(call) = parse_json_tool_call(&content)
        {
            tool_calls.push(call);
            CallGate::default().push(&content)
        } else {
            content
        };

        if tool_calls.is_empty() {
            sink.turn_event(AgentEvent::ReplyEnded).await;
            if policy.operator_control
                && continuations < CONTINUE_LIMIT
                && let Some(nudge) = unfinished_nudge(done_reason.as_deref())
            {
                continuations += 1;
                host.push(ChatMessage::user(nudge));
                continue;
            }
            // Finishing ends a headless run and kills its background work. The
            // first time a reply finishes over running work it is told so,
            // because a server started as a task would die with the run (Grok
            // Build waits on those and fails). Finishing over it again is a
            // wait: sleep until it has news and hand that to the model, as
            // `claude -p` does, instead of having the model poll.
            if policy.finish_ends_background {
                let running = running_work(host.ctx());
                if !running.is_empty() && !background_noted {
                    background_noted = true;
                    host.push(ChatMessage::user(format!(
                        "{STILL_RUNNING_PREFIX}{}. To wait for them, finish your reply again: \
                         the run sleeps until one ends and wakes you with its result, so do \
                         not poll. Stop what you do not need with task_kill. A server or \
                         anything else that must outlive the run dies with it unless it is \
                         started with `nohup <cmd> > log 2>&1 &`.",
                        running.join(", ")
                    )));
                    continue;
                }
                if !running.is_empty() {
                    sink.notice(format!("waiting for {}", running.join(", ")))
                        .await;
                    tokio::select! {
                        () = background_news(host.ctx()) => {}
                        () = sleep_until_deadline(policy.deadline) => {}
                        () = crate::agent::cancelled(policy.cancel.as_ref()) => {
                            return Ok(Ran::ended(cancelled_reason(policy), steps_used, last_text));
                        }
                    }
                    continue;
                }
            }
            // Nobody is there to say "go on" to a turn that ends on what it is
            // about to do, so the loop says it, once.
            if policy.operator_control
                && promise_nudges < PROMISE_NUDGE_LIMIT
                && ends_on_a_promise(&content)
            {
                promise_nudges += 1;
                host.push(ChatMessage::user(PROMISE_NUDGE));
                continue;
            }
            // `Stop` hooks: a hook may send the model back to work. Capped, so
            // a hook that always objects cannot hold the run open forever.
            if stop_continuations < crate::ext::hooks::lifecycle::STOP_CONTINUATION_CAP
                && let Some(feedback) = host
                    .stop_feedback(&content, stop_continuations > 0, sink)
                    .await
            {
                stop_continuations += 1;
                host.push(ChatMessage::user(format!("{STOP_HOOK_PREFIX}{feedback}")));
                continue;
            }
            return Ok(Ran::ended(DoneReason::Completed, steps_used, content));
        }
        stop_continuations = 0;
        if !content.trim().is_empty() {
            last_text = content.clone();
            host.note_text(&content);
            // What the model said on its way to calling something, for a pane
            // that renders whole messages. Nothing to render when it said
            // nothing.
            sink.step_text(&content).await;
        }

        // A batch's results go back as ONE message, and everything else the
        // batch produced goes *after* it.
        //
        // Anthropic requires every result for an assistant turn to arrive in
        // the single message that follows it, so answering call by call is an
        // HTTP 400 for any reply with two calls in it, which both Claude and
        // GPT emit by default. OpenAI takes one `tool` message per result, but
        // only if nothing else comes between them, so the images payload and
        // the failure nudge must not be pushed mid-batch. Accumulating here
        // satisfies both with one rule.
        let mut results: Vec<ToolResultBlock> = Vec::with_capacity(tool_calls.len());
        // Images tools returned, paired with the tool that produced them, in
        // call order.
        let mut tool_images: Vec<(String, Vec<Image>)> = Vec::new();
        let mut nudges: Vec<String> = save_drafts(host, drafted, &tool_calls)
            .into_iter()
            .collect();
        let mut ended: Option<DoneReason> = None;

        host.begin_step();
        for (index, call) in tool_calls.iter().enumerate() {
            // Cancellation is honored between tool calls: pending calls are
            // answered so the persisted assistant message never carries
            // dangling tool_use.
            if policy
                .cancel
                .as_ref()
                .is_some_and(super::CancelHandle::is_cancelled)
            {
                let [told, shown] = INTERRUPTED_SKIP;
                answer_skipped_calls(&mut results, &tool_calls[index..], told);
                show_skipped_calls(sink, &tool_calls[index..], shown).await;
                ended = Some(cancelled_reason(policy));
                break;
            }
            // A message they asked to have read now goes with this step's results, so
            // nothing more is started in front of it.
            if host.ctx().inbox.urged() {
                answer_skipped_calls(&mut results, &tool_calls[index..], CUT_IN_RESULT);
                show_skipped_calls(sink, &tool_calls[index..], CUT_IN_SHOWN).await;
                break;
            }
            let mut outcome = match host.intercept(call, sink).await {
                Some(outcome) => outcome,
                None => {
                    let dispatched =
                        until_interrupted(policy.cancel.as_ref(), host.dispatch(call, sink)).await;
                    match dispatched {
                        Some(dispatched) => CallOutcome::dispatched(dispatched),
                        None => {
                            let cut = ToolOutput::error(super::session::INTERRUPTED_TOOL_RESULT);
                            sink.tool_finished(&call.function.name, &cut).await;
                            CallOutcome {
                                failed: true,
                                ..CallOutcome::ended(cut.content, cancelled_reason(policy))
                            }
                        }
                    }
                }
            };
            if call.function.name == "read_file"
                && outcome.images.is_empty()
                && crate::agent::token_profile::current().safe()
                && let Some(stub) =
                    reread_stub(host.history(), &call.function.arguments, &outcome.body)
            {
                outcome.body = stub;
            }
            results.push(ToolResultBlock {
                tool_use_id: call.id.clone(),
                name: call.function.name.clone(),
                content: outcome.body,
                is_error: Some(outcome.failed),
            });
            if !outcome.images.is_empty() {
                tool_images.push((call.function.name.clone(), outcome.images));
            }
            nudges.extend(outcome.nudge);
            if let Some(reason) = outcome.done {
                // The rest of the batch never ran, but it still has to be
                // answered or the assistant message carries dangling tool_use.
                let [told, shown] = ENDED_SKIP;
                answer_skipped_calls(&mut results, &tool_calls[index + 1..], told);
                show_skipped_calls(sink, &tool_calls[index + 1..], shown).await;
                ended = Some(reason);
                break;
            }
        }

        if let Some(verdict) = host.batch_resolved(&tool_calls, &results, sink).await {
            nudges.extend(verdict.context);
            if let Some(note) = verdict.halt {
                nudges.push(format!("a PostToolBatch hook stopped the turn: {note}"));
                ended.get_or_insert(DoneReason::Stopped);
            }
        }
        host.push(tool_feedback(policy.native_tools, results));

        // Images a tool returned ride back to the model on a follow-up user
        // message: user messages carry images uniformly across every provider,
        // whereas a `tool` result cannot on OpenAI. A non-vision model simply
        // ignores the attachment. They are persisted and announced first, so
        // the surfaces see them attached to the tool card that produced them.
        for (tool, images) in tool_images {
            let announced = sink
                .absorb(
                    images,
                    host.ctx().images.as_ref(),
                    ImageSource::Tool(tool.clone()),
                )
                .await;
            if !announced.is_empty() {
                host.push(ChatMessage::user_with_images(
                    format!("{TOOL_IMAGES_PREFIX}{tool}`:"),
                    announced,
                ));
            }
        }
        for nudge in nudges {
            host.push(ChatMessage::system(nudge));
        }
        if let Some(reason) = ended {
            return Ok(Ran::ended(reason, steps_used, last_text));
        }

        if !sink.step_completed(step).await {
            return Ok(Ran::ended(DoneReason::Stopped, steps_used, last_text));
        }
    }

    Ok(Ran::ended(DoneReason::MaxSteps, steps_used, last_text))
}

/// Inject background work that finished since the last step into history (each
/// reported exactly once) and announce it. Called at the top of every step of a
/// turn, and between cycles by the perpetual runner.
pub(super) async fn drain_background(host: &mut impl Host, sink: &Sink) {
    // Monitor lines first, so a monitor that printed and then exited reads in
    // the order it happened.
    let batches = host.ctx().tasks.drain_monitor_events();
    for batch in batches {
        host.push(ChatMessage::system(super::monitor_note(&batch)));
    }
    let mail = host.ctx().inbox.take();
    for message in mail {
        if message.from == crate::tools::subagent_tasks::FROM_USER {
            host.push(ChatMessage::user(message.text.clone()));
            sink.turn_event(AgentEvent::UserMessageRead(message.text))
                .await;
            continue;
        }
        host.push(ChatMessage::system(format!(
            "[message from {}] {}",
            message.from, message.text
        )));
    }
    let tasks = host.ctx().tasks.drain_completed();
    for task in tasks {
        host.push(ChatMessage::system(super::task_note(&task)));
        sink.turn_event(AgentEvent::TaskFinished {
            id: task.id,
            command: task.command,
            status: task.status,
        })
        .await;
    }
    let subagents = host.ctx().subagents.drain_completed();
    for task in subagents {
        host.push(ChatMessage::system(super::subagent_note(&task)));
        sink.turn_event(AgentEvent::SubagentFinished {
            id: task.id,
            name: task.name,
            task: task.task,
            completed: task.completed,
            output: task.output,
        })
        .await;
    }
}

/// How often a `pause` re-reads the control file.
const PAUSE_POLL: Duration = Duration::from_secs(2);

/// Honor `.wizard/loop-control` between steps: `stop` ends the run, `pause`
/// blocks until released, `skip` injects an instruction to move on. `Some` when
/// the run must end.
pub(super) async fn honor_loop_control(
    host: &mut impl Host,
    policy: &Policy,
) -> Option<DoneReason> {
    loop {
        let root = host.ctx().cwd.clone();
        match read_loop_control(&root) {
            Some(LoopControl::Stop) => {
                clear_loop_control(&root);
                return Some(DoneReason::Stopped);
            }
            Some(LoopControl::Pause) => {
                // A pause is the operator asking the run to wait, not asking it
                // to stop obeying everything else. This loop observed neither
                // the cancel handle nor the deadline, so a `pause` left in
                // `.wizard/loop-control`, by an operator, or by a crashed
                // script that never wrote the release, survived Ctrl-C and
                // sailed straight past `--max-hours`, forever, in a two-second
                // sleep nothing could interrupt.
                if let Some(deadline) = policy.deadline
                    && Instant::now() >= deadline
                {
                    return Some(DoneReason::TimeLimit);
                }
                let woke = tokio::select! {
                    () = tokio::time::sleep(PAUSE_POLL) => Wake::Poll,
                    () = super::cancelled(policy.cancel.as_ref()) => Wake::Cancelled,
                    () = sleep_until_deadline(policy.deadline) => Wake::Deadline,
                };
                match woke {
                    Wake::Poll => {}
                    // The deadline raises the cancel handle too.
                    Wake::Cancelled => return Some(cancelled_reason(policy)),
                    Wake::Deadline => return Some(DoneReason::TimeLimit),
                }
            }
            Some(LoopControl::Skip) => {
                clear_loop_control(&root);
                host.push(ChatMessage::user(SKIP_NOTICE));
                return None;
            }
            None => return None,
        }
    }
}

/// How long a tool call may keep running once its turn is interrupted.
///
/// Longer than the 1.5 s the TUI and the gateway wait before they abort a
/// turn outright, so their own rule still decides there.
const INTERRUPT_GRACE: Duration = Duration::from_secs(2);

/// Run one tool call, but not far past an interrupt. A tool that watches the
/// cancel handle returns at once with its own result. Any other gets
/// [`INTERRUPT_GRACE`] to finish (a file write does) and is then dropped,
/// which is `None`.
async fn until_interrupted<T>(
    cancel: Option<&super::CancelHandle>,
    call: impl std::future::Future<Output = T>,
) -> Option<T> {
    tokio::pin!(call);
    tokio::select! {
        done = &mut call => return Some(done),
        () = super::cancelled(cancel) => {}
    }
    tokio::time::timeout(INTERRUPT_GRACE, call).await.ok()
}

/// Which of the three things a paused run is waiting on woke it.
enum Wake {
    Poll,
    Cancelled,
    Deadline,
}

/// Resolves at `deadline`, or never when there is none, the counterpart of
/// [`super::cancelled`] for a run with no wall-clock cap.
async fn sleep_until_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending::<()>().await,
    }
}

/// How full the next call's prompt is, from the numbers this run has.
async fn measure(host: &impl Host, policy: &Policy) -> super::ContextPressure {
    let window = context::effective_window(
        host.client().context_window(&policy.model).await,
        policy.max_context_tokens,
    );
    host.note_window(window);
    context::measure(
        host.history(),
        host.last_prompt(),
        window,
        policy.byte_threshold,
    )
}

/// Push the ephemeral notes the next completion rides with and report how many went on.
///
/// Each is a **user** message at the very end of the history, and that is
/// load-bearing rather than cosmetic. Anthropic takes its system prompt as a
/// separate top-level field, so its adapter hoists *every* `Role::System`
/// message in the history into it; a system note carrying a live token count
/// therefore rewrote the cached prefix on every single request. Prompt caching
/// then never hits and every request pays the 1.25x cache-*write* premium for a
/// prefix nothing will ever read, which is strictly worse than not caching at
/// all. As trailing user blocks they sit after everything cacheable, so the
/// prefix stays byte-identical from one request to the next however the numbers
/// move.
///
/// By default a run with no deadline and comfortable headroom pushes nothing.
fn attach_notes(host: &mut impl Host, policy: &Policy, reading: &super::ContextPressure) -> usize {
    let mut pushed = 0;
    if policy.pressure_signal && reading.level != PressureLevel::Ok {
        host.history_mut()
            .push(ChatMessage::user(reading.signal_line()));
        pushed += 1;
    }
    if let Some(budget) = policy.time_budget.as_ref() {
        // Last, so it is the final thing the model reads before it answers.
        let now = Instant::now();
        let line = budget.signal_line(now, &budget.missing(now));
        host.history_mut().push(ChatMessage::user(line));
        pushed += 1;
    }
    pushed
}

/// Drop the notes [`attach_notes`] just added.
///
/// Positional rather than a scan of the whole history: they are pushed last
/// and taken off before anything else is pushed, whereas a text-prefix scan over
/// user messages would eat a real prompt that happened to start with one of the
/// headings.
fn detach_notes(host: &mut impl Host, pushed: usize) {
    for _ in 0..pushed {
        let history = host.history_mut();
        let last_is_note = history.last().is_some_and(|message| {
            message.role == Role::User
                && (message.text().starts_with(CONTEXT_PRESSURE_HEADING)
                    || message.text().starts_with(TIME_BUDGET_HEADING))
        });
        debug_assert!(
            last_is_note,
            "an ephemeral note must still be the last message when it is dropped"
        );
        if !last_is_note {
            return;
        }
        history.pop();
    }
}

/// Why a model call that came back cancelled ended the run.
///
/// The stream is raced against the deadline as well as the interrupt (see
/// [`stream`]), and the two want different words: one is the operator, the
/// other is `--max-hours` doing what it was set for.
fn cancelled_reason(policy: &Policy) -> DoneReason {
    match policy.deadline {
        Some(deadline) if Instant::now() >= deadline => DoneReason::TimeLimit,
        _ => DoneReason::Stopped,
    }
}

/// Keep what the model had said when an interrupt cut its reply off, with a
/// note that it is unfinished. The user has read it, and may ask about it.
///
/// Calls go, since none of them will run, and so does reasoning the provider
/// cannot take back for want of a signature. A reply with nothing to read in it
/// leaves nothing.
fn keep_interrupted(host: &mut impl Host, partial: Option<Streamed>) {
    for message in partial.and_then(interrupted).into_iter().flatten() {
        host.push(message);
    }
}

fn interrupted(partial: Streamed) -> Option<[ChatMessage; 2]> {
    if partial.content.trim().is_empty() {
        return None;
    }
    let reasoning = partial
        .reasoning
        .into_iter()
        .filter(|block| block.signature.is_some() || block.data.is_some())
        .collect();
    Some([
        assistant_message(partial.content, Vec::new(), Vec::new(), reasoning),
        ChatMessage::user(super::session::INTERRUPTED_REPLY),
    ])
}

/// Re-ask after a completion came back with nothing in it, in memory only
/// so neither the nudge nor the discarded reply reaches the record.
async fn nudge_once(
    host: &mut impl Host,
    policy: &Policy,
    sink: &Sink,
) -> Result<retry::Climbed<Streamed>> {
    timing::reasked();
    let reading = measure(host, policy).await;
    let notes = attach_notes(host, policy, &reading);
    host.history_mut()
        .push(ChatMessage::user(EMPTY_COMPLETION_NUDGE));
    let retried = completion(host, policy, sink).await;
    host.history_mut().pop();
    detach_notes(host, notes);
    retried
}

/// Recover once from a reply the provider cut off while the model was still
/// writing a tool call.
///
/// [`retry::Ladder`] is right not to retry this on its own: the provider
/// answered, the answer was just unusable, and re-sending the identical request
/// re-bills the whole prompt to be cut off at the identical byte. But the
/// turn must not end on it: a hard `Err` out of the loop becomes a dead run
/// in [`crate::headless`], so a model that wrote one over-long `write_file`
/// call would end a standing mission that had been going for hours, over a
/// request it could restate in two calls.
///
/// The re-ask is not the same request, and *how* it differs depends on which
/// ceiling was hit, the two have opposite remedies, which is the whole reason
/// [`crate::llm::is_context_overflow`] exists:
///
/// - **The output-token ceiling.** A per-reply budget the next request gets
///   again in full, so the fix is to ask for less in one go:
///   `TRUNCATED_TOOL_CALL_NUDGE`, which names concrete ways to be smaller
///   because a model told only "that was too long" tends to re-emit the same
///   call and be cut off at the same byte.
/// - **The context window.** The history itself no longer fits, and no amount
///   of writing a shorter tool call changes that, so the history is compacted
///   first and the nudge merely says what happened.
///
/// In memory only, like [`nudge_once`]: neither nudge is part of the record,
/// and the truncated assistant message never entered history at all, so the
/// retried step lands exactly where the first one would have.
///
/// Exactly once. If the second reply is *also* cut off, the error surfaces as
/// it did before, another attempt costs another full prompt to learn the same
/// thing, and in the overflow case there is now nothing left to compact.
async fn recover_truncated(
    host: &mut impl Host,
    policy: &Policy,
    sink: &Sink,
    truncated: &TruncatedToolCall,
) -> Result<retry::Climbed<Streamed>> {
    timing::reasked();
    let overflowed = crate::llm::is_context_overflow(&truncated.reason);
    sink.error(format!(
        "{truncated}; {}",
        if overflowed {
            "compacting and asking again"
        } else {
            "asking for a smaller call"
        }
    ))
    .await;
    // Compact before the reading is taken, so the pressure note the retry
    // carries describes the history it is actually being sent with.
    if overflowed {
        host.compact(sink, None).await;
    }
    let reading = measure(host, policy).await;
    let notes = attach_notes(host, policy, &reading);
    let nudge = if overflowed {
        super::CONTEXT_OVERFLOW_NUDGE.to_string()
    } else {
        super::TRUNCATED_TOOL_CALL_NUDGE.replace("{tool}", &truncated.tool)
    };
    host.history_mut().push(ChatMessage::user(nudge));
    let retried = completion(host, policy, sink).await;
    host.history_mut().pop();
    detach_notes(host, notes);
    retried
}

/// Times one step compacts and asks again after the provider refuses its
/// prompt as too long.
const OVERFLOW_RETRIES: u32 = 3;

/// The provider refused the prompt as too long
/// ([`ProviderError::is_context_overflow`](crate::llm::ProviderError::is_context_overflow)):
/// compact, and send the step again.
///
/// Ending the run here would be wrong, because `--resume` would send the same
/// history into the same refusal. It is reached when the reading that
/// triggers compaction ahead of a request was wrong: the window is a guess
/// from the model's name,
/// the session was resumed or forked with no reported size yet, or one step
/// added more than the headroom.
///
/// Each pass is told the size that was refused and aims for half of it
/// ([`context::Pass::refused`]), so [`OVERFLOW_RETRIES`] passes get down to an
/// eighth of the first refusal. The estimate is compared before and after
/// every pass, and a pass that did not make the prompt smaller ends the climb
/// at once with the provider's refusal: sending the same prompt again cannot
/// work, and the session file still loads for a resume on a larger model or
/// with a shorter request. Nothing here is a nudge, because the refused
/// request produced no reply for the model to be told about.
async fn recover_overflow(
    host: &mut impl Host,
    policy: &Policy,
    sink: &Sink,
    mut refusal: anyhow::Error,
) -> Result<retry::Climbed<Streamed>> {
    for _ in 0..OVERFLOW_RETRIES {
        let before = crate::llm::estimate_history_tokens(host.history());
        host.compact(sink, Some(before)).await;
        if policy
            .cancel
            .as_ref()
            .is_some_and(super::CancelHandle::is_cancelled)
        {
            return Ok(retry::Climbed::Cancelled(None));
        }
        if crate::llm::estimate_history_tokens(host.history()) >= before {
            return Err(refusal.context(format!(
                "the provider refused the prompt as too long and compaction could not make it \
                 smaller (about {before} tokens)"
            )));
        }
        let reading = measure(host, policy).await;
        let notes = attach_notes(host, policy, &reading);
        let retried = completion(host, policy, sink).await;
        detach_notes(host, notes);
        match retried {
            Err(err) if crate::llm::error_is_context_overflow(&err) => refusal = err,
            other => return other,
        }
    }
    Err(refusal.context(format!(
        "the prompt is still too long for the provider after {OVERFLOW_RETRIES} compactions"
    )))
}

/// The request one step sends, with where the run works opening its first
/// user message ([`super::prompts::working_directory_note`]).
pub(super) fn request(
    history: &[ChatMessage],
    tools: Vec<ToolSpec>,
    policy: &Policy,
    cwd: &std::path::Path,
) -> ChatRequest {
    let mut messages = history.to_vec();
    if let Some(first) = messages
        .iter_mut()
        .find(|message| message.role != Role::System)
        && first.role == Role::User
    {
        let note = super::prompts::working_directory_note(cwd);
        first.content.insert(0, ContentBlock::text(note));
    }
    join_interrupt_notes(&mut messages);
    ChatRequest {
        model: policy.model.clone(),
        messages,
        tools: if policy.native_tools {
            tools
        } else {
            Vec::new()
        },
        stream: true,
        options: Some(ChatOptions {
            temperature: Some(policy.temperature),
            num_ctx: None,
            reasoning_effort: policy.reasoning_effort.clone(),
        }),
    }
}

/// Send each [`INTERRUPTED_REPLY`](super::session::INTERRUPTED_REPLY) note at
/// the head of what the user said next. Some chat templates refuse two user
/// messages in a row.
fn join_interrupt_notes(messages: &mut Vec<ChatMessage>) {
    let mut at = 0;
    while at + 1 < messages.len() {
        if messages[at].role == Role::User
            && messages[at + 1].role == Role::User
            && messages[at].text() == super::session::INTERRUPTED_REPLY
        {
            let note = format!("{}\n\n", super::session::INTERRUPTED_REPLY);
            messages.remove(at);
            messages[at].content.insert(0, ContentBlock::text(note));
        }
        at += 1;
    }
}

/// One step's model call, on the shared retry ladder: a transient LLM outage
/// (server down, rate-limited, mid-stream drop) pauses and retries instead of
/// aborting the run, and the endpoint's circuit breaker decides when to stop
/// trying. A non-transient error (auth, bad request, missing model) fails
/// immediately with the provider's message.
///
/// The policy itself lives in [`retry`] rather than here, because a turn and
/// every sub-run it fans out climb the same ladder over the same breaker: an
/// outage this turn already proved must not have to be rediscovered by each of
/// `/ultra`'s N candidates.
pub(super) async fn completion(
    host: &impl Host,
    policy: &Policy,
    sink: &Sink,
) -> Result<retry::Climbed<Streamed>> {
    let request = request(host.history(), host.tool_specs(), policy, &host.ctx().cwd);
    let ladder = retry::Ladder {
        breaker: &policy.breaker,
        budget: policy.retry_budget,
        patience: policy.retry_patience,
        wait_out_outage: policy.wait_out_outage,
        deadline: policy.deadline,
        base_secs: policy.retry_base_secs,
        max_secs: policy.retry_max_secs,
        cancel: policy.cancel.as_ref(),
        sink,
    };
    climb(
        &ladder,
        host.client(),
        &request,
        sink,
        policy.cancel.as_ref(),
        policy.native_tools,
        host.record(),
        |usage, model| async move { host.record_usage(&usage, model, sink).await },
    )
    .await
}

/// `request` to `client` on the retry ladder, the one place that dials a model.
/// `billed` hears what each attempt that got a reply cost.
#[allow(clippy::too_many_arguments)]
pub(super) async fn climb<F, Fut>(
    ladder: &retry::Ladder<'_>,
    client: &Arc<dyn LlmProvider>,
    request: &ChatRequest,
    sink: &Sink,
    cancel: Option<&super::CancelHandle>,
    native_tools: bool,
    record: Option<&Session>,
    billed: F,
) -> Result<retry::Climbed<Streamed>>
where
    F: Fn(StepUsage, Option<String>) -> Fut,
    Fut: Future<Output = ()>,
{
    ladder
        .climb(|| async {
            // A cancelled completion is a user interrupt, not a provider
            // outcome, and the ladder keeps it off the breaker.
            let began = std::time::Instant::now();
            let mut reply = Underway {
                streamed: Streamed::default(),
                gate: (!native_tools).then(CallGate::default),
                record,
            };
            let read = stream(client, request.clone(), sink, cancel, &mut reply).await;
            reply.record = None;
            let mut streamed = match read? {
                retry::Climbed::Done(streamed) => streamed,
                cut => {
                    // The prompt of an interrupted reply was read all the same.
                    // So was the time spent on it, whether or not the
                    // backend had said what it cost yet.
                    if let retry::Climbed::Cancelled(None) = &cut {
                        // stopped before the reply began, and waited all the same
                        let usage = StepUsage {
                            waited_ms: since(began),
                            ..StepUsage::default()
                        };
                        billed(usage, None).await;
                    } else if let retry::Climbed::Cancelled(Some(partial)) = &cut {
                        let mut usage = partial.usage;
                        // A backend that had said what the prompt cost
                        // says what the reply did only at its end, which
                        // never came.
                        if usage.prompt.is_some() && usage.completion.is_none() {
                            let chars = partial.content.chars().count() + partial.thought;
                            usage.completion = Some(crate::llm::estimate_tokens_from_chars(chars));
                        }
                        usage.waited_ms = since(began);
                        billed(usage, partial.model.clone()).await;
                    }
                    return Ok(cut);
                }
            };
            streamed.usage.waited_ms = since(began);
            // Bill the attempt before judging it: those tokens were spent
            // whatever the finish reason turns out to be.
            billed(streamed.usage, streamed.model.clone()).await;
            // A reply the provider cut off at its output-token ceiling while
            // the model was still writing a tool call is refused here: every
            // decoder turns half-written arguments into `{}` or a bare string,
            // and dispatching that runs the tool with empty arguments, which
            // for a shell command or a file edit is a different action, not a
            // smaller one.
            match truncated_tool_call(streamed.done_reason.as_deref(), &streamed.tool_calls) {
                Some(truncated) => Err(truncated.into()),
                None => Ok(retry::Climbed::Done(streamed)),
            }
        })
        .await
}

fn since(began: std::time::Instant) -> u64 {
    u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A reply as it comes in. Dropped half way, as when the terminal closes or a client goes away in
/// the middle of a turn, what the user had read of it is saved as an interrupt saves it.
struct Underway<'a> {
    streamed: Streamed,
    gate: Option<CallGate>,
    /// The session to save it in. `None` once the reply is over or was given up on.
    record: Option<&'a Session>,
}

impl Underway<'_> {
    /// Take what was shown. What the gate holds was not, and may be a call.
    fn shown(&mut self) -> Streamed {
        let mut streamed = std::mem::take(&mut self.streamed);
        if let Some(gate) = &self.gate {
            let shown = streamed.content.len().saturating_sub(gate.held.len());
            streamed.content.truncate(shown);
        }
        streamed
    }
}

impl Drop for Underway<'_> {
    fn drop(&mut self) {
        let Some(session) = self.record.take() else {
            return;
        };
        for message in interrupted(self.shown()).into_iter().flatten() {
            if let Err(err) = session.append(&message) {
                tracing::warn!("saving an unfinished reply: {err:#}");
            }
        }
    }
}

/// One completed model call: what the model said, what it asked to run, what it
/// wants replayed, and what it cost.
#[derive(Debug, Default)]
pub(super) struct Streamed {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    /// Images the model produced inline in this reply, in arrival order.
    pub images: Vec<Image>,
    /// Reasoning the provider handed back for replay, in arrival order.
    ///
    /// This is not the dimmed thinking text the UI renders (that is streamed
    /// and forgotten). It is the block a provider needs to see again (an
    /// encrypted Responses payload, an Anthropic signature) to continue a
    /// multi-step run from the reasoning it already did instead of deriving it
    /// again on the next request, and being billed for it again.
    pub reasoning: Vec<ThinkingBlock>,
    /// Characters of thinking shown, for the estimate of an interrupted reply.
    pub thought: usize,
    /// The provider's finish reason, verbatim. Load-bearing: see
    /// [`truncated_tool_call`].
    pub done_reason: Option<String>,
    /// The model that answered in place of the one asked for, if one did.
    pub served_by: Option<String>,
    /// The model the reply names.
    pub model: Option<String>,
    pub usage: StepUsage,
}

/// The assistant message one reply leaves in history.
///
/// Reasoning goes in front of the text and the calls it produced, which is the
/// order the model emitted it in and the order every provider that accepts
/// reasoning back wants it replayed in. It rides on the assistant message, so a
/// turn persists it and gets it back on `/resume` like everything else.
pub(super) fn assistant_message(
    content: String,
    images: Vec<Image>,
    tool_calls: Vec<ToolCall>,
    reasoning: Vec<ThinkingBlock>,
) -> ChatMessage {
    let mut message = ChatMessage::assistant_turn(content, images, tool_calls);
    message
        .content
        .splice(0..0, reasoning.into_iter().map(ContentBlock::Thinking));
    message
}

/// Stream one completion, reporting deltas on `sink` and collecting everything
/// the reply carried. When the run's interrupt lands mid-stream, what had
/// arrived comes back as [`retry::Climbed::Cancelled`].
async fn stream(
    client: &Arc<dyn LlmProvider>,
    request: ChatRequest,
    sink: &Sink,
    cancel: Option<&super::CancelHandle>,
    reply: &mut Underway<'_>,
) -> Result<retry::Climbed<Streamed>> {
    if cancel.is_some_and(super::CancelHandle::is_cancelled) {
        return Ok(retry::Climbed::Cancelled(None));
    }
    // Raced from the first byte of the request, not the first byte of the
    // reply: a provider that accepts the connection and then says nothing
    // would otherwise hold the run here, out of reach of Ctrl-C and SIGTERM.
    // Three phases of one request, timed apart: until the provider answers,
    // until the first text or call reaches this loop, and the rest.
    let mut phase = timing::span(Kind::FirstByte, "");
    let mut stream = tokio::select! {
        biased;
        () = super::cancelled(cancel) => return Ok(retry::Climbed::Cancelled(None)),
        started = client.chat_stream(request) => started.context("starting chat completion")?,
    };
    phase.advance(Kind::FirstToken, "");
    let mut waiting = true;

    let Underway { streamed, gate, .. } = reply;
    loop {
        let next = tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next());
        let chunk = tokio::select! {
            biased;
            // The deadline lands here too: it raises this same handle (see
            // [`Agent::turn_inner`]), so a reply still streaming when
            // `--max-hours` runs out is dropped rather than finished and acted on.
            () = super::cancelled(cancel) => {
                return Ok(retry::Climbed::Cancelled(Some(reply.shown())));
            }
            chunk = next => match chunk {
                // A stream that has gone silent is not a stream that ended:
                // raise it as a transport failure so the ladder redials
                // instead of accepting a half-written reply as complete.
                Err(_elapsed) => {
                    return Err(crate::llm::ProviderError::transport(format!(
                        "the model stream produced nothing for {}s; giving up on it and \
                         reconnecting",
                        STREAM_IDLE_TIMEOUT.as_secs()
                    ))
                    .into());
                }
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
            },
        };
        let chunk = chunk.context("reading chat stream")?;
        phase.touch();
        // Why the reply stopped, as the provider reported it. Only the final
        // chunk normally carries one, but a provider is free to report it
        // earlier, so the last one seen wins.
        if chunk.done_reason.is_some() {
            streamed.done_reason.clone_from(&chunk.done_reason);
        }
        if chunk.served_by.is_some() {
            streamed.served_by = chunk.served_by;
        }
        if chunk.model.is_some() {
            streamed.model = chunk.model;
        }
        if let Some(notice) = chunk.notice {
            sink.notice(notice).await;
        }
        // Images the model generated (see `ChatChunk::images`). They are
        // collected here and taken in by `absorb_images` once the reply is
        // complete, so a cancelled or retried stream leaves nothing behind.
        streamed.images.extend(chunk.images);
        if let Some(mut message) = chunk.message {
            let delta = message.text();
            if waiting && (!delta.is_empty() || !message.tool_calls().is_empty()) {
                waiting = false;
                phase.advance(Kind::Stream, "");
            }
            if !delta.is_empty() {
                if chunk.thinking {
                    // Reasoning is surfaced to the UI but never becomes part
                    // of the assistant message.
                    streamed.thought += delta.chars().count();
                    sink.thinking_delta(delta).await;
                } else {
                    streamed.content.push_str(&delta);
                    let shown = match gate.as_mut() {
                        Some(gate) => gate.push(&delta),
                        None => delta,
                    };
                    if !shown.is_empty() {
                        sink.text_delta(shown).await;
                    }
                }
            }
            streamed.images.extend(message.take_images());
            streamed.tool_calls.extend(message.take_tool_calls());
            // Reasoning a provider handed back for replay. It contributes no
            // text (see `ContentBlock::as_text`), so it never reached `content`
            // and the UI never renders it twice; it is collected onto the
            // assistant message so the *next* request can hand the model back
            // the thinking it already paid for.
            for block in std::mem::take(&mut message.content) {
                match block {
                    ContentBlock::Thinking(block) => streamed.reasoning.push(block),
                    ContentBlock::Text(_)
                    | ContentBlock::Image(_)
                    | ContentBlock::ToolUse(_)
                    | ContentBlock::ToolResult(_) => {}
                }
            }
        }
        if let Some((prompt, cache)) = chunk.opening {
            streamed.usage.prompt = Some(prompt);
            streamed.usage.cache = cache;
        }
        if chunk.prompt_eval_count.is_some() {
            streamed.usage.prompt = chunk.prompt_eval_count;
        }
        if chunk.eval_count.is_some() {
            streamed.usage.completion = chunk.eval_count;
        }
        if chunk.reasoning_eval_count.is_some() {
            streamed.usage.reasoning = chunk.reasoning_eval_count;
        }
        if !chunk.cache.is_empty() {
            streamed.usage.cache = chunk.cache;
        }
        if chunk.billed_ticks.is_some() {
            streamed.usage.billed_ticks = chunk.billed_ticks;
        }
        if chunk.done {
            break;
        }
    }
    // What the gate held turned out not to be a call, so it was prose all
    // along.
    if let Some(gate) = gate.take()
        && !gate.held.is_empty()
        && (!streamed.tool_calls.is_empty() || parse_json_tool_call(&streamed.content).is_none())
    {
        sink.text_delta(gate.held).await;
    }
    phase.end(true);
    Ok(retry::Climbed::Done(std::mem::take(streamed)))
}

/// Holds back the part of a JSON-protocol reply that may be a tool call, so a
/// surface draws the tool's row and never the JSON behind it. A `write_file`
/// call carries the whole file, and streamed as prose it buries the transcript.
#[derive(Default)]
struct CallGate {
    /// Text not shown yet. Starts at the beginning of a line.
    held: String,
    /// The text already shown stopped partway through a line.
    mid_line: bool,
}

impl CallGate {
    /// Take `delta` and return what is safe to show now.
    fn push(&mut self, delta: &str) -> String {
        self.held.push_str(delta);
        let mut shown = String::new();
        loop {
            if self.mid_line {
                let Some(end) = self.held.find('\n') else {
                    shown.push_str(&std::mem::take(&mut self.held));
                    break;
                };
                shown.extend(self.held.drain(..=end));
                self.mid_line = false;
            }
            if self.held.is_empty() || may_open_call(&self.held) {
                break;
            }
            self.mid_line = true;
        }
        shown
    }
}

/// Whether `text`, which starts a line, can still turn out to be a protocol
/// call: `{"tool"`, bare or inside a code fence, or a prefix of that.
fn may_open_call(text: &str) -> bool {
    let text = text.trim_start();
    let text = match text.strip_prefix("```") {
        Some(fenced) if "json".starts_with(fenced) => return true,
        Some(fenced) => fenced.strip_prefix("json").unwrap_or(fenced).trim_start(),
        None if "```".starts_with(text) => return true,
        None => text,
    };
    let Some(body) = text.strip_prefix('{') else {
        return text.is_empty();
    };
    let body = body.trim_start();
    "\"tool\"".starts_with(body) || body.starts_with("\"tool\"")
}

/// What one tool call in a batch produced. Nothing here is pushed to history
/// by the call itself: the loop accumulates the results into one message and
/// appends the images and nudges *after* the whole batch, which is the only
/// ordering both frontier APIs accept.
/// Smallest `read_file` result worth replacing with a pointer to an earlier
/// copy. Below this the stub saves nothing.
const REREAD_STUB_MIN_BYTES: usize = 400;

/// A stub for a `read_file` result the model already has: byte-for-byte
/// identical to one still whole in `history`, or the same lines of the same
/// path sitting inside a longer earlier read (a whole file, then a range of
/// it). `None` sends the result as is.
///
/// Comparing the fresh output with the earlier result, rather than trusting a
/// path and an mtime, is what makes this safe: if the file changed on disk by
/// any route (an `execute`, another process), or the earlier copy was shrunk,
/// evicted or compacted away, the bytes differ and the model gets the full
/// read. A range only counts when it sits at the same line numbers in the
/// earlier copy, so "lines 135-470" in the stub is exactly what is above.
/// The session file is append-only and keeps both results whole.
fn reread_stub(history: &[ChatMessage], args: &Value, body: &str) -> Option<String> {
    if body.len() < REREAD_STUB_MIN_BYTES {
        return None;
    }
    let lines = body.lines().count();
    let span = read_span(args);
    let calls: std::collections::HashMap<&str, &Value> = history
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::ToolUse(call) => Some((call.id.as_str(), &call.function.arguments)),
            _ => None,
        })
        .collect();
    history.iter().rev().find_map(|message| {
        message.content.iter().find_map(|block| {
            let ContentBlock::ToolResult(result) = block else {
                return None;
            };
            if result.name != "read_file" {
                return None;
            }
            let id = &result.tool_use_id;
            if result.content == body {
                return Some(format!(
                    "[unchanged: identical to the read_file result for call {id}, which is \
                     still in this conversation above; {lines} lines not repeated]"
                ));
            }
            let (path, start) = span?;
            let (earlier_path, earlier_start) = read_span(calls.get(id.as_str())?)?;
            let skip = start.checked_sub(earlier_start)?;
            if earlier_path != path || !holds_at_line(&result.content, skip, body) {
                return None;
            }
            Some(format!(
                "[unchanged: lines {start}-{} of {path} read exactly as they do in the \
                 read_file result for call {id}, which is still in this conversation above]",
                start + lines - 1
            ))
        })
    })
}

/// The path and first line a `read_file` call asked for.
fn read_span(args: &Value) -> Option<(&str, usize)> {
    let path = args.get("path")?.as_str()?;
    let start = match args.get("start_line") {
        None | Some(Value::Null) => 1,
        Some(start) => usize::try_from(start.as_u64()?).ok()?,
    };
    Some((path, start.max(1)))
}

/// Whether `part` is whole lines of `text` starting at its line `skip`
/// (0-based).
fn holds_at_line(text: &str, skip: usize, part: &str) -> bool {
    let mut at = 0;
    for _ in 0..skip {
        match text[at..].find('\n') {
            Some(newline) => at += newline + 1,
            None => return false,
        }
    }
    text[at..]
        .strip_prefix(part)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n'))
}

pub(super) struct CallOutcome {
    /// Result body as the model will see it, error prefix included.
    pub body: String,
    /// Images the tool returned, to ride back on a user message after the
    /// batch.
    pub images: Vec<Image>,
    /// Nudge to inject after the batch (repeated failures of one tool).
    pub nudge: Option<String>,
    /// Set when the turn must end early (UI gone, circuit breaker).
    pub done: Option<DoneReason>,
    /// The call failed or never ran; kept with the result in the session.
    pub failed: bool,
}

impl CallOutcome {
    /// A call that answered `body` and ends the turn.
    fn ended(body: impl Into<String>, reason: DoneReason) -> Self {
        Self {
            body: body.into(),
            images: Vec::new(),
            nudge: None,
            done: Some(reason),
            failed: false,
        }
    }

    /// What the dispatcher's pipeline made of one call.
    fn dispatched(outcome: DispatchOutcome) -> Self {
        match outcome.output {
            Some(output) => Self {
                body: result_body(&output),
                failed: output.is_error,
                images: output.images,
                nudge: outcome.nudge,
                done: outcome.done,
            },
            // No result (event receiver gone mid-batch): answer the call
            // anyway so the persisted history carries no dangling tool_use.
            None => Self {
                body: "(not executed — turn ended early)".to_string(),
                images: Vec::new(),
                nudge: outcome.nudge,
                done: outcome.done,
                failed: true,
            },
        }
    }
}

/// How a `!` command and its output sit in the conversation.
fn bash_record(command: &str, output: &str) -> String {
    format!("<bash-input>{command}</bash-input>\n<bash-output>{output}</bash-output>")
}

/// The command and output of a message [`bash_record`] wrote, for a surface
/// replaying the conversation.
pub fn parse_bash_record(text: &str) -> Option<(&str, &str)> {
    let (command, rest) = text
        .strip_prefix("<bash-input>")?
        .split_once("</bash-input>\n<bash-output>")?;
    Some((command, rest.strip_suffix("</bash-output>")?))
}

/// The result body a tool's output feeds back as, with the error prefix the
/// model keys off.
pub(super) fn result_body(output: &ToolOutput) -> String {
    if output.is_error {
        format!("Error: {}", output.content)
    } else {
        output.content.clone()
    }
}

/// Save the code this step drafted but did not write, and return the one-line
/// note naming it.
///
/// `None` whenever there is nothing to say, which is nearly every step: no
/// fenced block long enough, or the block went straight into `write_file`, or
/// the model drafted the same thing again and was already told where it is. A
/// store that cannot be written to is logged and dropped. A draft is a
/// convenience, and losing one must not cost a step.
fn save_drafts(
    host: &impl Host,
    drafted: Vec<drafts::Draft>,
    calls: &[ToolCall],
) -> Option<String> {
    let store = host.ctx().drafts.as_ref()?;
    let mut saved = Vec::new();
    for draft in drafts::unwritten(drafted, calls) {
        match store.save(&draft) {
            Ok(save) => saved.push((save, draft)),
            Err(err) => tracing::warn!("could not save a reasoning draft: {err:#}"),
        }
    }
    drafts::note(&saved)
}

/// Answer tool calls that will never run (turn ended early, user interrupt)
/// with a synthesized `note`, so the already-persisted assistant message
/// carries no dangling tool_use.
pub(super) fn answer_skipped_calls(
    results: &mut Vec<ToolResultBlock>,
    calls: &[ToolCall],
    note: &str,
) {
    results.extend(calls.iter().map(|call| ToolResultBlock {
        tool_use_id: call.id.clone(),
        name: call.function.name.clone(),
        content: note.to_string(),
        is_error: Some(true),
    }));
}

/// Put calls that were left out on the surface too, which otherwise never
/// hears of them. `shown` is for a person; the model reads its own note.
async fn show_skipped_calls(sink: &Sink, calls: &[ToolCall], shown: &str) {
    for call in calls {
        sink.tool_started(&call.function.name, &call.function.arguments)
            .await;
        sink.tool_finished(&call.function.name, &ToolOutput::error(shown))
            .await;
    }
}

/// The one message a batch's results feed back on: a `tool`-role message with
/// one `tool_result` block per call when the model has native tool calling, and
/// a single user message spelling the results out in text when it does not.
pub(super) fn tool_feedback(native_tools: bool, results: Vec<ToolResultBlock>) -> ChatMessage {
    if native_tools {
        return ChatMessage::new(
            Role::Tool,
            results.into_iter().map(ContentBlock::ToolResult).collect(),
        );
    }
    // No native tool calling: the results are prose on a user message, the
    // same way the calls themselves arrived as JSON in the model's text.
    let text = results
        .iter()
        .map(|result| format!("{TOOL_RESULT_PREFIX}{}`:\n{}", result.name, result.content))
        .collect::<Vec<_>>()
        .join("\n\n");
    ChatMessage::user(text)
}

/// The parent turn as the loop sees it: an [`Agent`] and the channel its
/// surface is reading.
///
/// A struct rather than an `impl Host for Agent`, because the loop's reporting
/// is per-run and an agent outlives its turns, the channel is armed once per
/// turn and must not be a field the next turn can inherit.
pub(super) struct TurnHost<'a> {
    pub agent: &'a mut Agent,
}

#[async_trait]
impl Host for TurnHost<'_> {
    fn client(&self) -> &Arc<dyn LlmProvider> {
        &self.agent.client
    }

    fn note_window(&self, window: Option<u32>) {
        let window = window.unwrap_or(0);
        self.agent
            .context_window
            .store(window, std::sync::atomic::Ordering::Relaxed);
    }

    async fn note_served_by(&mut self, model: Option<String>, sink: &Sink) {
        if self.agent.served_by != model {
            self.agent.served_by.clone_from(&model);
            sink.turn_event(AgentEvent::ServedBy(model)).await;
        }
    }

    fn ctx(&self) -> &ToolContext {
        &self.agent.ctx
    }

    fn tool_specs(&self) -> Vec<ToolSpec> {
        self.agent.dispatcher.registry().advertised_specs()
    }

    fn history(&self) -> &[ChatMessage] {
        &self.agent.history
    }

    fn history_mut(&mut self) -> &mut Vec<ChatMessage> {
        &mut self.agent.history
    }

    /// Append *and persist*: a turn is the session, so every message it keeps
    /// lands in the session file as it arrives and comes back on `/resume`.
    fn push(&mut self, message: ChatMessage) {
        self.agent.push(message);
    }

    fn record(&self) -> Option<&Session> {
        Some(self.agent.session())
    }

    fn last_prompt(&self) -> Option<u64> {
        self.agent.usage.last_prompt_tokens()
    }

    /// The turn's own tokens: they move the context meter, which is what
    /// decides when this history compacts.
    async fn record_usage(&self, usage: &StepUsage, model: Option<String>, sink: &Sink) {
        if !usage.reported() {
            // nothing to bill, but the reply was still waited for
            sink.usage(Default::default(), None, usage.waited_ms).await;
            return;
        }
        // The history is still the one this call was sent.
        if let Some(prompt) = usage.prompt {
            self.agent.note_prompt_size(prompt);
        }
        let billing = self.agent.billing().answered(model.as_deref());
        // A fast call costs more than the turn's others may have, so it gets a
        // line of its own in the usage log and in `/cost`.
        if crate::llm::usage::fast_of(&billing.model).is_some() {
            self.agent
                .usage
                .record_apart(billing.clone(), usage.tokens(), usage.billed_ticks);
            self.agent.usage.note_prompt(usage.prompt);
        } else {
            self.agent.usage.record(usage.prompt, usage.completion);
            // The cached split of the prompt this call was billed for. Kept out of
            // `record` because it is a subset of what that just took, not more
            // tokens: `record` moves the context meter and the session totals, this
            // only changes what those tokens *cost*. An adapter that reports no
            // split leaves this at zero and the turn prices as all-fresh, which is
            // the conservative reading and the one every backend without a prompt
            // cache deserves.
            self.agent.usage.record_cache(usage.cache);
            self.agent
                .usage
                .record_reasoning(usage.reasoning.unwrap_or(0));
            if let Some(ticks) = usage.billed_ticks {
                self.agent.usage.record_billed(ticks);
            }
            *self.agent.turn_billing() = Some(billing.clone());
        }
        sink.usage(usage.tokens(), Some(billing), usage.waited_ms)
            .await;
    }

    async fn compact(&mut self, sink: &Sink, refused: Option<u64>) {
        let began = std::time::Instant::now();
        let (outcome, used) = self.agent.compact_with(&|_, _| {}, "auto", refused).await;
        // Before `ContextSize`: a meter reads a `Usage` prompt as the size of
        // the conversation, and this one was the summarizer's.
        if let Some((used, billing)) = used {
            sink.usage(used, Some(billing), since(began)).await;
        }
        match &outcome {
            // The turn stopping says so itself.
            super::CompactOutcome::Nothing | super::CompactOutcome::Cancelled => return,
            // Success is informational; only a truncation (the summary LLM
            // genuinely failed) is an error.
            super::CompactOutcome::Summarized(_) | super::CompactOutcome::Evicted(_) => {
                sink.notice(outcome.describe()).await
            }
            super::CompactOutcome::Truncated { .. } => sink.error(outcome.describe()).await,
        }
        sink.turn_event(AgentEvent::ContextSize {
            tokens: self.agent.context_tokens(),
        })
        .await;
    }

    fn begin_step(&mut self) {
        self.agent.dispatcher.begin_step();
    }

    async fn stop_feedback(
        &mut self,
        last_text: &str,
        stop_hook_active: bool,
        sink: &Sink,
    ) -> Option<String> {
        let hooks = &self.agent.hooks;
        if !stop_hook_active && !last_text.trim().is_empty() {
            hooks
                .message_display(last_text, self.agent.mode, sink.channel())
                .await;
        }
        if !hooks.listens(crate::ext::hooks::event::HookEvent::Stop) {
            return None;
        }
        hooks
            .stop(last_text, stop_hook_active, self.agent.mode, sink.channel())
            .await
    }

    async fn batch_resolved(
        &mut self,
        calls: &[ToolCall],
        results: &[ToolResultBlock],
        sink: &Sink,
    ) -> Option<crate::ext::hooks::lifecycle::BatchVerdict> {
        let hooks = &self.agent.hooks;
        if !hooks.listens(crate::ext::hooks::event::HookEvent::PostToolBatch) {
            return None;
        }
        let args: Vec<Value> = calls
            .iter()
            .map(|call| crate::agent::normalize_args(&call.function.arguments))
            .collect();
        let batch: Vec<crate::ext::hooks::lifecycle::BatchCall<'_>> = calls
            .iter()
            .zip(&args)
            .zip(results)
            .map(
                |((call, args), result)| crate::ext::hooks::lifecycle::BatchCall {
                    tool: &call.function.name,
                    args,
                    tool_use_id: &call.id,
                    output: &result.content,
                },
            )
            .collect();
        Some(
            hooks
                .post_tool_batch(&batch, self.agent.mode, sink.channel())
                .await,
        )
    }

    async fn dispatch(&mut self, call: &ToolCall, sink: &Sink) -> DispatchOutcome {
        if !self.agent.dispatcher.offers(&call.function.name) {
            return self
                .agent
                .dispatcher
                .refuse_unoffered(
                    &call.function.name,
                    &crate::agent::normalize_args(&call.function.arguments),
                    sink,
                )
                .await;
        }
        let outcome = self
            .agent
            .dispatcher
            .dispatch(call, &self.agent.ctx, sink)
            .await;
        // Plan mode can flip mid-turn (an `exit_plan` approval lands inside the
        // call above): keep the system prompt's plan-mode block in step with
        // the flag before the next completion is composed.
        self.agent.sync_plan_prompt();
        outcome
    }

    /// `compact` can mutate the history the loop is standing on,
    /// so it is intercepted to run mid-turn on every
    /// surface. The tool's own execute path only runs outside this loop.
    async fn intercept(&mut self, call: &ToolCall, sink: &Sink) -> Option<CallOutcome> {
        if call.function.name != crate::tools::compact::COMPACT_TOOL_NAME
            || !self.agent.dispatcher.offers(&call.function.name)
        {
            return None;
        }
        Some(
            self.agent
                .dispatch_compact(&call.function.arguments, sink)
                .await,
        )
    }
}

impl Agent {
    /// Run one user turn: append `input`, then loop
    /// (stream completion → emit deltas → execute tool calls → feed results
    /// back) until the model stops calling tools, or, when `max_steps` is
    /// capped, until the budget runs out.
    /// Always finishes with [`AgentEvent::Done`]. Each message is appended
    /// to the session file as it lands.
    pub async fn run_turn(
        &mut self,
        input: &str,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<DoneReason> {
        self.run_turn_with_images(input, Vec::new(), events).await
    }

    /// Like [`Self::run_turn`], but attach filesystem image paths to the user
    /// message for vision-capable models.
    pub async fn run_turn_with_images(
        &mut self,
        input: &str,
        images: Vec<std::path::PathBuf>,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<DoneReason> {
        if let Some(warning) = self.load_warning.take() {
            let _ = emit(&events, AgentEvent::Error(warning)).await;
        }
        let turn = timing::span(Kind::Turn, "");
        // Arm cancellation for this turn; a stale request from a previous
        // turn must not kill this one.
        self.cancel.clear();
        // The tool breakers judge one turn. Left tripped, the eight failures
        // that ended a continuous run's cycle ended every later cycle on its
        // first failing command.
        self.dispatcher.reset_failures();
        self.usage.begin_turn();
        *self.turn_billing() = None;
        self.ctx.billing = Some(Arc::new(self.billing()));
        self.turn_routing = None;
        // Republish to the plugin host bridge now that the turn's event
        // channel exists, so a plugin's `wizard.ui.notify` lands in *this*
        // turn's transcript rather than in the log.
        self.bind_host(Some(&events));
        let result = match self.turn_inner(input, &images, &events).await {
            Ok(reason) => {
                let _ = emit(&events, AgentEvent::Done { reason }).await;
                Ok(reason)
            }
            Err(mut err) => {
                let detail = format!("{err:#}");
                self.hooks
                    .stop_failure(
                        stop_failure_kind(&detail),
                        &detail,
                        self.mode,
                        Some(&events),
                    )
                    .await;
                if self.print {
                    err = crate::config::providers::advise_shell(err, &self.config.active());
                }
                let said = crate::llm::plain_error(&err);
                let shown = match crate::config::providers::advice(&err, &self.config.active()) {
                    Some(advice) if !self.print => format!("{said}\n{advice}"),
                    _ => said,
                };
                // A caller with something else to try says what failed itself,
                // and the turn is not the end of anything.
                if self.retry_limit.is_none() {
                    let _ = emit(&events, AgentEvent::Error(shown)).await;
                    let _ = emit(
                        &events,
                        AgentEvent::Done {
                            reason: DoneReason::Stopped,
                        },
                    )
                    .await;
                }
                Err(err)
            }
        };
        // However the turn ended, ultra's guidance goes with it.
        self.drop_ultra_guidance();
        // turn_end hooks: observational, fired however the turn ended.
        self.hooks.turn_end(self.mode, Some(&events)).await;
        self.record_turn_usage();
        // And the turn's event channel comes back out of the host bridge.
        //
        // Not tidiness: [`crate::ext::plugins::host::bind`] stores the binding in a
        // process-wide slot that outlives the turn, so the `Sender` cloned into
        // it above is a sender that never drops. Every caller who waits for the
        // channel to *close*, `fleet::run_collect_text` collects a turn's text
        // by draining until `recv` returns `None`, and it is not the only shape
        // like that, then waits forever, unless some other agent in the
        // process happens to bind afterwards and free it. That is a hang whose
        // presence depends on what else is running, which is the worst kind.
        //
        // Re-binding with no channel restores exactly the state the host had
        // before the turn: `wizard.ui.notify` goes back to the log, which is
        // where a notice with no transcript in front of it belongs.
        self.bind_host(None);
        turn.end(result.is_ok());
        result
    }

    /// Run `command` the user typed after `!`: one `execute` call through the
    /// same hooks and permission rules as the model's, shown like one, with no
    /// model step. The command and its output go into the conversation as a
    /// user message, the way Claude Code's bash mode records them, so the
    /// next prompt can refer to them.
    pub async fn run_shell(
        &mut self,
        command: &str,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<DoneReason> {
        self.cancel.clear();
        let call = ToolCall::new("execute", serde_json::json!({ "command": command }));
        let sink = Sink::Turn(events.clone());
        let outcome = TurnHost { agent: self }.dispatch(&call, &sink).await;
        if let Some(output) = &outcome.output {
            self.push(ChatMessage::user(bash_record(
                command,
                &result_body(output),
            )));
        }
        // no model step follows to notice a stop, and a stopped command is not a finished turn
        let reason = outcome.done.unwrap_or(match self.cancel.is_cancelled() {
            true => DoneReason::Stopped,
            false => DoneReason::Completed,
        });
        emit(&events, AgentEvent::Done { reason }).await;
        Ok(reason)
    }

    async fn turn_inner(
        &mut self,
        input: &str,
        images: &[std::path::PathBuf],
        events: &mpsc::Sender<AgentEvent>,
    ) -> Result<DoneReason> {
        // user_prompt_submit hooks: may veto the turn before the model sees
        // the prompt (the message is never pushed to history), or append
        // extra context to it.
        let input = match self
            .hooks
            .user_prompt_submit_with_prompt(input, self.mode, Some(events))
            .await
        {
            PromptSubmit::Block(reason) => {
                let _ = emit(
                    events,
                    AgentEvent::Error(format!(
                        "prompt blocked by user_prompt_submit hook: {reason}"
                    )),
                )
                .await;
                return Ok(DoneReason::Stopped);
            }
            PromptSubmit::Continue(Some(extra)) => {
                format!("{input}\n\n[user_prompt_submit hook]\n{extra}")
            }
            PromptSubmit::Continue(None) => input.to_string(),
        };
        self.hooks.turn_start(&input).await;
        // Turn boundary: a fresh checkpoint turn for the dispatcher's
        // snapshots, anchored in the session file so /rewind can truncate
        // here. Best-effort, a marker failure never blocks the turn.
        let turn = self.checkpoints.begin_turn();
        if let Err(err) = self.session.append_marker(turn, &input) {
            tracing::warn!("could not append turn marker: {err}");
        }
        let routed = self.route(&input, events).await;
        // Images the user attached (pasted into the TUI, passed on the command
        // line). They are read off disk here, size-capped and media-typed from
        // their bytes, and ride the user message as `Image`s, the same shape a
        // tool's or the model's own images travel in. One that cannot be read
        // is reported and skipped: the rest of the turn still runs.
        let mut attachments: Vec<crate::llm::Image> = Vec::with_capacity(images.len());
        for path in images {
            match crate::llm::Image::from_path(path) {
                Ok(image) => attachments.push(image),
                Err(err) => {
                    let notice = format!("could not attach {}: {err}", path.display());
                    tracing::warn!("{notice}");
                    emit(events, AgentEvent::Notice(notice)).await;
                }
            }
        }
        // What a candidate is shown as history. The request, and the note
        // routing may add behind it, both come after.
        let before_request = self.history.len();
        if attachments.is_empty() {
            self.push(ChatMessage::user(input.clone()));
        } else {
            self.push(ChatMessage::user_with_images(input.clone(), attachments));
        }
        if let Some(note) = routed {
            self.push(note);
        }

        // Ultra: the mixture-of-agents pre-phase. Candidates propose and judges
        // compare *before* the main loop starts, so their conclusions enter the
        // turn as one system note and the loop below, the only thing in this
        // session that may write, proceeds unchanged.
        //
        // Position is load-bearing. After the user push, so a cancellation here
        // leaves history exactly as a cancelled model stream does. Before
        // the loop, so a large guidance block is *accounted for* by the
        // compactor's first pass instead of overflowing the window behind it.
        // `ultra::run`
        // borrows `self` immutably and hands back an owned outcome, so those
        // borrows are over by the time history needs `&mut self`.
        if let Some(engine) = self.ultra.clone() {
            let outcome = ultra::run(
                &engine,
                &input,
                // The history as it stood *before* this request: it is already
                // pushed, and a candidate must not read its own brief twice.
                &self.history[..before_request],
                &self.client,
                &self.model,
                self.dispatcher.registry(),
                &self.hooks,
                // Bare: `ultra::run` wires this turn's event channel into the
                // context itself, since that is what its candidates' panes hang
                // off (see its doc comment).
                &self.ctx,
                &self.cancel,
                // The council's candidates dial the endpoint this turn is
                // already dialing, so they share its breaker: an outage one of
                // them hits is one the others do not have to prove again.
                &self.llm_breaker,
                events,
            )
            .await;
            match outcome {
                ultra::UltraOutcome::Guidance(guidance) => {
                    // The drafts and the verdict, verbatim, for the surface to
                    // keep: the candidates' panes retire off the rail long
                    // before this turn ends, and the guidance itself is never
                    // rendered, so without this the work the user just paid N×
                    // for would be unreadable everywhere.
                    let _ = emit(
                        events,
                        AgentEvent::UltraGuidance {
                            label: engine.label(),
                            guidance: guidance.clone(),
                        },
                    )
                    .await;
                    // History only, never the session: this is advice about the
                    // *one* request below it, so it is dropped again at the end
                    // of the turn (`drop_ultra_guidance`) and must not come back
                    // on `/resume` either. `push` would persist it as a system
                    // note, which is exactly what we do not want.
                    self.history.push(ChatMessage::system(guidance));
                }
                ultra::UltraOutcome::Skipped(reason) => {
                    let _ = emit(events, AgentEvent::Notice(format!("ultra: {reason}"))).await;
                }
                ultra::UltraOutcome::Cancelled => return Ok(DoneReason::Stopped),
            }
        }

        // Plan mode may have been set before the turn started (`/plan`,
        // `--plan`): bake the block in before the first completion is composed.
        // Every later flip happens inside a tool call, and `TurnHost::dispatch`
        // syncs there.
        self.sync_plan_prompt();

        let policy = Policy::turn(self);
        let sink = Sink::Turn(events.clone());
        let mut host = TurnHost { agent: self };
        // One interrupt for everything in flight. Ctrl-C, SIGTERM and the
        // deadline all raise the turn's cancel handle, and the model call, the
        // backoff sleeps, the tools and the foreground subagents all watch
        // that. [`cancelled_reason`] tells the deadline apart afterwards.
        let alarm = async {
            sleep_until_deadline(policy.deadline).await;
            if let Some(cancel) = &policy.cancel {
                cancel.cancel();
            }
            std::future::pending::<std::convert::Infallible>().await
        };
        let ran = tokio::select! {
            ran = run(&mut host, &policy, &sink) => ran,
            never = alarm => match never {},
        };
        match ran {
            Ok(ran) => Ok(ran.reason),
            // Endpoint breaker open: end the turn as a circuit breaker (rolled
            // back and clean in sovereign) rather than a hard error.
            Err(err) if err.is::<breaker::LlmBreakerOpen>() => Ok(DoneReason::CircuitBreaker),
            Err(err) => Err(err),
        }
    }

    /// Only an empty object requests the original pressure-gated compaction.
    async fn dispatch_compact(&mut self, args: &Value, sink: &Sink) -> CallOutcome {
        use crate::tools::compact::Selection;

        let name = crate::tools::compact::COMPACT_TOOL_NAME;
        if !sink.tool_started(name, args).await {
            return CallOutcome::ended("(not executed — turn ended early)", DoneReason::Stopped);
        }

        let output = match Selection::parse(args.clone()) {
            None if args.as_object().is_some_and(|a| a.is_empty())
                || *args == serde_json::json!({"action":"summarize"})
                || *args == serde_json::json!({"action":"summarize","offset":0,"ids":[]}) =>
            {
                self.summarize_for_tool(sink).await
            }
            None => ToolOutput::error(
                "Expected {}, action=list with optional offset, or action=forget with ids.",
            ),
            Some(list @ Selection::List { .. }) => list.apply(&mut self.history),
            Some(forget) => {
                if self
                    .hooks
                    .pre_compact("auto", None, self.mode, None)
                    .await
                    .is_some()
                {
                    ToolOutput::error("Nothing forgotten: blocked by PreCompact hook.")
                } else {
                    let output = forget.apply(&mut self.history);
                    if !output.is_error {
                        self.usage.clear_last_prompt();
                        self.hooks.post_compact("auto", "", self.mode, None).await;
                        sink.turn_event(AgentEvent::ContextSize {
                            tokens: self.context_tokens(),
                        })
                        .await;
                    }
                    output
                }
            }
        };
        if !sink.tool_finished(name, &output).await {
            return CallOutcome::ended(result_body(&output), DoneReason::Stopped);
        }
        CallOutcome {
            body: result_body(&output),
            failed: output.is_error,
            images: Vec::new(),
            nudge: None,
            done: None,
        }
    }

    async fn summarize_for_tool(&mut self, sink: &Sink) -> ToolOutput {
        // Under the floor a pass would bust the prompt cache for little gain,
        // so touch nothing and say so.
        let reading = self.context_pressure().await;
        if reading.below_compact_floor() {
            return ToolOutput::ok(format!(
                "Context is at {}%; nothing was compacted. Compaction happens \
                 automatically when the context is nearly full.",
                (reading.fill * 100.0).round() as i32
            ));
        }

        let began = std::time::Instant::now();
        let (outcome, used) = self.compact_with(&|_, _| {}, "auto", None).await;
        if let Some((used, billing)) = used {
            sink.usage(used, Some(billing), since(began)).await;
        }
        let pressure = self.context_pressure().await;
        let body = match &outcome {
            crate::agent::CompactOutcome::Cancelled => outcome.describe(),
            crate::agent::CompactOutcome::Nothing => {
                format!(
                    "{}; {}",
                    outcome.describe(),
                    pressure
                        .signal_line()
                        .trim_start_matches(CONTEXT_PRESSURE_HEADING)
                        .trim()
                )
            }
            crate::agent::CompactOutcome::Summarized(_)
            | crate::agent::CompactOutcome::Evicted(_)
            | crate::agent::CompactOutcome::Truncated { .. } => {
                format!(
                    "{}. Next-call pressure: {}",
                    outcome.describe(),
                    pressure
                        .signal_line()
                        .trim_start_matches(CONTEXT_PRESSURE_HEADING)
                        .trim()
                )
            }
        };
        let output = match &outcome {
            crate::agent::CompactOutcome::Truncated { .. } => ToolOutput::error(body),
            _ => ToolOutput::ok(body),
        };

        match &outcome {
            crate::agent::CompactOutcome::Summarized(_)
            | crate::agent::CompactOutcome::Evicted(_) => {
                sink.notice(outcome.describe()).await;
            }
            crate::agent::CompactOutcome::Truncated { .. } => {
                sink.error(outcome.describe()).await;
            }
            crate::agent::CompactOutcome::Nothing | crate::agent::CompactOutcome::Cancelled => {}
        }
        if outcome != crate::agent::CompactOutcome::Nothing {
            sink.turn_event(AgentEvent::ContextSize {
                tokens: self.context_tokens(),
            })
            .await;
        }
        output
    }
}

/// The error for a completion the provider cut off at its output-token
/// ceiling while the model was still emitting tool calls, or `None` when the
/// reply ended for any other reason.
///
/// A plain text truncation is survivable: what arrived is still what the
/// model said. A truncated *tool call* is not: the provider's decoder has to
/// turn a half-written arguments string into some JSON value, so it degrades
/// to `{}` or to a bare string, and dispatching that runs the tool with empty
/// arguments. For a shell command or a file edit that is not a smaller
/// version of what the model meant, it is a different action.
pub(crate) fn truncated_tool_call(
    done_reason: Option<&str>,
    tool_calls: &[ToolCall],
) -> Option<TruncatedToolCall> {
    let reason = done_reason?;
    if !is_length_cutoff(reason) {
        return None;
    }
    // The call that was in flight when the ceiling hit is the last one; the
    // ones before it are complete, but the batch is reported as a whole and
    // partial dispatch would leave the model's own message half-answered.
    let cut_off = tool_calls.last()?;
    Some(TruncatedToolCall {
        reason: reason.to_string(),
        tool: cut_off.function.name.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use futures_util::stream;
    use serde_json::{Value, json};

    use super::*;
    use crate::agent::budget;
    use crate::agent::session::Session;
    use crate::config::Config;
    use crate::ext::hooks::HookEngine;
    use crate::llm::provider::LlmProvider;
    use crate::llm::{ChatChunk, ChatStream};
    use crate::tools::registry::ToolRegistry;
    use crate::tools::{Tool, ToolContext, ToolError};

    /// One tool call, as a provider hands it back after decoding a truncated
    /// arguments string: the name survived, the arguments did not.
    fn empty_argument_call(name: &str) -> ToolCall {
        ToolCall::new(name, json!({}))
    }

    #[test]
    fn a_length_cutoff_mid_tool_call_is_an_error_not_a_dispatch() {
        let calls = vec![empty_argument_call("execute")];
        let truncated = truncated_tool_call(Some("length"), &calls).expect("must refuse");
        assert_eq!(truncated.tool, "execute");
        assert_eq!(truncated.reason, "length");
        // Anthropic spells the same cutoff differently.
        assert!(truncated_tool_call(Some("max_tokens"), &calls).is_some());

        // A normal stop, a tool-call stop, or no reason at all: nothing to
        // refuse.
        for reason in [Some("stop"), Some("tool_calls"), Some("tool_use"), None] {
            assert!(
                truncated_tool_call(reason, &calls).is_none(),
                "{reason:?} is not a cutoff"
            );
        }
        // A length cutoff with no tool call is ordinary text truncation: the
        // partial answer is still the model's answer, so it is kept.
        assert!(truncated_tool_call(Some("length"), &[]).is_none());
    }

    /// Provider that replays one canned chunk sequence per call, keeping every
    /// request that asked for one so a test can assert on what actually went
    /// out.
    #[derive(Debug)]
    struct ScriptedProvider {
        responses: Mutex<VecDeque<Vec<ChatChunk>>>,
        requests: Mutex<Vec<ChatRequest>>,
        /// Context window this provider reports, which is what the pressure
        /// bands are measured against.
        window: Option<u32>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<Vec<ChatChunk>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
                window: None,
            }
        }

        fn with_window(responses: Vec<Vec<ChatChunk>>, window: u32) -> Self {
            Self {
                window: Some(window),
                ..Self::new(responses)
            }
        }

        /// The requests this provider was sent, in order.
        fn requests(&self) -> Vec<ChatRequest> {
            self.requests.lock().unwrap().clone()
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
            self.requests.lock().unwrap().push(request);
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
            self.window
        }
        fn label(&self) -> String {
            "scripted:test".to_string()
        }
    }

    /// One `done` chunk carrying `message`, with no usage counters so it does
    /// not disturb the pressure bands a test set up.
    fn final_chunk(message: ChatMessage) -> ChatChunk {
        ChatChunk {
            message: Some(message),
            done: true,
            done_reason: Some("stop".to_string()),
            ..Default::default()
        }
    }

    /// An agent wired to `provider`, with `registry`'s tools, in `root`.
    fn test_agent(
        root: &std::path::Path,
        provider: Arc<ScriptedProvider>,
        registry: ToolRegistry,
    ) -> Agent {
        test_agent_with(root, provider, registry)
    }

    /// [`test_agent`] for a provider that is not the scripted one.
    fn test_agent_with(
        root: &std::path::Path,
        provider: Arc<dyn LlmProvider>,
        registry: ToolRegistry,
    ) -> Agent {
        let session = Session::create(root).expect("create session");
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            root.to_path_buf(),
            session.id.clone(),
        ));
        let mut agent = Agent::new(
            provider,
            registry,
            Config {
                // No retry ladder: a failing step must fail on the first
                // attempt rather than sleep through a backoff.
                retry_base_secs: 0,
                retry_max_secs: 0,
                ..Config::default()
            },
            Vec::new(),
            root.to_path_buf(),
            session,
            true,
            hooks,
        )
        .expect("build agent");
        agent.set_usage_log(Some(root.join("usage.jsonl")));
        agent
    }

    /// A tool that counts how often it was actually dispatched.
    struct CountingTool(Arc<AtomicUsize>);

    #[async_trait::async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &str {
            "execute"
        }
        fn description(&self) -> &str {
            "Run a shell command."
        }
        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": { "command": { "type": "string" } } })
        }
        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::ok("ran"))
        }
    }

    /// What a provider emits when the output-token ceiling lands in the middle
    /// of the arguments object: the tool name made it out, the arguments
    /// decoded to `{}`, and the finish reason says why.
    fn truncated_chunk() -> Vec<ChatChunk> {
        let mut assistant = ChatMessage::assistant("");
        assistant.push_tool_call(empty_argument_call("execute"));
        vec![ChatChunk {
            message: Some(assistant),
            done: true,
            done_reason: Some("length".to_string()),
            ..Default::default()
        }]
    }

    /// The same call, this time complete: what the re-ask is supposed to
    /// produce.
    fn whole_call_chunk() -> Vec<ChatChunk> {
        let mut assistant = ChatMessage::assistant("");
        assistant.push_tool_call(ToolCall::new(
            "execute",
            json!({ "command": "rm -f /tmp/one" }),
        ));
        vec![ChatChunk {
            message: Some(assistant),
            done: true,
            done_reason: Some("tool_calls".to_string()),
            ..Default::default()
        }]
    }

    /// Provider whose first stream opens and then never says anything, and
    /// whose second behaves.
    ///
    /// This is not a contrived shape: it is what a dropped connection looks
    /// like when the peer never sends a FIN, what a load balancer that idled a
    /// socket out looks like, and what a local runtime that died with its
    /// socket still open looks like. `stream.next()` neither resolves nor
    /// errors, forever.
    #[derive(Debug)]
    struct StallingProvider {
        stalled: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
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
            if self.stalled.swap(true, Ordering::SeqCst) {
                return Ok(futures_util::StreamExt::boxed(stream::iter(vec![Ok(
                    final_chunk(ChatMessage::assistant("back")),
                )])));
            }
            Ok(futures_util::StreamExt::boxed(stream::pending()))
        }
        async fn context_window(&self, _model: &str) -> Option<u32> {
            None
        }
        fn label(&self) -> String {
            "stalling:test".to_string()
        }
    }

    /// A wedged run and a stopped run look identical from a terminal, and this
    /// is the shape that produces the first one: a response body that never
    /// ends. The turn must not park inside `stream.next()` for as long as the
    /// process lives.
    ///
    /// Time is paused, so the ten-minute idle ceiling costs the test nothing.
    #[tokio::test(start_paused = true)]
    async fn a_stream_that_goes_silent_is_abandoned_and_redialed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let provider = Arc::new(StallingProvider {
            stalled: std::sync::atomic::AtomicBool::new(false),
        });
        let session = Session::create(&root).expect("create session");
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            root.clone(),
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
            root.clone(),
            session,
            true,
            hooks,
        )
        .expect("build agent");

        let (tx, mut rx) = mpsc::channel(256);
        let reason = agent
            .run_turn("say something", tx)
            .await
            .expect("the silent stream is a transient failure, not the end of the run");
        assert_eq!(reason, DoneReason::Completed);
        assert!(
            agent
                .history()
                .iter()
                .any(|message| message.text().contains("back")),
            "the redial produced the reply"
        );
        let mut errors = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::Error(message) = event {
                errors.push(message);
            }
        }
        assert!(
            errors
                .iter()
                .any(|message| message.contains("produced nothing")),
            "and the wait was reported rather than being silent: {errors:?}"
        );
    }

    /// A reply cut off mid tool call is not a hard error out of the loop:
    /// [`crate::headless`] turns a hard error into a dead run, so one over-long
    /// `write_file` call would end a mission that had been running for hours.
    ///
    /// The truncated call is never dispatched, but the turn re-asks once with
    /// a nudge to send something smaller, and carries on with whatever comes
    /// back.
    #[tokio::test]
    async fn a_truncated_tool_call_is_re_asked_smaller_rather_than_ending_the_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let provider = Arc::new(ScriptedProvider::new(vec![
            truncated_chunk(),
            whole_call_chunk(),
            vec![final_chunk(ChatMessage::assistant("deleted it"))],
        ]));

        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(Arc::clone(&dispatches))));
        let mut agent = test_agent(&root, Arc::clone(&provider), registry);

        let (tx, _rx) = mpsc::channel(256);
        let reason = agent
            .run_turn("delete the temp files", tx)
            .await
            .expect("the turn survives a truncation");
        assert_eq!(reason, DoneReason::Completed);
        assert_eq!(
            dispatches.load(Ordering::SeqCst),
            1,
            "the whole call ran once; the truncated one never did"
        );

        // The re-ask is what makes the second attempt different from the first.
        let requests = provider.requests();
        assert_eq!(requests.len(), 3, "truncated, re-asked, then continued");
        let nudge = requests[1]
            .messages
            .last()
            .expect("the re-ask carries a message");
        assert_eq!(nudge.role, Role::User);
        assert!(
            nudge.text().contains("output-token limit") && nudge.text().contains("execute"),
            "the nudge names the call that was cut off: {}",
            nudge.text()
        );

        // And it is advice about one request, so it is gone by the next one and
        // never reaches the record.
        assert!(
            !requests[2]
                .messages
                .iter()
                .any(|message| message.text().contains("output-token limit")),
            "the nudge does not linger into the following request"
        );
        assert!(
            !agent
                .history()
                .iter()
                .any(|message| message.text().contains("output-token limit")),
            "nor into history"
        );
    }

    /// What compaction must not mistake for the user's words: every user-role
    /// message the loop writes itself, tool output under the JSON protocol
    /// included.
    #[test]
    fn the_loop_recognizes_its_own_user_messages() {
        let feedback = tool_feedback(
            false,
            vec![ToolResultBlock {
                tool_use_id: "id".to_string(),
                name: "execute".to_string(),
                content: "a build log".to_string(),
                is_error: None,
            }],
        );
        assert_eq!(feedback.role, Role::User);
        for text in [
            feedback.text(),
            format!("{STOP_HOOK_PREFIX}the tests fail"),
            format!("{TOOL_IMAGES_PREFIX}read_file`:"),
            PROMISE_NUDGE.to_string(),
            CUT_OFF_NUDGE.to_string(),
            NO_CALL_NUDGE.to_string(),
            LAST_STEP_NOTICE.to_string(),
            SKIP_NOTICE.to_string(),
        ] {
            assert!(is_loop_text(&text), "{text}");
        }
        for text in [
            "fix the parser",
            "Tool results are wrong, look again",
            "Stop. hook feedback later",
        ] {
            assert!(!is_loop_text(text), "{text}");
        }
    }

    /// The other cutoff, which has the opposite remedy.
    ///
    /// `is_context_overflow` is "exposed so a caller that can drive
    /// compaction, rather than only report, can tell them apart", and this
    /// turn is that caller: the two cutoffs must not be handled identically. A
    /// history that no longer fits gets smaller by being compacted, not by the
    /// model writing a shorter tool call, and telling it to write a shorter one
    /// is advice that cannot work.
    #[tokio::test]
    async fn a_context_overflow_compacts_before_asking_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();

        let mut cut_off = ChatMessage::assistant("");
        cut_off.push_tool_call(empty_argument_call("execute"));
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![ChatChunk {
                message: Some(cut_off),
                done: true,
                done_reason: Some("context_length_exceeded".to_string()),
                ..Default::default()
            }],
            // The compaction pass's own summary call.
            vec![final_chunk(ChatMessage::assistant("everything so far"))],
            vec![final_chunk(ChatMessage::assistant("carrying on"))],
        ]));
        let mut agent = test_agent(&root, Arc::clone(&provider), ToolRegistry::new());
        // Enough history for the compactor to have a middle span to cut.
        for step in 0..(crate::agent::context::KEEP_RECENT + 6) {
            agent.push(ChatMessage::user(format!("turn {step}")));
        }
        let before = agent.history().len();

        let (tx, _rx) = mpsc::channel(256);
        let reason = agent
            .run_turn("keep going", tx)
            .await
            .expect("an overflow is recovered, not fatal");
        assert_eq!(reason, DoneReason::Completed);
        assert!(
            agent.history().len() < before,
            "the history was compacted before the retry: {before} → {}",
            agent.history().len()
        );

        let requests = provider.requests();
        assert_eq!(requests.len(), 3, "cut off, summarized, then re-asked");
        let nudge = requests[2].messages.last().expect("the re-ask's nudge");
        assert!(
            nudge.text().contains("context") && nudge.text().contains("compacted"),
            "the nudge names the right ceiling and the remedy applied: {}",
            nudge.text()
        );
        assert!(
            !nudge.text().contains("output-token limit"),
            "and does not give the other cutoff's advice: {}",
            nudge.text()
        );
    }

    #[tokio::test]
    async fn a_second_truncation_in_a_row_still_fails_the_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();

        // Cut off, nudged to send something smaller, and cut off again: the
        // model is not listening, and a third full prompt would only buy the
        // same answer.
        let provider = Arc::new(ScriptedProvider::new(vec![
            truncated_chunk(),
            truncated_chunk(),
        ]));

        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(Arc::clone(&dispatches))));

        let mut agent = test_agent(&root, provider, registry);

        let (tx, mut rx) = mpsc::channel(256);
        let err = agent
            .run_turn("delete the temp files", tx)
            .await
            .expect_err("a truncated tool call fails the turn");
        let chain = format!("{err:#}");
        assert!(chain.contains("output-token limit"), "got: {chain}");
        assert!(chain.contains("execute"), "got: {chain}");

        assert_eq!(
            dispatches.load(Ordering::SeqCst),
            0,
            "the tool must never run with the arguments that survived truncation"
        );
        // The failure is surfaced, not swallowed.
        let mut errors = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::Error(message) = event {
                errors.push(message);
            }
        }
        assert!(
            errors.iter().any(|message| message.contains("execute")),
            "the user is told which call was cut off: {errors:?}"
        );
    }

    #[test]
    fn only_an_unfinished_reply_is_told_to_go_on() {
        assert_eq!(unfinished_nudge(Some("length")), Some(CUT_OFF_NUDGE));
        assert_eq!(unfinished_nudge(Some("max_tokens")), Some(CUT_OFF_NUDGE));
        assert_eq!(unfinished_nudge(Some("tool_calls")), Some(NO_CALL_NUDGE));
        assert_eq!(unfinished_nudge(Some("tool_use")), Some(NO_CALL_NUDGE));
        for reason in [
            Some("stop"),
            Some("end_turn"),
            Some("context_length_exceeded"),
            None,
        ] {
            assert_eq!(unfinished_nudge(reason), None, "{reason:?}");
        }
    }

    fn stopped_with(text: &str, reason: &str) -> Vec<ChatChunk> {
        vec![ChatChunk {
            done_reason: Some(reason.to_string()),
            ..final_chunk(ChatMessage::assistant(text))
        }]
    }

    fn sovereign_agent(
        root: &std::path::Path,
        provider: Arc<ScriptedProvider>,
        registry: ToolRegistry,
    ) -> Agent {
        let mut agent = test_agent(root, provider, registry);
        agent.set_mode(crate::config::Mode::Sovereign);
        agent
    }

    #[tokio::test]
    async fn a_sovereign_reply_cut_off_by_length_is_told_to_go_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let provider = Arc::new(ScriptedProvider::new(vec![
            stopped_with("The cause is", "length"),
            vec![final_chunk(ChatMessage::assistant(
                "the null check. Fixed.",
            ))],
        ]));
        let mut agent = sovereign_agent(dir.path(), Arc::clone(&provider), ToolRegistry::new());

        let (tx, _rx) = mpsc::channel(256);
        let reason = agent.run_turn("fix it", tx).await.expect("turn ok");
        assert_eq!(reason, DoneReason::Completed);
        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "cut off, then continued");
        assert_eq!(requests[1].messages.last().unwrap().text(), CUT_OFF_NUDGE);
    }

    #[tokio::test]
    async fn a_sovereign_tool_stop_with_no_call_is_asked_for_the_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let provider = Arc::new(ScriptedProvider::new(vec![
            stopped_with("Deleting the temp file.", "tool_calls"),
            whole_call_chunk(),
            vec![final_chunk(ChatMessage::assistant("deleted it"))],
        ]));
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(Arc::clone(&dispatches))));
        let mut agent = sovereign_agent(dir.path(), Arc::clone(&provider), registry);

        let (tx, _rx) = mpsc::channel(256);
        let reason = agent.run_turn("delete it", tx).await.expect("turn ok");
        assert_eq!(reason, DoneReason::Completed);
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
        let requests = provider.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].messages.last().unwrap().text(), NO_CALL_NUDGE);
    }

    #[tokio::test]
    async fn a_reply_that_keeps_getting_cut_off_ends_at_the_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cut = || stopped_with("and then", "length");
        let provider = Arc::new(ScriptedProvider::new(vec![cut(), cut(), cut(), cut()]));
        let mut agent = sovereign_agent(dir.path(), Arc::clone(&provider), ToolRegistry::new());

        let (tx, _rx) = mpsc::channel(256);
        let reason = agent.run_turn("go", tx).await.expect("turn ok");
        assert_eq!(reason, DoneReason::Completed);
        assert_eq!(provider.requests().len(), 1 + CONTINUE_LIMIT as usize);
    }

    /// The cached-prefix invariant, stated against two real requests.
    ///
    /// The live pressure note carries a token count that moves every step. It
    /// must not ride a `Role::System` message: Anthropic's adapter hoists
    /// every one of those into the request's top-level `system` field, so the
    /// cached prefix would be rewritten on every single request. That does not
    /// merely fail to hit: each miss is also a cache *write*, billed at 1.25x,
    /// so caching would cost more than not caching at all. As a trailing
    /// user block the note sits after everything cacheable and the prefix does
    /// not move.
    #[tokio::test]
    async fn the_pressure_note_leaves_the_cached_prefix_byte_identical() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        // Two identical replies: the two requests below differ in nothing but
        // whether the pressure note rides along.
        let provider = Arc::new(ScriptedProvider::with_window(
            vec![
                vec![final_chunk(ChatMessage::assistant("ok"))],
                vec![final_chunk(ChatMessage::assistant("ok"))],
            ],
            200_000,
        ));
        let mut agent = test_agent(&root, Arc::clone(&provider), ToolRegistry::new());
        agent.push(ChatMessage::user("do the thing"));

        let (tx, _rx) = mpsc::channel(64);
        let sink = Sink::Turn(tx);
        let policy = Policy::turn(&agent);
        let mut host = TurnHost { agent: &mut agent };

        // First request: comfortable headroom, so there is no note to add.
        let reading = measure(&host, &policy).await;
        let injected = attach_notes(&mut host, &policy, &reading);
        assert_eq!(injected, 0, "a fresh session with no deadline adds nothing");
        completion(&host, &policy, &sink)
            .await
            .expect("first completion streams");

        // Second request: same history, but the backend has now reported a
        // prompt filling 60% of the window, which is the elevated band.
        host.agent.usage.record(Some(120_000), Some(1));
        let reading = measure(&host, &policy).await;
        let injected = attach_notes(&mut host, &policy, &reading);
        assert_eq!(injected, 1, "60% of the window must raise the signal");
        completion(&host, &policy, &sink)
            .await
            .expect("second completion streams");
        detach_notes(&mut host, injected);

        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        let (plain, pressured) = (&requests[0].messages, &requests[1].messages);
        assert_eq!(
            pressured.len(),
            plain.len() + 1,
            "the note must be the only difference between the two requests"
        );
        for (index, (before, after)) in plain.iter().zip(pressured.iter()).enumerate() {
            assert_eq!(
                serde_json::to_string(before).expect("serialize"),
                serde_json::to_string(after).expect("serialize"),
                "message {index} of the prefix moved between the two requests"
            );
        }

        // The note is a trailing user block, which is what keeps the prefix
        // still: an adapter that hoists system messages has nothing to hoist.
        let note = pressured.last().expect("the note");
        assert_eq!(note.role, Role::User, "a system note would move the prefix");
        assert!(note.text().starts_with(CONTEXT_PRESSURE_HEADING));

        // The projection Anthropic actually caches: every Role::System message
        // in the history, joined. Byte-identical, with and without pressure.
        let system_of = |messages: &[ChatMessage]| -> Vec<String> {
            messages
                .iter()
                .filter(|message| message.role == Role::System)
                .map(ChatMessage::text)
                .collect()
        };
        assert_eq!(
            system_of(plain),
            system_of(pressured),
            "the cached system prefix must not mutate with the token count"
        );

        // And it is gone again the moment the completion it was for is over.
        assert!(
            agent
                .history
                .iter()
                .all(|message| !message.text().starts_with(CONTEXT_PRESSURE_HEADING)),
            "the note is ephemeral"
        );
    }

    /// Each request of a run repeats the one before it byte for byte, on every
    /// wire, up to where that request's per-step notes began. A provider
    /// caches by prefix, so anything that moved there would be billed again
    /// in full on every step.
    #[tokio::test]
    async fn every_step_repeats_the_last_request_up_to_its_notes() {
        const STEPS: u64 = 8;
        let dir = tempfile::tempdir().expect("tempdir");
        // Reported prompts in the elevated band and growing, so a pressure
        // note with a new number rides every step, beside the clock.
        let mut responses: Vec<Vec<ChatChunk>> = (0..STEPS)
            .map(|step| {
                let mut call = ChatMessage::assistant(format!("step {step}"));
                call.push_tool_call(ToolCall::new("execute", json!({ "command": "ls" })));
                if step % 3 == 0 {
                    call.push_tool_call(ToolCall::new("execute", json!({ "command": "pwd" })));
                }
                vec![ChatChunk {
                    prompt_eval_count: Some(110_000 + step * 2_000),
                    done_reason: Some("tool_calls".to_string()),
                    ..final_chunk(call)
                }]
            })
            .collect();
        responses.push(vec![final_chunk(ChatMessage::assistant("done"))]);
        let provider = Arc::new(ScriptedProvider::with_window(responses, 200_000));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(BlobTool(64)));
        let mut agent = test_agent(dir.path(), Arc::clone(&provider), registry);
        agent.set_time_budget(Some(TimeBudget::new(
            Instant::now(),
            Duration::from_secs(3600),
            budget::DEFAULT_WRAP_UP_AT,
            budget::DEFAULT_FINISH_AT,
        )));
        let (tx, _rx) = mpsc::channel(256);
        agent.run_turn("go", tx).await.expect("turn ok");

        let requests = provider.requests();
        assert_eq!(requests.len() as u64, STEPS + 1);
        let anthropic = crate::llm::providers::anthropic::AnthropicProvider::new(
            "http://127.0.0.1:9",
            "claude-sonnet-5-5",
            "",
        );
        let openai = crate::llm::wire::OpenAiProvider::new("http://127.0.0.1:9/v1", "grok-4.7", "")
            .with_prompt_cache_key(crate::llm::wire::prompt_cache_key);
        // A breakpoint marker moves to the newest message by design and is
        // not part of what the provider matches.
        let bodies = |request: &ChatRequest| {
            let mut bodies = [
                ("anthropic", anthropic.build_request_body(request)),
                ("openai", openai.build_request_body(request)),
            ];
            bodies
                .iter_mut()
                .for_each(|(_, body)| strip_cache_control(body));
            bodies
        };
        let notes = |request: &ChatRequest| {
            let is_note = |message: &&ChatMessage| {
                let text = message.text();
                message.role == Role::User
                    && (text.starts_with(CONTEXT_PRESSURE_HEADING)
                        || text.starts_with(TIME_BUDGET_HEADING))
            };
            request.messages.iter().rev().take_while(is_note).count()
        };
        assert_eq!(notes(&requests[STEPS as usize]), 2, "pressure and clock");
        for (step, pair) in requests.windows(2).enumerate() {
            let notes = notes(&pair[0]);
            assert!(notes > 0, "step {step} carries the clock");
            for ((wire, mut before), (_, mut after)) in
                bodies(&pair[0]).into_iter().zip(bodies(&pair[1]))
            {
                let before_messages = before["messages"].take();
                let after_messages = after["messages"].take();
                assert_eq!(
                    before, after,
                    "{wire}: step {step} changed the request head"
                );
                let kept = before_messages.as_array().expect("messages").len() - notes;
                for index in 0..kept {
                    assert_eq!(
                        before_messages[index].to_string(),
                        after_messages[index].to_string(),
                        "{wire}: step {step} moved message {index} of the cached prefix"
                    );
                }
            }
        }
    }

    fn strip_cache_control(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("cache_control");
                map.values_mut().for_each(strip_cache_control);
            }
            Value::Array(items) => items.iter_mut().for_each(strip_cache_control),
            _ => {}
        }
    }

    /// A run with no deadline is the run it always was: no time note anywhere
    /// in any request. This is the whole "interactive sessions are unchanged"
    /// claim, asserted rather than asserted about.
    #[tokio::test]
    async fn a_run_with_no_deadline_says_nothing_about_time() {
        let dir = tempfile::tempdir().expect("tempdir");
        let provider = Arc::new(ScriptedProvider::new(vec![vec![final_chunk(
            ChatMessage::assistant("done"),
        )]]));
        let mut agent = test_agent(dir.path(), Arc::clone(&provider), ToolRegistry::new());
        let (tx, _rx) = mpsc::channel(64);
        agent.run_turn("go", tx).await.expect("turn ok");

        assert!(
            provider.requests()[0]
                .messages
                .iter()
                .all(|message| !message.text().starts_with(TIME_BUDGET_HEADING)),
            "no --max-hours, no note"
        );
    }

    /// With a deadline, every step's request ends with the clock, and the
    /// wording follows the stage the run is in.
    #[tokio::test]
    async fn a_timed_run_carries_the_clock_on_every_step() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut call = ChatMessage::assistant("");
        call.push_tool_call(ToolCall::new("execute", json!({ "command": "ls" })));
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![final_chunk(call)],
            vec![final_chunk(ChatMessage::assistant("done"))],
        ]));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(BlobTool(8)));
        let mut agent = test_agent(dir.path(), Arc::clone(&provider), registry);
        agent.set_time_budget(Some(TimeBudget::new(
            Instant::now(),
            Duration::from_secs(3600),
            budget::DEFAULT_WRAP_UP_AT,
            budget::DEFAULT_FINISH_AT,
        )));

        let (tx, _rx) = mpsc::channel(256);
        agent.run_turn("go", tx).await.expect("turn ok");

        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        for (step, request) in requests.iter().enumerate() {
            let note = request.messages.last().expect("a last message");
            assert_eq!(note.role, Role::User, "a system note would move the prefix");
            let text = note.text();
            assert!(
                text.starts_with("[time budget] 59m") && text.ends_with("of 1h left."),
                "step {step} note was {text:?}"
            );
        }
        assert!(
            agent
                .history
                .iter()
                .all(|message| !message.text().starts_with(TIME_BUDGET_HEADING)),
            "the note is ephemeral"
        );
    }

    /// Past the wrap-up threshold the note asks for the file and names the one
    /// the task called for that is not there.
    #[tokio::test]
    async fn the_late_note_names_a_deliverable_that_is_not_on_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let provider = Arc::new(ScriptedProvider::new(vec![vec![final_chunk(
            ChatMessage::assistant("done"),
        )]]));
        let mut agent = test_agent(dir.path(), Arc::clone(&provider), ToolRegistry::new());
        let wanted = dir.path().join("answer.txt");
        agent.set_time_budget(Some(
            TimeBudget::new(
                Instant::now() - Duration::from_secs(70),
                Duration::from_secs(100),
                budget::DEFAULT_WRAP_UP_AT,
                budget::DEFAULT_FINISH_AT,
            )
            .with_deliverables(vec![wanted.clone()]),
        ));

        let (tx, _rx) = mpsc::channel(64);
        agent
            .run_turn("write answer.txt", tx)
            .await
            .expect("turn ok");

        let note = provider.requests()[0]
            .messages
            .last()
            .expect("a last message")
            .text();
        assert!(
            note.contains("Get the deliverable on disk now"),
            "wrap-up wording missing from {note:?}"
        );
        assert!(
            note.ends_with(&format!("Not written yet: {}.", wanted.display())),
            "the missing path is not named in {note:?}"
        );
    }

    /// The deadline ends a call that is still in flight. A deadline checked
    /// only between steps would let a reply that was still streaming when the
    /// clock ran out finish, dispatch its tool calls, and write to the
    /// workspace after the run was supposed to be over.
    #[tokio::test]
    async fn the_deadline_ends_a_model_call_that_is_still_streaming() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The first stream this provider opens never says anything, which is
        // exactly the state a run is in when its clock runs out mid-call.
        let mut agent = test_agent_with(
            dir.path(),
            Arc::new(StallingProvider {
                stalled: std::sync::atomic::AtomicBool::new(false),
            }),
            ToolRegistry::new(),
        );
        agent.set_time_budget(Some(TimeBudget::new(
            Instant::now(),
            Duration::from_millis(200),
            budget::DEFAULT_WRAP_UP_AT,
            budget::DEFAULT_FINISH_AT,
        )));

        let (tx, _rx) = mpsc::channel(64);
        let started = Instant::now();
        let reason = agent.run_turn("go", tx).await.expect("turn ok");
        assert_eq!(reason, DoneReason::TimeLimit);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the run outlived its deadline by {:?}",
            started.elapsed()
        );
    }

    /// Test tool returning a fixed blob of `0` characters.
    struct BlobTool(usize);

    #[async_trait::async_trait]
    impl Tool for BlobTool {
        fn name(&self) -> &str {
            "execute"
        }
        fn description(&self) -> &str {
            "Run a shell command."
        }
        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": { "command": { "type": "string" } } })
        }
        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::ok("B".repeat(self.0)))
        }
    }

    /// The everyday cost this avoids: a working session's old tool output
    /// would be re-sent whole on every step until a compaction that, on a 500k
    /// window, never comes. Instead it stops being sent long before that, and
    /// the pass is free: no summarization call, no compaction note.
    #[tokio::test]
    async fn old_tool_results_shrink_between_steps_without_a_compaction() {
        const STEPS: usize = 20;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();

        let mut script: Vec<Vec<ChatChunk>> = (0..STEPS)
            .map(|step| {
                let mut reply = ChatMessage::assistant("");
                reply.push_tool_call(ToolCall::new(
                    "execute",
                    json!({ "command": format!("cargo test step{step}") }),
                ));
                vec![final_chunk(reply)]
            })
            .collect();
        script.push(vec![final_chunk(ChatMessage::assistant("done"))]);

        let provider = Arc::new(ScriptedProvider::with_window(script, 500_000));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(BlobTool(20_000)));
        let mut agent = test_agent(&root, Arc::clone(&provider), registry);
        agent.config.prune_after_tokens = 4_000;

        let (tx, _rx) = mpsc::channel(256);
        agent.run_turn("go", tx).await.expect("turn ok");

        let requests = provider.requests();
        assert_eq!(requests.len(), STEPS + 1);
        let last = &requests[STEPS];
        assert!(
            last.messages
                .iter()
                .all(|message| !message.text().contains(context::COMPACT_SUMMARY_HEADING)),
            "nothing was summarized: the pass costs no model call"
        );
        let elided = last
            .messages
            .iter()
            .flat_map(ChatMessage::tool_results)
            .filter(|result| result.content.contains("elided"))
            .count();
        assert!(elided >= 10, "old results were cut down: {elided}");

        // The newest results are still there whole, and the prompt is a
        // fraction of the one the same session sends without pruning.
        let whole = last
            .messages
            .iter()
            .flat_map(ChatMessage::tool_results)
            .filter(|result| result.content.len() == 20_000)
            .count();
        assert!(whole >= 4, "recent results are carried verbatim: {whole}");
        let sent = crate::llm::estimate_history_tokens(&last.messages);
        let unpruned = STEPS as u64 * 20_000 / 4;
        assert!(
            sent < unpruned / 2,
            "the prompt is under half of what {STEPS} whole results would be: {sent}"
        );

        // And the record kept every byte: the session file is what a pruned
        // result points at.
        let session = agent.session().load_history().expect("session");
        assert_eq!(
            session
                .iter()
                .flat_map(ChatMessage::tool_results)
                .filter(|result| result.content.len() == 20_000)
                .count(),
            STEPS,
            "every result is on disk in full"
        );
    }

    /// A program the model wrote out while thinking is gone at the next step,
    /// because reasoning is not sent back. One trial drafted the same 1,400
    /// line file eleven times and never called `write_file`. Saving it costs
    /// nothing and turns the next step into a `cp`.
    #[tokio::test]
    async fn a_program_drafted_in_reasoning_is_saved_and_its_path_handed_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let program: String = (0..40).map(|n| format!("let x{n} = {n};\n")).collect();

        let mut reply = ChatMessage::new(
            Role::Assistant,
            vec![ContentBlock::Thinking(ThinkingBlock {
                thinking: format!("Here is the interpreter:\n\n```javascript\n{program}```\n"),
                signature: None,
                data: None,
            })],
        );
        reply.push_tool_call(ToolCall::new("execute", json!({ "command": "ls" })));

        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![final_chunk(reply)],
            vec![final_chunk(ChatMessage::assistant("done"))],
        ]));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(Arc::new(AtomicUsize::new(0)))));
        let mut agent = test_agent(&root, Arc::clone(&provider), registry);
        let drafts_dir = Config::drafts_dir()
            .expect("drafts dir")
            .join(&agent.session().id);

        let (tx, _rx) = mpsc::channel(256);
        agent
            .run_turn("write an interpreter", tx)
            .await
            .expect("turn ok");

        let saved: Vec<std::path::PathBuf> = std::fs::read_dir(&drafts_dir)
            .expect("the draft directory exists")
            .map(|entry| entry.expect("entry").path())
            .collect();
        assert_eq!(saved.len(), 1, "one draft, {saved:?}");
        assert_eq!(
            saved[0].extension().and_then(|e| e.to_str()),
            Some("js"),
            "named for the fence: {:?}",
            saved[0]
        );
        assert_eq!(
            std::fs::read_to_string(&saved[0]).expect("read the draft"),
            program
        );

        let requests = provider.requests();
        let note = requests[1]
            .messages
            .iter()
            .map(ChatMessage::text)
            .find(|text| text.contains("Saved from your reasoning"))
            .expect("the next step is told where the file is");
        assert!(note.contains(&saved[0].display().to_string()), "{note}");
        assert!(note.contains("40-line javascript block"), "{note}");
    }

    /// Reasoning has to survive the step boundary, or a provider that keeps no
    /// server-side state (the Responses API with `store: false`) hands the
    /// model its own tool results with none of the thinking that asked for
    /// them, and it derives the lot again on every step, billed every time.
    #[tokio::test]
    async fn reasoning_rides_the_assistant_turn_into_the_next_request() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();

        // Step one: the model reasons, then calls a tool. The reasoning
        // arrives as a thinking block on the reply, the shape every adapter
        // that can replay reasoning decodes into.
        let mut thinking_reply = ChatMessage::new(
            Role::Assistant,
            vec![ContentBlock::Thinking(ThinkingBlock {
                thinking: "list the directory first".to_string(),
                signature: Some("rs_1".to_string()),
                data: Some("gAAAAAB-opaque".to_string()),
            })],
        );
        thinking_reply.push_tool_call(ToolCall::new("execute", json!({ "command": "ls" })));

        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![final_chunk(thinking_reply)],
            vec![final_chunk(ChatMessage::assistant("all done"))],
        ]));
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(Arc::clone(&dispatches))));
        let mut agent = test_agent(&root, Arc::clone(&provider), registry);

        let (tx, _rx) = mpsc::channel(256);
        agent
            .run_turn("what is in here", tx)
            .await
            .expect("turn ok");
        assert_eq!(dispatches.load(Ordering::SeqCst), 1, "the tool ran");

        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "one call, then the follow-up");
        let assistant = requests[1]
            .messages
            .iter()
            .find(|message| message.role == Role::Assistant)
            .expect("the first step's turn is in the second request");

        // The thinking block is there, verbatim, and it comes *before* the
        // call it produced: every API that takes reasoning back replays a turn
        // in the order the model emitted it.
        let ContentBlock::Thinking(replayed) = &assistant.content[0] else {
            panic!("reasoning must lead the turn: {:?}", assistant.content);
        };
        assert_eq!(replayed.data.as_deref(), Some("gAAAAAB-opaque"));
        assert_eq!(replayed.signature.as_deref(), Some("rs_1"));
        assert_eq!(replayed.thinking, "list the directory first");
        assert_eq!(assistant.tool_calls().len(), 1);

        // Reasoning is not answer text, so it stays out of what the message
        // says and out of every surface that renders it.
        assert!(
            !assistant.text().contains("list the directory"),
            "reasoning is not the reply: {:?}",
            assistant.text()
        );

        // It is persisted with the turn, so `/resume` brings it back rather
        // than making the next session re-derive it.
        let persisted = agent.session().load_history().expect("session loads");
        assert!(
            persisted.iter().any(|message| message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Thinking(block)
                    if block.data.as_deref() == Some("gAAAAAB-opaque")))),
            "the session file keeps the reasoning: {persisted:?}"
        );
    }

    /// Whether `line` opens a step loop: the `for` header of a run that
    /// cycles a model over a step budget.
    ///
    /// Two shapes, because a fork can arrive under either name. The bound is
    /// what the loop is always counted against, whatever the binding ends up
    /// being; the binding is what it has always been called.
    ///
    /// A step loop counts a budget, so the name alone is not enough to be one.
    /// `for step ` matched anything that happened to iterate something called
    /// steps, `for step in sudo_install_plan(…)` in `update.rs` walks two
    /// `sudo` argv vectors, and the guard read it as a second agent loop and
    /// forced a rename that had nothing to do with the thing being guarded.
    /// Under the name-only rule the binding must therefore also range over
    /// something, which iterating a collection does not.
    fn is_a_step_loop(line: &str) -> bool {
        let line = line.trim_start();
        if !line.starts_with("for ") {
            return false;
        }
        if line.contains("max_steps") || line.contains("last_step()") {
            return true;
        }
        (line.starts_with("for step ") || line.starts_with("for _step ")) && line.contains("..")
    }

    /// Production source of `path`: everything before its test module. A
    /// fixture that walks eight fake steps is not a second agent loop.
    fn without_tests(source: &str) -> &str {
        source
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(source, |(before, _)| before)
    }

    /// Every `.rs` file under `dir` that is not itself a test file.
    fn sources(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && path.file_name().is_some_and(|name| name != "tests.rs")
            {
                found.push(path);
            }
        }
    }

    /// **The anti-fork test.** There is one step loop in this program.
    ///
    /// A second copy of the loop (in `subagent::spawn`, say) drifts from the
    /// first: no compaction, no circuit breaker, no deadline, nothing that
    /// could interrupt it. Each of those would be fixed in the parent and then
    /// found again in the copy, and a council fans N sub-runs out per turn, so
    /// every one of them is worth N.
    ///
    /// Grepping is the honest instrument here, for the same reason it is in
    /// `commands::surface`: a runtime assertion cannot observe a loop that a
    /// future call site would introduce, and what this guards against is not a
    /// wrong answer but a second place to have to remember.
    #[test]
    fn steps_do_not_fork() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        assert!(files.len() > 50, "the scan found the tree: {}", files.len());

        let mut loops: Vec<String> = Vec::new();
        for path in &files {
            let source = std::fs::read_to_string(path).expect("read a source file");
            let rel = path.strip_prefix(&root).expect("under src");
            for (number, line) in without_tests(&source).lines().enumerate() {
                if is_a_step_loop(line) {
                    loops.push(format!("{}:{}", rel.display(), number + 1));
                }
            }
        }
        assert_eq!(
            loops.len(),
            1,
            "there is one step loop, in agent/turn.rs, and every run in the process \
             goes through it. These are the loops found:\n{}",
            loops.join("\n")
        );
        assert!(
            loops[0].starts_with("agent/turn.rs:"),
            "and it is this module's: {}",
            loops[0]
        );
    }

    /// The scan above has to recognize the shapes a second loop is written in,
    /// or it passes because it cannot see one rather than because there is
    /// none.
    #[test]
    fn the_scan_knows_what_a_second_step_loop_looks_like() {
        // The loop as it stands, and as it stood in the copy.
        assert!(is_a_step_loop("    for step in 1..=policy.max_steps {"));
        assert!(is_a_step_loop("    for step in 1..=max_steps {"));
        // Renaming the binding does not hide it, and neither does taking the
        // budget from somewhere else.
        assert!(is_a_step_loop("        for turn in 1..=config.max_steps {"));
        assert!(is_a_step_loop("        for n in 1..=budget.last_step() {"));
        // Loops that are not this one stay out of it: a council's rounds, a
        // retry ladder, a scan over history.
        assert!(!is_a_step_loop(
            "                for round in 1..=*rounds {"
        ));
        assert!(!is_a_step_loop("        for message in history {"));
        assert!(!is_a_step_loop("    let max_steps = config.max_steps;"));
        // And a loop over a collection that happens to hold steps is not a
        // step loop either, however its binding is spelled. This exact line
        // cost `update.rs` a rename.
        assert!(!is_a_step_loop(
            "        for step in sudo_install_plan(staged, dest_exe, &backup) {"
        ));
        assert!(!is_a_step_loop("    for step in plan.steps {"));
        assert!(!is_a_step_loop("    for _step in recipe.iter() {"));
    }

    /// A second loop that talks to a model has to climb the retry ladder, or
    /// it is a loop with no circuit breaker, which is the worse bug: `/ultra`
    /// would spend N × 7 requests proving one outage. Pinning the
    /// call site is what makes "one loop" mean "one place that dials", the way
    /// `trust` pins which files may prompt on a terminal.
    #[test]
    fn only_the_loop_climbs_the_ladder() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        // Assembled, or the needle would match this assertion.
        let needle = concat!(".cli", "mb(");
        let mut callers: Vec<String> = Vec::new();
        for path in &files {
            let source = std::fs::read_to_string(path).expect("read a source file");
            if without_tests(&source).contains(needle) {
                callers.push(
                    path.strip_prefix(&root)
                        .expect("under src")
                        .display()
                        .to_string(),
                );
            }
        }
        assert_eq!(
            callers,
            vec!["agent/turn.rs".to_string()],
            "every model call in the process climbs the one ladder, from the one loop"
        );
    }

    /// And a second loop that runs tools has to go through the one dispatcher.
    /// Only this module (the loop, and the turn's host), the sub-run's host and
    /// code mode's bridge may hand it a call; anything else is a caller quietly
    /// running a tool with some pipeline stage missing, a hook, a checkpoint, a
    /// breaker.
    ///
    /// `tools/code.rs` is on the list for the same reason `agent/subagent.rs`
    /// is, and adding it is the point of the feature rather than an exception to
    /// it: a Lua program calls Wizard's tools through `Dispatcher::sub_run`, so
    /// every call it makes is hooked, snapshotted and post-hooked exactly like
    /// one the model made itself. A fourth name appearing here without that
    /// argument behind it is the defect this test exists to catch.
    #[test]
    fn only_the_hosts_dispatch_a_tool_call() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        let needle = concat!(".dis", "patch(");
        let mut callers: Vec<String> = Vec::new();
        for path in &files {
            let source = std::fs::read_to_string(path).expect("read a source file");
            if without_tests(&source).contains(needle) {
                callers.push(
                    path.strip_prefix(&root)
                        .expect("under src")
                        .display()
                        .to_string(),
                );
            }
        }
        callers.sort();
        assert_eq!(
            callers,
            vec![
                "agent/subagent.rs".to_string(),
                "agent/turn.rs".to_string(),
                "tools/code.rs".to_string(),
            ],
            "the turn's host, the sub-run's host and code mode's bridge, and nothing else"
        );
    }

    /// **The declines, stated.** A sub-run turns three of the turn's gates off,
    /// and this is where each one is on the record as a decision.
    ///
    /// The `Policy` is destructured whole, with no `..`: a capability added to
    /// the loop cannot compile until it has been answered for here, which is
    /// the difference between a sub-run that declines operator control and a
    /// sub-run that has simply never heard of it.
    #[tokio::test]
    async fn a_sub_run_declines_the_turns_gates_on_purpose() {
        let policy = Policy::sub_run(
            50,
            "a-model".to_string(),
            true,
            None,
            breaker::LlmBreaker::new(),
            1,
            30,
            48_000,
            150_000,
            32_000,
        );
        let Policy {
            max_steps,
            deadline,
            cancel,
            model,
            native_tools,
            temperature,
            reasoning_effort,
            breaker: _,
            retry_budget,
            retry_patience,
            wait_out_outage,
            recover_truncation,
            retry_base_secs,
            retry_max_secs,
            byte_threshold,
            max_context_tokens,
            prune_after_tokens,
            auto_compact,
            background_drain,
            operator_control,
            pressure_signal,
            last_step_notice,
            time_budget,
            finish_ends_background,
        } = policy;
        assert!(auto_compact, "a sub-run keeps its own context in bounds");
        assert!(!finish_ends_background, "its parent outlives it");

        // What it carries.
        assert_eq!(max_steps, 50);
        assert_eq!(model, "a-model");
        assert!(native_tools);
        assert_eq!(reasoning_effort, None);
        assert_eq!(retry_budget, Some(RETRY_ATTEMPTS));
        assert_eq!(retry_patience, None);
        assert_eq!((retry_base_secs, retry_max_secs), (1, 30));
        assert_eq!(byte_threshold, 48_000);
        assert_eq!(max_context_tokens, 150_000);
        assert_eq!(prune_after_tokens, 32_000);
        assert_eq!(temperature, crate::config::Mode::Sovereign.temperature());

        // What it declines, and why. The deadline and the interrupt are not
        // missing: `spawn` races the whole loop against both, which also ends a
        // run parked inside a model call, where a between-steps check would
        // not fire until the call returned.
        assert!(deadline.is_none(), "spawn owns the deadline");
        assert!(
            time_budget.is_none(),
            "a clock the parent owns is not one a sub-run can act on"
        );
        assert!(cancel.is_none(), "spawn owns the interrupt");
        // background_drain is on: the registries are the child's, so the
        // child is who should hear about its own shell tasks. Operator
        // control and the pressure signal stay off.
        assert!(
            background_drain,
            "a sub-run drains its own registries, not the parent's"
        );
        assert!(
            !operator_control,
            "loop-control is the operator's handle on the session, not on one delegated run"
        );
        assert!(
            !pressure_signal,
            "the note's content is advice to call `compact`, which a sub-run cannot"
        );
        assert!(
            last_step_notice,
            "a sub-run's output is its last text, so it must know which step is the last"
        );
        assert!(
            !recover_truncation,
            "a sub-run's cutoff comes back to the parent as a tool result, and the parent is \
             better placed to decide whether to ask again"
        );
        assert!(
            !wait_out_outage,
            "a sub-run is raced against a deadline from the outside; parking it in a \
             breaker cooldown would spend the parent's patience on a call it can no longer see"
        );

        // And each of those is something the turn genuinely has, so declining
        // it is a choice rather than a gap in the loop.
        let dir = tempfile::tempdir().expect("tempdir");
        let agent = test_agent(
            dir.path(),
            Arc::new(ScriptedProvider::new(Vec::new())),
            ToolRegistry::new(),
        );
        let turn = Policy::turn(&agent);
        assert!(turn.background_drain);
        assert!(turn.pressure_signal);
        assert!(turn.cancel.is_some());
        // Operator control is sovereign-only on a turn too, so it is asserted
        // where the mode is, not here.
        assert_eq!(
            turn.operator_control,
            agent.mode == crate::config::Mode::Sovereign
        );
    }

    /// A repeated `read_file` of an unchanged file is stubbed; once the file
    /// changes on disk, by any route, the new read goes through whole.
    #[tokio::test]
    async fn a_reread_is_stubbed_only_while_the_file_is_unchanged() {
        use crate::tools::Tool;
        let dir = std::env::temp_dir().join(format!("wizard-reread-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.rs");
        std::fs::write(&path, "let x = 1;\n".repeat(200)).unwrap();
        let ctx = crate::tools::ToolContext::new(&dir);
        let read = || async {
            crate::tools::file::ReadFileTool
                .execute(serde_json::json!({ "path": "big.rs" }), &ctx)
                .await
                .unwrap()
                .content
        };

        let whole = serde_json::json!({ "path": "big.rs" });
        let first = read().await;
        let history = vec![ChatMessage::tool_result(
            "call_1",
            "read_file",
            first.clone(),
        )];
        let stub = reread_stub(&history, &whole, &read().await).expect("unchanged file is stubbed");
        assert!(stub.contains("call_1"), "{stub}");

        std::fs::write(&path, "let x = 2;\n".repeat(200)).unwrap();
        assert!(
            reread_stub(&history, &whole, &read().await).is_none(),
            "a file that changed on disk is read again in full"
        );

        let mut shrunk = history.clone();
        if let ContentBlock::ToolResult(result) = &mut shrunk[0].content[0] {
            result.content = "[read_file big.rs: elided]".to_string();
        }
        std::fs::write(&path, "let x = 1;\n".repeat(200)).unwrap();
        assert!(
            reread_stub(&shrunk, &whole, &read().await).is_none(),
            "an earlier copy that was shrunk away is not pointed at"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A range of a file the model already read whole is stubbed while those
    /// lines still read the same at the same line numbers; a shifted, edited
    /// or different file goes through whole.
    #[tokio::test]
    async fn a_range_inside_an_earlier_read_is_stubbed() {
        use crate::tools::Tool;
        let dir = std::env::temp_dir().join(format!("wizard-range-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.rs");
        let text = |first: &str| {
            std::iter::once(first.to_string())
                .chain((2..=300).map(|n| format!("let x{n} = {n};")))
                .collect::<Vec<_>>()
                .join("\n")
        };
        std::fs::write(&path, text("// top")).unwrap();
        let ctx = crate::tools::ToolContext::new(&dir);
        let read = |args: Value| {
            let ctx = &ctx;
            async move {
                crate::tools::file::ReadFileTool
                    .execute(args, ctx)
                    .await
                    .unwrap()
                    .content
            }
        };
        let whole = serde_json::json!({ "path": "big.rs" });
        let range = serde_json::json!({ "path": "big.rs", "start_line": 100, "end_line": 220 });
        let mut call = crate::llm::ToolCall::new("read_file", whole.clone());
        call.id = "call_1".into();
        let mut asked = ChatMessage::assistant("");
        asked.push_tool_call(call);
        let history = vec![
            asked,
            ChatMessage::tool_result("call_1", "read_file", read(whole.clone()).await),
        ];

        let stub = reread_stub(&history, &range, &read(range.clone()).await)
            .expect("lines already read whole are stubbed");
        assert!(
            stub.contains("lines 100-220 of big.rs") && stub.contains("call_1"),
            "{stub}"
        );
        let elsewhere = serde_json::json!({ "path": "other.rs", "start_line": 100 });
        assert!(
            reread_stub(&history, &elsewhere, &read(range.clone()).await).is_none(),
            "the same text under another path is not pointed at"
        );

        std::fs::write(&path, format!("// added\n{}", text("// top"))).unwrap();
        assert!(
            reread_stub(&history, &range, &read(range.clone()).await).is_none(),
            "lines that moved are read again even though the text is above"
        );
        std::fs::write(
            &path,
            text("// top").replace("let x150 = 150;", "let x150 = 0;"),
        )
        .unwrap();
        assert!(
            reread_stub(&history, &range, &read(range.clone()).await).is_none(),
            "an edited range is read again"
        );
        std::fs::write(&path, text("// changed top")).unwrap();
        assert!(
            reread_stub(&history, &range, &read(range.clone()).await).is_some(),
            "an edit outside the range leaves it stubbed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reply_that_ends_on_a_plan_is_a_promise() {
        assert!(ends_on_a_promise(
            "Read the spec.\n\nI\u{2019}ll branch from main and implement it."
        ));
        assert!(ends_on_a_promise("Let me check that path.\n"));
        assert!(ends_on_a_promise(
            "The public API lives in `v1/rego`. I'll look at Result and the eval options."
        ));
        assert!(!ends_on_a_promise(
            "I'll note one caveat.\nAll 12 tests pass and the change is committed."
        ));
        assert!(!ends_on_a_promise("Done. The parser handles both forms."));
        assert!(!ends_on_a_promise(""));
    }

    /// Feed `reply` through a gate a few characters at a time, the way a stream
    /// delivers it, and return what was shown and what was still held.
    fn gated(reply: &str) -> (String, String) {
        let mut gate = CallGate::default();
        let chars: Vec<char> = reply.chars().collect();
        let shown = chars
            .chunks(3)
            .map(|chunk| gate.push(&chunk.iter().collect::<String>()))
            .collect();
        (shown, gate.held)
    }

    #[test]
    fn the_gate_holds_a_protocol_call_and_lets_prose_through() {
        let call = r#"{"tool": "write_file", "arguments": {"path": "a.md", "content": "x\ny"}}"#;
        assert_eq!(gated(call), (String::new(), call.to_string()));

        let fenced = format!("```json\n{call}\n```");
        assert_eq!(gated(&fenced), (String::new(), fenced.clone()));

        let (shown, held) = gated(&format!("Writing the notes.\n{call}"));
        assert_eq!(shown, "Writing the notes.\n");
        assert_eq!(held, call);

        for prose in [
            "All done. The tests pass.",
            "Config:\n{\"name\": \"x\"}\nand that is it",
            "```rust\nfn main() {}\n```\nDone.",
            "```json\n[1, 2]\n```\nDone.",
            "{ not json at all",
        ] {
            assert_eq!(gated(prose), (prose.to_string(), String::new()), "{prose}");
        }
    }

    /// On the JSON tool protocol a call is text the model wrote. It must not be
    /// streamed to the surface like other text, file body and all.
    #[tokio::test]
    async fn a_protocol_call_is_never_streamed_as_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let delta = |text: &str| ChatChunk {
            done: false,
            done_reason: None,
            ..final_chunk(ChatMessage::assistant(text))
        };
        let provider = Arc::new(ScriptedProvider::new(vec![
            vec![
                delta("Running it.\n{\"to"),
                delta("ol\": \"execute\", \"arguments\": {\"command\": \"leaked-body\"}}"),
                final_chunk(ChatMessage::assistant("")),
            ],
            vec![
                delta("{\"result\": 1} is what it printed."),
                final_chunk(ChatMessage::assistant("")),
            ],
        ]));
        let ran = Arc::new(AtomicUsize::new(0));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(CountingTool(ran.clone())));
        let mut agent = test_agent(dir.path(), provider, registry);
        agent.set_model("a-small-local-model".to_string(), false);

        let (tx, mut rx) = mpsc::channel(256);
        agent.run_turn("run it", tx).await.expect("turn ok");
        assert_eq!(ran.load(Ordering::SeqCst), 1, "the call still ran");

        let mut text = String::new();
        let mut started = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                AgentEvent::TextDelta(delta) => text.push_str(&delta),
                AgentEvent::ToolStarted { name, .. } => started.push(name),
                _ => {}
            }
        }
        assert_eq!(started, ["execute"]);
        assert_eq!(text, "Running it.\n{\"result\": 1} is what it printed.");
    }
}

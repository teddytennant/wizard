//! Tool-call dispatch pipeline.
//!
//! Every tool call in every mode (TUI, headless, gateway) and at every depth
//! (the user's turn, a delegated sub-run) funnels through
//! [`Dispatcher::dispatch`]. The pipeline runs in stages, in order:
//! plan-mode gate (blocks non-read-only tools while planning) → pre-tool
//! hooks (may rewrite arguments or block) → checkpoint snapshot of
//! `Edit`-class targets (best-effort, never blocks the call) → execute →
//! post-tool hooks (may append context) → failure bookkeeping.
//!
//! Which of those stages a call passes through is [`Pipeline`], and it is the
//! only thing that differs between a turn's call and a sub-run's. Both go
//! through one block, so a sub-run gets the failure bookkeeping too and a fix
//! to this file does not have to be remembered twice.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::agent::subagent::SPAWN_SUBAGENT_TOOL_NAME;
use crate::agent::turn::Sink;
use crate::agent::{AgentEvent, DoneReason, coerce_scalars, normalize_args};
use crate::config::Mode;
use crate::ext::hooks::{Before, HookEngine};
use crate::llm::ToolCall;
use crate::tools::plan::EXIT_PLAN_TOOL_NAME;
use crate::tools::{ToolAccess, ToolContext, ToolOutput, registry::ToolRegistry};

/// Identical repeats of one failing call before the model is told, in a system
/// note, to stop making it.
///
/// This is a nudge, not the *trip*. Three is a perfectly ordinary number of
/// times to run the same failing build: a `cargo test` that fails the same way
/// three times while the model reads the output between runs produces three
/// byte-identical results. Ending the turn there would end the whole run,
/// because [`crate::headless`] stops on a circuit breaker. Saying "stop doing
/// that" is what is wanted.
pub(crate) const IDENTICAL_FAILURE_NUDGE: u32 = 3;

/// Identical repeats of one *faulted* call before the turn ends with
/// [`DoneReason::CircuitBreaker`].
///
/// Only faults reach this (see [`Grade`]). Six is far enough past the nudge to
/// mean the nudge was read and ignored, and by then the call has failed
/// identically, same tool, same arguments, same message, six times with
/// nothing whatsoever succeeding in between, which is not a model working on a
/// hard problem, it is a model in a loop.
pub(crate) const IDENTICAL_FAULT_TRIP: u32 = 6;

/// Consecutive failures of one tool (any args, any grade) before the model is
/// nudged to change approach.
const TOOL_FAILURE_NUDGE: u32 = 5;
/// Repeated failures of one tool before the model is warned that the turn is
/// about to end, and one more after the warning ends it with
/// [`DoneReason::CircuitBreaker`]. Only repeats count: see
/// [`ToolFailureCounter::record`].
///
/// "Consecutive" means *nothing at all succeeded in between*, not "this tool
/// did not succeed in between", see [`ToolFailureCounter`]. Eight failing
/// `cargo test` runs spread across an afternoon of successful edits are not a
/// trip: the successes were `write_file`'s and the failures were `execute`'s.
/// Eight failures with not one success anywhere between them is the picture of
/// an agent that has stopped being able to affect the machine.
pub(crate) const TOOL_FAILURE_TRIP: u32 = 8;

/// A call that could not be carried out, as the model reads it.
///
/// The whole cause chain, not the top line. A `ToolError::Execution` displays
/// as "tool 'x' failed" and keeps the reason in its source, so a subagent that
/// died on a 401 and one that ran out of time were the same three words to the
/// parent, which could not tell "try again" from "give up". Anything shaped
/// like a credential is scrubbed first, because a provider's error text can
/// quote one and this text goes back to a model.
fn fault_text(err: crate::tools::ToolError) -> String {
    let chain = format!("{:#}", anyhow::Error::new(err));
    crate::tools::truncate_output_without_spill(
        crate::commands::doctor::scrub_text(&chain, &[]),
        crate::tools::MAX_ERROR_BYTES,
    )
}

/// Identical repeats of one call (same tool, same arguments, same result) at
/// which the model is told so. It is told again each time the count doubles
/// (5, 10, 20, ...), so a run that really is waiting on something is not nagged.
const REPEAT_NUDGE: u32 = 5;

/// Identical repeats past which each further one is held back before the
/// model sees it: one second, doubling, up to [`REPEAT_DELAY_MAX`].
///
/// This is the whole penalty, and it is deliberately not a trip. A model
/// polling a deploy and a model stuck re-reading one file make the same
/// calls and get the same answers, so a count cannot tell them apart. What
/// differs is the cost of being wrong: slowing a real poll costs it a minute
/// per check, while ending it loses the run. Slowing a stuck loop turns 270
/// requests in 20 seconds into one a minute.
const REPEAT_DELAY_FROM: u32 = 10;
const REPEAT_DELAY_MAX: Duration = Duration::from_secs(60);

/// What the `count`-th identical repeat of a call warrants: whether to tell
/// the model, and how long to hold the result back.
fn repeat_penalty(count: u32) -> (bool, Duration) {
    let nudge = count.is_multiple_of(REPEAT_NUDGE) && (count / REPEAT_NUDGE).is_power_of_two();
    let delay = match count.checked_sub(REPEAT_DELAY_FROM + 1) {
        Some(over) => Duration::from_secs(1 << over.min(6)).min(REPEAT_DELAY_MAX),
        None => Duration::ZERO,
    };
    (nudge, delay)
}

/// Which stages of the pipeline a dispatcher's calls pass through.
///
/// The stages a sub-run drops are not an oversight to be closed later; each is
/// a stage that has nothing to act on, or nowhere to report to, inside a
/// delegated run. See [`Pipeline::SubRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pipeline {
    /// The user's turn: every stage.
    Turn,
    /// A delegated sub-run: the pre-hooks, the checkpoint, the call, and the
    /// post-hooks, the part that decides what actually happens on the
    /// machine, and nothing that belongs to a session.
    ///
    /// Two callers, and everything below describes both: a subagent
    /// ([`crate::agent::subagent::spawn`]) and one `run_code` program
    /// ([`crate::tools::code`]), which re-enters through this pipeline so a
    /// tool a Lua program calls is hooked, snapshotted and post-hooked exactly
    /// like a tool the model called directly.
    ///
    /// - **No plan-mode gate.** A run spawned while planning was already
    ///   narrowed to the read-only tools before it started
    ///   (`SpawnOptions::read_only`),
    ///   so there is nothing left for the gate to block, and it has no
    ///   `exit_plan` to reach even if there were.
    /// - **No failure breakers.** Neither the identical-failure breaker nor
    ///   the per-tool one: a sub-run is bounded by its step budget and its
    ///   deadline, and a breaker trip here would end the run with the parent
    ///   holding nothing at all instead of a partial report.
    /// - **No surface events on the tools themselves.** The lifecycle events
    ///   are still reported, as the run's own, through [`Sink`], but the
    ///   tool context stays unwired, so a tool that converses with the user
    ///   (`interview`, `exit_plan`'s approval round-trip) declines instead of
    ///   asking a question nobody is positioned to answer.
    SubRun,
}

/// A shell call whose every piece only reads, which plan mode lets run
/// (Claude Code's plan mode runs `ls` and `pwd` too).
fn runs_read_only_command(name: &str, args: &Value) -> bool {
    crate::ext::hooks::toolmap::class(name) == crate::ext::hooks::toolmap::ToolClass::Shell
        && args
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(crate::agent::permissions::is_read_only_command)
}

/// What the model reads when plan mode refuses a call. A file write says what
/// Claude Code's plan mode says; everything else keeps Wizard's text.
fn plan_block_message(name: &str, args: &Value, cwd: &std::path::Path) -> String {
    use crate::ext::hooks::toolmap::{self, ToolClass};
    if toolmap::class(name) == ToolClass::Edit
        && let Some(path) = toolmap::paths(name, args).first()
    {
        return format!(
            "Cannot write to {} while in plan mode: only read-only tools are allowed; finish \
             your plan and call exit_plan",
            crate::agent::permissions::absolutize(path, cwd).display()
        );
    }
    "blocked by plan mode: only read-only tools are allowed; finish your plan and call exit_plan"
        .to_string()
}

/// Runs the tool-call pipeline and owns its per-session state: the tool
/// registry and the failure counters feeding the circuit breakers.
pub struct Dispatcher {
    registry: ToolRegistry,
    /// Lifecycle hooks, shared with the agent and the subagent spawner.
    hooks: Arc<HookEngine>,
    /// Which stages a call runs through (see [`Pipeline`]).
    pipeline: Pipeline,
    /// Sovereign runs add the identical-failure circuit breaker.
    mode: Mode,
    /// Plan-mode flag, shared with the agent (`/plan`, `--plan`) and the
    /// `exit_plan` tool (cleared on approval). While set, only read-only
    /// tools and `exit_plan` may run.
    plan_mode: Arc<AtomicBool>,
    /// Signature of the last failing tool call and how many consecutive
    /// times it has failed identically (sovereign only).
    failure_streak: Option<(String, u32)>,
    /// Per-tool consecutive-failure counts (args ignored).
    tool_failures: ToolFailureCounter,
    /// A breaker has tripped this turn and the model was told the next trip
    /// ends it. The first trip is only a warning, so a run that is about to
    /// stop gets one chance to write down what it learned.
    warned: bool,
    /// Tools whose failure this model step has already been counted. Eight
    /// edits sent in one response that miss the same way are one mistake.
    failed_this_step: HashSet<String>,
    /// How many times each call has come back with the same result, keyed by
    /// a hash of tool, arguments and result. See [`Self::track_repeat`].
    repeats: std::collections::HashMap<u64, u32>,
    /// Calls that wrote a file or ran a command and actually happened. See
    /// [`Self::effects`].
    effects: u64,
}

/// What [`Dispatcher::dispatch`] tells the agent loop to do after one call.
#[derive(Debug)]
pub struct DispatchOutcome {
    /// How the call went, as the breakers read it (see [`Grade`]).
    ///
    /// Reported rather than kept private because `output.is_error` cannot
    /// answer the question: a tool that ran and said no and a call that could
    /// not be made at all are both a `ToolOutput` with the flag set, and the
    /// difference between them is the whole reason [`Grade`] exists. The agent
    /// loop does not read this; `crate::tools::code` does, because a program
    /// has to hand a Lua caller `nil, message` for the first and a raise for
    /// the second, and deciding that by matching on the message text would be
    /// wrong in exactly the case the model can trigger.
    pub grade: Grade,
    /// Tool result to feed back to the model. `None` when the turn ended
    /// before a result could be reported (event receiver gone).
    pub output: Option<ToolOutput>,
    /// System-message nudge to inject after the feedback (repeated failures
    /// of one tool).
    pub nudge: Option<String>,
    /// Set when the turn must end early (UI gone, circuit breaker).
    pub done: Option<DoneReason>,
}

impl DispatchOutcome {
    /// The event receiver is gone: stop the turn without feedback.
    fn stopped() -> Self {
        Self {
            // Nothing was reported and nothing is known about the call, which
            // is the same standing a call that could not be made has.
            grade: Grade::Fault,
            output: None,
            nudge: None,
            done: Some(DoneReason::Stopped),
        }
    }
}

impl Dispatcher {
    pub fn new(
        registry: ToolRegistry,
        mode: Mode,
        hooks: Arc<HookEngine>,
        plan_mode: Arc<AtomicBool>,
    ) -> Self {
        Self {
            registry,
            hooks,
            pipeline: Pipeline::Turn,
            mode,
            plan_mode,
            failure_streak: None,
            tool_failures: ToolFailureCounter::default(),
            warned: false,
            failed_this_step: HashSet::new(),
            repeats: std::collections::HashMap::new(),
            effects: 0,
        }
    }

    /// A dispatcher for one delegated sub-run: the same pipeline under
    /// [`Pipeline::SubRun`], over the run's own scoped registry.
    ///
    /// The plan-mode flag it carries is its own and always clear, because the
    /// gate is not part of this pipeline; a sub-run spawned during planning
    /// arrives with a read-only registry instead, which is a narrower answer
    /// than the gate could give.
    pub fn sub_run(registry: ToolRegistry, hooks: Arc<HookEngine>) -> Self {
        Self {
            registry,
            hooks,
            pipeline: Pipeline::SubRun,
            // Only the hooks see this, and a delegated run is autonomous by
            // construction whatever the parent's mode is.
            mode: Mode::Sovereign,
            plan_mode: Arc::new(AtomicBool::new(false)),
            failure_streak: None,
            tool_failures: ToolFailureCounter::default(),
            warned: false,
            failed_this_step: HashSet::new(),
            repeats: std::collections::HashMap::new(),
            effects: 0,
        }
    }

    /// The registered tools (for specs and lookups).
    pub fn registry(&self) -> &ToolRegistry {
        &self.registry
    }

    /// Swap the tool registry (after `/reload` or `/evolve`).
    pub fn set_registry(&mut self, registry: ToolRegistry) {
        self.registry = registry;
    }

    /// Track a mode switch (the identical-failure breaker is sovereign-only).
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    /// Mark a model step: the calls dispatched until the next one came from
    /// one response, and count as at most one failure per tool.
    pub fn begin_step(&mut self) {
        self.failed_this_step.clear();
    }

    /// Forget all failure state (`/clear`).
    pub fn reset_failures(&mut self) {
        self.failure_streak = None;
        self.tool_failures.reset();
        self.repeats.clear();
        self.warned = false;
    }

    /// How many calls have written a file or run a command since this
    /// dispatcher was built.
    ///
    /// Monotonic, so a caller reads it before and after the stretch it cares
    /// about rather than resetting it. Two callers sharing one counter and each
    /// clearing it is how one of them silently stops working.
    ///
    /// Read-only calls never count, and neither does a [`Grade::Fault`]: a call
    /// that could not be carried out changed nothing on the machine, which is
    /// the same question this counter answers.
    pub fn effects(&self) -> u64 {
        self.effects
    }

    /// Whether a turn's request offered `name`: advertised to the model, or
    /// deferred behind `tool_search` and so reachable without being listed.
    pub(crate) fn offers(&self, name: &str) -> bool {
        self.registry.is_deferred(name)
            || self
                .registry
                .advertised_specs()
                .iter()
                .any(|spec| spec.function.name == name)
    }

    /// Answer a call for a tool the turn never offered, without running it:
    /// chat mode's cut of the registry is what the model was told about, and a
    /// name it invents or remembers from an earlier turn must not run anyway.
    pub(crate) async fn refuse_unoffered(
        &self,
        name: &str,
        args: &Value,
        sink: &Sink,
    ) -> DispatchOutcome {
        let output = ToolOutput::error(format!(
            "{name} is not available in this turn; use only the tools you were given"
        ));
        // announced first, so a surface pairs the result with a call it has drawn
        if !sink.tool_started(name, args).await || !sink.tool_finished(name, &output).await {
            return DispatchOutcome::stopped();
        }
        DispatchOutcome {
            grade: Grade::Fault,
            output: Some(output),
            nudge: None,
            done: None,
        }
    }

    /// Run one tool call through the pipeline.
    pub(crate) async fn dispatch(
        &mut self,
        call: &ToolCall,
        ctx: &ToolContext,
        sink: &Sink,
    ) -> DispatchOutcome {
        let ctx = &ctx.in_session_worktree();
        let name = call.function.name.clone();
        let mut args = normalize_args(&call.function.arguments);
        if let Some(tool) = self.registry.get(&name) {
            coerce_scalars(&mut args, || tool.parameters());
        }

        // Plan-mode gate, first stage: while planning, only read-only tools
        // and exit_plan may run. The block feeds back to the model as an
        // ordinary tool error but is exempt from the failure breakers, a
        // model probing for write access mid-plan must not end the turn.
        // Unknown tools fall through so the real "unknown tool" error
        // surfaces instead. Delegation stays available but demoted: the
        // spawn call is tagged so the subagent runs with a read-only scope.
        if self.pipeline == Pipeline::Turn
            && self.plan_mode.load(Ordering::SeqCst)
            && name != EXIT_PLAN_TOOL_NAME
        {
            if name == SPAWN_SUBAGENT_TOOL_NAME {
                if let Some(object) = args.as_object_mut() {
                    object.insert("plan_mode".to_string(), Value::Bool(true));
                }
            } else if self
                .registry
                .get(&name)
                .is_some_and(|tool| tool.access() != ToolAccess::ReadOnly)
                && !runs_read_only_command(&name, &args)
            {
                let output = ToolOutput::error(plan_block_message(&name, &args, &ctx.cwd));
                if !sink.tool_started(&name, &args).await
                    || !sink.tool_finished(&name, &output).await
                {
                    return DispatchOutcome::stopped();
                }
                return DispatchOutcome {
                    // The gate refused it, so the call did not happen. Named
                    // here, but exempt from the breakers by the early return.
                    grade: Grade::Fault,
                    output: Some(output),
                    nudge: None,
                    done: None,
                };
            }
        }

        // Pre-tool hooks, then the permission policy: hooks may rewrite the
        // arguments or veto the call, and a deny rule or an unanswered ask
        // refuses it. A refusal feeds back to the model as an ordinary tool
        // error (not fatal), so the failure breakers cover repeated blocked
        // calls too.
        //
        // A call the tool already knows cannot work (an edit whose text is not
        // in the file) changes nothing, so it is checked as a read: nobody is
        // asked to approve it, and it is answered with that failure below.
        let tool = self.registry.get(&name);
        let failure = match &tool {
            Some(tool) => tool.would_fail(&args, ctx).await,
            None => None,
        };
        let access = match (&failure, &tool) {
            (Some(_), _) => ToolAccess::ReadOnly,
            (None, Some(tool)) => tool.access(),
            (None, None) => ToolAccess::Execute,
        };
        let pre_context = match self
            .hooks
            .before_tool_cancellable(
                &name,
                access,
                &args,
                &call.id,
                self.mode,
                self.surface(sink),
                ctx.cancel.as_ref(),
            )
            .await
        {
            Before::Proceed {
                args: next,
                context,
            } => {
                args = next;
                context
            }
            Before::Blocked(message) => return self.refuse(&name, &args, message, sink).await,
            Before::NotRun => return not_run(&name, &args, sink).await,
            Before::Stopped(message) => {
                let mut outcome = self.refuse(&name, &args, message, sink).await;
                outcome.done.get_or_insert(DoneReason::Stopped);
                return outcome;
            }
        };

        // Checkpoint stage: snapshot the target of an Edit-class tool so the
        // turn can be rewound. Runs after the pre-hooks (which may have
        // rewritten the path) and never fails the call. A sub-run's edits are
        // snapshotted under the parent's current turn, the context carries
        // the parent's store, so `/rewind` undoes delegated work too.
        crate::agent::checkpoint::snapshot_edit_target(&self.registry, &name, &args, ctx);

        let Some((mut output, grade)) = self.execute(&name, args.clone(), ctx, sink, failure).await
        else {
            return DispatchOutcome::stopped();
        };

        // Post-tool hooks: stdout becomes extra context on the tool result.
        if let Some(extra) = self
            .hooks
            .after_tool(
                &name,
                &args,
                &output.content,
                output.is_error,
                &call.id,
                self.mode,
                self.surface(sink),
            )
            .await
        {
            crate::ext::hooks::append_context(&mut output.content, &extra);
        }
        if let Some(extra) = pre_context {
            output.content.push_str(
                "

[pre_tool_use hook]
",
            );
            output.content.push_str(&extra);
        }

        let (repeat_nudge, delay) = self.track_repeat(&name, &args, &output, grade);
        let mut outcome = self.bookkeep(&name, &args, output, grade, sink).await;
        if outcome.done.is_none() {
            if repeat_nudge && outcome.nudge.is_none() {
                outcome.nudge = Some(format!(
                    "You have called '{name}' with the same arguments again and again and gotten \
                     the same result every time. If you are waiting for something to finish, \
                     wait longer between checks (task_output takes wait_secs). Otherwise asking \
                     again will not change the answer: do something different. Identical calls \
                     are slowed down from here on."
                ));
            }
            if !delay.is_zero() {
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = crate::agent::cancelled(ctx.cancel.as_ref()) => {}
                }
            }
        }
        outcome
    }

    /// Answer a call that policy refused, without running it.
    async fn refuse(
        &mut self,
        name: &str,
        args: &Value,
        message: String,
        sink: &Sink,
    ) -> DispatchOutcome {
        let output = ToolOutput::error(message);
        if !sink.tool_started(name, args).await || !sink.tool_denied(name, args).await {
            return DispatchOutcome::stopped();
        }
        // A fault: the call did not happen, so nothing in the machine's
        // state changed and nothing the model reads in this result is
        // news about the world. A model that keeps making a call policy
        // refuses is talking to itself.
        self.bookkeep(name, args, output, Grade::Fault, sink).await
    }

    /// Count this result against earlier identical ones (sovereign turns
    /// only) and say what the repeat warrants: see [`repeat_penalty`].
    ///
    /// The result is part of the key, so a count only grows while the same
    /// question keeps getting the same answer. Reading something else in
    /// between does not reset it, which is what catches a failing command
    /// alternated with `true`: the identical-failure streak never sees that.
    ///
    /// What does reset every other count is a call that changed something and
    /// has not been made before: a new edit, a new command that succeeded.
    /// The machine is different after it, so a build that fails the same way
    /// before and after is a fix that did not take, not a loop.
    fn track_repeat(
        &mut self,
        name: &str,
        args: &Value,
        output: &ToolOutput,
        grade: Grade,
    ) -> (bool, Duration) {
        use std::hash::{Hash, Hasher};
        if self.pipeline != Pipeline::Turn || self.mode != Mode::Sovereign {
            return (false, Duration::ZERO);
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (name, args.to_string(), &output.content).hash(&mut hasher);
        let key = hasher.finish();
        let count = self.repeats.entry(key).or_insert(0);
        *count += 1;
        let count = *count;
        if count == 1
            && grade == Grade::Fine
            && self
                .registry
                .get(name)
                .is_some_and(|tool| tool.access() != ToolAccess::ReadOnly)
        {
            self.repeats.retain(|seen, _| *seen == key);
        }
        repeat_penalty(count)
    }

    /// Execute stage: announce the call and run the tool, with the [`Grade`]
    /// the registry's answer earns. `None` when the event receiver is gone and
    /// the turn must stop.
    async fn execute(
        &self,
        name: &str,
        args: Value,
        ctx: &ToolContext,
        sink: &Sink,
        failure: Option<Result<ToolOutput, crate::tools::ToolError>>,
    ) -> Option<(ToolOutput, Grade)> {
        if !sink.tool_started(name, &args).await {
            return None;
        }
        // On a turn, tools run with the turn's event channel in their context,
        // so a tool that converses with the surface (exit_plan's approval
        // round-trip) can reach it. A sub-run leaves the context unwired, see
        // [`Pipeline::SubRun`].
        let ctx = match self.surface(sink) {
            Some(events) => ctx.with_events(events.clone()),
            None => ctx.clone(),
        };
        // The registry's two answers are the grading, and they are not the same
        // thing however alike they look once both are a `ToolOutput` with
        // `is_error` set. `ToolOutput::is_error` is documented as "the tool ran
        // but reported failure ... distinct from `ToolError`, which means the
        // call itself could not be carried out", the distinction existed all
        // along and was thrown away exactly here, one line before the breakers
        // that most needed it.
        let timed = crate::platform::logging::timing::span(
            crate::platform::logging::timing::Kind::Tool,
            name,
        );
        if timed.live() {
            // Only a hash of the arguments, to count identical repeats.
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (name, args.to_string()).hash(&mut hasher);
            timed.identity(hasher.finish());
        }
        let result = match failure {
            Some(failure) => failure,
            None => self.registry.execute(name, args, &ctx).await,
        };
        timed.end(matches!(&result, Ok(output) if !output.is_error));
        Some(match result {
            Ok(output) if output.is_error => (output, Grade::Reported),
            Ok(output) => (output, Grade::Fine),
            Err(err) => (ToolOutput::error(fault_text(err)), Grade::Fault),
        })
    }

    /// The surface a call may talk *to*, as opposed to the [`Sink`] it is
    /// reported *on*: the channel a hook's own events ride, and the one a
    /// conversational tool finds in its context. `None` on a sub-run, which is
    /// what makes `interview` and `exit_plan` decline in there rather than ask
    /// a question with nobody positioned to answer it.
    fn surface<'a>(&self, sink: &'a Sink) -> Option<&'a mpsc::Sender<AgentEvent>> {
        match self.pipeline {
            Pipeline::Turn => sink.channel(),
            Pipeline::SubRun => None,
        }
    }

    /// Failure-bookkeeping stage: report the result and update both circuit
    /// breakers.
    ///
    /// Both of them now nudge before they trip, and neither trips on a result
    /// that merely *says* something went wrong. Between them they answer two
    /// different questions, "is this one call stuck?" ([`Self::track_identical`])
    /// and "has this run stopped getting anywhere at all?"
    /// ([`ToolFailureCounter`]), and a trip from either still ends the run
    /// once [`crate::headless`] sees it, which is why the bar for one is where
    /// it is.
    async fn bookkeep(
        &mut self,
        name: &str,
        args: &Value,
        output: ToolOutput,
        grade: Grade,
        sink: &Sink,
    ) -> DispatchOutcome {
        if grade != Grade::Fault
            && self
                .registry
                .get(name)
                .is_some_and(|tool| tool.access() != ToolAccess::ReadOnly)
        {
            self.effects = self.effects.saturating_add(1);
        }

        if !sink.tool_finished(name, &output).await {
            return DispatchOutcome::stopped();
        }

        // Both breakers are the turn's (see [`Pipeline::SubRun`]): a sub-run
        // reports the result and keeps going, bounded by its own budget.
        if self.pipeline == Pipeline::SubRun {
            return DispatchOutcome {
                grade,
                output: Some(output),
                nudge: None,
                done: None,
            };
        }

        // Both are updated on every call, whichever one has something to say:
        // the streaks they keep are only meaningful if every result feeds them.
        let identical = self.track_identical(name, args, &output, grade);
        let per_tool = if grade != Grade::Fine && !self.failed_this_step.insert(name.to_string()) {
            FailureAction::Continue
        } else {
            self.tool_failures.record(
                name,
                grade,
                digest(args.to_string()),
                digest(&output.content),
            )
        };

        // A trip from either breaker ends the turn. The identical-call one is
        // asked first because its message names the specific call to stop
        // making, which is the more useful thing to have in the log.
        let trip = if identical == FailureAction::Trip {
            Some(format!(
                "circuit breaker: '{name}' could not be run at all, identically, \
                 {IDENTICAL_FAULT_TRIP} times in a row"
            ))
        } else if per_tool == FailureAction::Trip {
            Some(format!(
                "circuit breaker: '{name}' failed {TOOL_FAILURE_TRIP} times in a row, \
                 repeating a command or an error, with nothing succeeding in between"
            ))
        } else {
            None
        };
        // The first trip is a warning. Ending a run here throws away whatever
        // the model knows and has not written down, and the next session
        // starts from nothing, so it gets one step to save its notes first.
        if let Some(message) = &trip
            && !self.warned
        {
            self.warned = true;
            return DispatchOutcome {
                grade,
                output: Some(output),
                nudge: Some(format!(
                    "{message}. The next repeat ends this turn. If you keep a notes file \
                     for this work, first add what you tried, what failed and what you would \
                     try next, so a later session can pick it up. Then make a genuinely \
                     different attempt."
                )),
                done: None,
            };
        }
        if let Some(message) = trip {
            sink.error(message).await;
            return DispatchOutcome {
                grade,
                output: Some(output),
                nudge: None,
                done: Some(DoneReason::CircuitBreaker),
            };
        }

        // At most one nudge per call: two system notes saying the same thing in
        // different words is worse advice than either alone.
        let nudge = if identical == FailureAction::Nudge {
            Some(format!(
                "You have now called '{name}' with the same arguments and gotten the same \
                 failure back, {IDENTICAL_FAILURE_NUDGE}+ times running, with nothing \
                 succeeding in between — repeating it cannot produce a different result. \
                 Change the arguments, use a different tool, or work on something else."
            ))
        } else if per_tool == FailureAction::Nudge {
            Some(format!(
                "Repeated failures with tool '{name}' ({TOOL_FAILURE_NUDGE} in a row) — \
                 stop retrying it and change approach."
            ))
        } else {
            None
        };
        DispatchOutcome {
            grade,
            output: Some(output),
            nudge,
            done: None,
        }
    }

    /// Update identical-failure circuit-breaker state (sovereign only) and say
    /// what this repeat warrants.
    ///
    /// The streak is broken by *any* successful call, not just a success of
    /// this tool, so a length of `n` means: the same tool, with the same
    /// arguments, answered with the same bytes, `n` times, and in between them
    /// nothing anywhere succeeded. That last clause is what makes the count
    /// mean something. A build-fix-build loop cannot produce it, the model has
    /// to successfully edit *something* between two runs for the second one to
    /// be worth making, while a model that has stopped reading its own tool
    /// results produces it immediately.
    ///
    /// Only a [`Grade::Fault`] streak may trip. A repeated [`Grade::Reported`]
    /// failure is not left unbounded by that: it is by definition also a
    /// consecutive failure of one tool, so [`ToolFailureCounter`] catches it two
    /// repeats later. What the grade buys is that the *long* leash is the one a
    /// diagnostic gets.
    fn track_identical(
        &mut self,
        name: &str,
        args: &Value,
        output: &ToolOutput,
        grade: Grade,
    ) -> FailureAction {
        if self.mode != Mode::Sovereign {
            return FailureAction::Continue;
        }
        if grade == Grade::Fine {
            self.failure_streak = None;
            return FailureAction::Continue;
        }
        let signature = format!("{name}\u{1}{args}\u{1}{}", output.content);
        let count = match &self.failure_streak {
            Some((last, count)) if *last == signature => count + 1,
            _ => 1,
        };
        self.failure_streak = Some((signature, count));
        if grade == Grade::Fault && count >= IDENTICAL_FAULT_TRIP {
            return FailureAction::Trip;
        }
        // Every third repeat, not only the third: a streak that is allowed to
        // run long (a diagnostic, which never trips here) would otherwise be
        // told once and then left alone for as long as it liked.
        if count >= IDENTICAL_FAILURE_NUDGE && count % IDENTICAL_FAILURE_NUDGE == 0 {
            return FailureAction::Nudge;
        }
        FailureAction::Continue
    }
}

/// How a dispatched call went, as the failure breakers read it.
///
/// The output's `is_error` flag alone would treat `execute("cargo test")`
/// returning exit 3 exactly like `execute` not existing. Those are opposite
/// situations. One is the machine answering a question the model asked, which
/// is the entire job; the other is the model failing to ask a question at all.
///
/// The `execute` tool's own description tells the model "non-zero exit is
/// diagnostic signal, read stderr and adapt". A run that ends because the
/// model took that advice three times is a run that punished it for reading
/// the manual.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grade {
    /// The tool ran and reported success.
    Fine,
    /// The tool ran, and what it has to report is unwelcome: a command exited
    /// non-zero, a file was not there, a patch did not apply, a test failed.
    /// Diagnostic signal, and the normal texture of engineering work.
    Reported,
    /// The call could not be carried out: no such tool, arguments that would
    /// not parse, a tool that timed out or panicked, a hook that refused it.
    /// Nothing happened on the machine, so nothing in the result is news about
    /// the world, which is what makes an identical repeat of one meaningful in
    /// a way an identical repeat of a diagnostic is not.
    Fault,
}

/// What [`ToolFailureCounter::record`] says to do after a tool result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailureAction {
    Continue,
    /// Inject a system nudge telling the model to stop retrying the tool.
    Nudge,
    /// End the turn via the circuit breaker.
    Trip,
}

/// Per-tool-name consecutive-failure counter, independent of arguments
/// (catches models that jitter args to dodge the identical-failure breaker).
///
/// **Any** success clears **every** count, and that is the whole design.
///
/// Resetting only the succeeding tool's count sounds narrower and more careful
/// and is neither. The workhorse tool is `execute`, and the shape of ordinary
/// work is: run the build (fails), read a file (succeeds), edit it (succeeds),
/// run the build (fails), … With per-tool resets the successes land on
/// `read_file` and `write_file` while `execute`'s count climbs monotonically
/// across the entire session, so the eighth failing build of a long debugging
/// afternoon would end the run, with seven successful edits sitting between
/// them, every one of them evidence that the agent is working as intended.
///
/// Counting progress globally asks the question the breaker was always for: not
/// "is this tool unhappy?", which it is allowed to be, but "has this agent
/// stopped being able to make anything at all work?" Eight results in a row,
/// not one of them a success of anything, is a good answer to that, and it is
/// not something a working session produces.
///
/// Only a repeat counts. A failure whose arguments and result both differ from
/// every other failure in the streak is a new attempt: a compile-and-fix loop
/// that edits through the shell, or a proof checker answering each new proof
/// with a new error, fails every time while getting somewhere. Eight of those
/// must not end the run. The same command again, or the same error again from a
/// different command, is what a model going round in circles produces, and
/// that still counts (including arguments jittered to dodge
/// [`Dispatcher::track_identical`], which come back with the same error).
#[derive(Debug, Default)]
struct ToolFailureCounter {
    streaks: std::collections::HashMap<String, FailureStreak>,
}

/// One tool's failures since the last success of anything.
#[derive(Debug, Default)]
struct FailureStreak {
    count: u32,
    attempts: HashSet<u64>,
    results: HashSet<u64>,
}

impl ToolFailureCounter {
    /// Record one graded tool result and return the action it warrants.
    /// `attempt` and `result` are digests of the call's arguments and of what
    /// it returned.
    fn record(&mut self, name: &str, grade: Grade, attempt: u64, result: u64) -> FailureAction {
        if grade == Grade::Fine {
            // Progress anywhere is progress: the run is not wedged, so no
            // tool's streak is evidence that it is.
            self.streaks.clear();
            return FailureAction::Continue;
        }
        let streak = self.streaks.entry(name.to_string()).or_default();
        let new_attempt = streak.attempts.insert(attempt);
        let new_result = streak.results.insert(result);
        if streak.count > 0 && new_attempt && new_result {
            return FailureAction::Continue;
        }
        streak.count += 1;
        match streak.count {
            count if count >= TOOL_FAILURE_TRIP => FailureAction::Trip,
            TOOL_FAILURE_NUDGE => FailureAction::Nudge,
            _ => FailureAction::Continue,
        }
    }

    fn reset(&mut self) {
        self.streaks.clear();
    }
}

/// The outcome of a call the interrupt caught before it started: the model is
/// told it did not run, and so is the screen.
async fn not_run(name: &str, args: &Value, sink: &Sink) -> DispatchOutcome {
    let [told, shown] = super::turn::INTERRUPTED_SKIP;
    if !sink.tool_started(name, args).await
        || !sink.tool_finished(name, &ToolOutput::error(shown)).await
    {
        return DispatchOutcome::stopped();
    }
    DispatchOutcome {
        grade: Grade::Fault,
        output: Some(ToolOutput::error(told)),
        nudge: None,
        done: Some(DoneReason::Stopped),
    }
}

/// A digest of `value`, for telling one attempt or result from another.
fn digest(value: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::FunctionCall;
    use crate::tools::{Tool, ToolError};
    use async_trait::async_trait;
    use serde_json::json;

    struct FakeTool {
        name: &'static str,
        access: ToolAccess,
        fails: bool,
    }

    #[async_trait]
    impl Tool for FakeTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "fake tool for dispatch tests"
        }

        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }

        fn access(&self) -> ToolAccess {
            self.access
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            if self.fails {
                return Err(ToolError::Execution {
                    tool: self.name.to_string(),
                    source: anyhow::anyhow!("scripted failure"),
                });
            }
            Ok(ToolOutput::ok("ok"))
        }
    }

    fn dir_for_hooks() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    /// What a turn's surface saw of one call, in order.
    fn started_and_finished(rx: &mut mpsc::Receiver<AgentEvent>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                AgentEvent::ToolStarted { name, .. } => seen.push(format!("start {name}")),
                AgentEvent::ToolFinished { name, .. } => seen.push(format!("finish {name}")),
                _ => {}
            }
        }
        seen
    }

    /// A write blocked by plan mode is announced before its refusal, so a surface draws the
    /// call it refused instead of a result with no call.
    #[tokio::test]
    async fn a_call_plan_mode_blocks_is_announced_first() {
        use crate::agent::turn::Sink;

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "write_file",
            access: ToolAccess::Edit,
            fails: false,
        }));
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            dir_for_hooks(),
            "test".to_string(),
        ));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(true)),
        );
        let (tx, mut rx) = mpsc::channel(64);
        let outcome = dispatcher
            .dispatch(
                &call("write_file"),
                &ToolContext::new(dir_for_hooks()),
                &Sink::Turn(tx),
            )
            .await;
        let output = outcome.output.expect("a refusal");
        assert!(
            output.content.contains("blocked by plan mode"),
            "{}",
            output.content
        );
        assert_eq!(
            started_and_finished(&mut rx),
            ["start write_file", "finish write_file"]
        );
    }

    /// A named `default` mode: every edit and command is asked about.
    fn asks_first() -> crate::agent::permissions::Policy {
        crate::agent::permissions::Policy {
            claude_defaults: true,
            ..Default::default()
        }
    }

    /// An edit whose text is not in the file is answered with the tool's own
    /// error. Asking someone to approve it first was asking them to approve
    /// nothing.
    #[tokio::test]
    async fn an_edit_that_cannot_apply_is_answered_without_asking() {
        use crate::agent::turn::Sink;

        let dir = std::env::temp_dir().join(format!("wizard-badedit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.rs"), "fn main() {}\n").unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(crate::tools::file::EditFileTool));
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        hooks.set_policy(asks_first());
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Genie,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, mut rx) = mpsc::channel(64);
        let call = call_with(
            "edit_file",
            json!({ "path": "main.rs", "old_string": "not in the file", "new_string": "x" }),
        );
        let ctx = ToolContext::new(dir.clone());
        let sink = Sink::Turn(tx);
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            dispatcher.dispatch(&call, &ctx, &sink),
        )
        .await
        .expect("the call waited on a prompt nobody should have seen");
        let output = outcome.output.expect("an answer");
        assert!(output.is_error);
        assert!(
            output.content.starts_with("old_string not found"),
            "{}",
            output.content
        );
        while let Ok(event) = rx.try_recv() {
            assert!(
                !matches!(event, AgentEvent::PermissionRequest { .. }),
                "asked about an edit that cannot apply"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A no with nothing typed refuses the call and ends the turn.
    #[tokio::test]
    async fn a_bare_no_at_the_prompt_ends_the_turn() {
        use crate::agent::turn::Sink;
        use crate::agent::{DoneReason, PermissionAnswer};

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "execute",
            access: ToolAccess::Execute,
            fails: false,
        }));
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            dir_for_hooks(),
            "test".to_string(),
        ));
        hooks.set_policy(asks_first());
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Genie,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, mut rx) = mpsc::channel(64);
        let surface = tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if let AgentEvent::PermissionRequest { gate, .. } = event {
                    gate.answer(PermissionAnswer::Deny { feedback: None });
                }
            }
        });
        let call = call_with("execute", json!({ "command": "touch x" }));
        let outcome = dispatcher
            .dispatch(&call, &ToolContext::new(dir_for_hooks()), &Sink::Turn(tx))
            .await;
        surface.abort();
        assert_eq!(outcome.done, Some(DoneReason::Stopped));
        assert!(outcome.output.expect("a refusal").is_error);
    }

    fn call_with(name: &str, args: Value) -> ToolCall {
        let mut call = call(name);
        call.function.arguments = args;
        call
    }

    /// oracle: under `--permission-mode plan` the real tool answers a write with
    /// "Cannot write to <path> while in plan mode." and still runs `ls`.
    #[cfg(unix)]
    #[tokio::test]
    async fn plan_mode_words_a_write_refusal_and_runs_read_only_commands() {
        use crate::agent::turn::Sink;

        let mut registry = ToolRegistry::new();
        for (name, access) in [
            ("write_file", ToolAccess::Edit),
            ("execute", ToolAccess::Execute),
        ] {
            registry.register(Arc::new(FakeTool {
                name,
                access,
                fails: false,
            }));
        }
        let hooks = Arc::new(HookEngine::new(
            Vec::new(),
            dir_for_hooks(),
            "test".to_string(),
        ));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(true)),
        );
        let (tx, _rx) = mpsc::channel(64);
        let ctx = ToolContext::new(std::path::PathBuf::from("/proj"));
        let mut text = Vec::new();
        for call in [
            call_with("write_file", json!({"path": "main.rs", "content": "x"})),
            call_with("execute", json!({"command": "ls -la"})),
            call_with("execute", json!({"command": "touch zz"})),
        ] {
            let out = dispatcher
                .dispatch(&call, &ctx, &Sink::Turn(tx.clone()))
                .await
                .output
                .unwrap();
            text.push((out.is_error, out.content));
        }
        assert!(text[0].0);
        assert!(
            text[0]
                .1
                .starts_with("Cannot write to /proj/main.rs while in plan mode"),
            "{}",
            text[0].1
        );
        assert!(!text[1].0, "ls runs in plan mode: {}", text[1].1);
        assert!(text[2].1.contains("blocked by plan mode"));
    }

    /// The same for a call a pre_tool_use hook vetoes.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_call_a_hook_blocks_is_announced_first() {
        use crate::agent::turn::Sink;
        use crate::ext::hooks::{HookDef, HookEvent};

        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "write_file",
            access: ToolAccess::Edit,
            fails: false,
        }));
        let veto = HookDef {
            event: HookEvent::PreToolUse,
            matcher: None,
            command: "echo no writes >&2; exit 2".to_string(),
            timeout_secs: None,
        };
        let hooks = Arc::new(HookEngine::new(
            vec![veto],
            dir_for_hooks(),
            "test".to_string(),
        ));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, mut rx) = mpsc::channel(64);
        let outcome = dispatcher
            .dispatch(
                &call("write_file"),
                &ToolContext::new(dir_for_hooks()),
                &Sink::Turn(tx),
            )
            .await;
        let output = outcome.output.expect("a refusal");
        assert!(
            output.content.contains("blocked by pre_tool_use hook"),
            "{}",
            output.content
        );
        assert_eq!(
            started_and_finished(&mut rx),
            ["start write_file", "finish write_file"]
        );
    }

    fn call(name: &str) -> ToolCall {
        ToolCall {
            id: "call_1".to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: json!({}),
            },
        }
    }

    /// What decides whether a finished run is worth reviewing: a turn that only
    /// looked at things and then said it was done has nothing for a reviewer to
    /// check, and a call that could not be made changed nothing either.
    #[tokio::test]
    async fn effects_count_writes_and_commands_and_nothing_else() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(FakeTool {
            name: "probe",
            access: ToolAccess::ReadOnly,
            fails: false,
        }));
        registry.register(Arc::new(FakeTool {
            name: "write",
            access: ToolAccess::Edit,
            fails: false,
        }));
        registry.register(Arc::new(FakeTool {
            name: "run",
            access: ToolAccess::Execute,
            fails: false,
        }));
        registry.register(Arc::new(FakeTool {
            name: "broken",
            access: ToolAccess::Execute,
            fails: true,
        }));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            Arc::new(HookEngine::new(
                Vec::new(),
                dir_for_hooks(),
                "dispatch-test".to_string(),
            )),
            Arc::new(AtomicBool::new(false)),
        );
        let dir = std::env::temp_dir();
        let ctx = ToolContext::new(&dir);
        let (tx, mut rx) = mpsc::channel::<AgentEvent>(64);
        // Keep the channel drained; a full one would stop the turn.
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let sink = Sink::Turn(tx);

        assert_eq!(dispatcher.effects(), 0);
        dispatcher.dispatch(&call("probe"), &ctx, &sink).await;
        assert_eq!(dispatcher.effects(), 0, "reading is not doing");
        dispatcher.dispatch(&call("broken"), &ctx, &sink).await;
        assert_eq!(
            dispatcher.effects(),
            0,
            "a call that could not be carried out changed nothing"
        );
        dispatcher.dispatch(&call("write"), &ctx, &sink).await;
        dispatcher.dispatch(&call("run"), &ctx, &sink).await;
        assert_eq!(dispatcher.effects(), 2);
    }

    struct TypedTool;

    #[derive(serde::Deserialize)]
    struct TypedArgs {
        limit: u32,
        ratio: f64,
        all: bool,
        path: String,
    }

    #[async_trait]
    impl Tool for TypedTool {
        fn name(&self) -> &str {
            "typed"
        }

        fn description(&self) -> &str {
            "takes a number, a boolean and a string"
        }

        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": {
                "limit": { "type": "integer" },
                "ratio": { "type": ["number", "null"] },
                "all": { "type": "boolean" },
                "path": { "type": "string" },
            } })
        }

        async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            let args: TypedArgs = crate::tools::parse_args("typed", args)?;
            Ok(ToolOutput::ok(format!(
                "{} {} {} {}",
                args.limit, args.ratio, args.all, args.path
            )))
        }
    }

    #[tokio::test]
    async fn quoted_numbers_and_booleans_are_coerced_to_the_schema() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(TypedTool));
        let mut dispatcher = Dispatcher::sub_run(
            registry,
            Arc::new(HookEngine::new(
                Vec::new(),
                dir_for_hooks(),
                "dispatch-test".to_string(),
            )),
        );
        let dir = std::env::temp_dir();
        let ctx = ToolContext::new(&dir);
        let sink = Sink::Run {
            name: "test".to_string(),
            run: 0,
            events: None,
            heard: false,
        };
        let mut call = call("typed");
        call.function.arguments =
            json!({ "limit": "5", "ratio": "0.5", "all": "true", "path": "7" });

        let outcome = dispatcher.dispatch(&call, &ctx, &sink).await;
        let output = outcome.output.expect("the call ran");
        assert!(!output.is_error, "{}", output.content);
        assert_eq!(output.content, "5 0.5 true 7");
    }

    #[test]
    fn tool_failures_nudge_then_trip() {
        let mut counter = ToolFailureCounter::default();
        for i in 1..TOOL_FAILURE_NUDGE {
            assert_eq!(
                counter.record("execute", Grade::Fault, 0, 0),
                FailureAction::Continue,
                "failure {i}"
            );
        }
        assert_eq!(
            counter.record("execute", Grade::Fault, 0, 0),
            FailureAction::Nudge
        );
        for i in TOOL_FAILURE_NUDGE + 1..TOOL_FAILURE_TRIP {
            assert_eq!(
                counter.record("execute", Grade::Fault, 0, 0),
                FailureAction::Continue,
                "failure {i}"
            );
        }
        assert_eq!(
            counter.record("execute", Grade::Fault, 0, 0),
            FailureAction::Trip
        );
    }

    #[test]
    fn tool_failures_reset_on_success_of_that_tool() {
        let mut counter = ToolFailureCounter::default();
        for _ in 0..TOOL_FAILURE_NUDGE - 1 {
            counter.record("execute", Grade::Fault, 0, 0);
        }
        assert_eq!(
            counter.record("execute", Grade::Fine, 0, 0),
            FailureAction::Continue
        );
        // The streak starts over after the success.
        for i in 1..TOOL_FAILURE_NUDGE {
            assert_eq!(
                counter.record("execute", Grade::Fault, 0, 0),
                FailureAction::Continue,
                "failure {i}"
            );
        }
        assert_eq!(
            counter.record("execute", Grade::Fault, 0, 0),
            FailureAction::Nudge
        );
    }

    /// The counts are still per tool, one unhappy tool must not spend another
    /// tool's leash, but any success at all clears every one of them.
    ///
    /// The second half matters most. `execute` fails, the model edits a file
    /// successfully, `execute` fails again: that is a debugging loop, not a
    /// wedged agent, and must not count as eight strikes against `execute`
    /// just because the successes all landed on `write_file`.
    #[test]
    fn tool_failures_count_per_tool_but_any_success_clears_them_all() {
        let mut counter = ToolFailureCounter::default();
        for _ in 0..TOOL_FAILURE_NUDGE - 1 {
            counter.record("execute", Grade::Fault, 0, 0);
            counter.record("write_file", Grade::Fault, 0, 0);
        }
        // Each tool climbs on its own: `write_file`'s four failures have not
        // pushed `execute` past its own fourth.
        assert_eq!(
            counter.record("execute", Grade::Fault, 0, 0),
            FailureAction::Nudge
        );

        // Now a success, of a *different* tool, and everything resets.
        assert_eq!(
            counter.record("read_file", Grade::Fine, 0, 0),
            FailureAction::Continue
        );
        for i in 1..TOOL_FAILURE_TRIP {
            assert_eq!(
                counter.record("execute", Grade::Reported, 0, 0),
                if i == TOOL_FAILURE_NUDGE {
                    FailureAction::Nudge
                } else {
                    FailureAction::Continue
                },
                "failing build {i} after a successful edit is not a wedged run"
            );
        }
    }

    /// A build that fails all afternoon while the model actually fixes things
    /// never trips, however many times it fails, because something keeps
    /// succeeding in between.
    #[test]
    fn an_interleaved_build_fix_loop_never_trips() {
        let mut counter = ToolFailureCounter::default();
        for round in 0..40 {
            assert_eq!(
                counter.record("execute", Grade::Reported, 0, 0),
                FailureAction::Continue,
                "round {round}: the build still fails"
            );
            assert_eq!(
                counter.record("edit_file", Grade::Fine, 0, 0),
                FailureAction::Continue,
                "round {round}: and the model fixes something"
            );
        }
    }

    /// A proof checker or compiler answering each new attempt with a new error
    /// is a model working, not a loop, even with nothing succeeding in between.
    /// Forty of them in a row never nudge or trip.
    #[test]
    fn new_attempts_with_new_errors_are_not_a_loop() {
        let mut counter = ToolFailureCounter::default();
        for attempt in 0..40 {
            assert_eq!(
                counter.record("execute", Grade::Reported, attempt, 1000 + attempt),
                FailureAction::Continue,
                "attempt {attempt}"
            );
        }
    }

    /// The same command again, or the same error from a different command, is
    /// a repeat and counts toward the trip.
    #[test]
    fn a_repeated_command_or_error_still_counts() {
        let mut counter = ToolFailureCounter::default();
        // Attempts 0..4 are new, so the streak is still at one.
        for attempt in 0..4 {
            counter.record("execute", Grade::Reported, attempt, attempt);
        }
        // Then: the same command twice, and new commands with an old error.
        let mut actions = vec![
            counter.record("execute", Grade::Reported, 0, 99),
            counter.record("execute", Grade::Reported, 0, 98),
        ];
        for attempt in 10..20 {
            actions.push(counter.record("execute", Grade::Reported, attempt, 1));
        }
        assert_eq!(
            actions[TOOL_FAILURE_NUDGE as usize - 2],
            FailureAction::Nudge
        );
        assert_eq!(
            actions[TOOL_FAILURE_TRIP as usize - 2],
            FailureAction::Trip,
            "{actions:?}"
        );
    }

    /// A Lean-style loop through the dispatcher: every attempt fails with its
    /// own error, nothing succeeds in between, and the run goes on.
    #[tokio::test]
    async fn a_proof_loop_with_new_errors_is_not_ended() {
        struct Prover;

        #[async_trait::async_trait]
        impl crate::tools::Tool for Prover {
            fn name(&self) -> &str {
                "execute"
            }
            fn description(&self) -> &str {
                "Check a proof (test tool; every proof fails its own way)."
            }
            fn parameters(&self) -> Value {
                json!({ "type": "object", "properties": {} })
            }
            fn access(&self) -> ToolAccess {
                ToolAccess::Execute
            }
            async fn execute(
                &self,
                args: Value,
                _ctx: &ToolContext,
            ) -> Result<ToolOutput, crate::tools::ToolError> {
                Ok(ToolOutput::error(format!(
                    "error: unsolved goals after {}\nexit code: 1",
                    args["command"]
                )))
            }
        }

        let dir = std::env::temp_dir().join(format!("wizard-breaker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let ctx = ToolContext::new(&dir);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Prover));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, _rx) = mpsc::channel(256);
        let sink = Sink::Turn(tx);
        for attempt in 0..3 * TOOL_FAILURE_TRIP {
            dispatcher.begin_step();
            let call = ToolCall::new(
                "execute",
                json!({ "command": format!("lake env lean Proof{attempt}.lean") }),
            );
            let outcome = dispatcher.dispatch(&call, &ctx, &sink).await;
            assert_eq!(outcome.done, None, "attempt {attempt} ended the run");
            assert_eq!(outcome.nudge, None, "attempt {attempt} was called a loop");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After the warning the model may save its notes. That success does not
    /// buy a second warning: the next trip in the same turn ends it.
    #[tokio::test]
    async fn the_warning_comes_once_a_turn() {
        let dir = std::env::temp_dir().join(format!("wizard-breaker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let ctx = ToolContext::new(&dir);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Shell("execute", ToolAccess::Execute)));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, _rx) = mpsc::channel(256);
        let sink = Sink::Turn(tx);
        let failing = ToolCall::new("execute", json!({ "command": "make test" }));
        let notes = ToolCall::new("execute", json!({ "command": "cat >> NOTES.md" }));

        let mut seen = Vec::new();
        for round in 0..2 * TOOL_FAILURE_TRIP {
            if round == TOOL_FAILURE_TRIP {
                // Warned: the model saves its notes, which succeeds.
                dispatcher.begin_step();
                let saved = dispatcher.dispatch(&notes, &ctx, &sink).await;
                assert_eq!(saved.done, None);
            }
            dispatcher.begin_step();
            let outcome = dispatcher.dispatch(&failing, &ctx, &sink).await;
            seen.push((outcome.nudge, outcome.done));
        }
        let (first, second) = seen.split_at(TOOL_FAILURE_TRIP as usize);
        assert!(first.iter().all(|(_, done)| done.is_none()), "{first:#?}");
        let warning = first.last().and_then(|(nudge, _)| nudge.as_deref());
        assert!(
            warning.is_some_and(|text| text.contains("notes")),
            "{first:#?}"
        );
        assert_eq!(
            second.last().expect("rounds").1,
            Some(DoneReason::CircuitBreaker),
            "no second warning: {second:#?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_failures_reset_clears_all_counts() {
        let mut counter = ToolFailureCounter::default();
        for _ in 0..TOOL_FAILURE_TRIP {
            counter.record("execute", Grade::Fault, 0, 0);
        }
        counter.reset();
        assert_eq!(
            counter.record("execute", Grade::Fault, 0, 0),
            FailureAction::Continue
        );
    }

    /// One tool that always answers the same way, either grade.
    struct Always(bool);

    #[async_trait::async_trait]
    impl crate::tools::Tool for Always {
        fn name(&self) -> &str {
            "execute"
        }
        fn description(&self) -> &str {
            "Always answers the same way."
        }
        fn parameters(&self) -> Value {
            serde_json::json!({ "type": "object", "properties": {} })
        }
        async fn execute(
            &self,
            _args: Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tools::ToolError> {
            if self.0 {
                // The tool ran; the command it ran exited non-zero. Byte for
                // byte the same output every time, which is exactly what a
                // deterministic failing build produces.
                Ok(ToolOutput::error(
                    "error[E0308]: mismatched types\nstderr:\nerror: could not compile\nexit code: 101",
                ))
            } else {
                // The call could not be carried out at all.
                Err(crate::tools::ToolError::InvalidArgs {
                    tool: "execute".to_string(),
                    message: "command must not be empty".to_string(),
                })
            }
        }
    }

    /// Dispatch the same call `rounds` times through a real sovereign
    /// dispatcher, collecting what each one asked the loop to do.
    async fn repeat(reported: bool, rounds: u32) -> Vec<(Option<String>, Option<DoneReason>)> {
        let dir = std::env::temp_dir().join(format!("wizard-breaker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let ctx = ToolContext::new(&dir);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Always(reported)));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, _rx) = mpsc::channel(256);
        let sink = Sink::Turn(tx);
        let call = ToolCall::new("execute", serde_json::json!({ "command": "cargo test" }));

        let mut seen = Vec::new();
        for _ in 0..rounds {
            dispatcher.begin_step();
            let outcome = dispatcher.dispatch(&call, &ctx, &sink).await;
            let done = outcome.done;
            seen.push((outcome.nudge, done));
            if done.is_some() {
                break;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        seen
    }

    /// A build that fails the same way three times running must not end the
    /// turn, because a sovereign turn ending on a circuit breaker ends the
    /// whole run.
    ///
    /// A non-zero exit is a `ToolOutput::error`, so three `cargo test` runs
    /// against unchanged code are three byte-identical failures. That is not a
    /// malfunction, it is the middle of a fix. The third one is told to stop
    /// repeating itself and the run carries on.
    #[tokio::test]
    async fn three_identical_build_failures_nudge_instead_of_ending_the_run() {
        let seen = repeat(true, IDENTICAL_FAILURE_NUDGE).await;
        assert_eq!(seen.len(), IDENTICAL_FAILURE_NUDGE as usize);
        assert!(
            seen.iter().all(|(_, done)| done.is_none()),
            "no repeat of a failing build may end the run this early: {seen:#?}"
        );
        let (nudge, _) = seen.last().expect("three rounds");
        let nudge = nudge.as_deref().expect("the third one says something");
        assert!(nudge.contains("same arguments"), "{nudge}");
    }

    /// It is still bounded, just at the bar that means something: eight results
    /// in a row without one success anywhere. Nothing a working session does.
    /// The eighth is a warning that asks for notes; the ninth ends the run.
    #[tokio::test]
    async fn a_diagnostic_repeated_forever_still_ends_at_the_backstop() {
        let seen = repeat(true, TOOL_FAILURE_TRIP + 4).await;
        assert_eq!(
            seen.len(),
            TOOL_FAILURE_TRIP as usize + 1,
            "the per-tool backstop is what ends it, one warning after it trips"
        );
        let (warning, done) = &seen[TOOL_FAILURE_TRIP as usize - 1];
        assert_eq!(*done, None, "the first trip only warns: {seen:#?}");
        let warning = warning.as_deref().expect("the trip says something");
        assert!(warning.contains("next repeat ends this turn"), "{warning}");
        assert!(warning.contains("notes file"), "{warning}");
        assert!(
            !warning.contains("NOTES.md"),
            "no stray file in the project: {warning}"
        );
        assert_eq!(
            seen.last().expect("rounds").1,
            Some(DoneReason::CircuitBreaker)
        );
    }

    /// A tool for the repeat tests: `execute`-shaped, failing on `make test`
    /// and succeeding on anything else, under the access it is given.
    struct Shell(&'static str, ToolAccess);

    #[async_trait::async_trait]
    impl crate::tools::Tool for Shell {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "Run a command (test tool)."
        }
        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        fn access(&self) -> ToolAccess {
            self.1
        }
        async fn execute(
            &self,
            args: Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tools::ToolError> {
            Ok(if args["command"] == "make test" {
                ToolOutput::error("FAIL: 3 tests failed\nexit code: 2")
            } else {
                ToolOutput::ok("(command succeeded with no output)")
            })
        }
    }

    /// Dispatch `calls` in order, `rounds` times over, through a sovereign
    /// dispatcher. Returns the rounds that were nudged and whether any call
    /// asked for the turn to end.
    async fn rounds_of(calls: &[(&str, Value)], rounds: u32) -> (Vec<u32>, bool) {
        let dir = std::env::temp_dir().join(format!("wizard-repeat-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let ctx = ToolContext::new(&dir);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Shell("execute", ToolAccess::Execute)));
        registry.register(Arc::new(Shell("task_output", ToolAccess::ReadOnly)));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, _rx) = mpsc::channel(4096);
        let sink = Sink::Turn(tx);
        let (mut nudged, mut ended) = (Vec::new(), false);
        for round in 1..=rounds {
            for (name, args) in calls {
                dispatcher.begin_step();
                let args = match args.get("fresh") {
                    Some(_) => json!({ "command": format!("sed -i s/{round}// f") }),
                    None => args.clone(),
                };
                let outcome = dispatcher
                    .dispatch(&ToolCall::new(*name, args), &ctx, &sink)
                    .await;
                if outcome.nudge.is_some() {
                    nudged.push(round);
                }
                ended |= outcome.done.is_some();
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        (nudged, ended)
    }

    /// **The case that has to be allowed.** A run waiting on a build asks the
    /// same question and gets the same answer for as long as the build takes.
    /// It is told, less and less often, and each check is held back, and that
    /// is all: forty identical polls never end the turn.
    #[tokio::test(start_paused = true)]
    async fn a_polling_loop_is_slowed_and_told_but_never_ended() {
        let started = tokio::time::Instant::now();
        let poll = [("task_output", json!({ "id": 1, "wait_secs": 600 }))];
        let (nudged, ended) = rounds_of(&poll, 40).await;
        assert!(!ended, "a count alone must never end a run");
        assert_eq!(nudged, vec![5, 10, 20, 40], "told as the count doubles");
        let held = started.elapsed();
        assert!(
            held > Duration::from_secs(60) && held < Duration::from_secs(40 * 60),
            "held back, a minute at most per check: {held:?}"
        );
    }

    /// A build that says "running" twenty times and then finishes.
    struct Build(std::sync::atomic::AtomicU32);

    #[async_trait::async_trait]
    impl crate::tools::Tool for Build {
        fn name(&self) -> &str {
            "task_output"
        }
        fn description(&self) -> &str {
            "Poll a build (test tool)."
        }
        fn parameters(&self) -> Value {
            json!({ "type": "object", "properties": {} })
        }
        fn access(&self) -> ToolAccess {
            ToolAccess::ReadOnly
        }
        async fn execute(
            &self,
            _args: Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutput, crate::tools::ToolError> {
            let polls = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(ToolOutput::ok(if polls <= 20 {
                "[running]"
            } else {
                "[exit 0] 412 tests passed"
            }))
        }
    }

    /// A sovereign dispatcher over one [`Build`], in a context that carries
    /// `cancel`.
    fn polling(cancel: &crate::agent::CancelHandle) -> (Dispatcher, ToolContext, Sink, ToolCall) {
        let dir = std::env::temp_dir();
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Build(std::sync::atomic::AtomicU32::new(0))));
        let dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, rx) = mpsc::channel(4096);
        // The events are not read; the channel only has to stay open.
        std::mem::forget(rx);
        let ctx = ToolContext::new(&dir).with_cancel(cancel.clone());
        let call = ToolCall::new("task_output", json!({ "id": 1, "wait_secs": 600 }));
        (dispatcher, ctx, Sink::Turn(tx), call)
    }

    /// The polling loop gets to its answer: every poll is answered, the turn
    /// is never ended, and the result that finally differs is read at once.
    #[tokio::test(start_paused = true)]
    async fn a_polling_loop_still_reaches_the_result_it_was_waiting_for() {
        let (mut dispatcher, ctx, sink, call) = polling(&crate::agent::CancelHandle::default());
        let mut last = String::new();
        for _ in 0..21 {
            dispatcher.begin_step();
            let outcome = dispatcher.dispatch(&call, &ctx, &sink).await;
            assert!(outcome.done.is_none(), "a poll must never end the turn");
            last = outcome.output.expect("every poll is answered").content;
        }
        assert_eq!(last, "[exit 0] 412 tests passed");
        let before = tokio::time::Instant::now();
        dispatcher.begin_step();
        dispatcher.dispatch(&call, &ctx, &sink).await;
        assert_eq!(
            before.elapsed(),
            Duration::ZERO,
            "a new answer is not held back"
        );
    }

    /// The hold is not a place to hide from the run's limits. A signal and
    /// the deadline both raise the cancel handle, and that ends the wait.
    #[tokio::test(start_paused = true)]
    async fn an_interrupt_ends_the_hold_on_a_repeated_call() {
        let cancel = crate::agent::CancelHandle::default();
        let (mut dispatcher, ctx, sink, call) = polling(&cancel);
        for _ in 0..19 {
            dispatcher.begin_step();
            dispatcher.dispatch(&call, &ctx, &sink).await;
        }
        // The twentieth identical poll is held for a minute.
        let raise = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            raise.cancel();
        });
        let before = tokio::time::Instant::now();
        dispatcher.begin_step();
        let outcome = dispatcher.dispatch(&call, &ctx, &sink).await;
        assert_eq!(before.elapsed(), Duration::from_secs(1));
        assert!(outcome.output.is_some(), "and the call keeps its result");
    }

    /// The loop the failure breakers never saw: a command that fails the same
    /// way every time with something that succeeds in between.
    #[tokio::test(start_paused = true)]
    async fn a_failing_command_alternated_with_a_success_is_noticed() {
        let calls = [
            ("execute", json!({ "command": "make test" })),
            ("execute", json!({ "command": "true" })),
        ];
        let (nudged, ended) = rounds_of(&calls, 12).await;
        assert!(!ended);
        assert!(nudged.contains(&5), "{nudged:?}");
    }

    /// A build that fails the same way before and after a new edit is a fix
    /// that did not take. That is work, however long it goes on.
    #[tokio::test(start_paused = true)]
    async fn a_build_that_keeps_failing_between_new_edits_is_not_a_loop() {
        let started = tokio::time::Instant::now();
        let calls = [
            ("execute", json!({ "command": "make test" })),
            ("execute", json!({ "fresh": true })),
        ];
        let (nudged, ended) = rounds_of(&calls, 40).await;
        assert!(!ended);
        assert_eq!(nudged, Vec::<u32>::new());
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "and nothing is held back"
        );
    }

    /// The parent of a failed call reads why it failed, and never a credential
    /// the cause happened to quote.
    #[test]
    fn a_failed_call_reports_its_cause_without_its_secrets() {
        let cause = anyhow::anyhow!(
            "HTTP 401 Unauthorized: Authorization: Bearer sk-live-1234567890abcdef"
        )
        .context("subagent 'worker' chat failed");
        let text = fault_text(crate::tools::ToolError::Execution {
            tool: "spawn_subagent".to_string(),
            source: cause,
        });
        assert!(text.starts_with("tool 'spawn_subagent' failed: subagent 'worker' chat failed"));
        assert!(text.contains("401"), "{text}");
        assert!(!text.contains("1234567890abcdef"), "{text}");
        assert!(text.len() <= crate::tools::MAX_ERROR_BYTES);
    }

    /// Eight edits in one response that all miss are one mistake, made once.
    /// They must not trip the breaker on the spot, before the model has read a
    /// single one of the errors.
    #[tokio::test]
    async fn a_step_of_parallel_failures_counts_once() {
        let dir = std::env::temp_dir().join(format!("wizard-breaker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let ctx = ToolContext::new(&dir);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Always(true)));
        let mut dispatcher = Dispatcher::new(
            registry,
            Mode::Sovereign,
            hooks,
            Arc::new(AtomicBool::new(false)),
        );
        let (tx, _rx) = mpsc::channel(256);
        let sink = Sink::Turn(tx);

        let mut ended_at = None;
        'steps: for step in 1..=TOOL_FAILURE_TRIP + 1 {
            dispatcher.begin_step();
            for hunk in 0..TOOL_FAILURE_TRIP {
                let call = ToolCall::new("execute", json!({ "command": format!("{step} {hunk}") }));
                if dispatcher.dispatch(&call, &ctx, &sink).await.done.is_some() {
                    ended_at = Some(step);
                    break 'steps;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            ended_at,
            Some(TOOL_FAILURE_TRIP + 1),
            "warned at the trip, ended after"
        );
    }

    /// A call that could not be *made* is the other animal. Repeating one
    /// verbatim teaches the model nothing, because nothing happened, so it gets
    /// the nudge at three and the trip at six rather than the diagnostic's much
    /// longer leash.
    #[tokio::test]
    async fn an_identical_fault_trips_once_the_nudge_has_been_ignored() {
        let seen = repeat(false, IDENTICAL_FAULT_TRIP + 4).await;
        assert_eq!(seen.len(), IDENTICAL_FAULT_TRIP as usize + 1);
        assert!(
            seen[IDENTICAL_FAILURE_NUDGE as usize - 1].0.is_some(),
            "nudged first: {seen:#?}"
        );
        assert!(
            seen[..IDENTICAL_FAULT_TRIP as usize]
                .iter()
                .all(|(_, done)| done.is_none()),
            "and not ended before the nudge had a chance: {seen:#?}"
        );
        let warning = seen[IDENTICAL_FAULT_TRIP as usize - 1].0.as_deref();
        assert!(
            warning.is_some_and(|text| text.contains("notes")),
            "the trip warns first: {seen:#?}"
        );
        assert_eq!(
            seen.last().expect("rounds").1,
            Some(DoneReason::CircuitBreaker)
        );
    }

    /// A sub-run's pipeline declines the turn's gates, and this is what that
    /// costs and buys, run through the real block rather than asserted about
    /// it.
    ///
    /// The same tool fails the same way under both. On a turn the per-tool
    /// breaker trips and ends it; on a sub-run nothing trips, because a trip
    /// there would hand the parent an empty result instead of a partial report,
    /// and the run is bounded by its step budget anyway. The tool also sees the
    /// surface on a turn and does not on a sub-run, which is what makes
    /// `interview` decline in there rather than ask a question nobody is
    /// positioned to answer.
    #[tokio::test]
    async fn a_sub_run_declines_the_gates_a_turn_keeps() {
        use std::sync::Mutex;

        use crate::agent::turn::Sink;
        use crate::tools::Tool;

        /// Always fails, and records whether it could see the surface.
        struct Failing(Arc<Mutex<Vec<bool>>>);

        #[async_trait::async_trait]
        impl Tool for Failing {
            fn name(&self) -> &str {
                "probe"
            }
            fn description(&self) -> &str {
                "Always fails."
            }
            fn parameters(&self) -> Value {
                serde_json::json!({ "type": "object", "properties": {} })
            }
            async fn execute(
                &self,
                _args: Value,
                ctx: &ToolContext,
            ) -> Result<ToolOutput, crate::tools::ToolError> {
                self.0.lock().unwrap().push(ctx.events.is_some());
                Ok(ToolOutput::error("nope"))
            }
        }

        let dir = std::env::temp_dir().join(format!("wizard-dispatch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let hooks = Arc::new(HookEngine::new(Vec::new(), dir.clone(), "test".to_string()));
        let ctx = ToolContext::new(&dir);
        let call = ToolCall::new("probe", serde_json::json!({}));

        let mut saw = Vec::new();
        for sub_run in [false, true] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let mut registry = ToolRegistry::new();
            registry.register(Arc::new(Failing(Arc::clone(&seen))));
            let (tx, _rx) = mpsc::channel(64);
            let (mut dispatcher, sink) = if sub_run {
                (
                    Dispatcher::sub_run(registry, Arc::clone(&hooks)),
                    Sink::Run {
                        run: 1,
                        name: "worker".to_string(),
                        events: Some(tx),
                        heard: false,
                    },
                )
            } else {
                (
                    Dispatcher::new(
                        registry,
                        Mode::Sovereign,
                        Arc::clone(&hooks),
                        Arc::new(AtomicBool::new(false)),
                    ),
                    Sink::Turn(tx),
                )
            };
            let mut ended = None;
            for _ in 0..=TOOL_FAILURE_TRIP {
                dispatcher.begin_step();
                let outcome = dispatcher.dispatch(&call, &ctx, &sink).await;
                assert!(outcome.output.expect("a result either way").is_error);
                if let Some(reason) = outcome.done {
                    ended = Some(reason);
                    break;
                }
            }
            saw.push((ended, seen.lock().unwrap().clone()));
        }
        let _ = std::fs::remove_dir_all(&dir);

        let (turn_ended, turn_seen) = &saw[0];
        assert_eq!(
            *turn_ended,
            Some(DoneReason::CircuitBreaker),
            "a turn's per-tool breaker trips on a tool that keeps failing"
        );
        assert!(
            turn_seen.iter().all(|wired| *wired),
            "and its tools run wired to the surface, so a conversational one can ask"
        );

        let (sub_ended, sub_seen) = &saw[1];
        assert_eq!(
            *sub_ended, None,
            "a sub-run answers every failure and keeps going; its budget is what bounds it"
        );
        assert_eq!(
            sub_seen.len(),
            TOOL_FAILURE_TRIP as usize + 1,
            "all of them ran"
        );
        assert!(
            sub_seen.iter().all(|wired| !*wired),
            "and none of them could reach a surface"
        );
    }
}

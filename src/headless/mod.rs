//! Sovereign headless runner: the surface that drives an [`Agent`] from the
//! command line instead of a terminal UI.
//!
//! It lives outside `crate::agent` on purpose. The agent core is UI-agnostic:
//! `turn.rs` reaches for `config`, `hooks`, `llm` and `tools` and nothing
//! else. This module is the opposite. It owns the CLI flags
//! ([`crate::cli::Cli`]), the `/command` and `@file` preprocessing
//! ([`crate::commands`]), the output sinks ([`crate::headless::output`]) and the
//! terminal spinner ([`crate::platform::progress`]). Keeping the two apart is what stops
//! a stray `println!` written for a headless run from landing in the ACP
//! server's JSON-RPC stream, which shares the same agent core and owns stdout.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use crate::agent::{
    Agent, AgentEvent, DoneReason, LoopControl, clear_loop_control, critic, mission,
    read_loop_control,
};
use crate::cli::Cli;
use crate::config::Config;
use crate::headless::output::OutputFormat;

#[cfg(unix)]
pub mod harness;
pub mod output;
mod stream_input;
mod support;

/// How often an inter-cycle wait wakes up to re-read the world.
///
/// Waits between cycles are built out of ticks this long, not one long sleep,
/// so a `stop` written into `.wizard/loop-control` and `--max-hours`, the two
/// things that may cut a wait short, are checked at human timescale. The cost
/// is one `read_to_string` of a tiny file per tick.
const WAIT_TICK: Duration = Duration::from_millis(500);

/// How often a run held by `pause` re-reads the control file. Longer than
/// [`WAIT_TICK`] because a hold is open-ended and nobody expects it to release
/// instantly; it matches the cadence the in-turn pause already polls at.
const PAUSE_TICK: Duration = Duration::from_secs(2);

/// Floor on the wait after a cycle ends in a tripped circuit breaker.
///
/// The endpoint breaker refuses every call for its own cooldown and only then
/// admits a single recovery probe. Starting the next cycle before that elapses
/// buys nothing: the very first model call is rejected without reaching the
/// network and the cycle dies again instantly, which reads to an operator as a
/// tight failure loop. This is deliberately a little longer than the breaker's
/// own 30-second cooldown (`agent::breaker::OPEN_DURATION`) so the probe is
/// admitted rather than raced. If that constant ever grows, this one must
/// follow it, the cost of being wrong in this direction is a wasted cycle,
/// the cost of being wrong in the other is a slower recovery.
const BREAKER_COOLDOWN_SECS: u64 = 35;

/// Floor on the backoff between failed cycles, applied even when
/// `retry_base_secs` is configured to zero. Without it a cycle that fails
/// instantly, a malformed request the provider rejects before reading it,
/// spins the outer loop as fast as the CPU allows.
const MIN_FAILURE_BACKOFF_SECS: u64 = 1;

/// Wall clock below which a self-evolve re-exec is not worth performing.
///
/// The relaunched process has to rebuild the agent, reload skills and hooks,
/// and re-read the mission before it can do anything; handing it a handful of
/// seconds produces a process that pays all of that and is then killed by its
/// own deadline having advanced the mission by nothing.
const MIN_REEXEC_SECS: f64 = 60.0;

/// Longest failure detail quoted back to the model in a recovery prompt. An
/// `anyhow` chain carrying a provider's HTML error page is unbounded, and the
/// prompt is prepended to a conversation that already has a context budget.
const MAX_DETAIL_CHARS: usize = 480;

/// Why an inter-cycle wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wake {
    /// The wait ran its full course.
    Elapsed,
    /// `.wizard/loop-control` asked for a stop. The caller consumes the file.
    Stop,
    /// The `--max-hours` deadline passed mid-wait.
    Deadline,
}

/// What `.wizard/loop-control` says to do at a cycle boundary.
///
/// The in-turn handler (`agent::turn::honor_loop_control`) reads the same file
/// between *steps*, so the outer loop must act on `pause` and `skip` as well as
/// `stop` at the boundary: a hold requested in the gap between one cycle
/// finishing and the next starting would otherwise be overwritten by the next
/// turn's first step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CycleGate {
    /// Nothing pending; start the cycle.
    Proceed,
    /// Graceful shutdown. The caller consumes the control file.
    Stop,
    /// Abandon the action this cycle was about to take and pick another.
    Skip,
    /// The `--max-hours` deadline passed while the gate was held.
    Deadline,
}

/// Whether the run's wall clock has run out. `None` is a run with no
/// `--max-hours`, which never expires.
pub(crate) fn deadline_passed(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

/// Seconds left on the run's wall clock, or `None` for a run without one.
pub(crate) fn secs_left(deadline: Option<Instant>) -> Option<u64> {
    deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()).as_secs())
}

/// Hours left on the run's wall clock, or `None` for a run without one. An
/// expired deadline reports `0.0` rather than going negative, so callers can
/// compare against a floor without worrying about the sign.
pub(crate) fn remaining_hours(deadline: Option<Instant>, now: Instant) -> Option<f64> {
    deadline.map(|deadline| deadline.saturating_duration_since(now).as_secs_f64() / 3600.0)
}

/// How long to wait after `streak` consecutive failed cycles: the configured
/// retry ladder, doubled per failure, capped at `max_secs`, and never below
/// `floor_secs`.
///
/// Unlike the per-call ladder in `agent::retry` this one is not jittered.
/// Jitter exists there to keep parallel workers pointed at one endpoint from
/// retrying in lockstep; there is exactly one outer loop per project, and a
/// deterministic wait is one an operator can predict and a test can assert.
pub(crate) fn failure_backoff(
    streak: u32,
    base_secs: u64,
    max_secs: u64,
    floor_secs: u64,
) -> Duration {
    let step = base_secs.max(MIN_FAILURE_BACKOFF_SECS);
    let ceiling = max_secs.max(step);
    let doublings = streak.saturating_sub(1).min(32);
    let climbed = step.saturating_mul(1u64 << doublings);
    Duration::from_secs(climbed.min(ceiling).max(floor_secs))
}

/// Trim a failure description to something a prompt can carry, cutting on a
/// character boundary so a multi-byte error message cannot panic the loop that
/// is trying to survive it.
pub(crate) fn brief(detail: &str, max_chars: usize) -> String {
    let detail = detail.trim();
    if detail.chars().count() <= max_chars {
        return detail.to_string();
    }
    let mut out: String = detail.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// How a cycle prompt names the mission. A continuous run pins the mission in
/// the system prompt (`Agent::pin_mission`), so under the `safe` token profile
/// and above each cycle points at that copy instead of appending the whole
/// text again: a months-long run otherwise carried one copy per cycle until
/// the next compaction, 47 of them in one Prometheus session.
fn mission_ref(goal: &str) -> String {
    if crate::agent::token_profile::current().safe() {
        "the standing mission in your system prompt.".to_string()
    } else {
        goal.to_string()
    }
}

/// The happy-path continuation prompt: a cycle reported its sub-task complete
/// and the mission has not, so the agent picks its own next action.
pub(crate) fn continuation_prompt(goal: &str, cycles: u64) -> String {
    let goal = mission_ref(goal);
    format!(
        "You are operating CONTINUOUSLY and autonomously toward this standing mission:\n\n\
         {goal}\n\nYou just reported the current sub-task complete (cycle {cycles}). \
         Re-examine the project state, then choose and carry out the single most valuable \
         next action that advances the mission. When that action is done, or when the next \
         useful action is waiting on something outside this process (a queue, CI, a GPU, \
         a human), stop calling tools and end the turn. Do not poll, sleep-loop, or start \
         another sub-task in this turn. The loop will start the next cycle after a wait. \
         If the mission itself is genuinely and fully complete, instead pick a high-value \
         improvement to the project (better tests, docs, performance, robustness) or \
         improve your OWN capabilities using the `evolve` tool."
    )
}

/// The prompt that opens the cycle after a failed one.
///
/// The happy-path continuation text is wrong here: a model that had just
/// wedged itself would be told "you just reported the sub-task complete" and
/// wedge itself the same way again. Two things have to be said instead. First,
/// what actually happened, because the failure is invisible from inside the
/// conversation when the turn ended without a final message. Second, that the
/// conversation is no longer a reliable account of the working tree: with
/// `rollback_failed_cycles` on, the failed cycle's edits have been restored to
/// their pre-cycle contents, so every file the model "remembers" writing may
/// be unchanged on disk.
pub(crate) fn recovery_prompt(
    goal: &str,
    cycles: u64,
    streak: u32,
    why: &str,
    detail: &str,
    rolled_back: bool,
) -> String {
    let state = if rolled_back {
        "The failed cycle's file edits have been ROLLED BACK to their pre-cycle contents, so \
         anything you remember writing during it is gone."
    } else {
        "The failed cycle's edits, if any, were left on disk in whatever half-finished state \
         it stopped in."
    };
    let goal = mission_ref(goal);
    format!(
        "You are operating CONTINUOUSLY and autonomously toward this standing mission:\n\n\
         {goal}\n\nThe previous cycle did NOT complete. It ended in {why}: {detail}\n\
         That is {streak} failed cycle(s) in a row; {cycles} cycle(s) have completed in \
         total.\n\n{state} Re-read the files you care about from disk before you reason \
         about them — trust the working tree, not this conversation.\n\n\
         Then take a MATERIALLY DIFFERENT approach. Do not re-issue the tool call, command, \
         or edit that just failed, and do not retry it with cosmetic changes. If the same \
         obstacle blocks you again, go around it: a smaller step, a different tool, or a \
         different part of the mission. Say in one line what you are doing differently and \
         why.",
        detail = brief(detail, MAX_DETAIL_CHARS)
    )
}

/// Instruction prepended when `skip` is observed at a cycle boundary. Between
/// steps the agent core injects its own skip message; between cycles there is
/// no turn in flight to inject into, so it rides on the next cycle's prompt.
const SKIP_AT_CYCLE_BOUNDARY: &str = "Operator control: skip the sub-task you were about to start. Re-read the project state, \
     choose a different next action, and do not retry the one you just skipped.";

/// The continuation prompt used when a turn ends on its step budget rather
/// than by finishing.
const CONTINUE_AFTER_MAX_STEPS: &str = "Continue the task from where you left off. If it is already complete, summarize what \
     was done.";

/// What a perpetual run does about a cycle that ended badly: `Some((prompt,
/// wait))` to roll into another cycle, `None` to give up.
///
/// The bound is on *consecutive* failures. A perpetual run is expected to
/// outlive individual mistakes, that is the entire premise of `--continuous`
/// but it must not outlive a setup that cannot work at all, because a run
/// that retries a structurally impossible task forever burns tokens and never
/// reports. Any cycle that lands clears the streak, so reaching the limit
/// means the run has failed `max_consecutive_failures` times without a single
/// success in between, which no transient outage produces.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_recovery(
    config: &Config,
    goal: &str,
    cycles: u64,
    streak: u32,
    why: &str,
    detail: &str,
    floor_secs: u64,
    rolled_back: bool,
) -> Option<(String, Duration)> {
    let limit = config.max_consecutive_failures;
    if limit != 0 && streak >= limit {
        return None;
    }
    Some((
        recovery_prompt(goal, cycles, streak, why, detail, rolled_back),
        failure_backoff(
            streak,
            config.retry_base_secs,
            config.retry_max_secs,
            floor_secs,
        ),
    ))
}

/// Git HEAD, `status --porcelain` and what each file it names looks like on
/// disk, since a second edit to a modified file leaves git's answer as it was.
/// `None` if this is not a git repo (or
/// git is missing), so non-git projects do not get idle-backed-off.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeStamp {
    head: String,
    porcelain: String,
}

fn git_output(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

/// The NUL-separated output of `status --porcelain -z`, with each path's size,
/// modification time and inode after it. Wizard's own untracked files are left
/// out: a continuous run rewrites its mission every cycle.
fn stamp_status(top: &Path, status: &[u8]) -> String {
    use std::fmt::Write;

    let mut stamp = String::new();
    let mut fields = status.split(|byte| *byte == 0);
    while let Some(entry) = fields.next() {
        let Some((code, path)) = entry.split_at_checked(3) else {
            continue;
        };
        let path = crate::platform::git::path_from_bytes(path);
        if code.starts_with(b"??") && path.components().any(|part| part.as_os_str() == ".wizard") {
            continue;
        }
        let _ = write!(stamp, "{}", String::from_utf8_lossy(entry));
        if let Ok(meta) = std::fs::symlink_metadata(top.join(path)) {
            let _ = write!(stamp, " {} {:?}", meta.len(), meta.modified().ok());
            #[cfg(unix)]
            let _ = write!(stamp, " {}", std::os::unix::fs::MetadataExt::ino(&meta));
        }
        stamp.push('\n');
        // A rename or copy is followed by the path it came from.
        if code.contains(&b'R') || code.contains(&b'C') {
            fields.next();
        }
    }
    stamp
}

fn tree_stamp(root: &Path) -> Option<TreeStamp> {
    // `status` failing is "not a git repo". `rev-parse HEAD` can fail in a
    // repo with no commits; treat that as empty HEAD so a brand-new repo
    // still participates in idle detection.
    let status = git_output(
        root,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    )?;
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    // The paths are relative to the top of the repository, not to `root`.
    let top = text(git_output(root, &["rev-parse", "--show-toplevel"])?);
    let head = git_output(root, &["rev-parse", "HEAD"]).map_or_else(String::new, text);
    let porcelain = stamp_status(Path::new(top.trim_end_matches('\n')), &status);
    Some(TreeStamp { head, porcelain })
}

/// Seconds to wait after a continuous cycle, and the idle streak to carry.
///
/// A cycle that did not move git pays `idle_backoff_secs`, doubled each
/// consecutive idle cycle, capped at `idle_backoff_max_secs`. Always at least
/// `cycle_pause_secs`. `idle_backoff_secs == 0` disables the ladder.
fn cycle_wait_secs(
    before: Option<&TreeStamp>,
    after: Option<&TreeStamp>,
    idle_streak: u32,
    cycle_pause_secs: u64,
    idle_backoff_secs: u64,
    idle_backoff_max_secs: u64,
) -> (u64, u32) {
    let mut wait = cycle_pause_secs;
    let mut streak = idle_streak;
    if idle_backoff_secs > 0 {
        let unchanged = matches!((before, after), (Some(a), Some(b)) if a == b);
        if unchanged {
            streak = streak.saturating_add(1);
            let idle =
                failure_backoff(streak, idle_backoff_secs, idle_backoff_max_secs, 0).as_secs();
            wait = wait.max(idle);
        } else {
            streak = 0;
        }
    }
    (wait, streak)
}

/// What to print and what to stamp for the pause after a cycle. A configured
/// pause also follows cycles that did change the tree.
fn pause_words(
    before: Option<&TreeStamp>,
    after: Option<&TreeStamp>,
    wait_secs: u64,
) -> (String, String) {
    if matches!((before, after), (Some(a), Some(b)) if a == b) {
        (
            format!("nothing changed; waiting {wait_secs}s"),
            format!("idle pause ({wait_secs}s)"),
        )
    } else {
        (
            format!("waiting {wait_secs}s"),
            format!("pause ({wait_secs}s)"),
        )
    }
}

/// Record a failed cycle in the mission and decide whether a perpetual run
/// survives it. `Some((prompt, wait))` continues; `None` gives up.
///
/// The mission write is the operator-facing half: the note says what failed,
/// the mirrored streak says how close the run is to the bound, and the phase
/// stamp says the loop was alive at the moment it decided. All of it is
/// best-effort, see [`persist`] for why a failure to write it is not allowed
/// to end the run that is already having a bad day.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_failed_cycle(
    config: &Config,
    mission: Option<&mut mission::Mission>,
    project_root: &Path,
    goal: &str,
    streak: u32,
    why: &str,
    detail: &str,
    floor_secs: u64,
    // Whether the failed cycle's edits really were restored.
    rolled_back: bool,
) -> Option<(String, Duration)> {
    let cycles = match mission {
        Some(mission) => {
            mission.record_failure(format!("{why}: {}", brief(detail, MAX_DETAIL_CHARS)));
            // Keep the persisted mirror in lockstep with the loop's own
            // counter rather than trusting two independent increments.
            mission.consecutive_failures = streak;
            persist(mission, project_root);
            mission.cycles
        }
        None => 0,
    };
    plan_recovery(
        config,
        goal,
        cycles,
        streak,
        why,
        detail,
        floor_secs,
        rolled_back,
    )
}

/// The command line a self-evolve re-exec relaunches with, or `None` when so
/// little wall clock is left that relaunching is pure waste.
///
/// The relaunch must carry the terms the run was started under, not a fixed
/// `--mode sovereign --continuous --cwd <root>`. A `--max-hours 8` run that
/// evolved itself at hour one would otherwise come back with no deadline, an
/// eight-hour job that never ends being the worst way to lose a machine
/// overnight. A `--output-format json` consumer would get human prose in the
/// middle of the JSON it is parsing. The same goes for `--permission-mode`,
/// the allow and deny rules, `--gate` and `--max-budget-usd`: a run started
/// read-only and capped must not come back with the defaults. See
/// [`carried_flags`].
pub(crate) fn reexec_args(
    project_root: &Path,
    remaining_hours: Option<f64>,
    cli: &Cli,
) -> Option<Vec<String>> {
    let output_format = cli.output_format;
    if let Some(hours) = remaining_hours
        && hours * 3600.0 < MIN_REEXEC_SECS
    {
        return None;
    }
    let mut args = vec![
        "--mode".to_string(),
        "sovereign".to_string(),
        "--continuous".to_string(),
        "--cwd".to_string(),
        project_root.display().to_string(),
    ];
    if let Some(hours) = remaining_hours {
        args.push("--max-hours".to_string());
        args.push(format!("{hours:.6}"));
    }
    if output_format != OutputFormat::Text {
        // Asking clap for the name rather than hand-writing it keeps this in
        // step with the flag's own spelling if a variant is ever renamed.
        if let Some(value) = clap::ValueEnum::to_possible_value(&output_format) {
            args.push("--output-format".to_string());
            args.push(value.get_name().to_string());
        }
    }
    args.extend(carried_flags(cli));
    Some(args)
}

/// The flags that bound what the run may do and spend, and which model does
/// it. The rest of the claude flags reach the new process through the
/// environment `ClaudeFlags::publish` filled in, which `exec` keeps; these
/// only exist on the command line. A `--max-budget-usd` starts counting from
/// zero again in the new process.
fn carried_flags(cli: &Cli) -> Vec<String> {
    let mut out = Vec::new();
    let mut flag = |name: &str, value: Option<String>| {
        out.push(name.to_string());
        out.extend(value);
    };
    let claude = &cli.claude;
    if let Some(mode) = cli.permission_mode {
        flag("--permission-mode", Some(mode.as_str().to_string()));
    }
    if claude.dangerously_skip_permissions {
        flag("--dangerously-skip-permissions", None);
    }
    for (name, rules) in [
        ("--allowedTools", &cli.allowed_tools),
        ("--disallowedTools", &cli.disallowed_tools),
        ("--gate", &cli.gate),
    ] {
        for rule in rules {
            flag(name, Some(rule.clone()));
        }
    }
    for dir in &claude.add_dir {
        flag("--add-dir", Some(dir.display().to_string()));
    }
    if cli.completion_review {
        flag("--completion-review", None);
    }
    if cli.no_completion_review {
        flag("--no-completion-review", None);
    }
    for (on, name) in [(cli.plan, "--plan"), (cli.omakase, "--omakase")] {
        if on {
            flag(name, None);
        }
    }
    if let Some(name) = &cli.provider {
        flag("--provider", Some(name.clone()));
        if cli.yes {
            flag("--yes", None);
        }
    }
    for (name, value) in [
        ("--model", claude.model.clone()),
        ("--effort", claude.effort.clone()),
        ("--fallback-model", claude.fallback_model.clone()),
        ("--autocompact", claude.autocompact.clone()),
        ("--max-turns", claude.max_turns.map(|n| n.to_string())),
        (
            "--max-budget-usd",
            claude.max_budget_usd.map(|usd| usd.to_string()),
        ),
    ] {
        if value.is_some() {
            flag(name, value);
        }
    }
    out
}

/// Write the mission to disk, logging a failure instead of propagating it.
///
/// Propagating the error would let a full disk, a read-only mount, or one
/// `EACCES` from a sandbox end a mission meant to run forever, over
/// bookkeeping, after the work of the cycle had already succeeded. The mission
/// file is a convenience for resuming and for watching; it is not worth the run.
pub(crate) fn persist(mission: &mission::Mission, project_root: &Path) {
    if let Err(err) = mission.save(project_root) {
        tracing::warn!("could not persist mission.toml: {err:#}");
    }
}

/// Ask the run to wind down at the next boundary when the process is signalled,
/// and report the flag the cycle loop reads.
///
/// A sovereign run is the one surface where a signal is routinely how the run
/// ends: `systemctl stop`, a terminal closing on a `nohup`'d mission (SIGHUP),
/// a container shutting down, or an operator's Ctrl-C. The default disposition
/// for all of them is to terminate the process outright, which drops everything
/// the loop does on the way out, the final mission stamp, the `session_end`
/// hooks, the flush of a structured output stream. A perpetual mission killed
/// that way leaves a `mission.toml` whose `phase` still claims a cycle is
/// running, so the next operator to look cannot tell a stopped run from a
/// wedged one. That is the same "did it stop or is it stuck?" question the
/// heartbeat exists to answer.
///
/// So the first signal is treated as exactly what `.wizard/loop-control` calls
/// `stop`: cancel the turn in flight (the agent unwinds it to
/// [`DoneReason::Stopped`], answering the tool call it interrupts and the ones
/// it skips) and refuse to start another cycle. The run then ends through its
/// ordinary path and everything downstream of the loop still happens.
///
/// The second signal exits at once. Stopping gracefully still means waiting
/// for whatever the first one interrupted to unwind, and a run wedged there
/// would otherwise be unkillable by the very key the user reaches for first.
/// It has to be done by hand: once tokio listens for a signal its default
/// disposition never comes back, so leaving the second one to the default
/// handler would mean a second Ctrl-C does nothing at all.
fn install_shutdown_signals(agent: &Agent) {
    let cancel = agent.cancel_handle();
    let (tasks, subagents) = (agent.task_registry(), agent.subagent_registry());
    tokio::spawn(async move {
        // A failure to register is not worth ending the run over: it costs
        // the graceful path, not the run.
        let Ok(mut signals) = ShutdownSignals::listen() else {
            tracing::warn!("could not listen for shutdown signals");
            return;
        };
        loop {
            let signo = signals.next().await;
            if SHUTDOWN.swap(true, Ordering::SeqCst) {
                crate::llm::providers::close_idle_children();
                #[cfg(windows)]
                crate::platform::process::kill_children();
                std::process::exit(128 + signo);
            }
            SIGNAL.store(signo, Ordering::SeqCst);
            cancel.cancel();
            // Background work goes now, not at the end of the run: a
            // second signal would exit before the end got to it.
            tasks.kill_all();
            subagents.kill_all();
        }
    });
}

/// What asks a run to stop, by its signal number.
#[cfg(unix)]
struct ShutdownSignals([(tokio::signal::unix::Signal, i32); 3]);

#[cfg(unix)]
impl ShutdownSignals {
    fn listen() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self([
            (signal(SignalKind::interrupt())?, libc::SIGINT),
            (signal(SignalKind::terminate())?, libc::SIGTERM),
            (signal(SignalKind::hangup())?, libc::SIGHUP),
        ]))
    }

    async fn next(&mut self) -> i32 {
        let [(int, a), (term, b), (hup, c)] = &mut self.0;
        tokio::select! {
            _ = int.recv() => *a,
            _ = term.recv() => *b,
            _ = hup.recv() => *c,
        }
    }
}

/// The console's Ctrl-C and Ctrl-Break, and its window closing, by the number
/// of the signal each is elsewhere. Commands run off this console, so none of
/// these reaches them and they have to be ended here.
#[cfg(windows)]
struct ShutdownSignals {
    int: tokio::signal::windows::CtrlC,
    stop: tokio::signal::windows::CtrlBreak,
    hup: tokio::signal::windows::CtrlClose,
}

#[cfg(windows)]
impl ShutdownSignals {
    fn listen() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
        Ok(Self {
            int: ctrl_c()?,
            stop: ctrl_break()?,
            hup: ctrl_close()?,
        })
    }

    async fn next(&mut self) -> i32 {
        tokio::select! {
            _ = self.int.recv() => 2,
            _ = self.stop.recv() => 15,
            _ = self.hup.recv() => 1,
        }
    }
}

/// Raised once a shutdown signal has been seen. Process-global because the
/// signal is: there is one set of dispositions per process, and every wait in
/// this module wants to observe it without the flag being threaded through a
/// signature that exists for testing the *timing* logic, not the signal.
/// Tests never set it, so it reads false throughout them.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Which signal raised [`SHUTDOWN`], for the exit code of a one-shot run.
static SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Exit code of a run a signal ended: `128 + signal`, which is what a shell
/// reports for a process the signal killed (130 for Ctrl-C, 143 for SIGTERM).
///
/// A continuous run keeps the code it had. Its stop was always graceful, and
/// a service manager that stopped a mission should not read that as a failure.
fn signal_exit_code(continuous: bool) -> Option<i32> {
    let signo = SIGNAL.load(Ordering::SeqCst);
    (signo != 0 && !continuous).then_some(128 + signo)
}

/// Whether a shutdown signal has been received.
fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::SeqCst)
}

/// Stamp the mission's liveness phase and persist it, best-effort.
fn stamp(mission: Option<&mut mission::Mission>, project_root: &Path, phase: impl Into<String>) {
    if let Some(mission) = mission {
        mission.stamp(phase);
        persist(mission, project_root);
    }
}

/// The stderr line for a project's `.mcp.json` servers that this run does not
/// start because nobody has approved them. `None` when there are none.
///
/// The two ways in that exist are named: the environment opt-in, which covers
/// one run, and `enabledMcpjsonServers` in the project's local Claude settings
/// (`crate::claude::dir::mcp::Approvals`), which is per server and stays.
/// `wizard mcp list` says to run `wizard`, which only asks when the project
/// also ships hooks, so that is not offered here.
fn skipped_mcp_line(pending: &[String]) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    let noun = if pending.len() == 1 {
        "server"
    } else {
        "servers"
    };
    Some(format!(
        "wizard: skipped {} project MCP {noun} from .mcp.json ({}): the project is not trusted. \
         Set {}=1 to start them for this run, or list them under enabledMcpjsonServers \
         in .claude/settings.local.json.",
        pending.len(),
        pending.join(", "),
        crate::claude::trust::TRUST_ENV,
    ))
}

/// What one completion review found.
enum Reviewed {
    /// Nothing to fix, or the reviewer had nothing to say.
    Pass,
    /// Something is wrong. `rework` is the turn that may fix it, while this
    /// claim still has a round left.
    Fail { why: String, rework: Option<String> },
    /// The reviewer could not run, so nothing is known either way.
    NotRun,
}

/// One completion review.
///
/// A reviewer that could not run at all does not fail the run. Nothing about
/// the work is known either way at that point, and ending a run that may be
/// perfectly good because a second model call did not connect trades one wrong
/// answer for another. It says so on the way out instead, which is the same
/// standing a run with no review configured has.
async fn run_completion_review(
    agent: &Agent,
    claim: critic::Claim<'_>,
    gates: &[String],
    rounds_used: u32,
    budget: Option<Duration>,
    events: &mpsc::Sender<AgentEvent>,
) -> Reviewed {
    let notice = |message: String| async move {
        let _ = events.send(AgentEvent::Notice(message)).await;
    };
    // Review runs after the turn's usage record has closed. Meter its calls
    // as they happen, without putting reviewer tools or text in the answer.
    let (tx, mut rx) = mpsc::channel(32);
    let ctx = agent.critique_context(Some(tx)).with_gates(gates);
    let review = async move { ctx.review(claim, budget).await };
    let meter = async {
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::Usage { .. } | AgentEvent::Reasoning { .. } => {
                    let _ = events.send(event).await;
                }
                AgentEvent::Notice(said) => notice(format!("review: {said}")).await,
                _ => {}
            }
        }
    };
    let (reviewed, ()) = tokio::join!(review, meter);
    let verdict = match reviewed {
        Ok(verdict) => verdict,
        Err(err) => {
            tracing::warn!("completion review could not run: {err:#}");
            notice(format!(
                "review could not run ({}); the claim of done was not checked",
                crate::llm::plain_error(&err)
            ))
            .await;
            return Reviewed::NotRun;
        }
    };
    notice(format!("review: {}", verdict.summary())).await;
    let rework = match critic::plan_after_review(claim, &verdict, rounds_used) {
        critic::ReviewAction::Rework(prompt) => Some(prompt),
        critic::ReviewAction::Accept => None,
    };
    match verdict {
        critic::ReviewVerdict::Fail(why) => Reviewed::Fail { why, rework },
        critic::ReviewVerdict::Pass | critic::ReviewVerdict::Unclear => Reviewed::Pass,
    }
}

/// Sleep for `total`, waking every `tick` to obey `.wizard/loop-control` and
/// the run deadline. See [`WAIT_TICK`] for why no wait between cycles is a
/// single `sleep`.
pub(crate) async fn wait_awake(
    project_root: &Path,
    total: Duration,
    deadline: Option<Instant>,
    tick: Duration,
    shutdown: &AtomicBool,
) -> Wake {
    let _timed = crate::platform::logging::timing::scope(
        crate::platform::logging::timing::Kind::Backoff,
        "",
    );
    let until = Instant::now() + total;
    loop {
        let now = Instant::now();
        if deadline_passed(deadline, now) {
            return Wake::Deadline;
        }
        // A signal during a backoff is the same answer as `stop` written into
        // the control file during one: a wait that can run to
        // `retry_max_secs` must not sit on it.
        if shutdown.load(Ordering::SeqCst)
            || read_loop_control(project_root) == Some(LoopControl::Stop)
        {
            return Wake::Stop;
        }
        let left = until.saturating_duration_since(now);
        if left.is_zero() {
            return Wake::Elapsed;
        }
        tokio::time::sleep(left.min(tick)).await;
    }
}

/// Block while `.wizard/loop-control` holds `pause`, returning as soon as it
/// is released, replaced by another command, or the deadline passes.
pub(crate) async fn await_release(
    project_root: &Path,
    deadline: Option<Instant>,
    tick: Duration,
    shutdown: &AtomicBool,
) -> CycleGate {
    loop {
        if deadline_passed(deadline, Instant::now()) {
            return CycleGate::Deadline;
        }
        // An operator hold must not outrank a shutdown: a paused run is still
        // a live process, and `systemctl stop` on one would otherwise block
        // until its timeout and then SIGKILL, losing exactly the bookkeeping
        // the graceful path exists to keep.
        if shutdown.load(Ordering::SeqCst) {
            return CycleGate::Stop;
        }
        match read_loop_control(project_root) {
            Some(LoopControl::Pause) => tokio::time::sleep(tick).await,
            Some(LoopControl::Stop) => return CycleGate::Stop,
            Some(LoopControl::Skip) => {
                clear_loop_control(project_root);
                return CycleGate::Skip;
            }
            None => return CycleGate::Proceed,
        }
    }
}

/// `rollback_failed_cycles`: restore every checkpoint from the failed
/// cycle's first turn onward and note the rollback in the persisted mission.
/// Best-effort, failures are logged and the run proceeds to its normal end.
pub(crate) fn rollback_failed_cycle(
    config: &Config,
    agent: &Agent,
    mission: Option<&mut mission::Mission>,
    project_root: &Path,
    first_turn: u64,
    why: &str,
    // `None` in the structured output formats, where stdout is JSON-only.
    spinner: Option<&crate::platform::progress::TurnSpinner>,
) -> bool {
    if !config.rollback_failed_cycles {
        return false;
    }
    match agent.checkpoints().restore_turns_from(first_turn) {
        Ok(restored) => {
            if restored.is_empty() {
                return false;
            }
            if let Some(spinner) = spinner {
                spinner.println(&format!(
                    "[rolled back {} file(s) after {why}]",
                    restored.len()
                ));
            }
            if let Some(mission) = mission {
                mission.note(format!(
                    "rolled back {} file(s) after {why} (cycle starting at turn {first_turn})",
                    restored.len()
                ));
                if let Err(err) = mission.save(project_root) {
                    tracing::warn!("could not record rollback in mission.toml: {err:#}");
                }
            }
            true
        }
        Err(err) => {
            tracing::warn!("cycle rollback failed: {err:#}");
            false
        }
    }
}

/// Whether the cycle loop goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Next,
    Stop,
}

/// The state a sovereign run carries from cycle to cycle.
struct Run {
    agent: Agent,
    config: Config,
    project_root: std::path::PathBuf,
    goal: String,
    goal_images: Vec<std::path::PathBuf>,
    tx: mpsc::Sender<AgentEvent>,
    spinner: Arc<crate::platform::progress::TurnSpinner>,
    text_mode: bool,
    gates: Option<crate::agent::gates::Gates>,
    deadline: Option<Instant>,
    mission_state: Option<mission::Mission>,
    input: String,
    final_reason: DoneReason,
    run_error: Option<anyhow::Error>,
    reexec_after: bool,
    iteration: u32,
    max_iterations: u32,
    gate_iterations: u32,
    review_on: bool,
    review_iterations: u32,
    self_check_on: bool,
    review_rounds: u32,
    review_failed: Option<(u64, String)>,
    effects_mark: u64,
    failure_streak: u32,
    idle_streak: u32,
    fallbacks: std::collections::VecDeque<String>,
    /// The next turn is the rework a gate or a review asked for.
    rework: bool,
}

impl Run {
    /// One cycle: a turn, what its ending means, and the wait before the next.
    async fn cycle(&mut self) -> Flow {
        if self.begin_cycle().await == Flow::Stop {
            return Flow::Stop;
        }
        let iteration = self.iteration;
        self.rework = false;

        // First checkpoint turn of this cycle, for rollback_failed_cycles
        // (run_turn assigns the next id via begin_turn).
        let cycle_first_turn = self.agent.checkpoints().current_turn() + 1;
        let cycle_stamp = tree_stamp(&self.project_root);
        // Images only ride on the first cycle's initial user prompt; later
        // continuation prompts are pure text.
        let turn_images = if self.iteration == 1 {
            self.goal_images.clone()
        } else {
            Vec::new()
        };
        // Set by a failed cycle a perpetual run intends to survive: the prompt
        // the next cycle opens with, and how long to wait before starting it.
        let mut recovery: Option<(String, Duration)> = None;
        let turn_began = Instant::now();
        match support::run_with_fallback(
            &mut self.agent,
            &self.input,
            turn_images,
            &self.tx,
            &mut self.fallbacks,
        )
        .await
        {
            Ok(reason) => {
                self.final_reason = reason;
                match reason {
                    DoneReason::MaxSteps => {
                        // The turn spent its step budget, which means it did
                        // real work and simply ran out of room. Not a failure:
                        // the streak clears.
                        self.failure_streak = 0;
                        if let Some(mission) = self.mission_state.as_mut() {
                            mission.clear_failures();
                            mission.stamp(format!("cycle {iteration}: step budget reached"));
                            persist(mission, &self.project_root);
                        }
                        self.input = CONTINUE_AFTER_MAX_STEPS.to_string();
                    }
                    DoneReason::Completed => {
                        if self.claim_done(turn_began, &mut recovery).await == Flow::Stop {
                            return Flow::Stop;
                        }
                    }
                    DoneReason::Stopped | DoneReason::TimeLimit => {
                        return Flow::Stop;
                    }
                    DoneReason::CircuitBreaker => {
                        let rolled_back = rollback_failed_cycle(
                            &self.config,
                            &self.agent,
                            self.mission_state.as_mut(),
                            &self.project_root,
                            cycle_first_turn,
                            "circuit breaker",
                            self.text_mode.then_some(&*self.spinner),
                        );
                        if !self.config.continuous {
                            return Flow::Stop;
                        }
                        // The breaker is self-healing by construction: it
                        // refuses calls for a cooldown and then admits one
                        // recovery probe. Ending a perpetual run on it turned
                        // a designed-in thirty-second outage into a permanent
                        // one, and contradicted what `docs/modes.md` promised.
                        //
                        self.failure_streak += 1;
                        let detail = "the circuit breaker opened — the provider failed \
                                      repeatedly, or one tool failed the same way over and over";
                        recovery = record_failed_cycle(
                            &self.config,
                            self.mission_state.as_mut(),
                            &self.project_root,
                            &self.goal,
                            self.failure_streak,
                            "a tripped circuit breaker",
                            detail,
                            BREAKER_COOLDOWN_SECS,
                            rolled_back,
                        );
                        if recovery.is_none() {
                            self.final_reason = DoneReason::CircuitBreaker;
                            return Flow::Stop;
                        }
                    }
                }
            }
            Err(err) => {
                let rolled_back = rollback_failed_cycle(
                    &self.config,
                    &self.agent,
                    self.mission_state.as_mut(),
                    &self.project_root,
                    cycle_first_turn,
                    "hard error",
                    self.text_mode.then_some(&*self.spinner),
                );
                if !self.config.continuous {
                    self.run_error = Some(err);
                    return Flow::Stop;
                }
                // A perpetual run outlives its own errors. One malformed tool
                // call or one unreadable path is a failed cycle, not the end
                // of a mission that was asked to run forever; only a streak of
                // them with nothing landing in between is evidence the setup
                // itself is broken.
                self.failure_streak += 1;
                let detail = format!("{err:#}");
                recovery = record_failed_cycle(
                    &self.config,
                    self.mission_state.as_mut(),
                    &self.project_root,
                    &self.goal,
                    self.failure_streak,
                    "a hard error",
                    &detail,
                    0,
                    rolled_back,
                );
                if recovery.is_none() {
                    let failure_streak = self.failure_streak;
                    self.run_error = Some(err.context(format!(
                        "continuous run gave up after {failure_streak} consecutive failed cycles"
                    )));
                    return Flow::Stop;
                }
            }
        }

        // A failed cycle a perpetual run intends to survive: say so, wait, and
        // open the next cycle with a prompt that names what went wrong.
        if let Some((next_input, wait)) = recovery {
            return self.back_off(next_input, wait).await;
        }

        self.end_cycle(cycle_stamp).await
    }

    /// The cycle boundary: the `--loop` bound, the clock, a signal, and the
    /// operator's `.wizard/loop-control`, checked before another turn starts.
    async fn begin_cycle(&mut self) -> Flow {
        self.iteration += 1;
        let iteration = self.iteration;
        if !self.config.continuous
            && self.iteration
                > self
                    .max_iterations
                    .saturating_add(self.gate_iterations)
                    .saturating_add(self.review_iterations)
        {
            return Flow::Stop;
        }

        // The wall clock, at the cycle boundary. The agent enforces it between
        // steps, which means a run whose deadline passes during a pause, a
        // backoff, or a long-running final tool call would otherwise start a
        // whole new cycle before noticing.
        if deadline_passed(self.deadline, Instant::now()) {
            self.final_reason = DoneReason::TimeLimit;
            return Flow::Stop;
        }

        // A signal that arrived during the last cycle, or in the gap since it
        // ended. Checked here as well as through the cancel handle because a
        // signal landing between cycles has no turn to interrupt.
        if shutdown_requested() {
            if self.text_mode {
                self.spinner
                    .println("[signalled: stopping after the current cycle]");
            }
            self.final_reason = DoneReason::Stopped;
            return Flow::Stop;
        }

        // Operator control at the cycle boundary, all three commands, not
        // just `stop`. `pause` and `skip` are handled inside a turn, between
        // steps; written into the gap between cycles, nothing else would read
        // them before the next turn's first step cleared them.
        let gate = match read_loop_control(&self.project_root) {
            Some(LoopControl::Stop) => CycleGate::Stop,
            Some(LoopControl::Pause) => {
                if self.text_mode {
                    self.spinner.println(
                        "[held by .wizard/loop-control: write `resume` or remove the file]",
                    );
                }
                stamp(
                    self.mission_state.as_mut(),
                    &self.project_root,
                    "held by operator pause (.wizard/loop-control)",
                );
                await_release(&self.project_root, self.deadline, PAUSE_TICK, &SHUTDOWN).await
            }
            Some(LoopControl::Skip) => {
                clear_loop_control(&self.project_root);
                CycleGate::Skip
            }
            None => CycleGate::Proceed,
        };
        match gate {
            CycleGate::Proceed => {}
            CycleGate::Stop => {
                clear_loop_control(&self.project_root);
                self.final_reason = DoneReason::Stopped;
                return Flow::Stop;
            }
            CycleGate::Deadline => {
                self.final_reason = DoneReason::TimeLimit;
                return Flow::Stop;
            }
            CycleGate::Skip => {
                self.input = format!("{SKIP_AT_CYCLE_BOUNDARY}\n\n{}", self.input);
            }
        }
        if self.config.continuous {
            if self.text_mode {
                self.spinner
                    .println(&format!("\n=== cycle {iteration} ==="));
            }
            // `plan_each_cycle = true`: every cycle starts by planning again
            // (the previous cycle's exit_plan approval cleared the flag).
            if self.config.plan_each_cycle {
                self.agent.set_plan_mode(true);
            }
        } else if self.max_iterations > 1 && self.text_mode {
            self.spinner.println(&format!(
                "\n=== cycle {iteration}/{} ===",
                self.max_iterations
            ));
        }

        // Fresh verb per turn (same mechanism as the TUI's busy spinner), so
        // one turn reads as one activity. Structured formats never spin.
        if self.text_mode {
            let verb_seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos() as u64)
                .wrapping_add(u64::from(self.iteration));
            self.spinner
                .set_verb(self.config.ui.spinner_verb(verb_seed));
            self.spinner.show();
        }

        // Surface background tasks that finished between cycles (the turn
        // loop also drains at the top of every step).
        self.agent.drain_background(&self.tx).await;
        Flow::Next
    }

    /// Whether the quality gates let a claim of done stand. A signal ends a
    /// gate too: dropping the check kills the gate's whole process tree.
    async fn gate_decision(&mut self) -> crate::agent::gates::GateDecision {
        let Some(gates) = self.gates.as_mut() else {
            return crate::agent::gates::GateDecision::Finish;
        };
        let cancel = self.agent.cancel_handle();
        tokio::select! {
            decision = gates.check(self.deadline, &self.tx) => decision,
            () = cancel.cancelled() => crate::agent::gates::GateDecision::GiveUp,
        }
    }

    /// "Done" is a claim, not evidence. With gates configured the claim has to
    /// survive them before the loop acts on it, then the completion review,
    /// then, in continuous mode, the independent goal critic.
    async fn claim_done(
        &mut self,
        turn_began: Instant,
        recovery: &mut Option<(String, Duration)>,
    ) -> Flow {
        let iteration = self.iteration;
        // "Done" is a claim, not evidence. With gates
        // configured, the claim has to survive them before the
        // loop is allowed to act on it, in continuous mode
        // too, where acting on it means recording a completed
        // cycle and moving the mission on.
        let decision = self.gate_decision().await;
        match decision {
            crate::agent::gates::GateDecision::Retry(prompt) => {
                self.gate_iterations = self.gate_iterations.saturating_add(1);
                stamp(
                    self.mission_state.as_mut(),
                    &self.project_root,
                    format!("cycle {iteration}: a quality gate failed"),
                );
                self.input = prompt;
                self.rework = true;
            }
            crate::agent::gates::GateDecision::GiveUp => {
                // The gates are still failing and there is no
                // budget left to fix them. Reaching a limit is
                // not success: the reported reason stays the
                // truthful one and the exit code comes from
                // the gate verdict (see `gates::exit_code`).
                if deadline_passed(self.deadline, Instant::now()) {
                    self.final_reason = DoneReason::TimeLimit;
                } else if shutdown_requested() {
                    self.final_reason = DoneReason::Stopped;
                }
                return Flow::Stop;
            }
            crate::agent::gates::GateDecision::Finish => {
                // Gates, when there are any, say the commands
                // the operator named still pass. They cannot
                // say the agent did the thing it was asked
                // for: nothing runs a gate for "serve this
                // repo over HTTP". That is this review's
                // question, and it is asked once.
                //
                // In continuous mode the turn ending is not a
                // claim the mission is finished, so both
                // verifiers judge what the turn reported
                // instead of the whole mission.
                let goal = self.goal.clone();
                let report = critic::last_reply(self.agent.history()).unwrap_or_default();
                let claim = critic::Claim::for_run(self.config.continuous, &goal, &report);
                let rework = self.review_claim(claim, turn_began).await;
                if let Some(prompt) = rework {
                    self.review_iterations = self.review_iterations.saturating_add(1);
                    stamp(
                        self.mission_state.as_mut(),
                        &self.project_root,
                        format!("cycle {iteration}: the review sent it back"),
                    );
                    self.input = prompt;
                    self.rework = true;
                } else if self.config.continuous {
                    return self.critique(claim, recovery).await;
                } else {
                    return Flow::Stop;
                }
            }
        }
        Flow::Next
    }

    /// The completion review of a claim of done. Returns the rework prompt when
    /// the review sent the claim back.
    async fn review_claim(
        &mut self,
        claim: critic::Claim<'_>,
        turn_began: Instant,
    ) -> Option<String> {
        let iteration = self.iteration;
        let report = critic::last_reply(self.agent.history()).unwrap_or_default();
        let failed_at = self.review_failed.as_ref().map(|(at, _)| *at);
        if let Some(failed_at) = failed_at {
            // The rework a failed review asked for is
            // over. "Fixed" is the claim that already
            // failed once, so the machine is read once
            // more when the turn changed anything, and
            // that verdict is final. An unchanged tree
            // has its answer already.
            if critic::plan_review(
                self.review_on,
                &report,
                self.agent.effects().saturating_sub(failed_at),
                0,
                secs_left(self.deadline),
                false,
            )
            .is_ok()
            {
                match run_completion_review(
                    &self.agent,
                    claim,
                    self.gates.as_ref().map_or(&[], |gates| gates.commands()),
                    critic::REVIEW_MAX_ROUNDS + 1,
                    secs_left(self.deadline).map(Duration::from_secs),
                    &self.tx,
                )
                .await
                {
                    Reviewed::Pass => self.review_failed = None,
                    Reviewed::Fail { why, .. } => {
                        self.review_failed = Some((self.agent.effects(), why));
                    }
                    Reviewed::NotRun => {}
                }
            }
            None
        } else {
            match critic::plan_review(
                self.review_on,
                &report,
                self.agent.effects().saturating_sub(self.effects_mark),
                self.review_rounds,
                secs_left(self.deadline),
                self.agent.ends_checked(),
            ) {
                Err(skip)
                    if skip != critic::ReviewSkip::Unverified
                        && critic::plan_self_check(
                            self.self_check_on,
                            self.agent.effects().saturating_sub(self.effects_mark),
                            self.review_rounds,
                            turn_began.elapsed().as_secs(),
                        ) =>
                {
                    self.review_rounds = self.review_rounds.saturating_add(1);
                    Some(critic::SELF_CHECK_PROMPT.to_string())
                }
                Err(skip) => {
                    tracing::debug!("completion review skipped: {}", skip.summary());
                    None
                }
                Ok(()) => {
                    self.review_rounds = self.review_rounds.saturating_add(1);
                    stamp(
                        self.mission_state.as_mut(),
                        &self.project_root,
                        format!("cycle {iteration}: reviewing the claim"),
                    );
                    match run_completion_review(
                        &self.agent,
                        claim,
                        self.gates.as_ref().map_or(&[], |gates| gates.commands()),
                        self.review_rounds,
                        secs_left(self.deadline).map(Duration::from_secs),
                        &self.tx,
                    )
                    .await
                    {
                        Reviewed::Fail { why, rework } => {
                            if !self.config.continuous {
                                self.review_failed = Some((self.agent.effects(), why));
                            }
                            rework
                        }
                        Reviewed::Pass | Reviewed::NotRun => None,
                    }
                }
            }
        }
    }

    /// The independent goal critic on a continuous cycle that survived its
    /// gates and review. A goal loop that trusts the builder's own verdict is
    /// grading its own homework.
    async fn critique(
        &mut self,
        claim: critic::Claim<'_>,
        recovery: &mut Option<(String, Duration)>,
    ) -> Flow {
        let iteration = self.iteration;
        // "Done" survived the gates; now it must
        // survive an INDEPENDENT critic before the
        // cycle is allowed to land. A goal loop that
        // trusts the builder's own verdict is
        // grading its own homework, the critic is
        // a fresh subagent that never saw this turn.
        stamp(
            self.mission_state.as_mut(),
            &self.project_root,
            format!("cycle {iteration}: verifying with an independent critic"),
        );
        match self.agent.critique_goal(claim).await {
            Ok(verdict) => {
                if self.text_mode {
                    self.spinner
                        .println(&format!("[critic: {}]", verdict.summary()));
                }
                match critic::plan_after_verdict(claim, &verdict) {
                    critic::CriticAction::Accept => {
                        // Verified done: record the
                        // cycle and self-direct the
                        // next action. Idle backoff
                        // waits if git did not move.
                        self.failure_streak = 0;
                        // This claim is settled, so
                        // the next cycle gets its
                        // own review and is judged
                        // on its own work.
                        self.review_rounds = 0;
                        self.effects_mark = self.agent.effects();
                        let cycles = match self.mission_state.as_mut() {
                            Some(mission) => {
                                mission.record_cycle(Some(
                                    "cycle done: critic returned ACHIEVED".to_string(),
                                ));
                                mission.stamp(format!(
                                    "cycle {iteration}: completed \
                                                                 (critic ACHIEVED)"
                                ));
                                persist(mission, &self.project_root);
                                mission.cycles
                            }
                            // Unreachable while
                            // `continuous` implies a
                            // mission, but a missing
                            // one must not leave
                            // `input` unchanged and
                            // re-issue the goal
                            // verbatim forever.
                            None => u64::from(self.iteration),
                        };
                        self.input = continuation_prompt(&self.goal, cycles);
                    }
                    critic::CriticAction::Rework(prompt) => {
                        // Not done. The cycle does
                        // not land; the builder gets
                        // the one gap and tries
                        // again. Not a failure
                        // either, the streak that
                        // trips the breaker is for
                        // errors, not honest rework.
                        stamp(
                            self.mission_state.as_mut(),
                            &self.project_root,
                            format!(
                                "cycle {iteration}: critic sent it \
                                                             back — {}",
                                verdict.summary()
                            ),
                        );
                        self.input = prompt;
                    }
                }
            }
            Err(err) => {
                // A critic that could not run is not
                // a pass. Fail the cycle so the
                // backoff and breaker apply, rather
                // than landing unverified work.
                self.failure_streak += 1;
                *recovery = record_failed_cycle(
                    &self.config,
                    self.mission_state.as_mut(),
                    &self.project_root,
                    &self.goal,
                    self.failure_streak,
                    "the goal critic could not run",
                    &format!("{err:#}"),
                    0,
                    false,
                );
                if recovery.is_none() {
                    let failure_streak = self.failure_streak;
                    self.run_error = Some(err.context(format!(
                        "continuous run gave up after \
                                                     {failure_streak} consecutive failed cycles"
                    )));
                    return Flow::Stop;
                }
            }
        }
        Flow::Next
    }

    /// A failed cycle a perpetual run intends to survive: say so, wait, and open
    /// the next cycle with a prompt that names what went wrong.
    async fn back_off(&mut self, next_input: String, wait: Duration) -> Flow {
        let iteration = self.iteration;
        let failure_streak = self.failure_streak;
        if self.text_mode {
            self.spinner.println(&format!(
                "[cycle {iteration} failed ({failure_streak} in a row); retrying in {}s]",
                wait.as_secs()
            ));
        }
        stamp(
            self.mission_state.as_mut(),
            &self.project_root,
            format!(
                "cycle {iteration}: backing off {}s after a failed cycle",
                wait.as_secs()
            ),
        );
        match wait_awake(
            &self.project_root,
            wait,
            self.deadline,
            WAIT_TICK,
            &SHUTDOWN,
        )
        .await
        {
            Wake::Elapsed => {}
            Wake::Stop => {
                clear_loop_control(&self.project_root);
                self.final_reason = DoneReason::Stopped;
                return Flow::Stop;
            }
            Wake::Deadline => {
                self.final_reason = DoneReason::TimeLimit;
                return Flow::Stop;
            }
        }
        self.input = next_input;
        Flow::Next
    }

    /// After the turn: re-exec after a self-evolve, stop at the loop bound, or
    /// wait out an idle pause before the next cycle.
    async fn end_cycle(&mut self, cycle_stamp: Option<TreeStamp>) -> Flow {
        let iteration = self.iteration;
        // After the turn, react to self-evolution markers: a deep rebuild
        // (`evolve-reexec`) or a tier-1 extension (`evolve-reload`) both mean
        // the running image is stale, so we re-exec to reload everything.
        // Only meaningful in continuous mode, where the persisted mission lets
        // the relaunched process resume without a `-p` goal; a one-shot run
        // just finishes and the next launch picks up the new binary.
        let reexec = mission::reexec_marker(&self.project_root);
        let reload = mission::reload_marker(&self.project_root);
        if self.config.continuous && (reexec.exists() || reload.exists()) {
            if let Some(mission) = self.mission_state.as_mut() {
                mission.stamp(format!("cycle {iteration}: re-exec after self-evolve"));
                persist(mission, &self.project_root);
            }
            let _ = std::fs::remove_file(&reexec);
            let _ = std::fs::remove_file(&reload);
            self.reexec_after = true;
            return Flow::Stop;
        }

        // The pause below comes before another cycle. After the last one it
        // only held the exit, a minute for a run that hit `--max-turns`.
        if !self.config.continuous
            && self.iteration
                >= self
                    .max_iterations
                    .saturating_add(self.gate_iterations)
                    .saturating_add(self.review_iterations)
        {
            return Flow::Stop;
        }

        // One answer is being waited for, and its rework is part of it.
        if self.rework && !self.config.continuous {
            return Flow::Next;
        }

        let after_stamp = tree_stamp(&self.project_root);
        let (wait_secs, new_idle) = cycle_wait_secs(
            cycle_stamp.as_ref(),
            after_stamp.as_ref(),
            self.idle_streak,
            self.config.cycle_pause_secs,
            self.config.idle_backoff_secs,
            self.config.idle_backoff_max_secs,
        );
        self.idle_streak = new_idle;
        if wait_secs > 0 {
            let (said, phase) = pause_words(cycle_stamp.as_ref(), after_stamp.as_ref(), wait_secs);
            if self.text_mode {
                self.spinner.println(&format!("[{said}]"));
            }
            stamp(
                self.mission_state.as_mut(),
                &self.project_root,
                format!("cycle {iteration}: {phase}"),
            );
            match wait_awake(
                &self.project_root,
                Duration::from_secs(wait_secs),
                self.deadline,
                WAIT_TICK,
                &SHUTDOWN,
            )
            .await
            {
                Wake::Elapsed => {}
                Wake::Stop => {
                    clear_loop_control(&self.project_root);
                    self.final_reason = DoneReason::Stopped;
                    return Flow::Stop;
                }
                Wake::Deadline => {
                    self.final_reason = DoneReason::TimeLimit;
                    return Flow::Stop;
                }
            }
        }
        Flow::Next
    }
}

/// The line for work that did not pass its checks. A structured format gets it
/// in the `result`'s `errors` (`stream-json` as an `error` line too), and on
/// stderr beside the exit code.
async fn say_unverified(tx: &mpsc::Sender<AgentEvent>, text_mode: bool, line: String) {
    if text_mode {
        let _ = tx.send(AgentEvent::Notice(line)).await;
    } else {
        crate::headless::output::eprint_line(&format!("wizard: {line}"));
        let _ = tx.send(AgentEvent::Error(line)).await;
    }
}

fn mark_unverified(sink: &mut dyn crate::headless::output::EventSink) {
    sink.annotate("subtype", serde_json::json!("error_during_execution"));
    sink.annotate("is_error", serde_json::json!(true));
    sink.annotate("stop_reason", serde_json::Value::Null);
}

/// Sovereign-mode headless runner: builds an [`Agent`] and drives it in an
/// outer loop. The goal comes from `cli.prompt`, or (on a self-evolve
/// re-exec) from the persisted [`mission::Mission`]. With `--continuous` it
/// runs perpetually, persisting a mission, self-directing the next action
/// after each completed cycle, sleeping-and-waking through transient LLM
/// outages, compacting context, and re-exec'ing itself after a self-evolve,
/// until stopped via `.wizard/loop-control`, `--max-hours`, or
/// `max_consecutive_failures` cycles in a row that ended badly. A hard error
/// or a tripped circuit breaker is a failed *cycle*, not the end of the run:
/// it is rolled back, recorded, backed off from, and followed by a cycle told
/// what went wrong. Otherwise it honors the `--loop N` bound, where a hard
/// error still ends the run. Prints progress to
/// stdout instead of the TUI (`--output-format` selects the
/// [`crate::headless::output::EventSink`]); the returned exit code encodes the
/// outcome (see [`crate::headless::output::exit_code`]).
pub async fn run(mut config: Config, cli: Cli) -> Result<i32> {
    let project_root = std::env::current_dir().context("determining project root")?;
    if let Some(warning) = config.active_provider_warning() {
        crate::headless::output::eprint_line(&format!("wizard: {warning}"));
    }
    for key in Config::unknown_keys() {
        crate::headless::output::eprint_line(&format!("wizard: config.toml: {key}"));
    }
    for problem in crate::agent::permissions::check_unattended(&config, &project_root)? {
        crate::headless::output::eprint_line(&format!("wizard: {problem}"));
    }

    // `--input-format stream-json` is a conversation, not a goal.
    if cli.claude.print
        && cli.claude.input_format == Some(crate::claude::flags::InputFormat::StreamJson)
    {
        return stream_input::run(config, cli).await;
    }
    crate::llm::providers::unattended();

    // Goal resolution: an explicit `-p` wins; otherwise resume the standing
    // mission (this is the path taken after a self-evolve re-exec, which
    // relaunches without `-p`); otherwise there is nothing to do.
    let goal = if let Some(prompt) = cli.prompt.clone() {
        prompt
    } else if let Some(existing) = mission::Mission::load(&project_root)? {
        existing.goal
    } else {
        return Err(anyhow::anyhow!(
            "headless mode needs a task: pass -p \"<task>\""
        ));
    };
    // The same preprocessing the TUI applies on submit: custom `/command`
    // expansion and `@file` references (including image attachments).
    let custom_commands = crate::commands::load(&project_root);
    let prepared = crate::commands::preprocess(&goal, &custom_commands, &project_root);
    let goal = prepared.text;
    let goal_images = prepared.images;

    // Settle the per-project trust question before the agent is built (which
    // is what loads the project's hooks) and before anything else has taken
    // stdio over.
    //
    // A sovereign run is headless, not necessarily unattended: `wizard -p
    // "..."` in a terminal has a human in front of it, and `Console::Owned` is
    // exactly the declaration for that. It is only permission, not a promise
    // that a terminal exists: `crate::claude::trust::can_ask` still requires a tty on
    // both ends and this process in the foreground, so `echo x | wizard -p`,
    // a systemd unit, and a CI job all refuse without blocking on a pipe.
    //
    // The structured output formats never ask: their stdout is a
    // machine-readable stream and a prompt would be the first thing in it.
    // Those runs take the ordinary unattended path (refuse, say so on stderr,
    // and name WIZARD_TRUST_PROJECT as the way through).
    let refusal = if cli.output_format == crate::headless::output::OutputFormat::Text {
        crate::claude::trust::preflight(&project_root)
    } else {
        crate::claude::trust::unattended_refusal(&project_root)
    };
    // Before the spinner and the sink exist, so stderr is still plain.
    if let Some(why) = refusal {
        crate::headless::output::eprint_line(&format!("wizard: {why}"));
    }
    if let Some(line) = skipped_mcp_line(&crate::claude::dir::mcp::discover(&project_root).pending)
    {
        crate::headless::output::eprint_line(&line);
    }

    let (mut agent, fallbacks) = support::open_agent(&mut config, &project_root, &cli).await?;
    let model = config.active().model.clone();
    let endpoint = config.active().base_url.clone();
    // Kept alongside the agent's copy: the agent checks it between steps
    // inside a turn, and the outer loop checks it at the cycle boundary and
    // inside every wait. Without it, `cycle_pause_secs` and any backoff would
    // run unbounded past `--max-hours`: a run told to stop after two hours
    // could sit in a five-minute sleep for as long as it kept failing, because
    // nothing outside a turn would know of the deadline.
    //
    // Through the shared converter rather than `Duration::from_secs_f64`
    // directly: that call panics on a negative, a NaN and an infinity, and
    // this is the second entry point for the number (the first is
    // `schedule.toml`). `--max-hours` has a clap validator, so a bad value
    // is refused before the run starts; this stays a `?` rather than an
    // `unwrap` so the flag's parser is the only thing that has to hold.
    //
    // The budget carries more than the instant: the run's total, so the
    // per-step note can say "5m of 15m left" rather than a bare number, and
    // the output paths the task named, so the late note can say which of them
    // are still not on disk. Extraction is deliberately timid (see
    // [`crate::agent::budget::named_paths`]); a task that names none of its
    // outputs in a shape it recognizes just gets the clock.
    let time_budget = cli
        .max_hours
        .map(crate::services::schedule::max_hours_duration)
        .transpose()?
        .map(|total| {
            crate::agent::budget::TimeBudget::new(
                Instant::now(),
                total,
                config.time_wrap_up_at,
                config.time_finish_at,
            )
            .with_deliverables(crate::agent::budget::named_paths(&goal, &project_root))
        });
    let deadline = time_budget.as_ref().map(|budget| budget.deadline());
    agent.set_time_budget(time_budget);
    // Unattended is something the user said, not something read off the
    // terminal: sovereign mode, a continuous mission, or a deadline. A plain
    // `--print` is somebody (or a script) waiting on one answer, and it keeps
    // the retry limit it always had.
    let unattended =
        config.mode == crate::config::Mode::Sovereign || config.continuous || deadline.is_some();
    agent.set_unattended(unattended);
    agent.set_print(true);
    // Quality gates (`--gate`, the `gates` config key, the project's
    // `.wizard/gates.toml`). `None` when none are configured, which is the
    // default and must cost nothing. See [`crate::agent::gates`] for why a run that
    // finishes is not the same thing as a run that succeeded.
    if let Some(line) = crate::agent::gates::skipped_project_gates(&config, &project_root) {
        crate::headless::output::eprint_line(&format!("wizard: {line}"));
    }
    let gates = crate::agent::gates::Gates::for_run(
        &config,
        &cli.gate,
        &project_root,
        agent.tool_context(),
    );
    // `--plan` / `plan_first = true`: the first turn starts in plan mode.
    // The model investigates read-only, presents a plan via exit_plan, the
    // printer below auto-approves it, and the same turn proceeds to execute
    // a natural two-phase turn with no human in the loop.
    if config.plan_first {
        agent.set_plan_mode(true);
    }
    // `--omakase` / `omakase = true`: chef's choice. It implies plan mode (set
    // just above, since `apply_cli` turns `plan_first` on with it) and adds the
    // prompt that tells the model to decide for itself rather than come back
    // with questions, plus the `interview` tool's omakase behaviour.
    //
    // Every surface applies it: the TUI, the GUI and the gateway all call
    // `set_omakase`. Honouring only `plan_first` here would make
    // `wizard --omakase "..."` in sovereign, headless and continuous run plain
    // plan mode with the flag doing nothing at all.
    if config.omakase {
        agent.set_omakase(true);
    }
    // A continuous mission outlives many compactions, and compaction
    // summarizes the first user message along with everything else. Pinned in
    // the system prompt, the mission's own wording is still there on cycle 40.
    if config.continuous {
        agent.pin_mission(&goal);
    }

    // Dashboard-dispatched background session (`--bg`): register in the session
    // registry and keep a heartbeat ticking so `/dashboard` shows it as a live
    // "Working" row. The terminal state is written once the run ends, below.
    let bg_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut bg_record: Option<crate::agent::session_registry::SessionRecord> = None;
    let mut bg_ticker: Option<tokio::task::JoinHandle<()>> = None;
    if cli.bg {
        let headline = goal
            .lines()
            .next()
            .unwrap_or("background run")
            .chars()
            .take(48)
            .collect::<String>();
        let record = crate::agent::session_registry::SessionRecord {
            id: agent.session().id.clone(),
            name: if headline.is_empty() {
                "background run".to_string()
            } else {
                headline.clone()
            },
            cwd: project_root.display().to_string(),
            model: model.clone(),
            mode: "sovereign".to_string(),
            state: crate::agent::session_registry::SessionState::Working,
            activity: format!("working: {headline}"),
            pid: std::process::id(),
            started_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            updated_unix: 0,
        };
        crate::agent::session_registry::write(&record);
        let stop = Arc::clone(&bg_stop);
        let ticker_record = record.clone();
        bg_ticker = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                crate::agent::session_registry::write(&ticker_record);
            }
        }));
        bg_record = Some(record);
    }

    // Busy spinner ("Conjuring…") shown while the model thinks or a tool
    // runs, hidden while output streams. Shared with the text sink; a
    // no-op when stderr is not a terminal. The structured formats never
    // show it and keep stdout pure JSON (`text_mode` gates every plain
    // stdout line below).
    let spinner = Arc::new(crate::platform::progress::TurnSpinner::new());
    let text_mode = cli.output_format == crate::headless::output::OutputFormat::Text;
    // A plain `-p` is one answer for somebody waiting on it, and stderr stays
    // empty unless something went wrong, as with `claude -p` and `pi -p`. A run
    // nobody watches, or one that loops, has its progress on stderr to show for
    // itself, and `--verbose` asks for it.
    let progress =
        cli.claude.verbose || unattended || config.continuous || cli.loop_limit.unwrap_or(1) > 1;

    let (tx, mut rx) = mpsc::channel::<AgentEvent>(256);
    // The sink consumes every agent event off the run loop; it is returned
    // so `finish` can emit the run summary once the outcome is known.
    let run_info = || {
        let mut info = crate::claude::stream::info::describe(
            &config,
            &project_root,
            &agent.session().id,
            &agent.tool_names(),
            agent.mcp_servers(),
            crate::claude::stream::info::StreamFlags::from_flags(&cli.claude),
        );
        info.name_mode(&agent.hooks().policy());
        info
    };
    if cli.claude.max_budget_usd.is_some() {
        let info = run_info();
        let meter = crate::claude::stream::meter::Meter::new(
            &info.model,
            info.price,
            cli.claude.max_budget_usd,
        );
        if let Some(line) = meter.guess_warning() {
            crate::headless::output::eprint_line(&format!("wizard: {line}"));
        }
    }
    let mut sink: Box<dyn crate::headless::output::EventSink> = match cli.output_format {
        crate::headless::output::OutputFormat::Text => {
            let text = Box::new(crate::headless::output::TextSink::new(
                Arc::clone(&spinner),
                progress,
            ));
            match cli.claude.max_budget_usd {
                Some(limit) => {
                    let info = run_info();
                    let mut meter = crate::claude::stream::meter::Meter::new(
                        &info.model,
                        info.price,
                        Some(limit),
                    );
                    meter.set_cancel(agent.cancel_handle());
                    Box::new(crate::headless::output::BudgetSink::new(text, meter))
                }
                None => text,
            }
        }
        crate::headless::output::OutputFormat::Json => Box::new(
            crate::headless::output::JsonSink::stdout()
                .with_info(run_info(), Some(agent.cancel_handle())),
        ),
        crate::headless::output::OutputFormat::StreamJson => Box::new(
            crate::headless::output::StreamJsonSink::stdout()
                .with_info(run_info(), Some(agent.cancel_handle())),
        ),
    };
    sink.start();
    let printer = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            sink.event(event);
        }
        sink
    });

    if text_mode && progress {
        crate::headless::output::eprint_line(&format!(
            "wizard {} — model {model}{} — task: {goal}",
            config.mode,
            crate::config::ProviderConfig::at_url(&endpoint)
        ));
        if let Some(gates) = gates.as_ref() {
            crate::headless::output::eprint_line(&format!(
                "gates (all must exit 0 before this run may finish): {}",
                gates
                    .commands()
                    .iter()
                    .map(|command| format!("`{command}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    // session_start hooks fire once for the whole run.
    agent.fire_session_start(&tx).await;

    // Continuous mode persists a long-lived mission so the loop survives
    // restarts and binary self-replacement (deep evolve re-exec).
    let mut mission_state = if config.continuous {
        let mission = match mission::Mission::load(&project_root)? {
            Some(existing) => existing,
            None => {
                let fresh = mission::Mission::new(goal.clone());
                fresh.save(&project_root)?;
                fresh
            }
        };
        Some(mission)
    } else {
        None
    };
    // A fresh process starts with a clean streak. The failures that produced a
    // stored count belong to a run that is over; the notes still record them,
    // but inheriting the number would let a run that failed four times last
    // week give up on its first stumble today.
    if let Some(mission) = mission_state.as_mut() {
        mission.clear_failures();
        mission.stamp("run started");
        persist(mission, &project_root);
    }

    let max_iterations = cli.loop_limit.unwrap_or(1).max(1);
    let input = goal.clone();
    let final_reason = DoneReason::Completed;
    let run_error: Option<anyhow::Error> = None;
    // Set when a self-evolve marker is consumed: after draining the printer we
    // re-exec into the freshly built/extended binary.
    let reexec_after = false;
    let iteration: u32 = 0;
    // Iterations spent fixing a failing gate rather than advancing the task.
    // They extend the `--loop` bound instead of consuming it: `--loop` is the
    // budget for the *work*, and its default of 1 would otherwise mean a gate
    // could report a failure and never be given a turn to have it fixed, which
    // is a gate that does nothing but slow the run down. The remediation turns
    // have their own bound (`gate_max_attempts`) and the same wall clock as
    // everything else.
    let gate_iterations: u32 = 0;
    // Is the claim of done reviewed before the loop acts on it? Headless is
    // never the interactive surface, so this is the config key or the default
    // for an unattended run, which is yes.
    // Chat mode has nothing to review: it answers a question and cannot write
    // a file or run a command.
    let review_on = config.mode != crate::config::Mode::Chat
        && critic::review_enabled(config.completion_review, false);
    // Iterations spent on a review's rework, which extend the `--loop` bound
    // for the same reason gate remediation does: `--loop` is the budget for
    // the work, and a review with no turn to fix what it found is a review
    // that only slows the run down. Its own bound is `REVIEW_MAX_ROUNDS`.
    let review_iterations: u32 = 0;
    let self_check_on = config.self_check && !review_on && config.mode != crate::config::Mode::Chat;
    // Reviews spent on the claim currently being judged. Reset when one lands,
    // so a continuous mission gets a review per cycle rather than one ever.
    let review_rounds: u32 = 0;
    // A one-shot run's review that said FAIL and has not been answered by a
    // later PASS: the effect count when it failed, and what it found. Still
    // set at the end, the run does not exit 0. A continuous run has its goal
    // critic for the second look, and no exit code to speak of.
    let review_failed: Option<(u64, String)> = None;
    // Effect count (files written, commands run) as of the last claim that
    // landed. A turn that only read and then said it was finished has nothing
    // for a reviewer to look at.
    let effects_mark = agent.effects();
    // Cycles that ended in a hard error or a tripped breaker since the last
    // one that landed. Mirrored into the mission so it is visible from outside
    // the process; the local copy is what the bound is checked against.
    let failure_streak: u32 = 0;
    // Consecutive cycles that landed without moving git. Drives idle backoff
    // so a blocked mission does not spend a frontier turn every few seconds
    // re-reading the same queue.
    let idle_streak: u32 = 0;
    // Raised by SIGTERM/SIGHUP/SIGINT. The handler also cancels the turn in
    // flight, so this is read at the boundary to stop the *next* cycle from
    // starting, a signal that lands between cycles has no turn to cancel, and
    // the cancel flag resets itself at the start of the next turn.
    install_shutdown_signals(&agent);

    let mut run = Run {
        agent,
        config,
        project_root,
        goal,
        goal_images,
        tx,
        spinner,
        text_mode,
        gates,
        deadline,
        mission_state,
        input,
        final_reason,
        run_error,
        reexec_after,
        iteration,
        max_iterations,
        gate_iterations,
        review_on,
        review_iterations,
        self_check_on,
        review_rounds,
        review_failed,
        effects_mark,
        failure_streak,
        idle_streak,
        fallbacks,
        rework: false,
    };
    while run.cycle().await == Flow::Next {}
    let Run {
        mut agent,
        config,
        project_root,
        tx,
        spinner,
        text_mode,
        gates,
        deadline,
        mut mission_state,
        mut final_reason,
        run_error,
        reexec_after,
        review_failed,
        ..
    } = run;

    // The run is over and the process is about to be. What it left running in
    // the background goes first, and is waited for, so the exit does not win
    // that race. A service started with `nohup ... &` is never tracked here.
    agent.save_finished_tasks();
    agent.stop_background().await;

    if let Some((_, why)) = &review_failed {
        let line = format!("review still failing after its rework round: {why}");
        say_unverified(&tx, text_mode, line).await;
    }

    // Last stamp of the run, so a mission file left behind says how it ended
    // rather than freezing on whatever the final cycle was doing.
    if let Some(mission) = mission_state.as_mut() {
        mission.stamp(match (&run_error, reexec_after) {
            (Some(err), _) => format!(
                "run ended with an error: {}",
                brief(&format!("{err:#}"), 200)
            ),
            (None, true) => "run handing off to a re-exec".to_string(),
            (None, false) => format!("run ended: {final_reason:?}"),
        });
        persist(mission, &project_root);
    }

    // A run a signal cut short did not finish, even when the signal landed
    // after a turn had: the outcome says so, and so does the `result`.
    if shutdown_requested() {
        final_reason = DoneReason::Stopped;
    }

    // The gate verdict is the run's last word on whether the work is verified,
    // and it has to be legible on every output format.
    let gate_failing = crate::agent::gates::exit_code(DoneReason::Completed, gates.as_ref()) != 0;
    if let Some(gates) = gates.as_ref()
        && let Some(summary) = gates.summary(final_reason)
    {
        if gate_failing {
            say_unverified(&tx, text_mode, summary).await;
        } else {
            let _ = tx.send(AgentEvent::Notice(summary.clone())).await;
            if !text_mode {
                crate::headless::output::eprint_line(&format!("wizard: {summary}"));
            }
        }
    }

    // `--json-schema`: the final answer has to match, or go back for a fix.
    let mut schema_failed = false;
    let mut structured: Option<serde_json::Value> = None;
    if let Some(schema_text) = cli.claude.json_schema.as_deref()
        && run_error.is_none()
        && final_reason == DoneReason::Completed
    {
        match support::enforce_schema(&mut agent, schema_text, &tx).await {
            Ok(support::SchemaOutcome::Valid(value)) => structured = Some(value),
            Ok(support::SchemaOutcome::Invalid(problems)) => {
                schema_failed = true;
                let line = format!(
                    "the final answer does not match --json-schema: {}",
                    problems.join("; ")
                );
                let _ = tx.send(AgentEvent::Error(line)).await;
            }
            // An answer nobody could check has not passed the check.
            Err(err) => {
                schema_failed = true;
                let _ = tx.send(AgentEvent::Error(format!("{err:#}"))).await;
            }
        }
    }

    // session_end hooks fire however the run ended (including just before a
    // self-evolve re-exec replaces the process).
    agent.fire_session_end(Some(&tx)).await;

    drop(tx);
    // A printer that died takes its sink with it, and with the sink goes the
    // run summary. That is worth a word on stderr, but not the run: by this
    // point every cycle has already happened, so returning an error here would
    // throw away a completed mission's exit code over a failure to *narrate*
    // it. The outcome still reaches the caller through `final_reason`.
    let mut sink = match printer.await {
        Ok(sink) => Some(sink),
        Err(err) => {
            crate::headless::output::eprint_line(&format!(
                "wizard: output task ended abnormally ({err}); the run summary is missing"
            ));
            None
        }
    };
    spinner.finish();

    // Background session: stop the heartbeat and record the terminal state so
    // the dashboard shows the result (completed/failed) rather than the row
    // vanishing. The terminal record is retained (not removed) by the registry.
    if let Some(mut record) = bg_record.take() {
        bg_stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(ticker) = bg_ticker.take() {
            ticker.abort();
        }
        if run_error.is_some() {
            record.state = crate::agent::session_registry::SessionState::Failed;
            record.activity = "failed".to_string();
        } else {
            record.state = crate::agent::session_registry::SessionState::Completed;
            record.activity = "completed".to_string();
        }
        crate::agent::session_registry::write(&record);
    }

    if reexec_after {
        match reexec_args(
            &project_root,
            remaining_hours(deadline, Instant::now()),
            &cli,
        ) {
            Some(args) => {
                let exe =
                    std::env::current_exe().context("locating current executable for re-exec")?;
                if text_mode {
                    crate::headless::output::eprint_line(&format!(
                        "[re-exec into evolved binary {}]",
                        exe.display()
                    ));
                }
                // `exec` skips destructors; dropping the sink first is what
                // moves a reply it still holds to stderr instead of losing it.
                drop(sink.take());
                let mut next = std::process::Command::new(exe);
                next.args(&args);
                let err = crate::platform::process::become_command(next);
                return Err(anyhow::anyhow!("re-exec after evolve failed: {err}"));
            }
            None => {
                // The evolved binary is on disk and the markers are consumed;
                // the next launch picks it up. Relaunching now would only
                // rebuild an agent for a deadline that has already passed.
                if text_mode {
                    crate::headless::output::eprint_line(
                        "[skipping re-exec: the run's time limit has run out]",
                    );
                }
                final_reason = DoneReason::TimeLimit;
            }
        }
    }

    if let Some(err) = run_error {
        // The turn has usually said it already, and saying it twice reads as
        // two failures. A structured consumer still gets its `result`.
        let said = crate::llm::plain_error(&err);
        if let (Some(sink), Some(status)) = (sink.as_mut(), crate::llm::error_status(&err)) {
            sink.annotate("api_error_status", serde_json::json!(status));
        }
        if sink.as_mut().is_some_and(|sink| sink.fail(&said)) {
            return Ok(1);
        }
        return Err(err);
    }
    // The sink emits the run summary (the text trailer line, or the final
    // JSON object / `done` JSONL line) and leaves stdout flushed. Absent only
    // when the printer task died, which was reported above.
    let mut over_budget = false;
    if let Some(sink) = sink.as_mut() {
        if let Some(value) = structured {
            sink.annotate("structured_output", value);
        }
        if schema_failed {
            sink.annotate(
                "subtype",
                serde_json::json!("error_max_structured_output_retries"),
            );
            sink.annotate("is_error", serde_json::json!(true));
        }
        // A limit has its own subtype; work that was not verified must not
        // read as `success`.
        if (gate_failing || review_failed.is_some())
            && final_reason == DoneReason::Completed
            && !schema_failed
            && !sink.budget_exceeded()
        {
            mark_unverified(sink.as_mut());
        }
        sink.finish(final_reason);
        over_budget = sink.budget_exceeded();
    }
    support::discard_session(&agent);
    if over_budget {
        crate::headless::output::eprint_line(&format!(
            "wizard: stopped, the estimated cost passed --max-budget-usd {}",
            cli.claude.max_budget_usd.unwrap_or_default()
        ));
        return Ok(1);
    }
    if schema_failed {
        return Ok(1);
    }
    if let Some(code) = signal_exit_code(config.continuous) {
        return Ok(code);
    }
    // Gates outrank the loop's own reason for stopping: a caller scripting
    // `wizard … && deploy` is asking whether the work is verified, not why the
    // loop exited. A review that still fails is the same answer for a run
    // that would otherwise report success.
    match crate::agent::gates::exit_code(final_reason, gates.as_ref()) {
        0 if review_failed.is_some() => Ok(critic::EXIT_REVIEW_FAILED),
        code => Ok(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Temp project dir removed on drop.
    struct TempProject(PathBuf);

    impl TempProject {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "wizard-headless-test-{}-{}",
                std::process::id(),
                n
            ));
            std::fs::create_dir_all(dir.join(".wizard")).expect("create temp project");
            Self(dir)
        }

        fn control(&self, value: &str) {
            std::fs::write(self.0.join(".wizard").join("loop-control"), value)
                .expect("write loop-control");
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn completion_review_bills_the_result_without_publishing_its_transcript() {
        use crate::agent::session::Session;
        use crate::claude::stream::{ClaudeRun, RunInfo};
        use crate::ext::hooks::HookEngine;
        use crate::llm::{test_support::Recorded, wire::OpenAiProvider};
        use crate::tools::registry::ToolRegistry;

        let replay = Recorded::replay(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"PASS\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":90,\"cached_tokens\":20,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n",
        ))
        .await;
        let tmp = TempProject::new();
        let session = Session::create(&tmp.0).unwrap();
        let hooks = HookEngine::new(vec![], tmp.0.clone(), session.id.clone());
        let agent = Agent::new(
            Arc::new(OpenAiProvider::new(replay.root, "test", "")),
            ToolRegistry::new(),
            Config::default(),
            vec![],
            tmp.0.clone(),
            session,
            true,
            Arc::new(hooks),
        )
        .unwrap();
        let (tx, mut rx) = mpsc::channel(32);
        let claim = critic::Claim::Finished("check the file");
        let reviewed = run_completion_review(&agent, claim, &[], 1, None, &tx).await;
        assert!(matches!(reviewed, Reviewed::Pass));
        let mut run = ClaudeRun::new(RunInfo::default());
        while let Ok(event) = rx.try_recv() {
            assert!(matches!(
                event,
                AgentEvent::Usage { .. } | AgentEvent::Reasoning { .. } | AgentEvent::Notice(_)
            ));
            run.on_event(&event);
        }
        let result = run.result("completed", Default::default());
        assert_eq!(result["num_turns"], 1);
        assert_eq!(result["usage"]["input_tokens"], 70);
        assert_eq!(result["usage"]["cache_read_input_tokens"], 20);
        assert_eq!(result["usage"]["output_tokens"], 4);
    }

    /// A review provider that always answers 500.
    struct Down;

    #[async_trait::async_trait]
    impl crate::llm::provider::LlmProvider for Down {
        async fn health(&self) -> anyhow::Result<()> {
            Ok(())
        }
        async fn supports_native_tools(&self, _model: &str) -> anyhow::Result<bool> {
            Ok(true)
        }
        async fn list_models(&self) -> anyhow::Result<Vec<String>> {
            Ok(Vec::new())
        }
        async fn chat_stream(
            &self,
            _request: crate::llm::ChatRequest,
        ) -> anyhow::Result<crate::llm::ChatStream> {
            Err(crate::llm::ProviderError::http(
                500,
                r#"down returned HTTP 500: {"error":{"message":"the backend is down"}}"#,
            )
            .into())
        }
        async fn context_window(&self, _model: &str) -> Option<u32> {
            None
        }
        fn label(&self) -> String {
            "down:test".to_string()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_review_that_cannot_reach_the_model_says_so_as_it_goes() {
        use crate::agent::session::Session;
        use crate::ext::hooks::HookEngine;
        use crate::tools::registry::ToolRegistry;

        let tmp = TempProject::new();
        let session = Session::create(&tmp.0).unwrap();
        let hooks = HookEngine::new(vec![], tmp.0.clone(), session.id.clone());
        let mut agent = Agent::new(
            Arc::new(Down),
            ToolRegistry::new(),
            Config::default(),
            vec![],
            tmp.0.clone(),
            session,
            true,
            Arc::new(hooks),
        )
        .unwrap();
        agent.set_print(true);
        let (tx, mut rx) = mpsc::channel(32);
        let claim = critic::Claim::Finished("check the file");
        let started = tokio::time::Instant::now();
        let reviewed = run_completion_review(&agent, claim, &[], 1, None, &tx).await;
        assert!(matches!(reviewed, Reviewed::NotRun));
        let waited = started.elapsed();
        assert!(waited <= Duration::from_secs(30), "{waited:?}");
        let mut said = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::Notice(line) = event {
                said.push(line);
            }
        }
        let (last, retries) = said.split_last().expect("the review said something");
        assert!(!retries.is_empty(), "{said:?}");
        assert!(
            retries[0].starts_with("review: LLM unavailable (HTTP 500)"),
            "{said:?}"
        );
        assert!(last.contains("the backend is down"), "{said:?}");
        assert!(!last.contains('{'), "{said:?}");
    }

    fn continuous_config() -> Config {
        Config {
            continuous: true,
            retry_base_secs: 5,
            retry_max_secs: 300,
            ..Config::default()
        }
    }

    /// A run with no gates configured exits exactly as it always did.
    #[test]
    fn a_run_without_gates_keeps_the_exit_codes_it_always_had() {
        for reason in [
            DoneReason::Completed,
            DoneReason::MaxSteps,
            DoneReason::TimeLimit,
            DoneReason::Stopped,
            DoneReason::CircuitBreaker,
        ] {
            assert_eq!(
                crate::agent::gates::exit_code(reason, None),
                crate::headless::output::exit_code(reason),
                "{reason:?} must not change for the runs that configured no gate"
            );
        }
    }

    #[test]
    fn deadline_only_bites_when_one_was_set() {
        let now = Instant::now();
        assert!(!deadline_passed(None, now), "no --max-hours never expires");
        assert!(deadline_passed(Some(now), now));
        assert!(deadline_passed(Some(now - Duration::from_secs(1)), now));
        assert!(!deadline_passed(Some(now + Duration::from_secs(1)), now));
    }

    #[test]
    fn remaining_hours_saturates_at_zero_rather_than_going_negative() {
        let now = Instant::now();
        assert_eq!(remaining_hours(None, now), None);
        let left = remaining_hours(Some(now + Duration::from_secs(1800)), now).expect("a deadline");
        assert!((left - 0.5).abs() < 1e-3, "half an hour left, got {left}");
        assert_eq!(
            remaining_hours(Some(now - Duration::from_secs(600)), now),
            Some(0.0),
            "an expired deadline must not report negative hours to --max-hours"
        );
    }

    #[test]
    fn failure_backoff_climbs_caps_and_honours_its_floor() {
        // The ladder doubles per consecutive failure.
        assert_eq!(failure_backoff(1, 5, 300, 0), Duration::from_secs(5));
        assert_eq!(failure_backoff(2, 5, 300, 0), Duration::from_secs(10));
        assert_eq!(failure_backoff(4, 5, 300, 0), Duration::from_secs(40));
        // ...and stops at the configured cap rather than overflowing.
        assert_eq!(failure_backoff(30, 5, 300, 0), Duration::from_secs(300));
        assert_eq!(
            failure_backoff(u32::MAX, 5, 300, 0),
            Duration::from_secs(300)
        );
        // A zero base must not spin the outer loop.
        assert_eq!(
            failure_backoff(1, 0, 0, 0),
            Duration::from_secs(MIN_FAILURE_BACKOFF_SECS)
        );
        // The breaker's cooldown wins over a short ladder: starting sooner
        // just gets the first model call refused without reaching the network.
        assert_eq!(
            failure_backoff(1, 1, 2, BREAKER_COOLDOWN_SECS),
            Duration::from_secs(BREAKER_COOLDOWN_SECS)
        );
    }

    #[test]
    fn brief_truncates_on_a_character_boundary() {
        assert_eq!(brief("  short  ", 10), "short");
        // Multi-byte throughout: a byte-wise cut here would panic.
        let wide = "é".repeat(50);
        let cut = brief(&wide, 10);
        assert_eq!(cut.chars().count(), 11, "10 kept plus the ellipsis");
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn a_perpetual_run_survives_a_failure_and_gives_up_on_a_streak() {
        let config = continuous_config();
        assert_eq!(config.max_consecutive_failures, 5);

        for streak in 1..5 {
            let (prompt, wait) = plan_recovery(
                &config,
                "harden it",
                12,
                streak,
                "a hard error",
                "boom",
                0,
                false,
            )
            .expect("a run asked to go forever survives one bad cycle");
            assert!(prompt.contains("did NOT complete"));
            assert!(wait >= Duration::from_secs(config.retry_base_secs));
        }
        assert!(
            plan_recovery(
                &config,
                "harden it",
                12,
                5,
                "a hard error",
                "boom",
                0,
                false
            )
            .is_none(),
            "five failures with nothing landing in between is a broken setup, not bad luck"
        );
    }

    #[test]
    fn zero_max_consecutive_failures_never_gives_up() {
        let config = Config {
            max_consecutive_failures: 0,
            ..continuous_config()
        };
        assert!(
            plan_recovery(
                &config,
                "endure",
                3,
                10_000,
                "a hard error",
                "boom",
                0,
                false
            )
            .is_some(),
            "0 disables the bound; it does not mean give up immediately"
        );
    }

    #[test]
    fn a_recovery_prompt_names_the_failure_and_distrusts_the_conversation() {
        let prompt = recovery_prompt(
            "harden it",
            7,
            2,
            "a tripped circuit breaker",
            "provider returned 503 eleven times",
            true,
        );
        assert!(
            prompt.contains(&mission_ref("harden it")),
            "the mission is restated, or pointed at where it is pinned"
        );
        assert!(prompt.contains("a tripped circuit breaker"));
        assert!(prompt.contains("provider returned 503 eleven times"));
        assert!(prompt.contains("2 failed cycle(s) in a row"));
        assert!(prompt.contains("ROLLED BACK"), "rollback must be disclosed");
        assert!(prompt.contains("MATERIALLY DIFFERENT"));
        assert!(
            !prompt.contains("sub-task complete"),
            "the happy-path text is exactly what taught the model to repeat itself"
        );

        // With rollback off, the model is told the opposite thing about disk.
        let kept = recovery_prompt("harden it", 7, 1, "a hard error", "boom", false);
        assert!(!kept.contains("ROLLED BACK"));
        assert!(kept.contains("left on disk"));
    }

    #[test]
    fn a_long_error_chain_cannot_swamp_the_recovery_prompt() {
        let huge = "x".repeat(20_000);
        let prompt = recovery_prompt("m", 1, 1, "a hard error", &huge, false);
        assert!(prompt.len() < 2_000, "prompt was {} bytes", prompt.len());
        assert!(prompt.contains('…'));
    }

    #[test]
    fn the_happy_path_prompt_still_quotes_the_cycle_count() {
        let prompt = continuation_prompt("ship it", 42);
        assert!(prompt.contains("cycle 42"));
        assert!(prompt.contains(&mission_ref("ship it")));
        assert!(prompt.contains("stop calling tools"));
        assert!(prompt.contains("Do not poll"));
        assert!(
            !prompt.contains("Never idle"),
            "that line is what taught a blocked loop to spend a frontier turn every minute"
        );
    }

    #[test]
    fn cycle_wait_idles_when_git_did_not_move_and_resets_when_it_did() {
        let a = TreeStamp {
            head: "h".into(),
            porcelain: String::new(),
        };
        let b = TreeStamp {
            head: "h2".into(),
            porcelain: String::new(),
        };
        assert_eq!(
            cycle_wait_secs(Some(&a), Some(&a), 0, 0, 60, 900),
            (60, 1),
            "first idle cycle waits the base"
        );
        assert_eq!(
            cycle_wait_secs(Some(&a), Some(&a), 1, 0, 60, 900),
            (120, 2),
            "second idle cycle doubles"
        );
        assert_eq!(
            cycle_wait_secs(Some(&a), Some(&b), 4, 0, 60, 900),
            (0, 0),
            "a tree that moved resets the streak"
        );
        assert_eq!(
            cycle_wait_secs(None, None, 0, 7, 60, 900),
            (7, 0),
            "no git: only cycle_pause_secs"
        );
        assert_eq!(
            cycle_wait_secs(Some(&a), Some(&a), 0, 3, 0, 900),
            (3, 0),
            "idle_backoff_secs = 0 disables the ladder"
        );
        assert_eq!(
            cycle_wait_secs(Some(&a), Some(&a), 0, 180, 60, 900),
            (180, 1),
            "cycle_pause_secs is a floor"
        );
    }

    #[test]
    fn a_pause_says_nothing_changed_only_when_nothing_did() {
        let a = TreeStamp {
            head: "h".into(),
            porcelain: String::new(),
        };
        let b = TreeStamp {
            head: "h2".into(),
            porcelain: String::new(),
        };
        assert_eq!(
            pause_words(Some(&a), Some(&a), 5),
            (
                "nothing changed; waiting 5s".into(),
                "idle pause (5s)".into()
            )
        );
        for (before, after) in [(Some(&a), Some(&b)), (None, None)] {
            assert_eq!(
                pause_words(before, after, 5),
                ("waiting 5s".into(), "pause (5s)".into())
            );
        }
    }

    #[test]
    fn tree_stamp_is_none_outside_a_repo_and_moves_when_dirty() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(
            tree_stamp(dir.path()).is_none(),
            "a random directory is not a git repo"
        );
        let status = std::process::Command::new("git")
            .args(["init"])
            .current_dir(dir.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .status()
            .expect("spawn git");
        assert!(status.success(), "git init");
        let first = tree_stamp(dir.path()).expect("git repo");
        std::fs::write(dir.path().join("f"), "a").unwrap();
        let dirty = tree_stamp(dir.path()).expect("still a git repo");
        assert_ne!(first, dirty, "an untracked file must change the stamp");

        // git says `??` for both of these, before and after the edit.
        std::fs::create_dir(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("d/g"), "a").unwrap();
        let before = tree_stamp(dir.path()).unwrap();
        std::fs::write(dir.path().join("d/g"), "ab").unwrap();
        let nested = tree_stamp(dir.path()).unwrap();
        assert_ne!(before, nested, "an edit under an untracked directory");
        std::fs::write(dir.path().join("f"), "ab").unwrap();
        let again = tree_stamp(dir.path()).unwrap();
        assert_ne!(nested, again, "a second edit to the same file");
        // From a subdirectory too.
        let from_below = tree_stamp(&dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("f"), "abc").unwrap();
        assert_ne!(from_below, tree_stamp(&dir.path().join("d")).unwrap());

        std::fs::create_dir(dir.path().join(".wizard")).unwrap();
        std::fs::write(dir.path().join(".wizard/mission.toml"), "1").unwrap();
        let before = tree_stamp(dir.path()).unwrap();
        std::fs::write(dir.path().join(".wizard/mission.toml"), "12").unwrap();
        assert_eq!(
            before,
            tree_stamp(dir.path()).unwrap(),
            "the mission is not work"
        );
    }

    #[test]
    fn reexec_carries_the_runs_terms_and_refuses_when_the_clock_is_gone() {
        let root = Path::new("/tmp/proj");
        let cli = |args: &[&str]| {
            use clap::Parser;
            Cli::try_parse_from(std::iter::once("wizard").chain(args.iter().copied())).unwrap()
        };

        // No deadline: the command line is what it always was.
        let args = reexec_args(root, None, &cli(&[])).expect("no deadline, always re-exec");
        assert_eq!(
            args,
            vec!["--mode", "sovereign", "--continuous", "--cwd", "/tmp/proj"]
        );

        // A deadline rides across, so an 8-hour run that evolves at hour one
        // does not come back immortal.
        let args = reexec_args(root, Some(7.0), &cli(&[])).expect("plenty of time left");
        let at = args
            .iter()
            .position(|a| a == "--max-hours")
            .expect("carried");
        assert_eq!(args[at + 1], "7.000000");

        // So does the output format, or a JSON consumer gets prose mid-stream.
        let args = reexec_args(root, Some(7.0), &cli(&["--output-format", "stream-json"]))
            .expect("plenty of time left");
        let at = args
            .iter()
            .position(|a| a == "--output-format")
            .expect("carried");
        assert_eq!(args[at + 1], "stream-json");

        // Nearly out of time: relaunching costs more than it can ever return.
        assert!(reexec_args(root, Some(0.0), &cli(&[])).is_none());
        assert!(reexec_args(root, Some(10.0 / 3600.0), &cli(&[])).is_none());
    }

    /// The relaunch keeps the original permissions: a run started read-only,
    /// with a gate and a spending cap, must not carry on without them after it
    /// evolves itself.
    #[test]
    fn reexec_keeps_permissions_gates_and_the_budget() {
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "wizard",
            "-p",
            "the goal",
            "--permission-mode",
            "plan",
            "--allowedTools",
            "Read,Bash(git diff:*)",
            "--disallowedTools",
            "Write",
            "--gate",
            "cargo test",
            "--gate",
            "cargo clippy",
            "--no-completion-review",
            "--max-budget-usd",
            "2.5",
            "--max-turns",
            "40",
            "--model",
            "some-model",
            "--add-dir",
            "/srv/data",
            "--omakase",
        ])
        .unwrap();
        let args = reexec_args(Path::new("/tmp/proj"), None, &cli).expect("re-exec");
        // The relaunch has to parse, say the same things, and not carry the
        // goal: the mission file has it.
        let again = Cli::try_parse_from(std::iter::once("wizard".to_string()).chain(args)).unwrap();
        assert_eq!(again.prompt, None);
        assert_eq!(again.permission_mode, cli.permission_mode);
        assert_eq!(again.allowed_tools, cli.allowed_tools);
        assert_eq!(again.disallowed_tools, cli.disallowed_tools);
        assert_eq!(again.gate, cli.gate);
        assert!(again.no_completion_review && !again.completion_review);
        assert_eq!(again.claude.max_budget_usd, Some(2.5));
        assert_eq!(again.claude.max_turns, Some(40));
        assert_eq!(again.claude.model.as_deref(), Some("some-model"));
        assert_eq!(again.claude.add_dir, cli.claude.add_dir);
        assert!(again.omakase);
        assert!(again.continuous);
    }

    // These wait tests run on the real clock on purpose. Tokio's paused clock
    // only fast-forwards its own timers, and the deadline these waits compare
    // against is a `std::time::Instant` handed down from `--max-hours`, so a
    // paused runtime would spin the loop for the full wall-clock duration
    // instead of skipping it. Short durations keep them honest and quick.

    #[tokio::test]
    async fn an_inter_cycle_wait_runs_its_course_when_nothing_intervenes() {
        let project = TempProject::new();
        let started = Instant::now();
        let wake = wait_awake(
            &project.0,
            Duration::from_millis(120),
            None,
            Duration::from_millis(10),
            &AtomicBool::new(false),
        )
        .await;
        assert_eq!(wake, Wake::Elapsed);
        assert!(
            started.elapsed() >= Duration::from_millis(120),
            "ticking must not cut the wait short"
        );
    }

    #[tokio::test]
    async fn an_inter_cycle_wait_obeys_the_kill_switch() {
        let project = TempProject::new();
        project.control("stop");
        let wake = wait_awake(
            &project.0,
            Duration::from_secs(86_400),
            None,
            Duration::from_millis(10),
            &AtomicBool::new(false),
        )
        .await;
        assert_eq!(
            wake,
            Wake::Stop,
            "a day-long pause must not swallow `stop` until it ends"
        );
    }

    #[tokio::test]
    async fn an_inter_cycle_wait_obeys_a_shutdown_signal() {
        let project = TempProject::new();
        let wake = wait_awake(
            &project.0,
            Duration::from_secs(86_400),
            None,
            Duration::from_millis(10),
            &AtomicBool::new(true),
        )
        .await;
        assert_eq!(
            wake,
            Wake::Stop,
            "a SIGTERM during a backoff must not wait out the backoff"
        );
    }

    #[tokio::test]
    async fn a_shutdown_signal_outranks_an_operator_hold() {
        let project = TempProject::new();
        project.control("pause");
        assert_eq!(
            await_release(
                &project.0,
                None,
                Duration::from_millis(10),
                &AtomicBool::new(true),
            )
            .await,
            CycleGate::Stop,
            "a paused run is still a live process; `systemctl stop` must not \
             block on the hold until it is SIGKILLed"
        );
    }

    #[tokio::test]
    async fn an_inter_cycle_wait_stops_at_the_deadline_it_would_have_overrun() {
        let project = TempProject::new();
        let deadline = Instant::now() + Duration::from_millis(60);
        let wake = wait_awake(
            &project.0,
            Duration::from_secs(3_600),
            Some(deadline),
            Duration::from_millis(10),
            &AtomicBool::new(false),
        )
        .await;
        assert_eq!(
            wake,
            Wake::Deadline,
            "a one-hour pause inside a run with five seconds left is not allowed to finish"
        );
    }

    #[tokio::test]
    async fn a_hold_releases_when_the_control_file_is_cleared() {
        let project = TempProject::new();
        // No `pause` on disk: nothing to hold for.
        assert_eq!(
            await_release(
                &project.0,
                None,
                Duration::from_millis(10),
                &AtomicBool::new(false)
            )
            .await,
            CycleGate::Proceed
        );

        // `resume` parses as no command, which is the documented release.
        project.control("resume");
        assert_eq!(
            await_release(
                &project.0,
                None,
                Duration::from_millis(10),
                &AtomicBool::new(false)
            )
            .await,
            CycleGate::Proceed
        );
    }

    #[tokio::test]
    async fn a_hold_re_dispatches_to_stop_and_skip() {
        let project = TempProject::new();
        project.control("stop");
        assert_eq!(
            await_release(
                &project.0,
                None,
                Duration::from_millis(10),
                &AtomicBool::new(false)
            )
            .await,
            CycleGate::Stop,
            "an operator who gives up on a paused run must not have to un-pause it first"
        );

        project.control("skip");
        assert_eq!(
            await_release(
                &project.0,
                None,
                Duration::from_millis(10),
                &AtomicBool::new(false)
            )
            .await,
            CycleGate::Skip
        );
        assert!(
            read_loop_control(&project.0).is_none(),
            "a consumed one-shot command is cleared"
        );
    }

    #[tokio::test]
    async fn a_hold_still_ends_at_the_runs_deadline() {
        let project = TempProject::new();
        project.control("pause");
        let deadline = Instant::now() + Duration::from_millis(60);
        assert_eq!(
            await_release(
                &project.0,
                Some(deadline),
                Duration::from_millis(10),
                &AtomicBool::new(false)
            )
            .await,
            CycleGate::Deadline,
            "`pause` must not outlive --max-hours"
        );
    }

    #[test]
    fn a_failed_cycle_is_recorded_in_the_mission_without_counting_as_progress() {
        let project = TempProject::new();
        let config = continuous_config();
        let mut mission = mission::Mission::new("harden it");
        mission.record_cycle(Some("first".to_string()));

        let plan = record_failed_cycle(
            &config,
            Some(&mut mission),
            &project.0,
            "harden it",
            1,
            "a hard error",
            "the disk went away",
            0,
            false,
        );
        assert!(plan.is_some(), "one error does not end a perpetual run");
        assert_eq!(mission.cycles, 1, "a failure is not a completed cycle");
        assert_eq!(mission.consecutive_failures, 1);
        assert!(
            mission
                .notes
                .last()
                .expect("a note")
                .contains("the disk went away")
        );

        let reloaded = mission::Mission::load(&project.0)
            .expect("load")
            .expect("the failure was persisted for an operator to find");
        assert_eq!(reloaded.consecutive_failures, 1);
    }

    #[test]
    fn a_mission_that_cannot_be_written_does_not_end_the_run() {
        // A path under a regular file can never be a directory, which is the
        // cheapest reliable stand-in for a full disk or a read-only mount.
        let project = TempProject::new();
        let blocked = project.0.join("not-a-dir");
        std::fs::write(&blocked, "").expect("create blocking file");
        let root = blocked.join("project");

        let config = continuous_config();
        let mut mission = mission::Mission::new("harden it");
        // The point of the assertion is that this returns at all.
        let plan = record_failed_cycle(
            &config,
            Some(&mut mission),
            &root,
            "harden it",
            1,
            "a hard error",
            "boom",
            0,
            false,
        );
        assert!(
            plan.is_some(),
            "a perpetual run must not die of a bookkeeping write it cannot perform"
        );
    }
}

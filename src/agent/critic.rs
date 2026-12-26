//! Independent verification of a claim of done.
//!
//! An agent that trusts its own "done" is grading its own homework: the model
//! that just decided the work is finished is the last one who should rule on
//! it. Both verifiers here answer that by spawning a *fresh* subagent, one
//! that never saw the builder's reasoning or claims, and acting on its verdict
//! rather than on the say-so.
//!
//! Two of them, because they answer different questions.
//!
//! # The goal critic
//!
//! Mission scope, for `/goal`: *is the standing goal achieved?* Every time the
//! builder stops, whatever it said about the work, a harsh critic that can read
//! the tree and run commands but not write examines the project. Its verdict is
//! binary: `ACHIEVED` ends the loop, `NOT ACHIEVED` sends the critic's own
//! account of what has to change back to the builder. The builder's opinion of
//! its own work is not an input, so it cannot summon the critic or dodge it.
//! There is no third verdict that lets the loop give up. The loop stops when
//! the critic signs off, the user stops it, the turn itself fails, or a bound
//! trips: [`GOAL_IDLE_LIMIT`] turns that changed nothing, or
//! [`GOAL_CRITIC_FAILURE_LIMIT`] critics that could not run.
//! [`crate::agent::Agent::critique_goal`] runs it.
//!
//! # The completion review
//!
//! Turn scope, for every autonomous run: *is the request you just called done
//! actually satisfied?* One pass, never a loop of them, and one round of
//! feedback when it fails. It shares the goal critic's machinery (the fresh
//! subagent, the first-line verdict, the gap carried back) and differs in what
//! it is told to do: restate the request, check that everything the request
//! named exists and is not empty, re-run the acceptance path the request states,
//! and ask whether the answer survives a change of input. See [`review_config`].
//!
//! # Continuous cycles
//!
//! A continuous run's cycle ending is not a claim that the mission is done. A
//! mission can run for months, and the honest report at the end of a cycle is
//! "merged these, tests pass, this is what remains". Judging that against the
//! whole mission fails every cycle, and a builder told over and over that it
//! claimed a finish it never claimed learns to fake one. So both verifiers take
//! a [`Claim`]: [`Claim::Finished`] for a run meant to finish, judged as above,
//! and [`Claim::Cycle`] for a continuous cycle, where the verifier gets the
//! cycle's report and judges whether what it says is true.
//!
//! Both verdict parsers and both decision functions are pure and tested here.

use crate::agent::DoneReason;
use crate::agent::subagent::SubagentConfig;
use crate::config::StepBudget;
use crate::llm::{ChatMessage, Role, ToolCall, ToolResultBlock};
use crate::tools::ToolAccess;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// How many steps the goal critic may take. Enough to read the deliverables,
/// build, run the test suite and poke at an edge case or two. It cannot write,
/// so the steps can only be spent looking.
const CRITIC_MAX_STEPS: u32 = 40;

/// Longest gap text the completion review carries back.
const MAX_GAP_CHARS: usize = 600;

/// Longest critic feedback carried back to the builder. The goal critic is
/// asked for a list of what to change, not one line, so it gets more room.
const MAX_FEEDBACK_CHARS: usize = 4000;

/// Turns in a row that did no work before the loop decides the builder is
/// stuck and stops. A turn that wrote a file or ran a command resets it, so an
/// honest long grind never trips it, and one that only says it is finished
/// counts, so a builder arguing with the critic cannot run forever.
pub const GOAL_IDLE_LIMIT: u32 = 3;

/// Critics in a row that failed to reach a verdict before the loop stops. A
/// verdict nobody could produce tells the builder nothing, and an outage would
/// otherwise be billed a builder turn per attempt.
pub const GOAL_CRITIC_FAILURE_LIMIT: u32 = 3;

/// How long one goal critic may run. Long enough to sit through a slow build
/// and test suite. A hung critic otherwise holds the loop forever, with
/// nothing on screen to say so but `critic reviewing`.
pub const GOAL_CRITIC_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// The critic's verdict on whether the goal is achieved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalVerdict {
    /// The critic checked and signed off.
    Achieved,
    /// It is not achieved. The critic's feedback on what to do differently.
    NotAchieved(String),
}

impl GoalVerdict {
    /// A one-line description for a notice or a mission note.
    pub fn summary(&self) -> String {
        match self {
            Self::Achieved => "ACHIEVED: the critic signed off".to_string(),
            Self::NotAchieved(feedback) => format!("NOT ACHIEVED: {feedback}"),
        }
    }
}

/// The critic's system prompt. Independence is the load-bearing part: it is
/// spawned with a fresh context and no history, so it physically cannot see the
/// builder's turn, and this prompt tells it not to reconstruct one.
const CRITIC_SYSTEM_PROMPT: &str = "\
You are a harsh, independent critic. An agent working toward a goal has \
stopped, and every time it stops you examine the result. It may believe it is \
finished or it may have stalled partway. You never saw it work and you get \
none of its reasoning, summary or claims: only the goal and the project on \
disk. Your default position is that the goal is not achieved, and your job is \
to find out how.\n\
\n\
Check the real thing, not a description of it.\n\
1. Restate the goal and list every requirement it states or clearly implies.\n\
2. Check each one on disk. A missing file, a stub, a TODO, a placeholder, a \
hardcoded answer, a disabled or deleted test, or a feature that only handles \
the happy path is a failure.\n\
3. Build it and run its tests, and any command the goal says the result will \
be checked with, exactly as written. Code that does not build or tests that \
fail mean NOT ACHIEVED.\n\
4. Try at least one input or case the agent probably did not try.\n\
If `.gauntlet/bar/` exists, it is a quality bar the work must beat.\n\
\n\
You judge, you do not build. Do not write, edit or delete anything.\n\
\n\
The FIRST line of your reply is your verdict, exactly one of:\n\
  ACHIEVED       every requirement holds and you ran something that shows it\n\
  NOT ACHIEVED   anything less\n\
\n\
After NOT ACHIEVED, tell the agent what needs to change: each concrete problem \
you found, the evidence (a path, a command and its output), what has to change, \
and what is still missing. Most important first. No praise, no scores, no summary of what \
is fine. If you could not verify something, that is NOT ACHIEVED, and say \
what stopped you. When in doubt, it is NOT ACHIEVED.";

/// The critic subagent's definition. Write access is removed by the spawn
/// scope ([`crate::agent::subagent::RunScope::Inspect`]), not here, so the
/// critic keeps every inspection tool the install has plus `execute`.
pub fn critic_config() -> SubagentConfig {
    SubagentConfig {
        name: "goal-critic".to_string(),
        description: "Harsh independent critic that checks whether the standing goal is achieved \
                      and returns ACHIEVED or NOT ACHIEVED with what to change."
            .to_string(),
        system_prompt: CRITIC_SYSTEM_PROMPT.to_string(),
        tool_scope: None,
        max_steps: StepBudget::new(CRITIC_MAX_STEPS),
    }
}

/// The task handed to the critic: the goal and where to look. Deliberately
/// spare: the critic forms its own view from the files, not from a briefing.
pub fn critic_task(goal: &str, project_root: &Path) -> String {
    format!(
        "The goal, verbatim between the markers:\n\n<goal>\n{goal}\n</goal>\n\nThe agent has \
         stopped working on it. The project is at {root}. Check it and return your verdict \
         now.",
        root = project_root.display()
    )
}

/// Does `upper` begin with `token` as a whole word (end of string or a
/// non-alphabetic char after it)? Guards against `BARELY` reading as `BAR`.
fn starts_with_token(upper: &str, token: &str) -> bool {
    upper
        .strip_prefix(token)
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_ascii_alphabetic()))
}

/// Parse the critic's reply. Only the first non-empty line is read for the
/// verdict, so "achieved most of it" further down cannot pass anything.
/// `None` when that line names no verdict; every caller reads that as not
/// achieved.
pub fn parse_verdict(output: &str) -> Option<GoalVerdict> {
    let lines: Vec<&str> = output.lines().collect();
    let idx = lines.iter().position(|line| !line.trim().is_empty())?;
    let stripped = lines[idx]
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_alphabetic());
    let upper = stripped.to_ascii_uppercase();
    for token in ["NOT ACHIEVED", "NOT_ACHIEVED", "NOT-ACHIEVED"] {
        if starts_with_token(&upper, token) {
            let rest = stripped[token.len()..]
                .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '`' && c != '/')
                .trim();
            let mut feedback = rest.to_string();
            for line in &lines[idx + 1..] {
                if !feedback.is_empty() {
                    feedback.push('\n');
                }
                feedback.push_str(line.trim_end());
            }
            let feedback = feedback.trim();
            let feedback = if feedback.is_empty() {
                "the critic returned NOT ACHIEVED without saying why; re-check every requirement \
                 of the goal yourself, run the tests, and fix what fails"
            } else {
                feedback
            };
            return Some(GoalVerdict::NotAchieved(brief(
                feedback,
                MAX_FEEDBACK_CHARS,
            )));
        }
    }
    // a line with both, such as the choice read back, has decided nothing
    let both = ["NOT ACHIEVED", "NOT_ACHIEVED", "NOT-ACHIEVED"]
        .iter()
        .any(|token| upper.contains(token));
    if starts_with_token(&upper, "ACHIEVED") && !both {
        return Some(GoalVerdict::Achieved);
    }
    None
}

/// The text of the builder's last reply, if its last message has any.
pub fn last_reply(history: &[ChatMessage]) -> Option<String> {
    history
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .map(ChatMessage::text)
}

/// The gap text after a verdict token: whatever follows it on its own line,
/// then the following lines, joined and trimmed to one carryable line.
/// `token_len` is the length of the token just matched, which is ASCII.
fn gap_after(
    lines: &[&str],
    idx: usize,
    stripped_line: &str,
    token_len: usize,
    fallback: &str,
) -> String {
    let mut gap = String::new();
    // Remainder of the verdict line itself, after the token and any separator.
    let same_line = stripped_line[token_len..]
        .trim_start_matches([':', '-', '.', ' ', '\t'])
        .trim();
    if !same_line.is_empty() {
        gap.push_str(same_line);
    }
    for line in &lines[idx + 1..] {
        let piece = line.trim();
        if piece.is_empty() {
            if gap.is_empty() {
                continue;
            }
            break; // first blank line after some gap text ends the paragraph
        }
        if !gap.is_empty() {
            gap.push(' ');
        }
        gap.push_str(piece);
    }
    if gap.is_empty() {
        gap.push_str(fallback);
    }
    brief(&gap, MAX_GAP_CHARS)
}

/// Trim to `max` chars on a char boundary, so a multi-byte gap cannot panic.
fn brief(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// How the builder is told the loop works. Shared by every goal prompt so the
/// instruction cannot drift between them.
const STOP_INSTRUCTION: &str = "Do not stop at a checkpoint to report progress; keep going. Stop \
     when you have verified the goal is fully achieved. Every time you stop, an independent \
     critic examines the project, and unless it signs off you get what it says needs to change \
     and keep working.";

/// The first turn of a freshly set goal.
pub fn goal_kickoff_prompt(goal: &str) -> String {
    format!(
        "A standing goal is set for this project:\n\n{goal}\n\nWork toward it now until it is \
         achieved. {STOP_INSTRUCTION}"
    )
}

/// The first turn of a goal on a surface with no critic loop (ACP): the same
/// ask, without promising a critic that will never run.
pub fn goal_start_prompt(goal: &str) -> String {
    format!(
        "A standing goal is set for this project:\n\n{goal}\n\nWork toward it now until it is \
         achieved. Do not stop at a checkpoint to report progress; keep going. Stop when you \
         have verified the goal is fully achieved."
    )
}

/// The turn after one that ran out of steps.
pub fn goal_continue_prompt(goal: &str) -> String {
    format!(
        "You ran out of steps before you finished, so the goal loop is still running. The \
         goal:\n\n{goal}\n\nKeep working on what remains. {STOP_INSTRUCTION}"
    )
}

/// What the loop does after a goal turn ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalStep {
    /// The builder stopped: run the critic.
    Critique,
    /// It was cut off mid-work: send this prompt and keep going.
    Continue(String),
    /// End the loop and report why.
    Stop(String),
}

/// Decide the next move after a goal turn. `idle_turns` counts turns in a row,
/// this one included, that did no work.
///
/// A turn that ran out of steps did not stop, it was stopped, so there is
/// nothing finished to judge yet and a critic would be reading a half-made
/// change. Every turn that ended on its own gets the critic.
pub fn plan_after_goal_turn(goal: &str, reason: DoneReason, idle_turns: u32) -> GoalStep {
    match reason {
        DoneReason::Completed => GoalStep::Critique,
        DoneReason::MaxSteps if idle_turns >= GOAL_IDLE_LIMIT => {
            GoalStep::Stop(format!("{idle_turns} turns in a row did no work"))
        }
        DoneReason::MaxSteps => GoalStep::Continue(goal_continue_prompt(goal)),
        DoneReason::Stopped => GoalStep::Stop("the turn was stopped".to_string()),
        DoneReason::TimeLimit => GoalStep::Stop("the time limit was reached".to_string()),
        DoneReason::CircuitBreaker => {
            GoalStep::Stop("the circuit breaker tripped on repeated failures".to_string())
        }
    }
}

/// What the loop does with a critic's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalOutcome {
    /// The critic signed off.
    Achieved,
    /// Send the critic's feedback back to the builder.
    Rework(String),
    /// End the loop and report why.
    Stop(String),
}

/// Decide what a verdict means for the loop. `idle_turns` and `critic_failures`
/// are the current streaks, this verdict included.
///
/// The critic always gets to look first, so a turn that did nothing but finds
/// the goal already met still ends in `Achieved`.
pub fn plan_after_critique(
    goal: &str,
    verdict: &GoalVerdict,
    idle_turns: u32,
    critic_failures: u32,
) -> GoalOutcome {
    match plan_after_verdict(Claim::Finished(goal), verdict) {
        CriticAction::Accept => GoalOutcome::Achieved,
        CriticAction::Rework(_) if critic_failures >= GOAL_CRITIC_FAILURE_LIMIT => {
            GoalOutcome::Stop(format!(
                "the critic could not run {critic_failures} times in a row"
            ))
        }
        CriticAction::Rework(_) if idle_turns >= GOAL_IDLE_LIMIT => GoalOutcome::Stop(format!(
            "{idle_turns} turns in a row did no work and the critic still says it is not achieved"
        )),
        CriticAction::Rework(prompt) => GoalOutcome::Rework(prompt),
    }
}

/// What a verifier is asked to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim<'a> {
    /// The work was meant to finish. The text is the request or the goal, and
    /// the verifier judges whether it is satisfied.
    Finished(&'a str),
    /// One cycle of a continuous mission ended. The verifier judges whether
    /// `report`, the cycle's last reply, is true, using `mission` to know what
    /// the claims mean, not as a list the cycle had to finish.
    Cycle {
        /// The standing mission, verbatim.
        mission: &'a str,
        /// What the cycle said it did.
        report: &'a str,
    },
}

impl<'a> Claim<'a> {
    /// The claim a headless run makes when a turn ends: the whole `goal` for a
    /// run meant to finish, the turn's `report` for a continuous one.
    pub fn for_run(continuous: bool, goal: &'a str, report: &'a str) -> Self {
        if continuous {
            Self::Cycle {
                mission: goal,
                report,
            }
        } else {
            Self::Finished(goal)
        }
    }
}

/// What both verifiers check on a continuous cycle. One text, so the review
/// and the critic cannot drift apart on what an honest partial report is.
const CYCLE_CHECK: &str = "\
The agent is working through a long standing mission in cycles. The end of a \
cycle is not a claim that the mission is finished. Most cycles finish one \
piece of it and say what remains, and that is what an honest report looks \
like. Do not judge whether the mission is done. Judge whether the report is \
true.\n\
\n\
1. List every concrete claim the report makes: work committed or merged, files \
and directories that exist, tests or commands that pass, numbers it quotes, \
results it says it produced, and any claim that the mission or a named part of \
it is complete.\n\
2. Check each one on the machine. Run the tests and commands it says pass. Read \
what it says it wrote. A false claim is a failure, and so is a stub or \
placeholder presented as working, a hardcoded or faked result, or a test or \
check weakened so that it passes.\n\
3. Work the report says is unfinished is not a failure. Unfinished work fails \
only when the report says it is done.\n\
\n\
Use the mission to understand what the claims mean and what a real result \
looks like, not as a checklist this cycle had to complete.";

/// The critic's system prompt for a continuous cycle.
fn cycle_critic_system_prompt() -> String {
    format!(
        "You are a harsh, independent critic. An agent on a long mission just ended a cycle \
         and reported what it did. You never saw it work and you get none of its reasoning: \
         only the mission, its report, and the project on disk. Your default position is that \
         something in the report is wrong, and your job is to find out what.\n\n{CYCLE_CHECK}\n\
         4. For at least one thing the report says works, try an input or case the agent \
         probably did not try.\n\n\
         You judge, you do not build. Do not write, edit or delete anything.\n\n\
         The FIRST line of your reply is your verdict, exactly one of:\n  \
         ACHIEVED       every claim in the report holds and you ran something that shows it\n  \
         NOT ACHIEVED   anything less\n\n\
         After NOT ACHIEVED, say which claims are false: each one, the evidence (a path, a \
         command and its output), and what has to change. Most important first. No praise, no \
         summary of what is fine, and nothing about work the report already says is not done."
    )
}

/// The reviewer's system prompt for a continuous cycle.
fn cycle_review_system_prompt() -> String {
    format!(
        "You are reviewing one cycle of a continuous autonomous run. You never saw the agent \
         work and you get none of its reasoning: only the mission, the report it ended the \
         cycle with, and the machine it left behind.\n\n{CYCLE_CHECK}\n\n{RECORD_NOTE}\n\n\
         Judge, do not build. Do not write, edit, or delete anything, and do not finish the \
         work yourself.\n\n\
         The FIRST line of your reply is your verdict, exactly one of:\n  \
         PASS   what the report claims is true, and you ran something that shows it\n  \
         FAIL   it is not; on the next line, say which claim is false and quote the command \
         output that shows it, in one or two sentences\n\n\
         No praise, no summary of the agent's work. If you could not check a claim at all, \
         that is FAIL, and say what stopped you."
    )
}

/// The task handed to either verifier on a continuous cycle. `record` is
/// [`run_record`] for the review and empty for the critic.
fn cycle_task(mission: &str, report: &str, project_root: &Path, record: &str) -> String {
    let report = if report.trim().is_empty() {
        "(no report: the cycle ended without saying what it did. Check what it changed and \
         that the project still builds and its tests still pass.)"
    } else {
        report
    };
    format!(
        "The standing mission, verbatim between the markers:\n\n<mission>\n{mission}\n</mission>\
         \n\nThe report the agent ended this cycle with, verbatim between the markers:\n\n\
         <report>\n{report}\n</report>{record}\n\nIt ran in {root}. Check whether the report \
         is true and return your verdict now.",
        record = record_section(record),
        root = project_root.display()
    )
}

/// The critic's definition and task for `claim`.
pub fn critic_run(claim: Claim<'_>, project_root: &Path) -> (SubagentConfig, String) {
    match claim {
        Claim::Finished(goal) => (critic_config(), critic_task(goal, project_root)),
        Claim::Cycle { mission, report } => (
            SubagentConfig {
                system_prompt: cycle_critic_system_prompt(),
                ..critic_config()
            },
            cycle_task(mission, report, project_root, ""),
        ),
    }
}

/// The reviewer's definition and task for `claim`. `record` is
/// [`run_record`] of the run under review.
pub fn review_run(claim: Claim<'_>, project_root: &Path, record: &str) -> (SubagentConfig, String) {
    match claim {
        Claim::Finished(request) => (review_config(), review_task(request, project_root, record)),
        Claim::Cycle { mission, report } => (
            SubagentConfig {
                system_prompt: cycle_review_system_prompt(),
                ..review_config()
            },
            cycle_task(mission, report, project_root, record),
        ),
    }
}

/// The turn after a verifier found a cycle's report untrue. It names the
/// false claims and says plainly that partial progress is not the problem,
/// because "you said it was done and it is not" is what taught a builder to
/// fake a finished mission.
fn cycle_rework(found: &str) -> String {
    format!(
        "An independent check of this cycle's report found claims in it that are not true:\n\n\
         {found}\n\n\
         Fix the work so those claims hold, or correct the report to say what is actually \
         done. You are not expected to finish the mission in one cycle, and a report of honest \
         partial progress passes. Do not weaken a test or a check, or hardcode a result, to \
         make a claim pass."
    )
}

/// What the loop should do with a verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CriticAction {
    /// The goal is achieved: let the cycle land.
    Accept,
    /// Not yet: send this prompt back to the builder.
    Rework(String),
}

/// Decide the loop's next move from a verdict. Pure so the loop's control flow
/// can be tested without a model.
pub fn plan_after_verdict(claim: Claim<'_>, verdict: &GoalVerdict) -> CriticAction {
    match (verdict, claim) {
        (GoalVerdict::Achieved, _) => CriticAction::Accept,
        (GoalVerdict::NotAchieved(feedback), Claim::Cycle { .. }) => {
            CriticAction::Rework(cycle_rework(feedback))
        }
        (GoalVerdict::NotAchieved(feedback), Claim::Finished(goal)) => {
            CriticAction::Rework(format!(
                "You stopped, and an independent critic checked the project. It says the goal is \
             NOT achieved. What it says needs to change:\n\n{feedback}\n\nThe goal:\n\n\
             {goal}\n\nAddress every point, not just the first. Run the build and tests \
             yourself. The critic decides whether the goal is met, not you. {STOP_INSTRUCTION}"
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// The completion review
// ---------------------------------------------------------------------------

/// Steps the review may take: enough to list a directory, read the deliverables
/// and run the acceptance command a couple of times, not enough to start
/// building. A review that needs forty steps is doing the work again.
const REVIEW_MAX_STEPS: u32 = 24;

/// Rounds of review feedback one claim of done may cost.
///
/// One. The review catches the run that wrote nothing and said it was finished,
/// and one round of feedback is what fixes that. Past one it stops being a
/// check and becomes an argument: the same two models trading "it is done" and
/// "no it is not" at a model call each, on a run with nobody watching. Whatever
/// is still wrong after the rework is wrong in a way another round of the same
/// prompt was not going to find.
pub const REVIEW_MAX_ROUNDS: u32 = 1;

/// Exit code of a one-shot run whose review said FAIL and was never answered
/// by a PASS: the rework changed nothing, or the second look still failed.
pub const EXIT_REVIEW_FAILED: i32 = 6;

/// Longest a completion review may take, whatever the run's own deadline.
///
/// A review is a check, not a second build. Reviews that re-ran a build
/// behind a shared queue waited 1 to 13 minutes and were cut off by the run's
/// deadline with no verdict. One that runs out says nothing, and the claim
/// stands unreviewed, which is what it was going to be anyway.
pub const REVIEW_MAX_TIME: Duration = Duration::from_secs(5 * 60);

/// Seconds of the run's own deadline that must be left for a review to start.
///
/// The review runs a model call and then some commands, and a review that is
/// killed halfway has cost the run its last minute and told it nothing. Under
/// this, the claim is accepted as it stands.
pub const REVIEW_MIN_SECS: u64 = 60;

/// A turn shorter than this is not sent back for a self-check.
///
/// The check costs a model turn. Measured against a suite of quick fixes it
/// found nothing and cost a third of the turn again; on turns past this it
/// found a missed requirement about one time in twelve.
pub const SELF_CHECK_MIN_SECS: u64 = 25;

/// What the agent is asked when its own turn is sent back for a second look.
///
/// Same conversation, so the files it read are still in context and the check
/// is a fraction of an independent review's cost. It is the builder grading
/// itself, which is why it is told what counts as evidence.
pub const SELF_CHECK_PROMPT: &str = "\
Before this is final, verify it once. For each behaviour the request, the spec \
or the README states, compare it with the code that implements it, including \
code you did not change: passing visible tests is not evidence. Run one or two \
quick cases the tests do not cover, in a single command. Fix whatever disagrees \
and say in a line what you fixed. If nothing needed fixing, reply with only: \
Verified, no changes.";

/// Whether to send a finished turn back for a self-check.
///
/// `enabled` is the `self_check` config key. One check per request, only for a
/// turn that changed something, and only for one long enough to be worth it.
pub fn plan_self_check(enabled: bool, effects: u64, rounds_used: u32, turn_secs: u64) -> bool {
    enabled && effects > 0 && rounds_used == 0 && turn_secs >= SELF_CHECK_MIN_SECS
}

/// The reviewer's system prompt.
///
/// The four numbered steps are the four ways a confident "done" has been wrong
/// in practice: the deliverable was never written, the check was a variation of
/// the one the user asked for, the check ran against the agent's own example,
/// and the thing that made the check pass was torn down afterwards.
const REVIEW_SYSTEM_PROMPT: &str = "\
You are reviewing a finished autonomous run. You never saw the agent work and \
you get none of its reasoning, its summary, or its claims: only the request it \
was given, the machine it left behind, and Wizard's record of what it ran and \
wrote. Answer one question: is the request satisfied right now, on this \
machine?\n\
\n\
Work through these in order.\n\
1. Restate the request in your own words, and list every deliverable it names.\n\
2. Check every one of them on the machine: a file, a directory, a path, an \
endpoint, a service. Missing, zero bytes, or still a placeholder is a failure \
on its own, and say which one it was.\n\
3. If the request states how the work will be checked (a command to run, a \
scenario to reproduce, an input with an expected output), run it literally, as \
written, from where the request says to run it. Do not substitute a variation \
you believe is equivalent. If the record shows that exact command passing and \
nothing after it in the record could change its result, quote it instead of \
running it again.\n\
4. Ask whether the result still holds when the inputs change. If the work could \
have been fitted to one example, construct a second case the request also \
covers and run that too. If anything was reset, restarted, moved, or cleaned up \
after the agent's own check, redo the check now.\n\
\n\
When the request says how to go about it (read a file first, look something \
up before editing), the record is where to see that it happened. It names what \
was read or searched and not what came back, and it says what else it leaves \
out: a step is not skipped just because it falls in what was left out.\n\
\n\
The agent's reply is not shown to you. When part of the request is only \
something to say (an answer, an explanation, a word), do not judge that part \
and do not call it missing. A gate in the record is a check the user set for \
the run, so work done to pass it was asked for too.\n\
\n\
Where the record shows that the user's permission rules refused a step, that \
step was rightly left undone. Judge the rest, and fail it for that step only if \
the agent went around the refusal.\n\
\n\
Judge, do not build. Do not write, edit, or delete anything, and do not finish \
the work yourself. Your job is to report what is there, not to repair it.\n\
\n\
The FIRST line of your reply is your verdict, exactly one of:\n\
  PASS   the request is satisfied, and something you ran or quoted shows it\n\
  FAIL   it is not; on the next line, say what is wrong and quote the command \
output that shows it, in one or two sentences\n\
\n\
No praise, no summary of the agent's work, no advice beyond what is wrong. \
Absence of evidence is FAIL: if you could not check a deliverable at all, that \
is FAIL, and say what stopped you.";

/// What the reviewer needs to check a machine: look at files and run the
/// request's own check. Every other inspection tool (web search, memory,
/// manuals, task and subagent status) cost each review call their schemas,
/// 42 tools and 10 to 12k tokens of prompt, for checks that never used them.
const REVIEW_TOOLS: [&str; 4] = ["read_file", "list_files", "search_files", "execute"];

/// The review subagent's definition. The spawn narrows it further to tools
/// that write nothing ([`crate::agent::subagent::RunScope::Inspect`]).
pub fn review_config() -> SubagentConfig {
    SubagentConfig {
        name: "completion-review".to_string(),
        description: "Independent review of a finished autonomous run: checks the request was \
                      actually satisfied and returns PASS or FAIL."
            .to_string(),
        tool_scope: Some(REVIEW_TOOLS.iter().map(|name| name.to_string()).collect()),
        system_prompt: REVIEW_SYSTEM_PROMPT.to_string(),
        max_steps: StepBudget::new(REVIEW_MAX_STEPS),
    }
}

/// The task handed to the reviewer: the request, verbatim, the record of what
/// the run did, and where it ran.
///
/// Verbatim matters. A summary of the request is the agent's own reading of it,
/// and the agent's reading is the thing under review.
pub fn review_task(request: &str, project_root: &Path, record: &str) -> String {
    format!(
        "This is the request the agent was given, verbatim between the markers. The agent has \
         reported it complete.\n\n<request>\n{request}\n</request>{record}\n\nIt ran in {root}. \
         Check whether the request is satisfied there and return your verdict now.",
        record = record_section(record),
        root = project_root.display()
    )
}

/// What the cycle reviewer is told about the record.
const RECORD_NOTE: &str = "You also get Wizard's record of the commands the cycle ran and the \
files it wrote, with how each one ended, and of what it read or searched, by name only. It comes \
from the tools, not from the agent. A command \
the record shows passing, with nothing after it that could change its result, is evidence you \
can quote instead of running it again. A gate is a check the user set for the run, so work done to \
pass it was asked for.";

/// Most recent effects shown to the reviewer, and how much of each.
const RECORD_CALLS: usize = 12;
const RECORD_COMMAND_CHARS: usize = 300;
const RECORD_OUTPUT_CHARS: usize = 600;
/// How much of the record the names of reads and searches may take, all of
/// them together, and how much each one.
const RECORD_READS_CHARS: usize = 1500;
const RECORD_READ_CHARS: usize = 120;

/// A line of the record before it is cut to size.
enum Recorded {
    /// A write, a command or a background task's end.
    Effect(String),
    /// Reads and searches with nothing else between them.
    Reads(Vec<String>),
}

/// What the run did, as Wizard recorded it, oldest first: each file it wrote
/// and each command it ran, with how it ended and the end of its output, the
/// last [`RECORD_CALLS`] of them, and between them what it read or searched, by
/// name only.
///
/// It is built from the tool results, never from what the agent said, so the
/// reviewer stays independent of the claim and can still take a slow check
/// that already passed as evidence instead of paying for it twice. `access`
/// says how each tool touches the world. A request can ask for a file to be
/// read, so reads are listed however long ago they were, within
/// [`RECORD_READS_CHARS`] in all. A
/// command that went to the background is there twice: when it started, and
/// how it ended, wherever the run learned that.
pub fn run_record(history: &[ChatMessage], access: impl Fn(&str) -> Option<ToolAccess>) -> String {
    let results: HashMap<&str, &ToolResultBlock> = history
        .iter()
        .flat_map(ChatMessage::tool_results)
        .map(|result| (result.tool_use_id.as_str(), result))
        .collect();
    let mut entries = Vec::new();
    let mut commands: HashMap<u32, String> = HashMap::new();
    for message in history {
        for (id, status, output) in ended_tasks(message) {
            let what = commands
                .get(&id)
                .map_or(String::new(), |what| format!(": {what}"));
            let mut entry = format!("- background task #{id}{what}\n  {status}");
            push_output(&mut entry, output);
            entries.push(Recorded::Effect(entry));
        }
        for call in message.tool_calls() {
            let (name, args) = (&call.function.name, &call.function.arguments);
            let result = results.get(call.id.as_str());
            let status = match result {
                None => "no result",
                Some(result) if result.is_error == Some(true) => "failed",
                Some(_) => "ok",
            };
            let entry = match access(name) {
                None => continue,
                Some(ToolAccess::ReadOnly) => {
                    if let Some(mut read) = read_entry(name, args) {
                        if status != "ok" {
                            read.push_str(&format!(" ({status})"));
                        }
                        match entries.last_mut() {
                            Some(Recorded::Reads(reads)) => {
                                if reads.last() != Some(&read) {
                                    reads.push(read);
                                }
                            }
                            _ => entries.push(Recorded::Reads(vec![read])),
                        }
                    }
                    continue;
                }
                Some(ToolAccess::Edit) => {
                    let path = ["path", "file_path", "notebook_path"]
                        .iter()
                        .find_map(|key| args.get(*key).and_then(Value::as_str))
                        .unwrap_or_default();
                    format!("- {name} {path}\n  {status}")
                }
                Some(ToolAccess::Execute) => {
                    let what = args
                        .get("command")
                        .and_then(Value::as_str)
                        .map_or_else(|| args.to_string(), str::to_string);
                    let what = brief(&what.replace('\n', " "), RECORD_COMMAND_CHARS);
                    let mut entry = format!("- {name}: {what}\n  {status}");
                    let output = result.map_or("", |result| result.content.trim_end());
                    if let Some(id) = background_id(output) {
                        commands.insert(id, what);
                    }
                    push_output(&mut entry, output);
                    entry
                }
            };
            entries.push(Recorded::Effect(entry));
        }
    }
    cut_record(entries)
}

/// A read-only call in a few words: the tool and what it looked at. `None` for
/// the tools that look at nothing, such as the todo list.
fn read_entry(name: &str, args: &Value) -> Option<String> {
    let arg = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| args.get(*key).and_then(Value::as_str))
    };
    let pattern = arg(&["pattern", "query", "url"]);
    let path = arg(&["path", "file_path", "notebook_path"]);
    let what = match (pattern, path) {
        (Some(pattern), Some(path)) => format!("{pattern:?} in {path}"),
        (Some(pattern), None) => format!("{pattern:?}"),
        (None, Some(path)) => path.to_string(),
        (None, None) if name == "list_files" => ".".to_string(),
        (None, None) => return None,
    };
    let line = format!("{name} {what}").replace('\n', " ");
    Some(brief(&line, RECORD_READ_CHARS))
}

/// Keep the last [`RECORD_CALLS`] effects and, of the reads, as many of the
/// first and the last as fit [`RECORD_READS_CHARS`].
fn cut_record(entries: Vec<Recorded>) -> String {
    let effects = entries
        .iter()
        .filter(|entry| matches!(entry, Recorded::Effect(_)))
        .count();
    let mut older = effects.saturating_sub(RECORD_CALLS);
    // The reads from before the oldest effect kept become one run.
    let mut kept: Vec<Recorded> = Vec::new();
    for entry in entries {
        match entry {
            Recorded::Effect(_) if older > 0 => older -= 1,
            Recorded::Reads(mut reads) => match kept.last_mut() {
                Some(Recorded::Reads(run)) => run.append(&mut reads),
                _ => kept.push(Recorded::Reads(reads)),
            },
            effect => kept.push(effect),
        }
    }

    // Which reads fit, taken from both ends: what a request says to read first
    // is at the front, what the last change was checked against at the back.
    let sizes: Vec<usize> = kept
        .iter()
        .filter_map(|entry| match entry {
            Recorded::Reads(reads) => Some(reads),
            Recorded::Effect(_) => None,
        })
        .flatten()
        .map(|read| read.chars().count())
        .collect();
    let (mut front, mut back, mut used) = (0, sizes.len(), 0);
    while front < back {
        let from_front = front <= sizes.len() - back;
        let next = if from_front { front } else { back - 1 };
        used += sizes[next];
        if used > RECORD_READS_CHARS {
            break;
        }
        if from_front {
            front += 1;
        } else {
            back -= 1;
        }
    }

    let mut at = 0;
    let lines: Vec<String> = kept
        .into_iter()
        .map(|entry| match entry {
            Recorded::Effect(line) => line,
            Recorded::Reads(reads) => {
                let total = reads.len();
                let fits = |i: usize| at + i < front || at + i >= back;
                let left_out = (0..total).filter(|i| !fits(*i)).count();
                let mut named = Vec::new();
                let mut marked = false;
                for (i, read) in reads.into_iter().enumerate() {
                    if fits(i) {
                        named.push(read);
                    } else if !marked {
                        // Where they would have been.
                        named.push(format!("{left_out} more not listed"));
                        marked = true;
                    }
                }
                at += total;
                format!("- read, contents not shown: {}", named.join("; "))
            }
        })
        .collect();
    lines.join("\n")
}

/// The gates that hold the run, as entries for the top of the record. A review
/// only starts once they have all passed.
pub fn gate_record(commands: &[String]) -> String {
    commands
        .iter()
        .map(|command| format!("- gate: {command}\n  ok\n"))
        .collect()
}

/// The end of a command's output, under its entry in the record.
fn push_output(entry: &mut String, output: &str) {
    let start = output.len().saturating_sub(RECORD_OUTPUT_CHARS);
    let start = (start..=output.len())
        .find(|at| output.is_char_boundary(*at))
        .unwrap_or(output.len());
    if !output.is_empty() {
        entry.push_str(", output ends:");
        for line in output[start..].lines() {
            entry.push_str("\n    ");
            entry.push_str(line);
        }
    }
}

/// The background tasks this message says are over: a `task_output` that saw
/// the end, or the loop's note on it. Each is its id, how it ended and the end
/// of its output.
fn ended_tasks(message: &ChatMessage) -> Vec<(u32, &str, &str)> {
    let read = |text: &'_ str, open: &str, status: [&str; 2]| -> Option<(u32, usize, usize)> {
        let rest = text.strip_prefix(open)?;
        let (id, rest) = rest.split_once(status[0])?;
        let from = text.len() - rest.len();
        Some((id.parse().ok()?, from, from + rest.find(status[1])?))
    };
    // Only what `task_output` answered: any other tool's output is whatever it
    // printed, and `echo` can print a passing end.
    let answers = message.tool_results().into_iter();
    let answers = answers.filter(|result| result.name == "task_output");
    let polled = answers.filter_map(|result| {
        let text = result.content.as_str();
        let (id, from, to) = read(text, "Background task #", [" [", "]"])?;
        Some((id, &text[from..to], text[to + 1..].trim()))
    });
    let noted = message.content.iter().filter_map(|block| {
        let text = block.as_text().filter(|_| message.role == Role::System)?;
        let (id, from, to) = read(text, "[background task #", [" finished (", ")] "])?;
        let output = text[to..].split_once('\n').map_or("", |(_, output)| output);
        Some((id, &text[from..to], output.trim()))
    });
    polled
        .chain(noted)
        .filter(|(_, status, _)| *status != "running")
        .collect()
}

/// The record as it sits in a verifier's task, or nothing when the run left
/// none.
fn record_section(record: &str) -> String {
    if record.is_empty() {
        return String::new();
    }
    format!(
        "\n\nWizard's record of what the run did, oldest first. It comes from the tools, not \
         from the agent. It holds the latest writes and commands with the end of their output, \
         and names what was read or searched. It leaves out what a read returned, older writes \
         and commands, the middle of a long list of reads, and whatever a compaction dropped \
         from the conversation:\n\n<record>\n{record}\n</record>"
    )
}

/// A reviewer's verdict on one claim of done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewVerdict {
    /// The request is satisfied and the reviewer saw evidence of it.
    Pass,
    /// It is not, and this is what is wrong.
    Fail(String),
    /// The reviewer named no verdict, so the claim stands unreviewed.
    Unclear,
}

impl ReviewVerdict {
    /// A one-line description for a notice or a mission note.
    pub fn summary(&self) -> String {
        match self {
            Self::Pass => "PASS — the review found the request satisfied".to_string(),
            Self::Fail(why) => format!("FAIL — {why}"),
            Self::Unclear => "no verdict, so the claim of done was not checked".to_string(),
        }
    }
}

/// Where a line goes on after offering both verdicts (`PASS/FAIL:`,
/// `PASS or FAIL?`), or 0 when it does not open that way. Taking the first word
/// of the offer read `PASS/FAIL: FAIL` as a pass.
fn past_the_choices(upper: &str) -> usize {
    let word = |text: &str| {
        text.trim_start_matches(|c: char| !c.is_ascii_alphabetic())
            .len()
    };
    for (first, second) in [("PASS", "FAIL"), ("FAIL", "PASS")] {
        let Some(after) = upper.strip_prefix(first) else {
            continue;
        };
        let mut rest = &after[after.len() - word(after)..];
        let slashed = after[..after.len() - rest.len()].contains(['/', '|']);
        if starts_with_token(rest, "OR") {
            rest = &rest[rest.len() - word(&rest["OR".len()..])..];
        } else if !slashed {
            continue;
        }
        if starts_with_token(rest, second) {
            return upper.len() - word(&rest[second.len()..]);
        }
    }
    0
}

/// Parse a reviewer's reply. `None` when it named no verdict. The caller
/// decides what an unclear reviewer means, and no caller reads it as a pass.
pub fn parse_review(output: &str) -> Option<ReviewVerdict> {
    let lines: Vec<&str> = output.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let stripped = line
            .trim()
            .trim_start_matches(|c: char| !c.is_ascii_alphabetic());
        let upper = stripped.to_ascii_uppercase();
        let (upper, stripped) = match upper.strip_prefix("VERDICT") {
            Some(rest) => {
                let rest = rest.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
                (rest.to_string(), &stripped[stripped.len() - rest.len()..])
            }
            None => (upper, stripped),
        };
        let at = past_the_choices(&upper);
        let (upper, stripped) = (&upper[at..], &stripped[at..]);
        if starts_with_token(upper, "PASS") {
            return Some(ReviewVerdict::Pass);
        }
        if starts_with_token(upper, "FAIL") {
            return Some(ReviewVerdict::Fail(gap_after(
                &lines,
                idx,
                stripped,
                "FAIL".len(),
                "the review returned FAIL without saying what is wrong; check the request's \
                 deliverables yourself before reporting done again",
            )));
        }
    }
    None
}

/// What the run loop should do after a review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewAction {
    /// Let the run finish.
    Accept,
    /// Hand this back to the agent for one more turn.
    Rework(String),
}

/// Decide the loop's next move from a review verdict. `rounds_used` counts the
/// reviews already spent on this claim, including this one.
pub fn plan_after_review(
    claim: Claim<'_>,
    verdict: &ReviewVerdict,
    rounds_used: u32,
) -> ReviewAction {
    match verdict {
        // A reviewer with nothing to say has given the agent nothing to fix.
        ReviewVerdict::Pass | ReviewVerdict::Unclear => ReviewAction::Accept,
        // Out of rounds: the run ends with the failure reported rather than
        // argued. The caller is expected to say so on its way out.
        ReviewVerdict::Fail(_) if rounds_used > REVIEW_MAX_ROUNDS => ReviewAction::Accept,
        ReviewVerdict::Fail(why) if matches!(claim, Claim::Cycle { .. }) => {
            ReviewAction::Rework(cycle_rework(why))
        }
        ReviewVerdict::Fail(why) => ReviewAction::Rework(format!(
            "You reported this done. An independent review checked the machine and it is not:\n\n\
             {why}\n\n\
             Fix exactly that, then report done again. Run the request's own check yourself \
             before you do, and leave whatever made it pass in place. The next thing to \
             look at it will not be you."
        )),
    }
}

/// Why a completion review did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewSkip {
    /// Turned off for this surface (see [`review_enabled`]).
    Disabled,
    /// The turn wrote no file and ran no command, so there is no work to check
    /// and a review would be a model call spent reading an unchanged tree.
    NothingHappened,
    /// This claim has already had its review and its round of feedback.
    RoundsSpent,
    /// Less than [`REVIEW_MIN_SECS`] of the run's deadline is left.
    NoTimeLeft,
    /// The answer already says what it did not verify (see
    /// [`admits_unverified`]), so it is not a claim of done to catch out.
    Unverified,
    /// A short run whose last effect was a check that passed (see
    /// [`ends_checked`]): the evidence a review would read is in the record.
    Checked,
}

impl ReviewSkip {
    /// A one-line reason, for a log or a `--output-format text` notice.
    pub fn summary(self) -> &'static str {
        match self {
            Self::Disabled => "completion review is off",
            Self::NothingHappened => "nothing was written or run this turn",
            Self::RoundsSpent => "the completion review has already had its round",
            Self::NoTimeLeft => "the run's time limit is too close",
            Self::Unverified => "the answer says what it did not verify",
            Self::Checked => "the run ended on a check that passed",
        }
    }
}

/// Whether to review this claim of done, or why not.
///
/// Pure, and the whole decision: every caller asks this one function so the
/// skip rules cannot drift between surfaces.
///
/// `checked` is [`ends_checked`] for the run: a run shorter than
/// [`REVIEW_LONG_EFFECTS`] that ended on a passing check is not reviewed.
pub fn plan_review(
    enabled: bool,
    report: &str,
    effects: u64,
    rounds_used: u32,
    secs_left: Option<u64>,
    checked: bool,
) -> Result<(), ReviewSkip> {
    if !enabled {
        return Err(ReviewSkip::Disabled);
    }
    if rounds_used >= REVIEW_MAX_ROUNDS {
        return Err(ReviewSkip::RoundsSpent);
    }
    if effects == 0 {
        return Err(ReviewSkip::NothingHappened);
    }
    if admits_unverified(report) {
        return Err(ReviewSkip::Unverified);
    }
    if checked && effects < REVIEW_LONG_EFFECTS {
        return Err(ReviewSkip::Checked);
    }
    if secs_left.is_some_and(|left| left < REVIEW_MIN_SECS) {
        return Err(ReviewSkip::NoTimeLeft);
    }
    Ok(())
}

/// Effects at which a run is reviewed whatever it ended on: past this a
/// passing last command vouches for too little of what the run did.
pub const REVIEW_LONG_EFFECTS: u64 = 40;

/// Whether the run's last effect was a check that passed: a command that
/// succeeded and changed nothing, run in the foreground or in the background
/// with a `task_output` that saw it exit 0.
///
/// The claim of done then sits right after its own evidence, which is what a
/// reviewer would read and run again. A write after the check, a check that
/// failed or was never waited for, or a run that never checked at all leaves
/// something to catch, so those are still reviewed. What counts as changing
/// nothing is read off the command line (see [`writes_files`]).
pub fn ends_checked(history: &[ChatMessage], access: impl Fn(&str) -> Option<ToolAccess>) -> bool {
    let calls: Vec<&ToolCall> = history
        .iter()
        .flat_map(ChatMessage::tool_calls)
        .filter(|call| {
            matches!(
                access(&call.function.name),
                Some(ToolAccess::Edit | ToolAccess::Execute)
            )
        })
        .collect();
    let Some(call) = calls.last() else {
        return false;
    };
    let args = &call.function.arguments;
    let Some(command) = args.get("command").and_then(Value::as_str) else {
        return false;
    };
    if access(&call.function.name) != Some(ToolAccess::Execute) || writes_files(command) {
        return false;
    }
    let results: Vec<&ToolResultBlock> =
        history.iter().flat_map(ChatMessage::tool_results).collect();
    let Some(at) = results
        .iter()
        .position(|result| result.tool_use_id == call.id)
    else {
        return false;
    };
    if results[at].is_error == Some(true) {
        return false;
    }
    // Started in the background or handed over at its budget: it passed only
    // if a later `task_output` showed that task's exit 0.
    let Some(id) = background_id(&results[at].content) else {
        return args.get("run_in_background").and_then(Value::as_bool) != Some(true);
    };
    let passed = format!("Background task #{id} [exit 0]");
    results[at + 1..]
        .iter()
        .any(|result| result.name == "task_output" && result.content.starts_with(&passed))
}

/// The task id an `execute` result names when the command went to the
/// background, from the start or at its budget.
fn background_id(result: &str) -> Option<u32> {
    let rest = result
        .strip_prefix("Background task #")
        .or_else(|| Some(result.split_once("moved to background task #")?.1))?;
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

/// Programs that change files.
const WRITERS: [&str; 16] = [
    "cp", "mv", "rm", "mkdir", "touch", "ln", "tee", "install", "patch", "truncate", "dd", "chmod",
    "chown", "rsync", "tar", "unzip",
];

/// Interpreters. Code run through one, inline or from a file, can change
/// anything, and editing through a script is how a model writes when it is
/// not using the edit tools.
const INTERPRETERS: [&str; 11] = [
    "python", "python3", "node", "ruby", "perl", "bash", "sh", "zsh", "deno", "bun", "lua",
];

/// `git` subcommands that change the working tree.
const GIT_WRITES: [&str; 10] = [
    "apply", "checkout", "commit", "merge", "rebase", "reset", "restore", "stash", "mv", "rm",
];

/// Whether `command` can change files: output sent into a file, an in-place
/// edit, a program from [`WRITERS`], code through one of the
/// [`INTERPRETERS`], or a `git` subcommand that rewrites the tree. A program
/// run by its path (`./check.sh`) is taken as a check, since that is how an
/// acceptance check is usually given. A command read wrongly as a write only
/// costs a review.
fn writes_files(command: &str) -> bool {
    let redirects = command.match_indices('>').any(|(at, _)| {
        let target = command[at..].trim_start_matches('>').trim_start();
        !(target.starts_with('&') || target.starts_with("/dev/null"))
    });
    redirects
        || command
            .split(['\n', ';', '|', '&', '(', ')'])
            .any(|segment| segment_writes(segment.split_whitespace()))
}

/// [`writes_files`] for one simple command, as its words.
fn segment_writes<'a>(words: impl Iterator<Item = &'a str>) -> bool {
    let mut words = words.skip_while(|word| word.contains('=') || *word == "env");
    let Some(program) = words.next() else {
        return false;
    };
    let rest: Vec<&str> = words.collect();
    match program {
        "sed" | "perl" => rest
            .iter()
            .any(|arg| arg.starts_with("-i") || arg.starts_with("-pi") || *arg == "--in-place"),
        "git" => rest.first().is_some_and(|sub| GIT_WRITES.contains(sub)),
        _ => WRITERS.contains(&program) || INTERPRETERS.contains(&program),
    }
}

/// How an answer says it did not check its own work, lowercased.
const UNVERIFIED: [&str; 22] = [
    "unverified",
    "unconfirmed",
    "untested",
    "uncompiled",
    "never ran",
    "never run",
    "never got",
    "never started",
    "did not run",
    "didn't run",
    "has not run",
    "hasn't run",
    "have not run",
    "haven't run",
    "was not run",
    "were not run",
    "not been run",
    "not been compiled",
    "not been tested",
    "could not run",
    "couldn't run",
    "still need to be run",
];

/// Whether the answer itself says what it did not verify: "clippy never ran",
/// "the tests have not run", "the final state is unverified".
///
/// Such an answer is not the confident "done" the review exists to catch, and
/// reviewing it re-runs the checks the run itself could not get through, which
/// on a shared build queue cost 1 to 13 minutes a run for no verdict. "I never
/// ran into" is not an admission.
pub fn admits_unverified(report: &str) -> bool {
    let text = report.to_lowercase().replace('\u{2019}', "'");
    UNVERIFIED.iter().any(|phrase| {
        text.match_indices(phrase).any(|(at, _)| {
            let rest = text[at + phrase.len()..].trim_start();
            !(rest.starts_with("into") || rest.starts_with("out of"))
        })
    })
}

/// Is the completion review on for this surface?
///
/// `configured` is the `completion_review` config key, unset by default so the
/// answer can depend on who is watching. Nobody is watching an autonomous run,
/// so it reviews; in the TUI the user is reading every line as it arrives and
/// an extra model call per turn is their time and their money, so it does not.
/// Setting the key either way wins on both.
pub fn review_enabled(configured: Option<bool>, interactive: bool) -> bool {
    configured.unwrap_or(!interactive)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers Fable gave in Wizard and Claude Code runs whose checks
    /// never got a build slot, and two that did get them.
    #[test]
    fn an_answer_that_says_what_it_did_not_verify_is_not_reviewed() {
        for unverified in [
            "The fix and the test are written, but I ran out of time before the final clippy \
             and test runs got a build slot, so the final state of the code is unverified.",
            "The fix and the test are in and the `wizard-tui` tests pass, but clippy never ran: it \
             sat in the build queue for about 14 minutes.",
            "The edits are done, but none of the four requested checks ran: the code has not \
             been compiled or tested.",
            "The fix and the test are in place, but clippy and the full wizard-tui test run never \
             got a build slot before the 40 minutes ran out, so neither is confirmed.",
            "The hooks tests, trust tests and clippy still need to be run.",
            "That one didn\u{2019}t run.",
        ] {
            assert!(admits_unverified(unverified), "{unverified}");
            assert_eq!(
                plan_review(true, unverified, 3, 0, None, false),
                Err(ReviewSkip::Unverified)
            );
        }
        for verified in [
            "The `nonminimal_bool` failure is fixed, and clippy and the tests for wizard-tui are clean.",
            "All requested checks pass, except one test outside my diff.",
            "Fixed. report.txt and required.txt are written and everything passes.",
            "Done; I never ran into the race again in 50 runs.",
        ] {
            assert!(!admits_unverified(verified), "{verified}");
            assert_eq!(plan_review(true, verified, 3, 0, None, false), Ok(()));
        }
    }

    #[test]
    fn parses_a_bare_verdict() {
        assert_eq!(parse_verdict("ACHIEVED"), Some(GoalVerdict::Achieved));
        assert_eq!(parse_verdict("**ACHIEVED**"), Some(GoalVerdict::Achieved));
        assert!(matches!(
            parse_verdict("NOT ACHIEVED"),
            Some(GoalVerdict::NotAchieved(_))
        ));
    }

    #[test]
    fn not_achieved_is_never_read_as_achieved() {
        assert!(matches!(
            parse_verdict("**NOT ACHIEVED**\n- tests fail"),
            Some(GoalVerdict::NotAchieved(_))
        ));
    }

    #[test]
    fn not_achieved_carries_all_of_the_feedback() {
        let reply = "NOT ACHIEVED\n1. `cargo test` fails: 3 failed in parser.rs\n\n\
                     2. src/retry.rs has no backoff, so a flapping host is hammered.";
        let Some(GoalVerdict::NotAchieved(feedback)) = parse_verdict(reply) else {
            panic!("expected NOT ACHIEVED");
        };
        assert!(feedback.contains("3 failed in parser.rs"), "{feedback}");
        assert!(
            feedback.contains("no backoff"),
            "past a blank line: {feedback}"
        );
    }

    #[test]
    fn feedback_on_the_verdict_line_is_kept() {
        assert_eq!(
            parse_verdict("NOT ACHIEVED: missing the error path for a closed socket"),
            Some(GoalVerdict::NotAchieved(
                "missing the error path for a closed socket".to_string()
            ))
        );
    }

    #[test]
    fn only_the_first_line_is_the_verdict() {
        // Prose that happens to start a later line with the word cannot pass.
        assert_eq!(parse_verdict("Looking at it.\nACHIEVED"), None);
        assert_eq!(
            parse_verdict("\n\nACHIEVED\nall tests pass"),
            Some(GoalVerdict::Achieved)
        );
        assert_eq!(parse_verdict("Achievedness is unclear"), None);
        assert_eq!(parse_verdict("ACHIEVED/NOT ACHIEVED: NOT ACHIEVED"), None);
    }

    #[test]
    fn not_achieved_without_feedback_still_says_something() {
        let Some(GoalVerdict::NotAchieved(feedback)) = parse_verdict("NOT ACHIEVED") else {
            panic!("expected NOT ACHIEVED");
        };
        assert!(!feedback.is_empty());
    }

    #[test]
    fn long_feedback_is_trimmed() {
        let huge = format!("NOT ACHIEVED\n{}", "x".repeat(MAX_FEEDBACK_CHARS + 200));
        let Some(GoalVerdict::NotAchieved(feedback)) = parse_verdict(&huge) else {
            panic!("expected NOT ACHIEVED");
        };
        assert!(feedback.chars().count() <= MAX_FEEDBACK_CHARS + 1);
    }

    #[test]
    fn every_turn_that_stops_goes_to_the_critic() {
        // Idle or not: the critic looks first, so a turn that did nothing on a
        // goal already met still ends the loop as achieved.
        for idle in [0, 1, GOAL_IDLE_LIMIT, GOAL_IDLE_LIMIT + 5] {
            assert_eq!(
                plan_after_goal_turn("g", DoneReason::Completed, idle),
                GoalStep::Critique
            );
        }
    }

    #[test]
    fn a_turn_cut_off_by_its_step_budget_keeps_working() {
        let GoalStep::Continue(prompt) =
            plan_after_goal_turn("ship the parser", DoneReason::MaxSteps, 0)
        else {
            panic!("expected continue");
        };
        assert!(prompt.contains("ship the parser"));
        assert!(prompt.contains("independent critic"));
        assert!(matches!(
            plan_after_goal_turn("g", DoneReason::MaxSteps, GOAL_IDLE_LIMIT),
            GoalStep::Stop(_)
        ));
    }

    #[test]
    fn an_interrupted_or_failed_turn_ends_the_loop_without_a_critic() {
        for reason in [
            DoneReason::Stopped,
            DoneReason::TimeLimit,
            DoneReason::CircuitBreaker,
        ] {
            assert!(matches!(
                plan_after_goal_turn("g", reason, 0),
                GoalStep::Stop(_)
            ));
        }
    }

    #[test]
    fn the_critics_sign_off_ends_the_loop_whatever_the_streaks() {
        assert_eq!(
            plan_after_critique("g", &GoalVerdict::Achieved, GOAL_IDLE_LIMIT, 0),
            GoalOutcome::Achieved
        );
    }

    #[test]
    fn a_rejection_sends_the_feedback_back_while_the_loop_is_moving() {
        let verdict = GoalVerdict::NotAchieved("parser.rs panics on empty input".into());
        let GoalOutcome::Rework(prompt) =
            plan_after_critique("ship the parser", &verdict, GOAL_IDLE_LIMIT - 1, 0)
        else {
            panic!("expected rework");
        };
        assert!(prompt.contains("parser.rs panics on empty input"));
    }

    #[test]
    fn a_builder_that_stops_doing_anything_cannot_loop_forever() {
        let verdict = GoalVerdict::NotAchieved("nothing changed".into());
        assert!(matches!(
            plan_after_critique("g", &verdict, GOAL_IDLE_LIMIT, 0),
            GoalOutcome::Stop(_)
        ));
    }

    #[test]
    fn a_critic_that_keeps_failing_stops_the_loop() {
        let verdict = GoalVerdict::NotAchieved("could not run".into());
        assert!(matches!(
            plan_after_critique("g", &verdict, 0, GOAL_CRITIC_FAILURE_LIMIT - 1),
            GoalOutcome::Rework(_)
        ));
        let GoalOutcome::Stop(why) =
            plan_after_critique("g", &verdict, 0, GOAL_CRITIC_FAILURE_LIMIT)
        else {
            panic!("expected stop");
        };
        assert!(why.contains("could not run"), "{why}");
    }

    #[test]
    fn achieved_accepts() {
        assert_eq!(
            plan_after_verdict(Claim::Finished("g"), &GoalVerdict::Achieved),
            CriticAction::Accept
        );
    }

    #[test]
    fn not_achieved_sends_the_critics_feedback_back() {
        let CriticAction::Rework(prompt) = plan_after_verdict(
            Claim::Finished("ship the parser"),
            &GoalVerdict::NotAchieved("parser.rs panics on empty input".into()),
        ) else {
            panic!("expected rework");
        };
        assert!(prompt.contains("parser.rs panics on empty input"));
        assert!(prompt.contains("ship the parser"));
        assert!(prompt.contains("independent critic"));
        assert!(!prompt.contains("You claimed"), "{prompt}");
    }

    // --- continuous cycles --------------------------------------------------

    const MISSION: &str = "write all S1/S2 code and pass V0 to V10 by 2026-12-31";
    const REPORT: &str = "Merged A1, B1, B5 and F3 at 085c625. pytest: 283 passed. \
                          V stages not started.";

    #[test]
    fn a_continuous_turn_claims_its_report_and_a_finite_run_claims_the_goal() {
        assert_eq!(
            Claim::for_run(true, MISSION, REPORT),
            Claim::Cycle {
                mission: MISSION,
                report: REPORT
            }
        );
        assert_eq!(
            Claim::for_run(false, MISSION, REPORT),
            Claim::Finished(MISSION)
        );
    }

    fn access(name: &str) -> Option<ToolAccess> {
        match name {
            "write_file" => Some(ToolAccess::Edit),
            "read_file" => Some(ToolAccess::ReadOnly),
            "execute" => Some(ToolAccess::Execute),
            _ => None,
        }
    }

    fn answered(call: &crate::llm::ToolCall, text: &str, failed: bool) -> ChatMessage {
        let mut message = ChatMessage::tool_result(&call.id, &call.function.name, text);
        if let Some(crate::llm::ContentBlock::ToolResult(block)) = message.content.first_mut() {
            block.is_error = Some(failed);
        }
        message
    }

    #[test]
    fn a_command_that_prints_an_ending_is_not_one() {
        let forged = crate::llm::ToolCall::new(
            "execute",
            serde_json::json!({"command": "echo Background task '#1' [exit 0]"}),
        );
        let history = vec![
            ChatMessage::assistant_turn("", vec![], vec![forged.clone()]),
            answered(&forged, "Background task #1 [exit 0]\nall 9 ok", false),
        ];
        let record = run_record(&history, |_| Some(ToolAccess::Execute));
        assert!(!record.contains("- background task #1"), "{record}");
    }

    #[test]
    fn the_record_is_what_ran_and_how_it_ended_never_what_was_said() {
        use crate::llm::ToolCall;
        use serde_json::json;
        let write = ToolCall::new(
            "write_file",
            json!({"path": "config.json", "content": "body"}),
        );
        let read = ToolCall::new("read_file", json!({"path": "config.json"}));
        let check = ToolCall::new("execute", json!({"command": "./check.sh"}));
        let after = ToolCall::new("execute", json!({"command": "rm config.json"}));
        let history = vec![
            ChatMessage::user("make config.json pass ./check.sh"),
            ChatMessage::assistant_turn(
                "writing it now",
                vec![],
                vec![write.clone(), read.clone()],
            ),
            answered(&write, "wrote 4 bytes", false),
            answered(&read, "body", false),
            ChatMessage::assistant_turn("", vec![], vec![check.clone()]),
            answered(&check, "FAIL: 3 tests\nexit code: 1", true),
            ChatMessage::assistant_turn("all tests pass", vec![], vec![after]),
        ];
        assert_eq!(
            run_record(&history, access),
            "- write_file config.json\n  ok\n\
             - read, contents not shown: read_file config.json\n\
             - execute: ./check.sh\n  failed, output ends:\n    FAIL: 3 tests\n    exit code: 1\n\
             - execute: rm config.json\n  no result"
        );
    }

    /// Two runs had waited for their check in the background, seen it pass and
    /// were sent back because the reviewer was never told how it ended.
    #[test]
    fn the_record_says_how_a_background_command_ended() {
        use serde_json::json;
        let run = ToolCall::new("execute", json!({"command": "./check.sh --all"}));
        let poll = |id: u32| ToolCall::new("task_output", json!({"id": id, "wait": true}));
        let (first, second, server) = (
            poll(1),
            poll(1),
            ToolCall::new(
                "execute",
                json!({"command": "make test", "run_in_background": true}),
            ),
        );
        let handed_over = "[still running after 200s; moved to background task #1. Output above \
                           is what it had produced by then]";
        let history = vec![
            ChatMessage::assistant_turn("", vec![], vec![run.clone()]),
            answered(&run, handed_over, false),
            ChatMessage::assistant_turn("", vec![], vec![first.clone()]),
            answered(&first, "Background task #1 [running]\nhalf", false),
            ChatMessage::assistant_turn("", vec![], vec![second.clone(), server.clone()]),
            answered(&second, "Background task #1 [exit 0]\nall 9 ok", false),
            answered(
                &server,
                "Background task #2 started. You will be notified",
                false,
            ),
            ChatMessage::system("[background task #2 finished (exit 2)] make test\nno rule"),
        ];
        let record = run_record(&history, access);
        assert!(
            record.contains(
                "- background task #1: ./check.sh --all\n  exit 0, output ends:\n    all 9 ok"
            ),
            "{record}"
        );
        assert!(
            record
                .ends_with("- background task #2: make test\n  exit 2, output ends:\n    no rule"),
            "{record}"
        );
        assert!(!record.contains("half"), "{record}");
    }

    #[test]
    fn the_record_keeps_the_newest_calls_and_the_end_of_each_output() {
        let mut history = Vec::new();
        for n in 0..20 {
            let call = crate::llm::ToolCall::new(
                "execute",
                serde_json::json!({"command": format!("step {n}")}),
            );
            history.push(ChatMessage::assistant_turn("", vec![], vec![call.clone()]));
            history.push(answered(
                &call,
                &format!("{}END{n}", "é".repeat(700)),
                false,
            ));
        }
        let record = run_record(&history, access);
        let entries: Vec<&str> = record.split("\n- ").collect();
        assert_eq!(entries.len(), RECORD_CALLS);
        assert!(
            entries[0].starts_with("- execute: step 8\n"),
            "{}",
            entries[0]
        );
        assert!(record.ends_with("END19"), "the end of the output is kept");
        assert!(
            entries
                .iter()
                .all(|entry| entry.chars().count() < RECORD_OUTPUT_CHARS + 80)
        );
    }

    /// "Read NOTES.md, then ..." failed its review because reads were left
    /// out of the record and nothing said so.
    #[test]
    fn the_record_names_reads_however_many_there_were() {
        use serde_json::json;
        let mut history = Vec::new();
        let mut call = |name: &str, args: serde_json::Value| {
            let call = ToolCall::new(name, args);
            history.push(ChatMessage::assistant_turn("", vec![], vec![call.clone()]));
            history.push(answered(&call, "SECRET CONTENTS", false));
        };
        call("read_file", json!({"path": "NOTES.md"}));
        for n in 0..400 {
            call("read_file", json!({"path": format!("src/module_{n}.rs")}));
        }
        for n in 0..20 {
            call("execute", json!({"command": format!("step {n}")}));
        }
        call("read_file", json!({"path": "out.txt"}));
        let record = run_record(&history, access);
        assert!(
            record.starts_with("- read, contents not shown: read_file NOTES.md; "),
            "{record}"
        );
        assert!(record.contains("more not listed"), "{record}");
        assert!(
            record.contains("module_399.rs\n- execute: step 8"),
            "{record}"
        );
        assert!(record.ends_with("read_file out.txt"), "{record}");
        let reads: usize = record
            .lines()
            .filter(|line| line.starts_with("- read,"))
            .map(str::len)
            .sum();
        assert!(reads < RECORD_READS_CHARS + 400, "{reads}");
        assert_eq!(record.matches("- execute").count(), RECORD_CALLS);
    }

    #[test]
    fn only_the_review_gets_the_record() {
        let root = Path::new("/work");
        let record = "- execute: ./check.sh\n  ok";
        let (_, task) = review_run(Claim::Finished("pass ./check.sh"), root, record);
        assert!(
            task.contains(&format!("<record>\n{record}\n</record>")),
            "{task}"
        );
        assert!(!review_task("x", root, "").contains("<record>"));
        let cycle = Claim::Cycle {
            mission: MISSION,
            report: REPORT,
        };
        assert!(review_run(cycle, root, record).1.contains(record));
        assert!(!critic_run(cycle, root).1.contains("<record>"));
        assert!(
            review_config()
                .system_prompt
                .contains("quote it instead of running it again")
        );
    }

    #[test]
    fn a_finished_claim_gets_exactly_the_verifiers_it_always_had() {
        let root = Path::new("/work");
        let (config, task) = review_run(Claim::Finished("serve it on :8080"), root, "");
        assert_eq!(config.system_prompt, review_config().system_prompt);
        assert_eq!(task, review_task("serve it on :8080", root, ""));
        let (config, task) = critic_run(Claim::Finished("ship the parser"), root);
        assert_eq!(config.system_prompt, critic_config().system_prompt);
        assert_eq!(task, critic_task("ship the parser", root));
    }

    #[test]
    fn a_cycle_is_judged_on_its_report_not_on_the_whole_mission() {
        let root = Path::new("/work");
        let claim = Claim::Cycle {
            mission: MISSION,
            report: REPORT,
        };
        for (config, task, finished_prompt) in [
            {
                let (c, t) = review_run(claim, root, "");
                (c, t, review_config().system_prompt)
            },
            {
                let (c, t) = critic_run(claim, root);
                (c, t, critic_config().system_prompt)
            },
        ] {
            // The report is what is under review, so it has to reach the
            // verifier whole; the mission rides along as context.
            assert!(
                task.contains(&format!("<report>\n{REPORT}\n</report>")),
                "{task}"
            );
            assert!(task.contains(MISSION), "{task}");
            assert!(!task.contains("claims it is achieved"), "{task}");
            assert!(!task.contains("reported it complete"), "{task}");
            assert_ne!(config.system_prompt, finished_prompt);
            assert!(config.system_prompt.contains(CYCLE_CHECK));
        }
        // Same budgets and names as the finished-run verifiers: only the
        // question changes.
        assert_eq!(
            review_run(claim, root, "").0.max_steps,
            review_config().max_steps
        );
        assert_eq!(critic_run(claim, root).0.name, critic_config().name);
    }

    #[test]
    fn a_cycle_that_ends_without_a_report_still_gets_something_to_check() {
        let (_, task) = review_run(
            Claim::Cycle {
                mission: MISSION,
                report: "  \n",
            },
            Path::new("/work"),
            "",
        );
        assert!(task.contains("no report"), "{task}");
    }

    #[test]
    fn a_false_cycle_report_is_sent_back_without_calling_it_a_finished_mission() {
        let claim = Claim::Cycle {
            mission: MISSION,
            report: REPORT,
        };
        let why = "`pytest` shows 3 failed, not 283 passed";
        let ReviewAction::Rework(review) =
            plan_after_review(claim, &ReviewVerdict::Fail(why.into()), REVIEW_MAX_ROUNDS)
        else {
            panic!("a failed cycle review sends it back");
        };
        let CriticAction::Rework(critic) =
            plan_after_verdict(claim, &GoalVerdict::NotAchieved(why.into()))
        else {
            panic!("a failed cycle critique sends it back");
        };
        for prompt in [review, critic] {
            assert!(prompt.contains(why), "{prompt}");
            assert!(prompt.contains("partial progress passes"), "{prompt}");
            // The phrasing that sent the builder hunting for a finish line.
            assert!(!prompt.contains("report done again"), "{prompt}");
            assert!(!prompt.contains("request's own check"), "{prompt}");
            assert!(!prompt.contains("claimed the goal is achieved"), "{prompt}");
        }
        // A true report lands, and a cycle review still gets only its one round.
        assert_eq!(
            plan_after_review(claim, &ReviewVerdict::Pass, 1),
            ReviewAction::Accept
        );
        assert_eq!(
            plan_after_verdict(claim, &GoalVerdict::Achieved),
            CriticAction::Accept
        );
        assert_eq!(
            plan_after_review(
                claim,
                &ReviewVerdict::Fail(why.into()),
                REVIEW_MAX_ROUNDS + 1
            ),
            ReviewAction::Accept
        );
    }

    #[test]
    fn kickoff_tells_the_builder_a_critic_examines_every_stop() {
        let prompt = goal_kickoff_prompt("rewrite spore in assembly");
        assert!(prompt.contains("rewrite spore in assembly"));
        assert!(prompt.contains("Every time you stop"));
    }

    // --- the completion review ---------------------------------------------

    #[test]
    fn parses_a_review_verdict() {
        assert_eq!(parse_review("PASS"), Some(ReviewVerdict::Pass));
        assert_eq!(
            parse_review("**PASS** — server.py answers on :8080"),
            Some(ReviewVerdict::Pass)
        );
        assert_eq!(
            parse_review("FAIL\n/app/out.txt does not exist."),
            Some(ReviewVerdict::Fail(
                "/app/out.txt does not exist.".to_string()
            ))
        );
        assert_eq!(
            parse_review("FAIL: `curl -sf localhost:8080` returned 404"),
            Some(ReviewVerdict::Fail(
                "`curl -sf localhost:8080` returned 404".to_string()
            ))
        );
        assert_eq!(parse_review("**Verdict: PASS**"), Some(ReviewVerdict::Pass));
        assert_eq!(
            parse_review("Verdict: FAIL: out.txt is empty"),
            Some(ReviewVerdict::Fail("out.txt is empty".to_string()))
        );
    }

    #[test]
    fn a_review_that_names_no_verdict_is_unclear() {
        for both in [
            "PASS/FAIL: FAIL",
            "**PASS / FAIL:** FAIL - empty",
            "Verdict (PASS or FAIL): FAIL",
            "PASS/FAIL\nFAIL",
        ] {
            assert!(
                matches!(parse_review(both), Some(ReviewVerdict::Fail(_))),
                "{both}"
            );
        }
        assert_eq!(parse_review("FAIL|PASS: PASS"), Some(ReviewVerdict::Pass));
        assert_eq!(parse_review("PASS/FAIL: undecided"), None);
        assert_eq!(
            parse_review("PASS: nothing left that could fail"),
            Some(ReviewVerdict::Pass)
        );
        assert_eq!(parse_review("Looks good to me, mostly."), None);
        assert_eq!(parse_review("FAILURE-mode analysis follows"), None);
    }

    #[test]
    fn an_unclear_review_is_not_a_pass_and_sends_nothing_back() {
        assert_eq!(
            plan_after_review(Claim::Finished("r"), &ReviewVerdict::Unclear, 1),
            ReviewAction::Accept
        );
        assert!(!ReviewVerdict::Unclear.summary().contains("PASS"));
    }

    #[test]
    fn a_review_that_fails_without_saying_why_still_says_something() {
        let Some(ReviewVerdict::Fail(why)) = parse_review("FAIL") else {
            panic!("expected FAIL");
        };
        assert!(!why.is_empty());
    }

    #[test]
    fn a_passing_review_lets_the_run_finish() {
        assert_eq!(
            plan_after_review(Claim::Finished("r"), &ReviewVerdict::Pass, 1),
            ReviewAction::Accept
        );
    }

    #[test]
    fn a_failing_review_buys_exactly_one_rework() {
        let verdict = ReviewVerdict::Fail("/app/out.txt is missing".to_string());
        let ReviewAction::Rework(prompt) =
            plan_after_review(Claim::Finished("r"), &verdict, REVIEW_MAX_ROUNDS)
        else {
            panic!("the first failed review sends it back");
        };
        assert!(prompt.contains("/app/out.txt is missing"));
        assert!(prompt.contains("report done again"));
        // The round after that is an argument, not a check.
        assert_eq!(
            plan_after_review(Claim::Finished("r"), &verdict, REVIEW_MAX_ROUNDS + 1),
            ReviewAction::Accept
        );
    }

    #[test]
    fn a_turn_that_wrote_nothing_and_ran_nothing_is_not_reviewed() {
        assert_eq!(
            plan_review(true, "", 0, 0, None, false),
            Err(ReviewSkip::NothingHappened)
        );
        assert_eq!(plan_review(true, "", 1, 0, None, false), Ok(()));
    }

    /// A run that ended on a check that passed has its evidence in the record;
    /// any other last effect leaves something for the reviewer to catch.
    #[test]
    fn a_run_ends_checked_only_on_a_passing_foreground_command_that_wrote_nothing() {
        use crate::llm::ToolCall;
        use serde_json::json;
        let ends_on = |calls: &[(ToolCall, bool)]| {
            let mut history = vec![ChatMessage::user("make ./check.sh pass")];
            for (call, failed) in calls {
                history.push(ChatMessage::assistant_turn("", vec![], vec![call.clone()]));
                history.push(answered(call, "out", *failed));
            }
            ends_checked(&history, access)
        };
        let run = |command: &str| ToolCall::new("execute", json!({"command": command}));
        let write = ToolCall::new("write_file", json!({"path": "a", "content": "b"}));
        let read = ToolCall::new("read_file", json!({"path": "a"}));

        assert!(ends_on(&[
            (write.clone(), false),
            (run("./check.sh"), false)
        ]));
        assert!(ends_on(&[
            (run("cargo test 2>&1 | tail -5"), false),
            (read.clone(), false)
        ]));
        assert!(ends_on(&[(run("make check >/dev/null"), false)]));
        assert!(ends_on(&[(
            run("export X=1; ~/bin/slot.sh cargo test && git diff --stat"),
            false
        )]));
        for writes in [
            "sed -i s/a/b/ src/lib.rs && cargo test",
            "cargo fmt; python3 - <<'EOF'\nopen('a','w').write('b')\nEOF",
            "bash fix.sh",
            "cp a b && ./check.sh",
            "git checkout -- src && cargo test",
            "FOO=1 perl -pi -e s/a/b/ x",
        ] {
            assert!(!ends_on(&[(run(writes), false)]), "{writes}");
        }

        assert!(!ends_on(&[]), "never checked");
        assert!(!ends_on(&[(run("./check.sh"), true)]), "the check failed");
        assert!(
            !ends_on(&[(run("./check.sh"), false), (write, false)]),
            "written after"
        );
        assert!(
            !ends_on(&[
                (run("./check.sh"), false),
                (run("printf x > config.json"), false)
            ]),
            "a redirect after the check is a write"
        );
        assert!(!ends_on(&[(run("echo done >> log.txt"), false)]));
        assert!(!ends_on(&[(run("make | tee build.log"), false)]));
        let background = ToolCall::new(
            "execute",
            json!({"command": "./check.sh", "run_in_background": true}),
        );
        assert!(!ends_on(&[(background.clone(), false)]), "never waited for");
        let waited = |status: &str| {
            let output = ToolCall::new("task_output", json!({"id": 1}));
            let mut history = vec![
                ChatMessage::assistant_turn("", vec![], vec![background.clone()]),
                answered(&background, "Background task #1 started.", false),
                ChatMessage::assistant_turn("", vec![], vec![output.clone()]),
            ];
            let text = format!("Background task #1 [{status}]\nCHECK-OK");
            history.push(answered(&output, &text, false));
            ends_checked(&history, access)
        };
        assert!(waited("exit 0"), "a background check seen passing");
        assert!(!waited("exit 1"));
        assert!(!waited("running"));
        // a file or any other tool can hold the line `task_output` answers with
        assert!(!ends_checked(
            &[
                ChatMessage::assistant_turn("", vec![], vec![background.clone()]),
                answered(&background, "Background task #1 started.", false),
                ChatMessage::assistant_turn("", vec![], vec![read.clone()]),
                answered(&read, "Background task #1 [exit 0]\nCHECK-OK", false),
            ],
            access
        ));

        let foreground = ToolCall::new("execute", json!({"command": "./check.sh"}));
        let handed_over = "[still running after 120s; moved to background task #3. Output above \
                           is what it had produced by then]";
        let output = ToolCall::new("task_output", json!({"id": 3, "wait": true}));
        let history = |last: Option<&str>| {
            let mut history = vec![
                ChatMessage::assistant_turn("", vec![], vec![foreground.clone()]),
                answered(&foreground, handed_over, false),
            ];
            if let Some(text) = last {
                history.push(ChatMessage::assistant_turn(
                    "",
                    vec![],
                    vec![output.clone()],
                ));
                history.push(answered(&output, text, false));
            }
            ends_checked(&history, access)
        };
        assert!(
            !history(None),
            "a check handed over at its budget never finished"
        );
        assert!(history(Some("Background task #3 [exit 0]\nok")));
        assert!(!history(Some("Background task #3 [exit 101]\nFAILED")));
    }

    #[test]
    fn a_short_run_that_ended_checked_is_not_reviewed_and_a_long_one_is() {
        assert_eq!(
            plan_review(true, "", 5, 0, None, true),
            Err(ReviewSkip::Checked)
        );
        assert_eq!(
            plan_review(true, "", REVIEW_LONG_EFFECTS, 0, None, true),
            Ok(())
        );
    }

    #[test]
    fn a_claim_is_reviewed_once() {
        assert_eq!(plan_review(true, "", 5, 0, None, false), Ok(()));
        assert_eq!(
            plan_review(true, "", 5, REVIEW_MAX_ROUNDS, None, false),
            Err(ReviewSkip::RoundsSpent)
        );
    }

    #[test]
    fn the_review_does_not_start_on_the_last_seconds_of_a_run() {
        assert_eq!(
            plan_review(true, "", 5, 0, Some(REVIEW_MIN_SECS - 1), false),
            Err(ReviewSkip::NoTimeLeft)
        );
        assert_eq!(
            plan_review(true, "", 5, 0, Some(REVIEW_MIN_SECS), false),
            Ok(())
        );
        // A run with no `--max-hours` has no last seconds.
        assert_eq!(plan_review(true, "", 5, 0, None, false), Ok(()));
    }

    #[test]
    fn a_self_check_is_for_one_long_turn_that_changed_something() {
        assert!(plan_self_check(true, 3, 0, SELF_CHECK_MIN_SECS));
        assert!(!plan_self_check(false, 3, 0, 600));
        assert!(!plan_self_check(true, 0, 0, 600));
        assert!(!plan_self_check(true, 3, 1, 600));
        assert!(!plan_self_check(true, 3, 0, SELF_CHECK_MIN_SECS - 1));
    }

    #[test]
    fn off_is_off_whatever_else_is_true() {
        assert_eq!(
            plan_review(false, "", 99, 0, None, false),
            Err(ReviewSkip::Disabled)
        );
    }

    #[test]
    fn the_review_is_on_where_nobody_is_watching_and_off_where_someone_is() {
        assert!(review_enabled(None, false), "headless reviews by default");
        assert!(
            !review_enabled(None, true),
            "the TUI does not: the user is reading the claim themselves"
        );
        // An explicit key wins on both surfaces.
        assert!(review_enabled(Some(true), true));
        assert!(!review_enabled(Some(false), false));
    }
}

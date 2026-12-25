//! Background subagent registry, shared across tool calls via
//! [`ToolContext`](super::ToolContext), plus the `subagent_status` and
//! `subagent_kill` tools.
//!
//! `spawn_subagent` with `background: true` detaches the subagent's run as a
//! tokio task and registers it here instead of awaiting it inline. The agent
//! loop calls [`SubagentTaskRegistry::drain_completed`] at the top of every
//! step to notify the model of finished subagents exactly once, mirroring
//! [`super::tasks::TaskRegistry`] for background shell commands.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::{Tool, ToolAccess, ToolContext, ToolError, ToolOutput, parse_args};

/// Cap on the output included in `subagent_status` responses.
const STATUS_OUTPUT_CHARS: usize = 20_000;

/// One message from another agent in the session, waiting to be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxMessage {
    /// Who sent it: `main`, or `agent:<id> <name>`.
    pub from: String,
    pub text: String,
}

/// [`InboxMessage::from`] of something the user typed while a turn ran. No
/// tool sends under this name, so a model cannot forge one.
pub const FROM_USER: &str = "user";

/// Messages addressed to one agent (`SendMessage`, or the user typing while a
/// turn runs), read by its loop at the top of the next step, the way a
/// finished background task is.
#[derive(Debug, Default)]
pub struct Inbox {
    messages: Mutex<Vec<InboxMessage>>,
    /// Wakes a `subagent_status` wait, so mail from the user is not left
    /// unread behind it.
    arrived: Notify,
    /// Set by [`Inbox::urge`] until the waiting messages are taken.
    urged: AtomicBool,
}

impl Inbox {
    pub fn push(&self, from: impl Into<String>, text: impl Into<String>) {
        self.lock().push(InboxMessage {
            from: from.into(),
            text: text.into(),
        });
        self.arrived.notify_waiters();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<InboxMessage>> {
        self.messages.lock().expect("inbox lock poisoned")
    }

    /// Everything waiting, oldest first; each message is returned once.
    pub fn take(&self) -> Vec<InboxMessage> {
        let mut messages = self.lock();
        self.urged.store(false, Ordering::SeqCst);
        std::mem::take(&mut *messages)
    }

    /// The user's messages only, oldest first. A surface calls this when a
    /// turn ends with some unread, and runs them as the next turn.
    pub fn take_user(&self) -> Vec<String> {
        let mut messages = self.lock();
        self.urged.store(false, Ordering::SeqCst);
        messages
            .extract_if(.., |message| message.from == FROM_USER)
            .map(|message| message.text)
            .collect()
    }

    /// Mail between agents only; the user's stays for [`Self::take_user`].
    pub fn take_agents(&self) -> Vec<InboxMessage> {
        self.lock()
            .extract_if(.., |message| message.from != FROM_USER)
            .collect()
    }

    /// The user wants what they sent read now: the calls of this step that have not started
    /// are not to hold it up. Nothing happens with no message of theirs waiting.
    pub fn urge(&self) {
        let messages = self.lock();
        if messages.iter().any(|message| message.from == FROM_USER) {
            self.urged.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn urged(&self) -> bool {
        self.urged.load(Ordering::SeqCst)
    }

    fn has_user(&self) -> bool {
        self.lock().iter().any(|message| message.from == FROM_USER)
    }

    /// Resolves once the user has a message waiting.
    pub(crate) async fn user_wrote(&self) {
        loop {
            let arrived = self.arrived.notified();
            if self.has_user() {
                return;
            }
            arrived.await;
        }
    }
}

/// How a background run tells whoever started it that it is still going.
///
/// Subagents have no step ceiling by default. Instead, every
/// [`CHECK_IN_EVERY`] steps a background run leaves a note in its parent's
/// inbox, and the parent decides: leave it, steer it, kill it, or mute it.
#[derive(Debug, Clone)]
pub struct CheckIn {
    /// The run's id in the parent's registry, which is how it is addressed.
    pub id: u32,
    /// Raised by `subagent_status` with `mute: true`.
    pub muted: Arc<AtomicBool>,
}

/// Steps between two check-ins from one background run.
pub const CHECK_IN_EVERY: u32 = 50;

impl CheckIn {
    /// The note for a run entering `step`, or `None` when no check-in is due
    /// or the parent muted this run.
    pub fn due(&self, step: u32, last_said: &str) -> Option<String> {
        let done = step.checked_sub(1)?;
        if done == 0 || done % CHECK_IN_EVERY != 0 || self.muted.load(Ordering::Relaxed) {
            return None;
        }
        let said = last_said.split_whitespace().collect::<Vec<_>>().join(" ");
        let said = if said.chars().count() > 300 {
            said.chars().take(300).collect::<String>() + " …"
        } else {
            said
        };
        let said = if said.is_empty() {
            String::new()
        } else {
            format!(" Last said: \"{said}\".")
        };
        Some(format!(
            "still running, {done} steps in.{said} No action needed. To steer it use \
             subagent_message, to stop it subagent_kill, to silence these check-ins \
             subagent_status {{\"id\": {id}, \"mute\": true}}.",
            id = self.id
        ))
    }
}

/// Terminal outcome of one background subagent run.
#[derive(Debug, Clone)]
pub struct SubagentRunResult {
    /// True when the sub-loop finished on its own (not budget, error, kill).
    pub completed: bool,
    /// The subagent's final report (or an error description).
    pub output: String,
    pub steps_used: u32,
    /// Set when the run ended in a hard error or was killed, with the
    /// reason; `None` for a normal finish or a step-budget stop.
    pub error: Option<String>,
}

impl SubagentRunResult {
    pub(crate) fn killed() -> Self {
        Self {
            completed: false,
            output: String::new(),
            steps_used: 0,
            error: Some("killed on request".to_string()),
        }
    }

    /// One-line status label: `completed`, `hit its step budget`,
    /// `failed: <reason>`.
    pub fn describe(&self) -> String {
        match &self.error {
            Some(error) => format!("failed: {error}"),
            None if self.completed => "completed".to_string(),
            None => "hit its step budget".to_string(),
        }
    }
}

/// A finished background subagent run, returned by
/// [`SubagentTaskRegistry::drain_completed`] exactly once.
#[derive(Debug, Clone)]
pub struct SubagentTaskResult {
    pub id: u32,
    pub name: String,
    pub task: String,
    /// False when the sub-loop hit its step budget or errored out.
    pub completed: bool,
    pub output: String,
    pub steps_used: u32,
    /// Set when the run ended in a hard error (see
    /// [`SubagentRunResult::error`]).
    pub error: Option<String>,
}

/// Point-in-time view of one registered run, for `subagent_status`.
#[derive(Debug, Clone)]
pub struct SubagentTaskSnapshot {
    pub id: u32,
    pub name: String,
    pub task: String,
    /// `None` while the run is still in flight.
    pub result: Option<SubagentRunResult>,
    /// The completion note already carried the result into the conversation.
    pub reported: bool,
}

impl SubagentTaskSnapshot {
    /// Short status label: `running`, `completed`, `hit its step budget`,
    /// `failed: <reason>`.
    pub fn describe(&self) -> String {
        match &self.result {
            None => "running".to_string(),
            Some(result) => result.describe(),
        }
    }
}

/// Internal per-run state. `result` is `None` while running.
#[derive(Debug)]
struct Entry {
    name: String,
    task: String,
    result: Option<SubagentRunResult>,
    /// Already returned by [`SubagentTaskRegistry::drain_completed`].
    reported: bool,
    /// Detached driver task; aborted by [`SubagentTaskRegistry::kill`].
    handle: Option<tokio::task::JoinHandle<()>>,
    /// Where `SendMessage` leaves mail for the run.
    inbox: Arc<Inbox>,
    /// Silences the run's step check-ins.
    muted: Arc<AtomicBool>,
}

impl Entry {
    fn snapshot(&self, id: u32) -> SubagentTaskSnapshot {
        SubagentTaskSnapshot {
            id,
            name: self.name.clone(),
            task: self.task.clone(),
            result: self.result.clone(),
            reported: self.reported,
        }
    }
}

/// Session-wide registry of background subagent runs.
#[derive(Debug, Default)]
pub struct SubagentTaskRegistry {
    entries: Mutex<HashMap<u32, Entry>>,
    next_id: AtomicU32,
    /// Signalled whenever a run stops being in flight.
    finished: Notify,
}

impl SubagentTaskRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Entry>> {
        self.entries
            .lock()
            .expect("subagent task registry lock poisoned")
    }

    /// Register `name`/`task` as running and detach `fut` as a tokio task;
    /// returns the new id immediately. `fut` resolves to the run's
    /// [`SubagentRunResult`] once the subagent finishes.
    pub fn spawn(
        self: &Arc<Self>,
        name: &str,
        task: &str,
        fut: impl Future<Output = SubagentRunResult> + Send + 'static,
    ) -> u32 {
        let id = self.reserve(name, task);
        self.attach(id, fut);
        id
    }

    /// Register `name`/`task` as running and return its id *without* starting
    /// anything. Pair with [`SubagentTaskRegistry::attach`].
    ///
    /// The split exists so the caller can announce the run (emit
    /// `AgentEvent::SubagentRunStarted`, which carries this id) *before* the
    /// subagent starts emitting into it, `attach` can begin executing the
    /// future on another worker thread the instant it is called.
    pub fn reserve(&self, name: &str, task: &str) -> u32 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock().insert(
            id,
            Entry {
                name: name.to_string(),
                task: task.to_string(),
                result: None,
                reported: false,
                handle: None,
                inbox: Arc::new(Inbox::default()),
                muted: Arc::default(),
            },
        );
        id
    }

    /// The check-in handle of run `id`, if it is registered.
    pub fn check_in(&self, id: u32) -> Option<CheckIn> {
        self.lock().get(&id).map(|entry| CheckIn {
            id,
            muted: Arc::clone(&entry.muted),
        })
    }

    /// Silence (or with `muted` false, restore) step check-ins from run `id`,
    /// or from every registered run without an id. Returns how many runs that
    /// touched.
    pub fn set_muted(&self, id: Option<u32>, muted: bool) -> usize {
        let entries = self.lock();
        let mut touched = 0;
        for (_, entry) in entries
            .iter()
            .filter(|(key, _)| id.is_none_or(|id| **key == id))
        {
            entry.muted.store(muted, Ordering::Relaxed);
            touched += 1;
        }
        touched
    }

    /// The inbox of run `id`, if it is registered.
    pub fn inbox_of(&self, id: u32) -> Option<Arc<Inbox>> {
        self.lock().get(&id).map(|entry| Arc::clone(&entry.inbox))
    }

    /// Detach `fut` as the driver for a run already reserved under `id`.
    pub fn attach(
        self: &Arc<Self>,
        id: u32,
        fut: impl Future<Output = SubagentRunResult> + Send + 'static,
    ) {
        let registry = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let result = fut.await;
            registry.finish(id, result);
        });
        if let Some(entry) = self.lock().get_mut(&id) {
            // A kill can only race this while the entry is unresolved; if it
            // already resolved (kill_all between reserve and here), abort now.
            if entry.result.is_some() {
                handle.abort();
            } else {
                entry.handle = Some(handle);
            }
        }
    }

    fn finish(&self, id: u32, result: SubagentRunResult) {
        if let Some(entry) = self.lock().get_mut(&id) {
            if entry.result.is_none() {
                entry.result = Some(result);
            }
            entry.handle = None;
        }
        self.finished.notify_waiters();
    }

    /// Resolves once run `id` is no longer in flight, or with `None` once no
    /// run is. Returns at once when that is already so.
    pub async fn wait(&self, id: Option<u32>) {
        loop {
            let finished = self.finished.notified();
            let running = match id {
                Some(id) => self.get(id).is_some_and(|run| run.result.is_none()),
                None => self.pending_count() > 0,
            };
            if !running {
                return;
            }
            finished.await;
        }
    }

    /// A future that resolves at the next finish. Enable it before checking
    /// what to wait for, or a finish in between is missed.
    pub fn changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.finished.notified()
    }

    /// Whether a finished run is waiting for [`Self::drain_completed`].
    pub fn has_news(&self) -> bool {
        self.lock()
            .values()
            .any(|entry| !entry.reported && entry.result.is_some())
    }

    /// Count of runs still in flight (registered, no result yet). Read-only
    /// peek; does not consume anything `drain_completed` would return.
    pub fn pending_count(&self) -> usize {
        self.lock().values().filter(|e| e.result.is_none()).count()
    }

    /// Snapshot of every registered run (running and finished), ordered by
    /// id.
    pub fn list(&self) -> Vec<SubagentTaskSnapshot> {
        let mut runs: Vec<SubagentTaskSnapshot> = self
            .lock()
            .iter()
            .map(|(id, entry)| entry.snapshot(*id))
            .collect();
        runs.sort_unstable_by_key(|run| run.id);
        runs
    }

    /// Snapshot of one run, if it exists.
    pub fn get(&self, id: u32) -> Option<SubagentTaskSnapshot> {
        self.lock().get(&id).map(|entry| entry.snapshot(id))
    }

    /// Abort a running subagent. Returns false when the id is unknown or the
    /// run already finished. A killed run is marked reported, the killer
    /// already knows, so it is never drained as a notification.
    pub fn kill(&self, id: u32) -> bool {
        let mut entries = self.lock();
        let Some(entry) = entries.get_mut(&id) else {
            return false;
        };
        if entry.result.is_some() {
            return false;
        }
        if let Some(handle) = entry.handle.take() {
            handle.abort();
        }
        entry.result = Some(SubagentRunResult::killed());
        entry.reported = true;
        self.finished.notify_waiters();
        true
    }

    /// Abort every running subagent and mark everything reported, so nothing
    /// leaks a stale notification into a fresh conversation (`/clear`).
    pub fn kill_all(&self) {
        let mut entries = self.lock();
        for entry in entries.values_mut() {
            if let Some(handle) = entry.handle.take() {
                handle.abort();
            }
            if entry.result.is_none() {
                entry.result = Some(SubagentRunResult::killed());
            }
            entry.reported = true;
        }
        self.finished.notify_waiters();
    }

    /// [`kill_all`](Self::kill_all), then wait until the aborted runs have
    /// been dropped, which is what ends the commands they were running, or
    /// until `grace` runs out. For a caller about to exit the process.
    pub async fn stop_all(&self, grace: std::time::Duration) {
        let handles: Vec<_> = self
            .lock()
            .values_mut()
            .filter_map(|entry| entry.handle.take())
            .collect();
        for handle in &handles {
            handle.abort();
        }
        self.kill_all();
        let _ = tokio::time::timeout(grace, futures_util::future::join_all(handles)).await;
    }

    /// Finished subagent runs not yet reported, each returned exactly once,
    /// ordered by id. The outcome stays queryable via [`Self::get`] after.
    pub fn drain_completed(&self) -> Vec<SubagentTaskResult> {
        let mut finished = Vec::new();
        for (id, entry) in self.lock().iter_mut() {
            if entry.reported {
                continue;
            }
            if let Some(result) = entry.result.clone() {
                entry.reported = true;
                finished.push(SubagentTaskResult {
                    id: *id,
                    name: entry.name.clone(),
                    task: entry.task.clone(),
                    completed: result.completed,
                    output: result.output,
                    steps_used: result.steps_used,
                    error: result.error,
                });
            }
        }
        finished.sort_unstable_by_key(|task| task.id);
        finished
    }
}

/// Arguments for [`SubagentStatusTool`].
#[derive(Debug, Deserialize)]
struct SubagentStatusArgs {
    /// Omit to list every background subagent.
    #[serde(default)]
    id: Option<u32>,
    /// Return the report even when its completion note already delivered it.
    #[serde(default)]
    full: bool,
    /// Block until the run (or, without an id, every run) has finished.
    #[serde(default)]
    wait: bool,
    /// Silence (`true`) or restore (`false`) the run's step check-ins; without
    /// an id, every run's.
    #[serde(default)]
    mute: Option<bool>,
}

/// Longest one `wait` blocks. The model can wait again; a tool call that
/// never returns cannot be told from a hang.
const WAIT_CAP: Duration = Duration::from_secs(600);

/// `subagent_status`, state (and report, once finished) of background
/// subagents, mirroring `task_output` for background shell tasks.
pub struct SubagentStatusTool;

#[async_trait]
impl Tool for SubagentStatusTool {
    fn name(&self) -> &str {
        "subagent_status"
    }

    fn description(&self) -> &str {
        "Check background subagents started with spawn_subagent background: true. \
         Without an id, lists them all with their state; with an id, returns that \
         run's state and (once finished) its report. Pass wait: true to block until \
         it has finished (without an id, until they all have) instead of sleeping \
         and checking again. A long run checks in every 50 steps; pass mute: true \
         to silence its check-ins (without an id, every run's), mute: false to \
         restore them."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Background subagent id; omit to list all" },
                "full": { "type": "boolean", "description": "Repeat a report the completion note already delivered" },
                "wait": { "type": "boolean", "description": "Block until finished, up to 10 minutes; returns early if the user writes" },
                "mute": { "type": "boolean", "description": "true silences this run's step check-ins (all runs without an id); false restores them" }
            }
        })
    }

    fn access(&self) -> ToolAccess {
        ToolAccess::ReadOnly
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let args: SubagentStatusArgs = parse_args(self.name(), args)?;
        let mut muted_note = String::new();
        if let Some(mute) = args.mute {
            let touched = ctx.subagents.set_muted(args.id, mute);
            if let Some(id) = args.id
                && touched == 0
            {
                return Ok(ToolOutput::error(format!("no background subagent #{id}")));
            }
            let what = if mute { "muted" } else { "unmuted" };
            muted_note = match args.id {
                Some(id) => format!("check-ins from #{id} {what}\n"),
                None => format!("check-ins {what} for {touched} run(s)\n"),
            };
        }
        if args.wait {
            tokio::select! {
                () = ctx.subagents.wait(args.id) => {}
                () = ctx.inbox.user_wrote() => {}
                () = crate::agent::cancelled(ctx.cancel.as_ref()) => {}
                () = tokio::time::sleep(WAIT_CAP) => {}
            }
        }
        if let Some(id) = args.id {
            let Some(run) = ctx.subagents.get(id) else {
                return Ok(ToolOutput::error(format!("no background subagent #{id}")));
            };
            let mut content = format!(
                "{muted_note}Background subagent #{} '{}' [{}]: {}",
                run.id,
                run.name,
                run.describe(),
                run.task
            );
            let delivered =
                run.reported && crate::agent::token_profile::current().safe() && !args.full;
            if delivered && run.result.is_some() {
                content.push_str(
                    "\n(report already delivered in its completion note; pass full: true to repeat it)",
                );
            } else if let Some(result) = &run.result
                && !result.output.trim().is_empty()
            {
                let mut output = result.output.trim_end().to_string();
                if output.chars().count() > STATUS_OUTPUT_CHARS {
                    output = output.chars().take(STATUS_OUTPUT_CHARS).collect::<String>() + " …";
                }
                content.push('\n');
                content.push_str(&output);
            }
            return Ok(ToolOutput::ok(content));
        }
        let runs = ctx.subagents.list();
        if runs.is_empty() {
            return Ok(ToolOutput::ok("no background subagents"));
        }
        let lines: Vec<String> = runs
            .iter()
            .map(|run| {
                let task = run.task.lines().next().unwrap_or_default();
                format!("#{} '{}' [{}]: {}", run.id, run.name, run.describe(), task)
            })
            .collect();
        Ok(ToolOutput::ok(format!("{muted_note}{}", lines.join("\n"))))
    }
}

/// Arguments for [`SubagentKillTool`].
#[derive(Debug, Deserialize)]
struct SubagentKillArgs {
    id: u32,
}

/// Arguments for [`SubagentMessageTool`].
#[derive(Debug, Deserialize)]
struct SubagentMessageArgs {
    id: u32,
    message: String,
}

/// `subagent_message`, send a note to a running background subagent. It lands
/// in the run's inbox and the child reads it at the top of its next step, as
/// `[message from main]`, so it never cuts into a model call or a tool call in
/// flight.
pub struct SubagentMessageTool;

#[async_trait]
impl Tool for SubagentMessageTool {
    fn name(&self) -> &str {
        "subagent_message"
    }

    fn description(&self) -> &str {
        "Message a running background subagent (from spawn_subagent background: true) \
         without stopping it: steer it, correct it, add context, or tell it to wrap up. \
         It reads the message at its next step, after any tool call it is in the middle of. \
         A run that finishes first never sees it."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Background subagent id" },
                "message": { "type": "string", "description": "What to tell it" }
            },
            "required": ["id", "message"]
        })
    }

    /// It only queues text for a loop the session already runs; whatever the
    /// child does next is still under its own tool permissions.
    fn access(&self) -> ToolAccess {
        ToolAccess::ReadOnly
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let args: SubagentMessageArgs = parse_args(self.name(), args)?;
        let message = args.message.trim();
        if message.is_empty() {
            return Ok(ToolOutput::error("message is empty"));
        }
        let Some(run) = ctx.subagents.get(args.id) else {
            return Ok(ToolOutput::error(format!(
                "no background subagent #{}",
                args.id
            )));
        };
        if run.result.is_some() {
            return Ok(ToolOutput::error(format!(
                "background subagent #{} already finished ({}), so nothing would read it",
                args.id,
                run.describe()
            )));
        }
        let Some(inbox) = ctx.subagents.inbox_of(args.id) else {
            return Ok(ToolOutput::error(format!(
                "no background subagent #{}",
                args.id
            )));
        };
        inbox.push("main", message);
        Ok(ToolOutput::ok(format!(
            "Message sent to subagent #{} '{}'. It reads it at its next step.",
            args.id, run.name
        )))
    }
}

/// `subagent_kill`, abort a running background subagent.
pub struct SubagentKillTool;

#[async_trait]
impl Tool for SubagentKillTool {
    fn name(&self) -> &str {
        "subagent_kill"
    }

    fn description(&self) -> &str {
        "Abort a running background subagent started with spawn_subagent background: true."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Background subagent id" }
            },
            "required": ["id"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let args: SubagentKillArgs = parse_args(self.name(), args)?;
        if ctx.subagents.kill(args.id) {
            return Ok(ToolOutput::ok(format!(
                "background subagent #{} killed",
                args.id
            )));
        }
        Ok(match ctx.subagents.get(args.id) {
            None => ToolOutput::error(format!("no background subagent #{}", args.id)),
            Some(run) => ToolOutput::error(format!(
                "background subagent #{} already finished ({})",
                args.id,
                run.describe()
            )),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn done(output: &str, steps: u32) -> SubagentRunResult {
        SubagentRunResult {
            completed: true,
            output: output.to_string(),
            steps_used: steps,
            error: None,
        }
    }

    async fn wait_drained(registry: &Arc<SubagentTaskRegistry>) -> Vec<SubagentTaskResult> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let drained = registry.drain_completed();
            if !drained.is_empty() {
                return drained;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no subagent task finished in time"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn wait_pending_at_most(registry: &Arc<SubagentTaskRegistry>, n: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while registry.pending_count() > n {
            assert!(
                std::time::Instant::now() < deadline,
                "subagent tasks did not settle in time"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn spawn_returns_immediately_and_drains_exactly_once() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let id = registry.spawn("worker", "investigate X", async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            done("found X", 3)
        });
        assert_eq!(id, 1);
        // Not finished yet, `spawn` must not block on the future.
        assert!(registry.drain_completed().is_empty());

        let drained = wait_drained(&registry).await;
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].id, 1);
        assert_eq!(drained[0].name, "worker");
        assert_eq!(drained[0].task, "investigate X");
        assert!(drained[0].completed);
        assert_eq!(drained[0].output, "found X");
        assert_eq!(drained[0].steps_used, 3);
        assert!(drained[0].error.is_none());

        assert!(
            registry.drain_completed().is_empty(),
            "finished subagent runs are reported exactly once"
        );
        // The outcome stays queryable after the drain.
        let snapshot = registry.get(1).expect("still listed");
        assert_eq!(snapshot.describe(), "completed");
    }

    #[tokio::test]
    async fn drain_skips_runs_still_in_flight() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let quick = registry.spawn("worker", "quick", async { done("done", 1) });
        let _slow = registry.spawn("worker", "slow", async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            done("done", 1)
        });

        let drained = wait_drained(&registry).await;
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].id, quick);
    }

    #[tokio::test]
    async fn errors_carry_through_drain() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        registry.spawn("worker", "doomed", async {
            SubagentRunResult {
                completed: false,
                output: "subagent failed: connection refused".to_string(),
                steps_used: 0,
                error: Some("connection refused".to_string()),
            }
        });
        let drained = wait_drained(&registry).await;
        assert_eq!(drained[0].error.as_deref(), Some("connection refused"));
        assert!(!drained[0].completed);
        assert_eq!(
            registry.get(drained[0].id).unwrap().describe(),
            "failed: connection refused"
        );
    }

    #[tokio::test]
    async fn kill_aborts_a_running_subagent_without_a_notification() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let id = registry.spawn("worker", "slow", async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            done("never", 1)
        });
        assert!(registry.kill(id));
        assert_eq!(registry.pending_count(), 0);
        assert!(
            registry.drain_completed().is_empty(),
            "a killed run is not drained as a notification"
        );
        assert_eq!(
            registry.get(id).unwrap().describe(),
            "failed: killed on request"
        );
        assert!(!registry.kill(id), "kill of a finished run reports false");
        assert!(!registry.kill(999), "kill of an unknown id reports false");
    }

    #[tokio::test]
    async fn kill_all_aborts_everything_and_silences_drains() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        registry.spawn("worker", "finished", async { done("report", 1) });
        let running = registry.spawn("worker", "slow", async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            done("never", 1)
        });
        // Let the quick one land its result first.
        wait_pending_at_most(&registry, 1).await;

        registry.kill_all();
        assert_eq!(registry.pending_count(), 0);
        assert!(registry.drain_completed().is_empty());
        assert_eq!(
            registry.get(running).unwrap().describe(),
            "failed: killed on request"
        );
    }

    #[tokio::test]
    async fn wait_returns_when_the_run_stops_and_not_before() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let (go, gate) = tokio::sync::oneshot::channel::<()>();
        let slow = registry.spawn("worker", "slow", async move {
            let _ = gate.await;
            done("late", 1)
        });
        let quick = registry.spawn("worker", "quick", async { done("soon", 1) });
        let doomed = registry.spawn("worker", "doomed", std::future::pending());

        registry.wait(Some(quick)).await;
        registry.wait(Some(99)).await; // nothing by that id to wait for
        let all = registry.wait(None);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), all)
                .await
                .is_err(),
            "two runs are still going"
        );

        let waiter = {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move { registry.wait(None).await })
        };
        registry.kill(doomed);
        registry.wait(Some(doomed)).await;
        go.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("a wait for every run ends with the last of them")
            .unwrap();
        assert_eq!(registry.get(slow).unwrap().describe(), "completed");
    }

    #[tokio::test]
    async fn the_status_tool_waits_for_the_report_but_not_past_the_user() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let ctx = ToolContext {
            subagents: Arc::clone(&registry),
            ..ToolContext::new(std::env::temp_dir())
        };
        let id = registry.spawn("worker", "investigate", async {
            tokio::time::sleep(Duration::from_millis(30)).await;
            done("the report", 2)
        });
        let out = SubagentStatusTool
            .execute(json!({ "id": id, "wait": true }), &ctx)
            .await
            .unwrap();
        assert!(out.content.contains("[completed]"), "{}", out.content);
        assert!(out.content.contains("the report"), "{}", out.content);

        // A run that never ends: only the user's message lets the call return,
        // and mail from another agent does not.
        let stuck = registry.spawn("worker", "stuck", std::future::pending());
        ctx.inbox.push("agent:1 worker", "progress note");
        let inbox = Arc::clone(&ctx.inbox);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            inbox.push(FROM_USER, "stop, do this instead");
        });
        let started = std::time::Instant::now();
        let out = SubagentStatusTool
            .execute(json!({ "wait": true }), &ctx)
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(25));
        assert!(out.content.contains("[running]: stuck"), "{}", out.content);
        // The run was not stopped, and both messages are still there to be read.
        assert_eq!(registry.pending_count(), 1);
        assert_eq!(ctx.inbox.take_user(), ["stop, do this instead"]);
        assert_eq!(ctx.inbox.take_agents().len(), 1);
        registry.kill(stuck);
    }

    #[tokio::test]
    async fn status_tool_lists_and_details_runs() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let ctx = ToolContext {
            subagents: Arc::clone(&registry),
            ..ToolContext::new(std::env::temp_dir())
        };

        let out = SubagentStatusTool.execute(json!({}), &ctx).await.unwrap();
        assert!(out.content.contains("no background subagents"));

        let id = registry.spawn("worker", "investigate X\nmore detail", async {
            done("the report", 2)
        });
        wait_pending_at_most(&registry, 0).await;

        let out = SubagentStatusTool.execute(json!({}), &ctx).await.unwrap();
        assert!(!out.is_error);
        assert!(
            out.content
                .contains("#1 'worker' [completed]: investigate X"),
            "{}",
            out.content
        );

        let out = SubagentStatusTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(out.content.contains("the report"), "{}", out.content);

        let out = SubagentStatusTool
            .execute(json!({ "id": 999 }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no background subagent #999"));
    }

    #[tokio::test]
    async fn message_tool_reaches_a_running_run_only() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let ctx = ToolContext {
            subagents: Arc::clone(&registry),
            ..ToolContext::new(std::env::temp_dir())
        };
        let id = registry.spawn("worker", "slow", async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            done("never", 1)
        });

        let out = SubagentMessageTool
            .execute(
                json!({ "id": id, "message": "  check cache.rs first  " }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("'worker'"), "{}", out.content);
        let mail = registry.inbox_of(id).unwrap().take();
        assert_eq!(
            mail,
            vec![InboxMessage {
                from: "main".into(),
                text: "check cache.rs first".into()
            }]
        );

        let out = SubagentMessageTool
            .execute(json!({ "id": id, "message": "   " }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error, "an empty message is refused");

        registry.kill(id);
        let out = SubagentMessageTool
            .execute(json!({ "id": id, "message": "too late" }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("already finished"), "{}", out.content);
        assert!(
            registry.inbox_of(id).unwrap().take().is_empty(),
            "nothing is queued for a run that will never read it"
        );

        let out = SubagentMessageTool
            .execute(json!({ "id": 99, "message": "hi" }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no background subagent #99"));
    }

    #[tokio::test]
    async fn kill_tool_kills_and_reports_state() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let ctx = ToolContext {
            subagents: Arc::clone(&registry),
            ..ToolContext::new(std::env::temp_dir())
        };
        let id = registry.spawn("worker", "slow", async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            done("never", 1)
        });

        let out = SubagentKillTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("killed"), "{}", out.content);

        let out = SubagentKillTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("already finished"), "{}", out.content);

        let out = SubagentKillTool
            .execute(json!({ "id": 7 }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no background subagent #7"));
    }

    #[tokio::test]
    async fn a_run_checks_in_every_fifty_steps_until_muted() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let id = registry.spawn("worker", "long", std::future::pending());
        let check_in = registry.check_in(id).expect("registered run");

        // `step` is the one about to start, so a note is due once 50 are done.
        assert_eq!(check_in.due(1, "hi"), None);
        assert_eq!(check_in.due(50, "hi"), None);
        let note = check_in
            .due(51, "reading   the\nparser")
            .expect("due at 50 done");
        assert!(note.contains("50 steps in"), "{note}");
        assert!(note.contains("Last said: \"reading the parser\""), "{note}");
        assert!(
            note.contains(&format!("{{\"id\": {id}, \"mute\": true}}")),
            "{note}"
        );
        assert_eq!(check_in.due(52, ""), None);
        assert!(check_in.due(101, "").unwrap().contains("100 steps in"));

        // A long last message is clipped, not pasted whole into the parent.
        let long = "x".repeat(1000);
        assert!(check_in.due(151, &long).unwrap().chars().count() < 600);

        assert_eq!(registry.set_muted(Some(id), true), 1);
        assert_eq!(check_in.due(201, "hi"), None);
        assert_eq!(registry.set_muted(None, false), 1);
        assert!(check_in.due(201, "hi").is_some());
        registry.kill(id);
    }

    #[tokio::test]
    async fn the_status_tool_mutes_one_run_or_all() {
        let registry = Arc::new(SubagentTaskRegistry::new());
        let ctx = ToolContext {
            subagents: Arc::clone(&registry),
            ..ToolContext::new(std::env::temp_dir())
        };
        let a = registry.spawn("worker", "a", std::future::pending());
        let b = registry.spawn("worker", "b", std::future::pending());
        let (ca, cb) = (registry.check_in(a).unwrap(), registry.check_in(b).unwrap());

        let out = SubagentStatusTool
            .execute(json!({ "id": a, "mute": true }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains(&format!("check-ins from #{a} muted")),
            "{}",
            out.content
        );
        assert!(ca.due(51, "").is_none());
        assert!(cb.due(51, "").is_some());

        let out = SubagentStatusTool
            .execute(json!({ "mute": true }), &ctx)
            .await
            .unwrap();
        assert!(
            out.content.contains("muted for 2 run(s)"),
            "{}",
            out.content
        );
        assert!(cb.due(51, "").is_none());

        let out = SubagentStatusTool
            .execute(json!({ "id": 99, "mute": true }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        registry.kill(a);
        registry.kill(b);
    }
}

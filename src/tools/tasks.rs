//! Background task registry, shared across tool calls via
//! [`ToolContext`](super::ToolContext), plus the `task_output` and
//! `task_kill` tools.
//!
//! The `execute` tool with `run_in_background: true` spawns a detached child
//! and registers it here. A monitor task
//! captures stdout/stderr into a tail-capped buffer and records the exit. The
//! task belongs to the session: it has no time limit of its own and is
//! killed when the session ends. The agent loop calls
//! [`TaskRegistry::drain_completed`] at the top of every step to notify the
//! model of finished tasks exactly once. Surfaces poll [`TaskRegistry::output`]
//! for a live tail (the bash rail pane).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::oneshot;

use super::{Tool, ToolAccess, ToolContext, ToolError, ToolOutput, parse_args};

/// Cap on the output buffered per task; the tail is kept when exceeded.
pub const OUTPUT_CAP_BYTES: usize = 200 * 1024;

/// Output tail included in finished-task notifications to the model.
pub const NOTIFY_TAIL_BYTES: usize = 2 * 1024;

/// Default output tail returned by `task_output` when `tail_bytes` is unset.
const DEFAULT_TAIL_BYTES: usize = 20_000;

/// Largest tail `task_output` returns (stays inside the global tool-output
/// cap together with the status header).
const MAX_TAIL_BYTES: usize = 28_000;

/// Lifecycle state of one background task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    /// Exited with the given code (`-1` when terminated by a signal).
    Done(i32),
    /// Terminated on request (`task_kill`, `kill_all`).
    Killed,
    /// Killed at its own time limit (a `Monitor`'s `timeout_ms`).
    TimedOut,
}

impl TaskStatus {
    /// Whether the task is no longer running.
    pub fn is_finished(self) -> bool {
        !matches!(self, TaskStatus::Running)
    }

    /// Short human description: `running`, `exit 0`, `killed`, `timed out`.
    pub fn describe(self) -> String {
        match self {
            TaskStatus::Running => "running".to_string(),
            TaskStatus::Done(code) => format!("exit {code}"),
            TaskStatus::Killed => "killed".to_string(),
            TaskStatus::TimedOut => "timed out".to_string(),
        }
    }
}

/// Snapshot of one background command and its state.
#[derive(Debug, Clone)]
pub struct Task {
    pub id: u32,
    pub command: String,
    pub status: TaskStatus,
    /// When the task was registered (for elapsed clocks on the rail).
    pub started: Instant,
    /// When the task finished, if it has.
    pub finished: Option<Instant>,
}

/// A finished task as returned by [`TaskRegistry::drain_completed`],
/// reported to the model exactly once.
#[derive(Debug, Clone)]
pub struct FinishedTask {
    pub id: u32,
    pub command: String,
    pub status: TaskStatus,
    /// Last [`NOTIFY_TAIL_BYTES`] of combined stdout/stderr.
    pub tail: String,
}

/// Byte buffer that keeps only the most recent `cap` bytes.
#[derive(Debug)]
struct TailBuffer {
    buf: Vec<u8>,
    cap: usize,
    truncated: bool,
}

impl TailBuffer {
    fn with_cap(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            cap,
            truncated: false,
        }
    }

    fn append(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        if self.buf.len() > self.cap {
            let excess = self.buf.len() - self.cap;
            self.buf.drain(..excess);
            self.truncated = true;
        }
    }

    /// Last `bytes` of the buffer, lossily decoded.
    fn tail(&self, bytes: usize) -> String {
        let start = self.buf.len().saturating_sub(bytes);
        String::from_utf8_lossy(&self.buf[start..]).into_owned()
    }
}

/// Internal per-task state (snapshot exposed as [`Task`]).
#[derive(Debug)]
struct TaskEntry {
    command: String,
    status: TaskStatus,
    output: TailBuffer,
    /// Already returned by [`TaskRegistry::drain_completed`].
    reported: bool,
    /// Signals the monitor to kill the child. Consumed on first kill.
    kill: Option<oneshot::Sender<()>>,
    /// The child's process group, until the child is reaped.
    pid: Option<u32>,
    started: Instant,
    finished: Option<Instant>,
    /// Present when the task is a `Monitor`: its stdout lines are events.
    monitor: Option<MonitorState>,
}

/// Most lines of one monitor reported at once; the rest of a burst is counted.
pub const MONITOR_BATCH_LINES: usize = 100;

/// A monitor that has produced this many events is stopped. A watch that
/// matches this often is not selective enough to be worth the context.
pub const MONITOR_MAX_EVENTS: usize = 5000;

/// Event bookkeeping for a `Monitor` task.
#[derive(Debug, Default)]
struct MonitorState {
    description: String,
    /// Bytes of an unfinished line.
    partial: Vec<u8>,
    /// Complete lines not yet reported.
    pending: Vec<String>,
    /// Lines dropped from `pending` since the last report.
    dropped: usize,
    /// Lines seen over the monitor's life.
    total: usize,
}

/// New output lines of one monitor, returned once by
/// [`TaskRegistry::drain_monitor_events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorBatch {
    pub id: u32,
    pub description: String,
    pub lines: Vec<String>,
    /// Lines beyond [`MONITOR_BATCH_LINES`] that were counted and dropped.
    pub dropped: usize,
    /// The monitor was stopped for producing [`MONITOR_MAX_EVENTS`] lines.
    pub flooded: bool,
}

impl TaskEntry {
    fn snapshot(&self, id: u32) -> Task {
        Task {
            id,
            command: self.command.clone(),
            status: self.status,
            started: self.started,
            finished: self.finished,
        }
    }
}

/// Session-wide registry of background tasks.
#[derive(Debug, Default)]
pub struct TaskRegistry {
    tasks: Mutex<HashMap<u32, TaskEntry>>,
    next_id: AtomicU32,
    /// Woken when a task starts or finishes, or a monitor prints a line.
    changed: tokio::sync::Notify,
}

impl TaskRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u32, TaskEntry>> {
        self.tasks.lock().expect("task registry lock poisoned")
    }

    /// Register a new running task and return its id (1-based).
    pub fn add(&self, command: impl Into<String>) -> u32 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.lock().insert(
            id,
            TaskEntry {
                command: command.into(),
                status: TaskStatus::Running,
                output: TailBuffer::with_cap(OUTPUT_CAP_BYTES),
                reported: false,
                kill: None,
                pid: None,
                started: Instant::now(),
                finished: None,
                monitor: None,
            },
        );
        self.changed.notify_waiters();
        id
    }

    /// Register and start a `Monitor`: like [`spawn_with_timeout`](Self::spawn_with_timeout),
    /// except that every complete line the child writes to stdout is also an
    /// event for [`drain_monitor_events`](Self::drain_monitor_events). Stderr
    /// goes to the output buffer only, as in Claude Code.
    pub fn spawn_monitor(
        self: &Arc<Self>,
        description: &str,
        command_line: &str,
        mut child: tokio::process::Child,
        timeout: Duration,
    ) -> u32 {
        let id = self.add(command_line);
        if let Some(entry) = self.lock().get_mut(&id) {
            entry.monitor = Some(MonitorState {
                description: description.to_string(),
                ..MonitorState::default()
            });
        }
        let readers = vec![
            tokio::spawn(read_monitor(Arc::clone(self), id, child.stdout.take())),
            tokio::spawn(read_into(Arc::clone(self), id, child.stderr.take())),
        ];
        self.attach(id, child, readers, Some(timeout));
        id
    }

    /// Feed stdout bytes of a monitor: the output buffer gets them, and each
    /// completed line becomes a pending event.
    fn push_monitor_bytes(&self, id: u32, data: &[u8]) {
        let flood = {
            let mut tasks = self.lock();
            let Some(entry) = tasks.get_mut(&id) else {
                return;
            };
            entry.output.append(data);
            let Some(monitor) = entry.monitor.as_mut() else {
                return;
            };
            monitor.partial.extend_from_slice(data);
            while let Some(end) = monitor.partial.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = monitor.partial.drain(..=end).collect();
                let text = String::from_utf8_lossy(&line).trim_end().to_string();
                monitor.total += 1;
                if monitor.pending.len() < MONITOR_BATCH_LINES {
                    monitor.pending.push(text);
                } else {
                    monitor.dropped += 1;
                }
            }
            monitor.total >= MONITOR_MAX_EVENTS
        };
        self.changed.notify_waiters();
        if flood {
            self.kill(id);
        }
    }

    /// Lines every monitor wrote since the last call, each reported once. A
    /// line still being written (no newline yet) waits for its end, or for
    /// the monitor to exit, which flushes it.
    pub fn drain_monitor_events(&self) -> Vec<MonitorBatch> {
        let mut batches: Vec<MonitorBatch> = Vec::new();
        for (id, entry) in self.lock().iter_mut() {
            let finished = entry.status.is_finished();
            let Some(monitor) = entry.monitor.as_mut() else {
                continue;
            };
            if finished && !monitor.partial.is_empty() {
                let text = String::from_utf8_lossy(&monitor.partial)
                    .trim_end()
                    .to_string();
                monitor.partial.clear();
                monitor.total += 1;
                monitor.pending.push(text);
            }
            if monitor.pending.is_empty() && monitor.dropped == 0 {
                continue;
            }
            batches.push(MonitorBatch {
                id: *id,
                description: monitor.description.clone(),
                lines: std::mem::take(&mut monitor.pending),
                dropped: std::mem::take(&mut monitor.dropped),
                flooded: monitor.total >= MONITOR_MAX_EVENTS,
            });
        }
        batches.sort_unstable_by_key(|batch| batch.id);
        batches
    }

    /// Take ownership of an already-spawned child: register it, capture its
    /// stdout/stderr into the tail buffer, and record the exit. Returns the
    /// task id.
    pub fn spawn(self: &Arc<Self>, command_line: &str, child: tokio::process::Child) -> u32 {
        self.spawn_with_timeout(command_line, child, None)
    }

    /// [`spawn`](Self::spawn), killed after `timeout` when one is given.
    pub fn spawn_with_timeout(
        self: &Arc<Self>,
        command_line: &str,
        mut child: tokio::process::Child,
        timeout: Option<Duration>,
    ) -> u32 {
        let id = self.add(command_line);
        let readers = vec![
            tokio::spawn(read_into(Arc::clone(self), id, child.stdout.take())),
            tokio::spawn(read_into(Arc::clone(self), id, child.stderr.take())),
        ];
        self.attach(id, child, readers, timeout);
        id
    }

    /// Put an already-registered id in charge of a running child: install its
    /// kill handle, enforce `timeout` if there is one, and record the exit
    /// once `readers` have drained.
    ///
    /// [`spawn_with_timeout`](Self::spawn_with_timeout) is this plus the two
    /// readers it takes off the child itself. The split exists for the
    /// *handover* case: `execute` runs a foreground command with its own
    /// capture already attached to those pipes, and when the command outlives
    /// its foreground budget the child is handed here rather than killed (see
    /// [`crate::tools::shell::run_command`]). Its readers cannot be recreated,
    /// the pipe handles moved into them when the command started, so they come
    /// along as `readers`, already re-aimed at this task's buffer, and this
    /// function never touches `child.stdout`/`child.stderr`.
    ///
    /// The caller owns the seeding: [`add`](Self::add) for the id, then
    /// [`append_output`](Self::append_output) for whatever the command said
    /// before the handover, then this. Doing it in that order is what makes
    /// `task_output` show the whole command rather than the tail after the
    /// switch.
    pub fn attach(
        self: &Arc<Self>,
        id: u32,
        mut child: tokio::process::Child,
        readers: Vec<tokio::task::JoinHandle<()>>,
        timeout: Option<Duration>,
    ) {
        let (kill_tx, mut kill_rx) = oneshot::channel::<()>();
        if let Some(entry) = self.lock().get_mut(&id) {
            entry.kill = Some(kill_tx);
            entry.pid = child.id();
        }

        let reaper = crate::platform::process::Reaper::watch(child.id());
        let registry = Arc::clone(self);
        tokio::spawn(async move {
            // Wait for exit, kill request, or timeout. The wait future is
            // pinned in an inner scope so `child` is free again for `kill`.
            let waited = {
                let wait = async {
                    match timeout {
                        Some(limit) => tokio::time::timeout(limit, child.wait()).await,
                        None => Ok(child.wait().await),
                    }
                };
                tokio::pin!(wait);
                tokio::select! {
                    // a kill already asked for is what ended it
                    biased;
                    _ = &mut kill_rx => None,
                    res = &mut wait => Some(res),
                }
            };
            let status = match waited {
                // Kill requested (task_kill / kill_all).
                None => {
                    kill_tree(&mut child).await;
                    TaskStatus::Killed
                }
                Some(Ok(Ok(exit))) => TaskStatus::Done(exit.code().unwrap_or(-1)),
                Some(Ok(Err(err))) => {
                    tracing::warn!("waiting on background task #{id} failed: {err}");
                    TaskStatus::Done(-1)
                }
                // Timeout elapsed.
                Some(Err(_)) => {
                    kill_tree(&mut child).await;
                    TaskStatus::TimedOut
                }
            };
            // Ended: what it left running is left alone, and its pid can be
            // another process's from here on.
            drop(reaper);
            if let Some(entry) = registry.lock().get_mut(&id) {
                entry.pid = None;
            }
            // Let the readers capture whatever output is still buffered
            // before the task becomes drainable.
            for reader in readers {
                let _ = reader.await;
            }
            registry.finish(id, status);
        });
    }

    /// Register a running task with no process behind it (a workflow run). The
    /// receiver fires when [`kill`](Self::kill) or [`kill_all`](Self::kill_all)
    /// is called on it; the owner stops its work and calls
    /// [`finish_virtual`](Self::finish_virtual).
    pub fn add_virtual(&self, command: impl Into<String>) -> (u32, oneshot::Receiver<()>) {
        let id = self.add(command);
        let (kill_tx, kill_rx) = oneshot::channel();
        if let Some(entry) = self.lock().get_mut(&id) {
            entry.kill = Some(kill_tx);
        }
        (id, kill_rx)
    }

    /// Record how a [`add_virtual`](Self::add_virtual) task ended.
    pub fn finish_virtual(&self, id: u32, status: TaskStatus) {
        self.finish(id, status);
    }

    /// Record the final status of a task and drop its kill handle.
    fn finish(&self, id: u32, status: TaskStatus) {
        if let Some(entry) = self.lock().get_mut(&id) {
            if entry.status == TaskStatus::Running {
                entry.status = status;
                entry.finished = Some(Instant::now());
            }
            entry.kill = None;
        }
        self.changed.notify_waiters();
    }

    /// Resolves once task `id` is no longer running, at once when it is not.
    pub async fn wait(&self, id: u32) {
        loop {
            let changed = self.changed();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.status(id) != Some(TaskStatus::Running) {
                return;
            }
            changed.await;
        }
    }

    /// A future that resolves at the next start, finish or monitor line. Enable it
    /// before checking what to wait for, or a change in between is missed.
    pub fn changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.changed.notified()
    }

    /// Whether a task is still running.
    pub fn any_running(&self) -> bool {
        self.lock()
            .values()
            .any(|entry| entry.status == TaskStatus::Running)
    }

    /// Whether a finish or a monitor line is waiting for
    /// [`drain_completed`](Self::drain_completed) or
    /// [`drain_monitor_events`](Self::drain_monitor_events).
    pub fn has_news(&self) -> bool {
        self.lock().values().any(|entry| {
            (entry.status.is_finished() && !entry.reported)
                || entry
                    .monitor
                    .as_ref()
                    .is_some_and(|monitor| !monitor.pending.is_empty() || monitor.dropped > 0)
        })
    }

    /// Append captured output to a task's tail buffer.
    pub fn append_output(&self, id: u32, data: &[u8]) {
        if let Some(entry) = self.lock().get_mut(&id) {
            entry.output.append(data);
        }
    }

    /// Snapshot of all tasks, ordered by id.
    pub fn list(&self) -> Vec<Task> {
        let mut tasks: Vec<Task> = self
            .lock()
            .iter()
            .map(|(id, entry)| entry.snapshot(*id))
            .collect();
        tasks.sort_unstable_by_key(|task| task.id);
        tasks
    }

    /// Status of one task, if it exists.
    pub fn status(&self, id: u32) -> Option<TaskStatus> {
        self.lock().get(&id).map(|entry| entry.status)
    }

    /// Snapshot plus the last `tail_bytes` of buffered output of one task.
    pub fn output(&self, id: u32, tail_bytes: usize) -> Option<(Task, String)> {
        self.lock()
            .get(&id)
            .map(|entry| (entry.snapshot(id), entry.output.tail(tail_bytes)))
    }

    /// Request termination of a running task. Returns false when the task is
    /// unknown or already finished (or a kill is already in flight).
    pub fn kill(&self, id: u32) -> bool {
        let sender = self.lock().get_mut(&id).and_then(|entry| entry.kill.take());
        match sender {
            Some(sender) => sender.send(()).is_ok(),
            None => false,
        }
    }

    /// Kill every running task (agent shutdown). The children also carry
    /// `kill_on_drop`, this makes the teardown explicit and immediate.
    pub fn kill_all(&self) {
        let running: Vec<(oneshot::Sender<()>, Option<u32>)> = self
            .lock()
            .values_mut()
            .filter_map(|entry| Some((entry.kill.take()?, entry.pid)))
            .collect();
        for (sender, pid) in running {
            let _ = sender.send(());
            // Signalled here too: the monitor may never run again, when this is
            // the last thing before the process exits.
            if let Some(pid) = pid {
                crate::platform::process::kill_tree(pid);
            }
        }
    }

    /// [`kill_all`](Self::kill_all), then wait until every task has been
    /// reaped or `grace` runs out. The kill itself runs on each task's
    /// monitor, so a caller about to exit the process has to wait for it.
    pub async fn stop_all(&self, grace: Duration) {
        self.kill_all();
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline
            && self
                .lock()
                .values()
                .any(|entry| entry.status == TaskStatus::Running)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Count a finished task as reported: the model read its end through
    /// `task_output`, so no finish note follows.
    pub fn mark_reported(&self, id: u32) {
        if let Some(entry) = self.lock().get_mut(&id)
            && entry.status.is_finished()
        {
            entry.reported = true;
        }
    }

    /// Finished tasks not yet reported, each returned exactly once, ordered
    /// by id. The tail carries the last [`NOTIFY_TAIL_BYTES`] of output.
    pub fn drain_completed(&self) -> Vec<FinishedTask> {
        self.drain_completed_if(|_| true)
    }

    /// [`drain_completed`](Self::drain_completed), taking only the tasks whose status
    /// `take` accepts.
    pub fn drain_completed_if(&self, take: impl Fn(TaskStatus) -> bool) -> Vec<FinishedTask> {
        let mut finished: Vec<FinishedTask> = self
            .lock()
            .iter_mut()
            .filter(|(_, entry)| {
                entry.status.is_finished() && !entry.reported && take(entry.status)
            })
            .map(|(id, entry)| {
                entry.reported = true;
                FinishedTask {
                    id: *id,
                    command: entry.command.clone(),
                    status: entry.status,
                    tail: entry.output.tail(NOTIFY_TAIL_BYTES),
                }
            })
            .collect();
        finished.sort_unstable_by_key(|task| task.id);
        finished
    }
}

/// Kill a background task's whole process tree and reap the child.
///
/// Background children are spawned as their own process-group leaders, so the
/// SIGKILL goes to everything below it: the shell may fork the command rather than
/// exec it (dash does), and killing only the shell would leave a grandchild
/// running, holding the output pipes open, which blocks the monitor until the
/// orphan exits.
async fn kill_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        crate::platform::process::kill_tree(pid);
    }
    let _ = child.start_kill();
    // Reaped by polling rather than `wait`: off Linux, `wait` needs a SIGCHLD
    // wakeup, and on macOS one went missing and left the task running over a
    // zombie. SIGKILL cannot be refused, so this ends quickly.
    for _ in 0..200 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Stream a monitor's stdout into its tail buffer and its event queue.
async fn read_monitor(
    registry: Arc<TaskRegistry>,
    id: u32,
    stream: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
) {
    let Some(mut stream) = stream else { return };
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => registry.push_monitor_bytes(id, &buf[..n]),
        }
    }
}

/// Stream a child's stdout or stderr into the task's tail buffer.
async fn read_into(
    registry: Arc<TaskRegistry>,
    id: u32,
    stream: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
) {
    let Some(mut stream) = stream else { return };
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => registry.append_output(id, &buf[..n]),
        }
    }
}

/// Longest a `task_output` call will block waiting for a task to finish.
/// Matches the `execute` ceiling: this is the same "wait for a command" the
/// foreground path caps there, just asked after the fact.
const MAX_WAIT: Duration = Duration::from_secs(600);

/// Arguments for [`TaskOutputTool`].
#[derive(Debug, Deserialize)]
struct TaskOutputArgs {
    id: u32,
    /// How many bytes of the output tail to return (default 20000).
    #[serde(default)]
    tail_bytes: Option<usize>,
    /// Block up to this many seconds for the task to finish before answering
    /// (default 0: answer with whatever it has right now).
    #[serde(default)]
    wait_secs: Option<u64>,
    /// Block until the task has finished, up to [`MAX_WAIT`].
    #[serde(default)]
    wait: bool,
}

/// `task_output`, buffered output and status of a background task.
pub struct TaskOutputTool;

#[async_trait]
impl Tool for TaskOutputTool {
    fn name(&self) -> &str {
        "task_output"
    }

    fn description(&self) -> &str {
        "Return the status and the tail of stdout and stderr of a background task: \
         one started with execute run_in_background, or one execute moved to the \
         background when it outran its foreground wait. Pass wait: true to block until \
         it has finished instead of sleeping and checking again."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Background task id" },
                "tail_bytes": { "type": "integer", "description": "How many bytes of the output tail to return (default 20000)" },
                "wait": { "type": "boolean", "description": "Block until finished, up to 10 minutes; returns early if the user writes" },
                "wait_secs": { "type": "integer", "description": "A positive limit also caps wait:true (max 600 seconds)" }
            },
            "required": ["id"]
        })
    }

    fn access(&self) -> ToolAccess {
        ToolAccess::ReadOnly
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let args: TaskOutputArgs = parse_args(self.name(), args)?;
        let tail_bytes = args
            .tail_bytes
            .unwrap_or(DEFAULT_TAIL_BYTES)
            .min(MAX_TAIL_BYTES);
        if ctx.tasks.status(args.id).is_none() {
            return Ok(ToolOutput::error(format!(
                "no background task #{}",
                args.id
            )));
        }

        // The deliberate wait. `execute` hands a long command over rather than
        // killing it, which is right when the turn has something else to do
        // and wrong when it does not, this is how the model says it does not,
        // without re-running the command under a bigger budget. Cancellation
        // is observed here for the same reason `execute` observes it: the run
        // loop only checks between tool calls, which is too late for a call
        // that is deliberately parked.
        let limit = match args.wait_secs {
            Some(secs) if secs > 0 => Some(Duration::from_secs(secs).min(MAX_WAIT)),
            _ if args.wait => Some(MAX_WAIT),
            _ => None,
        }
        .map(crate::llm::warm::cap);
        let mut stopped = false;
        if let Some(limit) = limit {
            tokio::select! {
                () = ctx.tasks.wait(args.id) => {}
                () = ctx.inbox.user_wrote() => {}
                () = crate::agent::cancelled(ctx.cancel.as_ref()) => stopped = true,
                () = tokio::time::sleep(limit) => {}
            }
        }

        let Some((task, output)) = ctx.tasks.output(args.id, tail_bytes) else {
            return Ok(ToolOutput::error(format!(
                "no background task #{}",
                args.id
            )));
        };
        // The model wrote the command and has it above; only the id and the
        // state are news. Seeing a finished task here is seeing its end, so
        // the finish note that would repeat this tail is dropped.
        if task.status.is_finished() {
            ctx.tasks.mark_reported(task.id);
        }
        let mut content = format!("Background task #{} [{}]", task.id, task.status.describe());
        if output.trim().is_empty() {
            content.push_str("\n(no output)");
        } else {
            content.push('\n');
            content.push_str(output.trim_end());
        }
        // the wait was stopped, not the task, and the call did not do what was asked of it
        if stopped && !task.status.is_finished() {
            // the line the interfaces know a stopped call by
            content.push_str("\ninterrupted by the user before it finished");
            return Ok(ToolOutput::error(content));
        }
        Ok(ToolOutput::ok(content))
    }
}

/// Arguments for [`TaskKillTool`].
#[derive(Debug, Deserialize)]
struct TaskKillArgs {
    id: u32,
}

/// `task_kill`, terminate a running background task.
pub struct TaskKillTool;

#[async_trait]
impl Tool for TaskKillTool {
    fn name(&self) -> &str {
        "task_kill"
    }

    fn description(&self) -> &str {
        if crate::platform::shell::language() != crate::platform::shell::Language::Posix {
            return "Kill a running background task started with execute run_in_background.";
        }
        "Kill a running background task started with execute run_in_background. \
         Agent-managed jobs only — long-lived services should use `nohup ... &`, \
         not run_in_background."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "description": "Background task id" }
            },
            "required": ["id"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let args: TaskKillArgs = parse_args(self.name(), args)?;
        if ctx.tasks.kill(args.id) {
            return Ok(ToolOutput::ok(format!(
                "kill signal sent to background task #{}",
                args.id
            )));
        }
        Ok(match ctx.tasks.status(args.id) {
            None => ToolOutput::error(format!("no background task #{}", args.id)),
            Some(status) if status.is_finished() => ToolOutput::error(format!(
                "background task #{} already finished ({})",
                args.id,
                status.describe()
            )),
            Some(_) => ToolOutput::error(format!(
                "background task #{} is already being killed",
                args.id
            )),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use super::*;
    use crate::platform::process::ProcessGroupExt;

    /// Spawn `script` through the platform shell with piped stdio, ready for
    /// the registry: the same configuration as the `execute` tool's background
    /// branch, including the own process group that `kill_tree` targets.
    fn spawn_sh(script: &str) -> tokio::process::Child {
        let mut command = crate::platform::shell::tokio_command(script);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .own_process_group();
        command.spawn().expect("spawn test child")
    }

    /// Poll until task `id` is finished (10s deadline).
    async fn wait_finished(registry: &TaskRegistry, id: u32) -> TaskStatus {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let status = registry.status(id).expect("task exists");
            if status.is_finished() {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "task #{id} did not finish in time"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn ctx_with(registry: &Arc<TaskRegistry>) -> ToolContext {
        ToolContext {
            tasks: Arc::clone(registry),
            ..ToolContext::new(std::env::temp_dir())
        }
    }

    #[test]
    fn add_assigns_sequential_ids_and_list_is_ordered() {
        let registry = TaskRegistry::new();
        assert!(registry.list().is_empty());

        let first = registry.add("cargo build");
        let second = registry.add("cargo test");
        assert_eq!(first, 1);
        assert_eq!(second, 2);

        let tasks = registry.list();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, 1);
        assert_eq!(tasks[0].command, "cargo build");
        assert_eq!(tasks[0].status, TaskStatus::Running);
        assert_eq!(tasks[1].id, 2);
    }

    #[test]
    fn tail_buffer_keeps_the_tail_when_over_cap() {
        let mut buffer = TailBuffer::with_cap(10);
        buffer.append(b"0123456789");
        assert!(!buffer.truncated);
        assert_eq!(buffer.tail(100), "0123456789");

        buffer.append(b"abcdef");
        assert!(buffer.truncated);
        assert_eq!(buffer.buf.len(), 10);
        assert_eq!(buffer.tail(100), "6789abcdef");
        assert_eq!(buffer.tail(4), "cdef", "tail respects the byte count");

        // One oversized append keeps only the newest cap bytes.
        let mut buffer = TailBuffer::with_cap(4);
        buffer.append(b"abcdefgh");
        assert_eq!(buffer.tail(100), "efgh");
        assert!(buffer.truncated);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_records_exit_and_output_and_drains_exactly_once() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("echo demo", spawn_sh("echo out; echo err >&2; exit 3"));
        assert_eq!(id, 1);

        let status = wait_finished(&registry, id).await;
        assert_eq!(status, TaskStatus::Done(3));
        assert_eq!(status.describe(), "exit 3");

        let drained = registry.drain_completed();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].id, 1);
        assert_eq!(drained[0].command, "echo demo");
        assert_eq!(drained[0].status, TaskStatus::Done(3));
        assert!(drained[0].tail.contains("out"), "{}", drained[0].tail);
        assert!(drained[0].tail.contains("err"), "{}", drained[0].tail);

        assert!(
            registry.drain_completed().is_empty(),
            "finished tasks are reported exactly once"
        );
    }

    #[tokio::test]
    async fn drain_skips_running_tasks() {
        let registry = Arc::new(TaskRegistry::new());
        let quick = registry.spawn("quick", spawn_sh("echo hi"));
        let slow = registry.spawn("slow", spawn_sh("sleep 30"));
        wait_finished(&registry, quick).await;

        let drained = registry.drain_completed();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].id, quick);
        assert_eq!(registry.status(slow), Some(TaskStatus::Running));

        registry.kill_all();
        wait_finished(&registry, slow).await;
    }

    #[tokio::test]
    async fn kill_terminates_a_running_task() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("sleep", spawn_sh("sleep 30"));
        assert!(registry.kill(id));
        let status = wait_finished(&registry, id).await;
        assert_eq!(status, TaskStatus::Killed);
        assert!(!registry.kill(id), "kill of a finished task reports false");
        assert!(!registry.kill(999), "kill of an unknown id reports false");
    }

    #[tokio::test]
    async fn kill_all_terminates_every_running_task() {
        let registry = Arc::new(TaskRegistry::new());
        let a = registry.spawn("a", spawn_sh("sleep 30"));
        let b = registry.spawn("b", spawn_sh("sleep 30"));
        registry.kill_all();
        assert_eq!(wait_finished(&registry, a).await, TaskStatus::Killed);
        assert_eq!(wait_finished(&registry, b).await, TaskStatus::Killed);
    }

    #[tokio::test]
    async fn timeout_kills_the_task_and_marks_it_timed_out() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn_with_timeout(
            "sleep",
            spawn_sh("sleep 30"),
            Some(Duration::from_millis(50)),
        );
        let status = wait_finished(&registry, id).await;
        assert_eq!(status, TaskStatus::TimedOut);
        assert_eq!(status.describe(), "timed out");
        let drained = registry.drain_completed();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].status, TaskStatus::TimedOut);
    }

    /// The override on the other side of the handover. `execute` gives the
    /// turn back after a short budget, which is right when there is something
    /// else to do and wrong when there is not, `wait_secs` is how the model
    /// says there is not, without re-running the command under a bigger
    /// number and paying for the first attempt twice.
    #[tokio::test]
    async fn task_output_can_wait_for_the_task_to_finish() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("sleep", spawn_sh("sleep 1; echo landed"));
        let ctx = ctx_with(&registry);

        // Without the wait it answers with what it has, which is "running".
        let now = TaskOutputTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(now.content.contains("[running]"), "{}", now.content);

        let waited = TaskOutputTool
            .execute(json!({ "id": id, "wait_secs": 30 }), &ctx)
            .await
            .unwrap();
        assert!(waited.content.contains("[exit 0]"), "{}", waited.content);
        assert!(waited.content.contains("landed"), "{}", waited.content);
    }

    #[tokio::test]
    async fn a_wait_the_user_stops_reads_as_stopped() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("sleep", spawn_sh("sleep 30"));
        let mut ctx = ctx_with(&registry);
        let cancel = crate::agent::CancelHandle::default();
        cancel.cancel();
        ctx.cancel = Some(cancel);
        let out = TaskOutputTool
            .execute(json!({ "id": id, "wait": true }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error, "{}", out.content);
        assert!(out.content.contains("[running]"), "{}", out.content);
        assert!(
            out.content
                .ends_with("\ninterrupted by the user before it finished"),
            "{}",
            out.content
        );
        registry.kill_all();
    }

    /// `wait: true` is the same wait `subagent_status` has: block until the
    /// task is over instead of guessing a number of seconds and asking again.
    #[tokio::test]
    async fn task_output_wait_blocks_until_the_task_ends() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("sleep", spawn_sh("sleep 1; echo landed"));
        let ctx = ctx_with(&registry);
        let out = TaskOutputTool
            .execute(json!({ "id": id, "wait": true }), &ctx)
            .await
            .unwrap();
        assert!(out.content.contains("[exit 0]"), "{}", out.content);
        assert!(out.content.contains("landed"), "{}", out.content);
        assert!(
            !out.content.contains("sleep 1"),
            "the command is not echoed back: {}",
            out.content
        );
        assert!(
            registry.drain_completed().is_empty(),
            "a finish the model waited for is not announced again"
        );
    }

    /// A build past half an hour is the run's to wait for, not a timer's to
    /// kill: a 33 minute suite was killed at 30 and the model restarted it
    /// detached, where it outlived the run.
    #[tokio::test(start_paused = true)]
    async fn a_background_task_has_no_time_limit() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("suite", spawn_sh("sleep 1; echo passed"));
        // Let the task's watcher start its clock, then move the clock on.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(3 * 60 * 60)).await;
        assert_eq!(wait_finished(&registry, id).await, TaskStatus::Done(0));
    }

    /// A wait that runs out reports the task as it stands rather than failing:
    /// "still running" is an answer, and the task is still there to ask again.
    #[tokio::test]
    async fn a_wait_that_expires_reports_the_task_still_running() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("sleep", spawn_sh("sleep 30"));
        let ctx = ctx_with(&registry);

        let out = TaskOutputTool
            .execute(json!({ "id": id, "wait": true, "wait_secs": 1 }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("[running]"), "{}", out.content);
        registry.kill_all();
    }

    #[tokio::test]
    async fn task_output_tool_returns_status_and_tail() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("echo", spawn_sh("printf 'abcdefgh'"));
        wait_finished(&registry, id).await;
        let ctx = ctx_with(&registry);

        let out = TaskOutputTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("[exit 0]"), "{}", out.content);
        assert!(out.content.contains("abcdefgh"), "{}", out.content);

        // tail_bytes limits the returned output.
        let out = TaskOutputTool
            .execute(json!({ "id": id, "tail_bytes": 4 }), &ctx)
            .await
            .unwrap();
        assert!(out.content.contains("efgh"), "{}", out.content);
        assert!(!out.content.contains("abcd"), "{}", out.content);

        // Unknown ids are tool-level errors.
        let out = TaskOutputTool
            .execute(json!({ "id": 999 }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no background task #999"));
    }

    #[tokio::test]
    async fn task_kill_tool_kills_and_reports_state() {
        let registry = Arc::new(TaskRegistry::new());
        let id = registry.spawn("sleep", spawn_sh("sleep 30"));
        let ctx = ctx_with(&registry);

        let out = TaskKillTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("kill signal sent"), "{}", out.content);
        wait_finished(&registry, id).await;

        let out = TaskKillTool
            .execute(json!({ "id": id }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("already finished"), "{}", out.content);

        let out = TaskKillTool
            .execute(json!({ "id": 7 }), &ctx)
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("no background task #7"));
    }
}

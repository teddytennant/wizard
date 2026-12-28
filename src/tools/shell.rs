//! Native `execute` tool: run shell commands with a timeout.
//!
//! Security note (see `docs/architecture.md`): this is real shell access and
//! cannot be confined to the working directory.
//!
//! # Two ways to run a command, and why there are two
//!
//! [`run_command`] is the path every command in this codebase has always taken:
//! `/dev/null` on fd 0, both output streams read into buffers, one
//! [`tokio::time::timeout`] around [`Child::wait`](tokio::process::Child::wait),
//! and a [`CommandResult`] handed back when it is over. It is a handful of
//! polls for a command that echoes a word and exits, and that is the
//! overwhelmingly common case, the git tools, `search_files`, scripted tools
//! and every subagent's shell run through it unchanged.
//!
//! [`run_command_interactive`] is what `execute` uses when, and only when, the
//! surface has declared [`ConsoleAccess::Interactive`]: a human is watching and
//! can answer a question. It differs in exactly three ways, each of which is
//! one half of the bug it fixes:
//!
//! 1. **fd 0 is a pipe this process holds open**, rather than `/dev/null`. An
//!    installer asking `Do you want to continue? [Y/n]` blocks on a `read`
//!    that somebody can satisfy, instead of reading EOF and aborting or spinning.
//! 2. **Output is announced as it arrives**
//!    ([`AgentEvent::ConsoleOutput`]), not when the process exits. A prompt
//!    nobody can see is a prompt nobody can answer, which is why fixing only
//!    the first half would have fixed nothing.
//! 3. **The timeout is a budget of *unattended* time.** See
//!    [`run_command_interactive`] for the rule; the short version is that a
//!    command sitting on a question with a human in front of it is not hung,
//!    and killing it because the human went to get coffee is the same bug in a
//!    different costume.
//!
//! What the child sees on fd 0 is a **pipe**, not a pty. `isatty(0)` answers
//! `false` (`/dev/null` is not a terminal either), so nothing that branches
//! on it (colour, line buffering, progress bars, pagers) changes behaviour.
//! The cost of that choice is
//! written down in `docs/interactive-commands.md`: a program that deliberately
//! bypasses its own stdin and opens `/dev/tty` (`sudo`'s password prompt,
//! `ssh`'s host-key confirmation) is not reachable this way.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use super::{ConsoleAccess, Tool, ToolContext, ToolError, ToolOutput, parse_args};
use crate::agent::{AgentEvent, ConsoleGate, ConsoleInput};
use crate::platform::process::{ProcessGroupExt, Reaper};
use crate::platform::shell;

pub use crate::config::DEFAULT_FOREGROUND_SECS;

/// Default budget for a command whose caller names none.
///
/// Not used by `execute`: that one takes
/// [`ShellConfig::timeout_secs`](crate::config::ShellConfig) and hands the
/// command over at the end of it. What is left are the scripted-tool and Lua
/// paths, where the end of the budget is still a kill, so the number still
/// has to cover the longest run anybody legitimately makes.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// Hard upper bound a model-supplied timeout is clamped to.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(600);

/// What a shell reports for a command killed by SIGPIPE.
///
/// Normal at the head of a pipeline: `find . | head -20` kills `find` as soon
/// as `head` has its 20 lines and stops reading. Under `pipefail` that 141
/// becomes the pipeline's status, so it has to be told apart from a failure.
const SIGPIPE_STATUS: i32 = 128 + 13;

/// How long to keep draining the output pipes after the child exited (or was
/// killed). Bounds a stray descendant holding a pipe open.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// The same for a command that was killed with everything it started: whoever
/// still holds a pipe left its group on purpose and will not close it. Well under
/// the turn's own grace after an interrupt, or the two race and what the command
/// printed is thrown away with the call.
const KILLED_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// How quiet a command has to go, after output that did not end in a newline,
/// before an attended console treats it as a question rather than as work.
///
/// The newline is the load-bearing half. `Do you want to continue? [Y/n] ` ends
/// mid-line because the program expects the answer to be typed on that line,
/// that is what a prompt *is*, in every shell, installer and REPL, whereas a
/// build that is grinding away has written whole lines and is between them. The
/// delay only rules out catching the split second inside a `write` of a long
/// line.
///
/// This is a heuristic, and it is deliberately the *conservative* one: getting
/// it wrong by saying "not a prompt" costs a command its wall-clock timeout,
/// which is what it had before. Getting it wrong the other way is impossible to
/// do silently, because pausing the clock also requires a human to be attached.
const PROMPT_IDLE: Duration = Duration::from_millis(400);

/// How long one line may take to reach the child's stdin before the console
/// gives up on it. See the write itself for why it is bounded at all.
const STDIN_GRACE: Duration = Duration::from_secs(2);

/// Captured result of a finished child process.
#[derive(Debug)]
pub(crate) struct CommandResult {
    pub stdout: String,
    pub stderr: String,
    /// Exit code, or `None` when the process was terminated by a signal.
    pub code: Option<i32>,
    /// Set (to the budget in seconds) when the command was killed at the
    /// timeout. `stdout`/`stderr` then carry whatever was produced first.
    pub timed_out: Option<u64>,
    /// Set when the command outlived its foreground budget and was handed to
    /// the background task registry instead of being killed
    /// ([`OnTimeout::Detach`]). `stdout`/`stderr` carry what it had said by
    /// then; the rest lands in the task's buffer.
    pub detached: Option<Detached>,
    /// The user stopped the command. `stdout`/`stderr` carry what it had
    /// printed by then.
    pub interrupted: bool,
}

/// A foreground command that became a background task rather than a corpse.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Detached {
    /// Task id, for `task_output` and `task_kill`.
    pub id: u32,
    /// Seconds of foreground time it had before the handover.
    pub after: u64,
    /// The user asked for it (Ctrl+B, or a message to be read now), rather than the budget
    /// running out.
    pub by_user: bool,
}

/// Bytes of one output stream kept while the command runs: the first
/// [`CAPTURE_HEAD_BYTES`] and the most recent [`CAPTURE_TAIL_BYTES`].
///
/// Without a bound the reader would append every 8 KiB chunk into a
/// `Vec` and cut to [`MAX_OUTPUT_BYTES`](super::MAX_OUTPUT_BYTES) only *after* the child
/// exited, so `execute({"command": "yes", "timeout_secs": 600})` would buy ten
/// minutes of buffering at pipe speed, tens of gigabytes of resident memory
/// in the agent's own process, for output nobody would ever read. The
/// background-task path is capped likewise ([`super::tasks::OUTPUT_CAP_BYTES`]);
/// this is the same idea on the foreground path.
///
/// Head *and* tail rather than a plain tail because [`truncate_output`] frames
/// what the model finally sees as head + tail: a build whose first line is the
/// error has to stay readable. Both halves are far above `MAX_OUTPUT_BYTES`,
/// so for anything that reaches the model the truncation that matters is still
/// the one downstream. The callers to check against this cap are the ones that
/// take the capture whole: `git ls-files` in [`super::file`], whose
/// line-by-line parse fits a repository of roughly sixty thousand files inside
/// the head alone, and `search` in the same module, which hands all of
/// `result.stdout` to [`truncate_output`] — so an `rg` run past the cap shows
/// the marker [`CappedBuffer::into_string`] writes, mid-results, rather than a
/// clean cut of its own.
const CAPTURE_HEAD_BYTES: usize = 512 * 1024;
const CAPTURE_TAIL_BYTES: usize = 1536 * 1024;

/// Bounded capture of one stream: the head, the tail, and a count of the
/// bytes that fell out of the middle.
#[derive(Debug, Default)]
struct CappedBuffer {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl CappedBuffer {
    fn append(&mut self, data: &[u8]) {
        let mut data = data;
        if self.head.len() < CAPTURE_HEAD_BYTES {
            let take = (CAPTURE_HEAD_BYTES - self.head.len()).min(data.len());
            self.head.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
        if data.is_empty() {
            return;
        }
        self.tail.extend(data.iter().copied());
        if self.tail.len() > CAPTURE_TAIL_BYTES {
            let excess = self.tail.len() - CAPTURE_TAIL_BYTES;
            self.tail.drain(..excess);
            self.dropped += excess;
        }
    }

    /// Everything captured, as lossy UTF-8, with the gap named when there is
    /// one. Consumes the buffer rather than copying it, so an oversized `Vec`
    /// is not duplicated on the way out.
    fn into_string(self) -> String {
        let tail: Vec<u8> = self.tail.into();
        if self.dropped == 0 {
            // Decoded as one string: the head/tail boundary can land inside a
            // multi-byte character, and two lossy decodes would turn it into
            // two replacement characters.
            let mut bytes = self.head;
            bytes.extend_from_slice(&tail);
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        format!(
            "{}\n... [output truncated] {} bytes omitted from the middle ...\n{}",
            String::from_utf8_lossy(&self.head),
            self.dropped,
            String::from_utf8_lossy(&tail),
        )
    }
}

/// Where a [`Pipe`]'s reader puts what it reads.
///
/// It is `Local` for the whole life of a command that finishes inside its
/// budget, which is nearly all of them. A command that outlives its budget is
/// handed to the background task registry rather than killed
/// ([`OnTimeout::Detach`]), and from that moment the same reader has to append
/// somewhere else: `task_output` reads the registry's buffer, not this one.
///
/// Swapping the sink out from under the reader is what makes that handover
/// possible at all. The pipe handle moved *into* the reader task when the
/// command started and cannot be taken back out, so the alternatives were to
/// kill the reader (losing the rest of the output) or to give it a destination
/// that can change.
enum Capture {
    Local(CappedBuffer),
    Task(Arc<super::tasks::TaskRegistry>, u32),
}

impl Capture {
    fn append(&mut self, data: &[u8]) {
        match self {
            Capture::Local(buf) => buf.append(data),
            Capture::Task(tasks, id) => tasks.append_output(*id, data),
        }
    }

    /// Everything captured locally so far, leaving an empty buffer behind.
    fn take(&mut self) -> String {
        match self {
            Capture::Local(buf) => std::mem::take(buf).into_string(),
            Capture::Task(..) => String::new(),
        }
    }
}

/// Bytes of recent output a watched command reports while it runs.
const LIVE_TAIL_BYTES: usize = 4 * 1024;

/// How long a command runs before its output is first reported, so that a quick one only ever
/// shows its result, and how often it is reported after that.
const LIVE_TAIL_AFTER: Duration = Duration::from_millis(500);
const LIVE_TAIL_EVERY: Duration = Duration::from_millis(200);

/// The newest output of both streams together, in the order it was read.
#[derive(Debug, Default)]
struct Recent {
    bytes: VecDeque<u8>,
    written: usize,
}

impl Recent {
    fn append(&mut self, data: &[u8]) {
        self.written += data.len();
        self.bytes
            .extend(&data[data.len().saturating_sub(LIVE_TAIL_BYTES)..]);
        let excess = self.bytes.len().saturating_sub(LIVE_TAIL_BYTES);
        self.bytes.drain(..excess);
    }

    /// What is kept, without the line the cut went through.
    fn text(&self) -> String {
        let mut bytes: Vec<u8> = self.bytes.iter().copied().collect();
        if self.written > bytes.len()
            && let Some(end) = bytes.iter().position(|b| *b == b'\n')
            && end + 1 < bytes.len()
        {
            bytes.drain(..=end);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Report what `recent` holds whenever it has grown. It never returns: the wait on the command
/// ends it. A surface that is behind misses a report and the command is not held up.
async fn report_tail(
    recent: &Mutex<Recent>,
    events: &mpsc::Sender<AgentEvent>,
) -> std::convert::Infallible {
    let mut reported = 0;
    tokio::time::sleep(LIVE_TAIL_AFTER).await;
    loop {
        let news = {
            let recent = recent.lock().unwrap();
            (recent.written != reported).then(|| (recent.written, recent.text()))
        };
        if let Some((written, text)) = news
            && events.try_send(AgentEvent::ToolOutputTail(text)).is_ok()
        {
            reported = written;
        }
        tokio::time::sleep(LIVE_TAIL_EVERY).await;
    }
}

/// One piped output stream read incrementally into a shared sink, so a
/// timeout can still report what the command produced before it was killed,
/// or hand the rest of it to a background task.
struct Pipe {
    sink: Arc<Mutex<Capture>>,
    task: tokio::task::JoinHandle<()>,
}

impl Pipe {
    fn new(
        stream: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
        recent: Option<Arc<Mutex<Recent>>>,
    ) -> Self {
        let sink = Arc::new(Mutex::new(Capture::Local(CappedBuffer::default())));
        let task = tokio::spawn({
            let sink = Arc::clone(&sink);
            async move {
                let Some(mut stream) = stream else { return };
                let mut chunk = [0u8; 8192];
                loop {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            sink.lock().unwrap().append(&chunk[..n]);
                            if let Some(recent) = &recent {
                                recent.lock().unwrap().append(&chunk[..n]);
                            }
                        }
                    }
                }
            }
        });
        Self { sink, task }
    }

    /// Wait up to `grace` for the reader to hit EOF, then take whatever is
    /// buffered.
    async fn finish(self, grace: Duration) -> String {
        let mut task = self.task;
        if tokio::time::timeout(grace, &mut task).await.is_err() {
            task.abort();
        }
        self.sink.lock().unwrap().take()
    }

    /// Re-aim this pipe at background task `id`: seed the task's buffer with
    /// what has been read so far and leave the reader running against it.
    /// Returns that seed (for the tool result) and the reader, which the
    /// registry awaits before recording the exit.
    fn hand_over(
        self,
        tasks: &Arc<super::tasks::TaskRegistry>,
        id: u32,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let Pipe { sink, task } = self;
        let mut sink = sink.lock().unwrap();
        let taken = std::mem::replace(&mut *sink, Capture::Task(Arc::clone(tasks), id));
        let text = match taken {
            Capture::Local(buf) => buf.into_string(),
            Capture::Task(..) => String::new(),
        };
        // Seeded while the lock is held. Releasing it first would let a chunk
        // the command wrote in between reach the task's buffer ahead of the
        // output that preceded it, and `task_output` would read out of order.
        tasks.append_output(id, text.as_bytes());
        drop(sink);
        (text, task)
    }
}

/// Kills a running child's whole process group if it is dropped while armed.
///
/// A deadline, an interrupt and a stopped sub-run all cancel a command by
/// dropping the future that is waiting on it. `kill_on_drop` then reaps the
/// shell and nothing else, so `sh -c 'cargo test'` left cargo and every test
/// binary running. Disarmed as soon as the child has exited or changed hands:
/// from then on the group may hold a service the command started with `nohup`
/// to outlive it, and that must not be signalled.
pub(crate) struct TreeGuard(Option<u32>, Option<Reaper>);

impl TreeGuard {
    pub(crate) fn new(leader: Option<u32>) -> Self {
        // the drop below never runs if this process is killed outright
        Self(leader, Some(Reaper::watch(leader)))
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
        self.1 = None;
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        if let Some(leader) = self.0 {
            crate::platform::process::kill_tree(leader);
        }
    }
}

/// SIGKILL `child` with everything it started, and reap it. The shell may fork the command
/// rather than exec it, so killing only the shell would leave the command running.
async fn kill_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        crate::platform::process::kill_tree(pid);
    }
    let _ = child.kill().await;
}

/// What becomes of a foreground command that outlives its budget.
pub(crate) enum OnTimeout<'a> {
    /// Kill the process group and return the partial output with `timed_out`
    /// set.
    ///
    /// What every internal caller wants. The git tools, `search_files` and
    /// scripted tools run short commands whose *result* is the entire point of
    /// the call, a `git diff` still running after thirty seconds has nothing
    /// useful left to give, and there is nobody to hand a task id to.
    Kill,
    /// Hand the still-running child to the background task registry instead,
    /// and return with `detached` set.
    ///
    /// Killing a command at its budget throws away everything it was about to
    /// do, and leaves the model one move: run it again with a bigger number,
    /// paying for the first attempt twice. Detaching keeps the work, keeps the
    /// output (`task_output`), keeps the ability to stop it (`task_kill`), and
    /// announces the exit when it comes, so the turn moves on at the budget
    /// rather than stalling at it. `execute` is the only caller, because it is
    /// the only tool whose commands are worth continuing without an answer.
    ///
    /// This is what lets the budget itself be short. See
    /// [`ShellConfig::timeout_secs`](crate::config::ShellConfig).
    Detach {
        tasks: &'a Arc<super::tasks::TaskRegistry>,
        /// Command line, as the task registry should label it.
        label: &'a str,
    },
}

/// Spawn `command` with piped stdio, wait for it under `timeout`, and capture
/// its output. On timeout the whole process group is killed and the partial
/// output is returned with `timed_out` set. Shared by `execute`, the git
/// tools, `search_files`, and scripted tools.
pub(crate) async fn run_command(
    tool: &str,
    command: Command,
    timeout: Duration,
) -> Result<CommandResult, ToolError> {
    run_capturing(tool, command, timeout, OnTimeout::Kill, None, None).await
}

/// [`run_command`] with an explicit policy for outliving the budget, ended
/// early by `cancel` (see [`run_command_cancellable`]). `live` is told the newest output while
/// the command runs ([`AgentEvent::ToolOutputTail`]).
pub(crate) async fn run_command_with(
    tool: &str,
    command: Command,
    timeout: Duration,
    on_timeout: OnTimeout<'_>,
    cancel: Option<&crate::agent::CancelHandle>,
    live: Option<&mpsc::Sender<AgentEvent>>,
) -> Result<CommandResult, ToolError> {
    run_capturing(tool, command, timeout, on_timeout, cancel, live).await
}

/// [`run_command`], additionally ended by the turn's cancel handle.
///
/// The timeout is a budget, not an interrupt: a plugin's `wizard.process.run`
/// under a two-minute build would ignore Ctrl-C for two minutes, which is the
/// exact complaint [`ToolContext::cancel`](crate::tools::ToolContext::cancel)
/// exists to answer. Dropping the future would not do either, `kill_on_drop`
/// reaps the shell and leaves whatever it forked, so the cancel arm has to be
/// inside, where [`kill_tree`] is.
///
/// The git/search/scripted callers pass no handle: they run short commands
/// whose result is the whole point of the call.
pub(crate) async fn run_command_cancellable(
    tool: &str,
    command: Command,
    timeout: Duration,
    cancel: Option<&crate::agent::CancelHandle>,
) -> Result<CommandResult, ToolError> {
    let result = run_capturing(tool, command, timeout, OnTimeout::Kill, cancel, None).await?;
    if result.interrupted {
        return Err(interrupted(tool, ""));
    }
    Ok(result)
}

pub(crate) const INTERRUPTED: &str =
    "interrupted by the user before it finished; it may have run partly";

fn interrupted(tool: &str, printed: &str) -> ToolError {
    let printed = match printed {
        "" => String::new(),
        printed => format!(". It had printed:\n{printed}"),
    };
    ToolError::Execution {
        tool: tool.to_string(),
        source: anyhow::anyhow!("{INTERRUPTED}{printed}"),
    }
}

/// What both streams said, stderr under its label.
fn printed(result: &CommandResult) -> String {
    let stdout = result.stdout.trim_end();
    let stderr = result.stderr.trim_end();
    let mut content = stdout.to_string();
    if !stderr.is_empty() {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str("stderr:\n");
        content.push_str(stderr);
    }
    content
}

/// The one capture body behind the three entry points above.
async fn run_capturing(
    tool: &str,
    mut command: Command,
    timeout: Duration,
    on_timeout: OnTimeout<'_>,
    cancel: Option<&crate::agent::CancelHandle>,
    live: Option<&mpsc::Sender<AgentEvent>>,
) -> Result<CommandResult, ToolError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // Own process group so a timeout kill reaches the whole tree (see
        // `kill_tree`).
        .own_process_group();

    let mut child = command.spawn().map_err(|err| ToolError::Execution {
        tool: tool.to_string(),
        source: anyhow::Error::new(err).context("failed to spawn process"),
    })?;

    let mut guard = TreeGuard::new(child.id());
    let recent = live.map(|_| Arc::new(Mutex::new(Recent::default())));
    let stdout = Pipe::new(child.stdout.take(), recent.clone());
    let stderr = Pipe::new(child.stderr.take(), recent.clone());
    let report = async {
        match (recent.as_deref(), live) {
            (Some(recent), Some(events)) => report_tail(recent, events).await,
            _ => std::future::pending().await,
        }
    };

    let started = Instant::now();
    // Only a command that may become a task hears the user's Ctrl+B.
    let backgroundable = cancel.filter(|_| matches!(on_timeout, OnTimeout::Detach { .. }));
    let mut by_user = false;
    // `biased` so a handle that is already raised wins against a child that
    // has already exited: an interrupted caller wants the interruption
    // reported, not a race decided by scheduling order.
    let exited = tokio::select! {
        biased;
        () = crate::agent::cancelled(cancel) => {
            kill_tree(&mut child).await;
            guard.disarm();
            let (stdout, stderr) =
                tokio::join!(stdout.finish(KILLED_DRAIN_GRACE), stderr.finish(KILLED_DRAIN_GRACE));
            return Ok(CommandResult {
                stdout,
                stderr,
                code: None,
                timed_out: None,
                detached: None,
                interrupted: true,
            });
        }
        () = crate::agent::background_requested(backgroundable) => {
            by_user = true;
            None
        }
        waited = tokio::time::timeout(timeout, child.wait()) => match waited {
            Ok(Ok(status)) => Some(status.code()),
            Ok(Err(err)) => {
                return Err(ToolError::Execution {
                    tool: tool.to_string(),
                    source: anyhow::Error::new(err).context("failed to wait for process"),
                });
            }
            Err(_) => None,
        },
        never = report => match never {},
    };
    // Past the wait, every path below settles the child itself: it exited,
    // it is handed to the task registry, or it is killed by name.
    guard.disarm();

    if let Some(code) = exited {
        let (stdout, stderr) = tokio::join!(stdout.finish(DRAIN_GRACE), stderr.finish(DRAIN_GRACE));
        return Ok(CommandResult {
            stdout,
            stderr,
            code,
            timed_out: None,
            detached: None,
            interrupted: false,
        });
    }

    match on_timeout {
        OnTimeout::Detach { tasks, label, .. } => {
            // Registered before either pipe is re-aimed, because the id is
            // what they are re-aimed at.
            let id = tasks.add(label);
            let (stdout, out_reader) = stdout.hand_over(tasks, id);
            let (stderr, err_reader) = stderr.hand_over(tasks, id);
            tasks.attach(id, child, vec![out_reader, err_reader], None);
            Ok(CommandResult {
                stdout,
                stderr,
                code: None,
                timed_out: None,
                detached: Some(Detached {
                    id,
                    after: started.elapsed().as_secs(),
                    by_user,
                }),
                interrupted: false,
            })
        }
        OnTimeout::Kill => {
            kill_tree(&mut child).await;
            let (stdout, stderr) = tokio::join!(
                stdout.finish(KILLED_DRAIN_GRACE),
                stderr.finish(KILLED_DRAIN_GRACE)
            );
            Ok(CommandResult {
                stdout,
                stderr,
                code: None,
                timed_out: Some(timeout.as_secs()),
                detached: None,
                interrupted: false,
            })
        }
    }
}

/// Which of a child's two output streams a chunk arrived on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stream {
    Out,
    Err,
}

/// Read one of the child's streams into `sink`, chunk by chunk, tagged with
/// which stream it was.
///
/// One task per stream feeding *one* channel, rather than two buffers read at
/// the end: the merge is what puts a prompt on the screen in the order the
/// child wrote it, and plenty of programs prompt on stderr. The tool result
/// still separates them, because the model reads
/// [`render_command_result`]'s `stderr:` section as a signal.
fn pump(
    stream: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    which: Stream,
    sink: mpsc::Sender<(Stream, Vec<u8>)>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(mut stream) = stream else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if sink.send((which, chunk[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
    })
}

/// Why the interactive loop woke up. The select produces one of these and the
/// body acts on it *after* the block, because the arms cannot touch `child`
/// while [`Child::wait`](tokio::process::Child::wait) is borrowing it.
enum Wake {
    /// The child exited on its own.
    Exit(std::process::ExitStatus),
    /// The turn was cancelled (Ctrl-C).
    Cancelled,
    /// The user asked to move the command to the background (Ctrl+B).
    Background,
    /// The surface sent something, or went away (`None`).
    Input(Option<ConsoleInput>),
    /// The child wrote something, or both its streams closed (`None`).
    Chunk(Option<(Stream, Vec<u8>)>),
    /// A timer expired: either the unattended budget or the prompt threshold.
    /// Which one is worked out from the clock, not from the timer.
    Timer,
}

/// Sleep for `wake`, or never when the clock is stopped.
///
/// A future that is always pending rather than a second copy of the `select!`
/// for the paused case, the same trick, and the same justification, as
/// [`crate::agent::cancelled`].
async fn wake_after(wake: Option<Duration>) {
    match wake {
        Some(delay) => tokio::time::sleep(delay).await,
        None => std::future::pending().await,
    }
}

/// Run `command` with its stdin held open for a human, streaming output to the
/// surface as it is produced.
///
/// Used by `execute` when the surface declared [`ConsoleAccess::Interactive`],
/// and nowhere else. See the module docs for what the child sees on fd 0.
///
/// # The timeout is a budget of unattended time
///
/// The wall clock is the wrong instrument here. A command blocked on
/// `Do you want to continue? [Y/n]` for two minutes because the person it asked
/// went to make coffee has not hung; killing it at 120 seconds turns a working
/// prompt into the same failure the prompt was supposed to replace. But an idle
/// timer is the wrong instrument too, because then a genuinely wedged command
/// that dribbles a byte a minute runs forever.
///
/// So `timeout` is spent only while the command is *unattended*, and the clock
/// stops on a conjunction of two facts, neither of which is a guess about what
/// the child is doing:
///
/// 1. **A surface is holding the console's writer.** Not "a surface was told
///    about it", it claimed the gate (`ConsoleHost::attended`) and has not
///    dropped the writer since. Detaching with Esc drops it, and the clock
///    starts again, because "unattended" is once more the truth. If nobody ever
///    claimed it, the full wall clock applies from the start.
/// 2. **The child's last output did not end in a newline, and it has been quiet
///    for [`PROMPT_IDLE`] since.** That is the shape of a question in every
///    shell, installer and REPL: the cursor is parked at the end of the line the
///    answer goes on. Work in progress writes whole lines; `sleep 30` writes
///    none at all. Both keep their wall clock.
///
/// Answering restarts the budget from zero rather than resuming it: a human who
/// just typed has proved the command is alive, and the next step of an install
/// deserves the same allowance the first one got.
///
/// The failure modes are asymmetric on purpose. Reading a prompt as work costs
/// the command its old wall-clock timeout, no worse than before. Reading work
/// as a prompt cannot silently hang anything, because it also takes a human
/// sitting there, and Ctrl-C reaches the process group from inside this loop
/// (the run loop only checks cancellation between tool calls, which is far too
/// late for a call that is deliberately parked).
pub(crate) async fn run_command_interactive(
    tool: &str,
    mut command: Command,
    timeout: Duration,
    label: &str,
    events: &mpsc::Sender<AgentEvent>,
    cancel: Option<&crate::agent::CancelHandle>,
    on_timeout: OnTimeout<'_>,
) -> Result<CommandResult, ToolError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // Same reason as `run_command`: the shell may fork rather than exec,
        // and both the timeout kill and Ctrl-C have to reach the whole tree.
        .own_process_group();

    let mut child = command.spawn().map_err(|err| ToolError::Execution {
        tool: tool.to_string(),
        source: anyhow::Error::new(err).context("failed to spawn process"),
    })?;

    let mut guard = TreeGuard::new(child.id());
    // Held for the life of the command; dropping it is what sends EOF.
    let mut stdin = child.stdin.take();
    let (sink, mut chunks) = mpsc::channel::<(Stream, Vec<u8>)>(64);
    let out_pump = pump(child.stdout.take(), Stream::Out, sink.clone());
    let err_pump = pump(child.stderr.take(), Stream::Err, sink);

    let (gate, mut host) = ConsoleGate::open();
    // Announced before the first byte can be, so a surface that claims the gate
    // holds the writer before anything it might have to answer shows up.
    let _ = events
        .send(AgentEvent::ConsoleOpened {
            command: label.to_string(),
            gate,
        })
        .await;

    // Bounded for the same reason `Pipe` is: this loop reads the child at
    // pipe speed for as long as the command is allowed to run, and a human
    // watching a wall of output scroll past is no reason to hold all of it.
    let mut stdout = CappedBuffer::default();
    let mut stderr = CappedBuffer::default();
    // Unattended time already charged, plus when the current charged stretch
    // began. `None` is the clock stopped.
    let mut spent = Duration::ZERO;
    let mut running_since = Some(Instant::now());
    // When the current quiet stretch began, and whether the child's last write
    // left the cursor mid-line. Together they are the prompt test.
    let mut idle_since = Instant::now();
    let mut open_line = false;
    // Whether `ConsoleWaiting` has gone out. Once, per command: see the event's
    // docs for why a composer that flipped back on the next line of output
    // would be worse than one that stayed.
    let mut announced_waiting = false;
    let mut inputs_open = true;
    let mut chunks_open = true;

    let mut code = None;
    let mut exited = false;
    let mut cancelled = false;
    // Set when the loop ended because the unattended budget ran out. That is a
    // handover when there is a registry to hand to and a kill otherwise, which
    // is a decision the code after the loop makes.
    let mut over_budget = false;
    let started = Instant::now();
    let backgroundable = cancel.filter(|_| matches!(on_timeout, OnTimeout::Detach { .. }));
    let mut by_user = false;

    loop {
        let wake_in = running_since.map(|since| {
            let left = timeout.saturating_sub(spent + since.elapsed());
            if open_line {
                left.min(PROMPT_IDLE.saturating_sub(idle_since.elapsed()))
            } else {
                left
            }
        });

        let wake = tokio::select! {
            biased;
            () = crate::agent::cancelled(cancel) => Wake::Cancelled,
            () = crate::agent::background_requested(backgroundable) => Wake::Background,
            status = child.wait() => match status {
                Ok(status) => Wake::Exit(status),
                Err(err) => {
                    return Err(ToolError::Execution {
                        tool: tool.to_string(),
                        source: anyhow::Error::new(err).context("failed to wait for process"),
                    });
                }
            },
            got = host.receive.recv(), if inputs_open => Wake::Input(got),
            got = chunks.recv(), if chunks_open => Wake::Chunk(got),
            () = wake_after(wake_in) => Wake::Timer,
        };

        match wake {
            Wake::Exit(status) => {
                code = status.code();
                exited = true;
                break;
            }
            Wake::Cancelled => {
                cancelled = true;
                break;
            }
            Wake::Background => {
                (over_budget, by_user) = (true, true);
                break;
            }
            // The surface dropped its writer (Esc, or the TUI went away):
            // nobody is attending this command any more, so it goes back on the
            // wall clock, including right now, if the clock was stopped
            // waiting for the person who just left.
            Wake::Input(None) => {
                inputs_open = false;
                if running_since.is_none() {
                    running_since = Some(Instant::now());
                }
            }
            Wake::Input(Some(input)) => {
                match input {
                    ConsoleInput::Line(mut line) => {
                        line.push('\n');
                        if let Some(pipe) = stdin.as_mut() {
                            // Bounded, because this await is outside the
                            // `select!` and so out of reach of Ctrl-C. A child
                            // that stopped reading normally makes the write
                            // fail at once (`EPIPE`), and the sixteen-line
                            // queue cannot fill a 64 KiB pipe buffer from a
                            // person's typing, so this should be unreachable,
                            // but the alternative to bounding it is an
                            // interrupt that does nothing, and that is the
                            // exact failure this whole change is about.
                            let wrote = tokio::time::timeout(STDIN_GRACE, async {
                                pipe.write_all(line.as_bytes()).await?;
                                pipe.flush().await
                            })
                            .await;
                            if !matches!(wrote, Ok(Ok(()))) {
                                // Drop our end so a later line is refused
                                // rather than silently swallowed.
                                stdin = None;
                            }
                        }
                    }
                    ConsoleInput::Eof => stdin = None,
                }
                // A human just acted, so the command is demonstrably alive and
                // the budget starts over. Whatever prompt was on screen has
                // been answered, so it is no longer pending.
                spent = Duration::ZERO;
                running_since = Some(Instant::now());
                idle_since = Instant::now();
                open_line = false;
            }
            Wake::Chunk(None) => chunks_open = false,
            Wake::Chunk(Some((which, bytes))) => {
                open_line = !bytes.ends_with(b"\n");
                idle_since = Instant::now();
                // Output is progress: whatever the pause was for is over.
                if running_since.is_none() {
                    running_since = Some(Instant::now());
                }
                match which {
                    Stream::Out => stdout.append(&bytes),
                    Stream::Err => stderr.append(&bytes),
                }
                let _ = events
                    .send(AgentEvent::ConsoleOutput {
                        gate,
                        chunk: String::from_utf8_lossy(&bytes).into_owned(),
                    })
                    .await;
            }
            Wake::Timer => {
                // The timer only runs while the clock does, so this cannot be
                // reached with a stopped clock.
                let Some(since) = running_since else { continue };
                if spent + since.elapsed() >= timeout {
                    over_budget = true;
                    break;
                }
                // Not the budget, so it was the prompt threshold: the child's
                // last write left the cursor mid-line and nothing has followed
                // it. Tell the surface once, so a composer that has been left
                // alone for every `ls` and `cargo build` switches over for the
                // one command in a hundred that is actually asking something.
                if open_line && !announced_waiting {
                    announced_waiting = true;
                    let _ = events.send(AgentEvent::ConsoleWaiting { gate }).await;
                }
                if host.attended() && inputs_open {
                    spent += since.elapsed();
                    running_since = None;
                } else {
                    // Nobody to ask. Start another quiet stretch rather than
                    // re-arming a timer that already expired, which would spin.
                    idle_since = Instant::now();
                }
            }
        }
    }

    // The loop is over, and what follows hands the child over or kills it.
    guard.disarm();
    // Close our end of stdin before draining: a child still reading it would
    // otherwise outlive the loop that was feeding it.
    drop(stdin);

    // The command outlived its budget (or went quiet past the early point) and
    // there is a registry to hand it to: it becomes a background task rather
    // than a corpse. Nothing is killed and nothing is drained here, the two
    // pumps keep feeding the channel, and a drain task appends what arrives to
    // the task's buffer for `task_output` to read. The console closes either
    // way: the command is no longer this turn's, and a writer into a child
    // nobody is watching is not a console.
    if !exited
        && over_budget
        && let OnTimeout::Detach { tasks, label } = &on_timeout
    {
        let id = tasks.add(*label);
        let stdout = stdout.into_string();
        let stderr = stderr.into_string();
        // Seeded before the drain starts, so the task's buffer reads in the
        // order the command wrote: everything up to the handover, then
        // everything after it.
        tasks.append_output(id, stdout.as_bytes());
        tasks.append_output(id, stderr.as_bytes());
        let drain = {
            let tasks = Arc::clone(tasks);
            tokio::spawn(async move {
                while let Some((_, bytes)) = chunks.recv().await {
                    tasks.append_output(id, &bytes);
                }
            })
        };
        tasks.attach(id, child, vec![drain], None);
        gate.cancel();
        let _ = events.send(AgentEvent::ConsoleClosed { gate }).await;
        return Ok(CommandResult {
            stdout,
            stderr,
            code: None,
            timed_out: None,
            detached: Some(Detached {
                id,
                after: started.elapsed().as_secs(),
                by_user,
            }),
            interrupted: false,
        });
    }

    if !exited {
        kill_tree(&mut child).await;
    }
    // Whatever the pipes still hold belongs both on screen and in the result,
    // so the user and the model do not end up with different readings of what
    // the command said. Bounded, for the same reason `Pipe::finish` is.
    let grace = if exited {
        DRAIN_GRACE
    } else {
        KILLED_DRAIN_GRACE
    };
    let _ = tokio::time::timeout(grace, async {
        while let Some((which, bytes)) = chunks.recv().await {
            match which {
                Stream::Out => stdout.append(&bytes),
                Stream::Err => stderr.append(&bytes),
            }
            let _ = events
                .send(AgentEvent::ConsoleOutput {
                    gate,
                    chunk: String::from_utf8_lossy(&bytes).into_owned(),
                })
                .await;
        }
    })
    .await;
    out_pump.abort();
    err_pump.abort();

    // Void the ticket before announcing the close, so a surface that reacts to
    // `ConsoleClosed` by claiming (a bug, but a cheap one to make impossible)
    // finds nothing rather than a writer into a dead pipe.
    gate.cancel();
    let _ = events.send(AgentEvent::ConsoleClosed { gate }).await;

    Ok(CommandResult {
        stdout: stdout.into_string(),
        stderr: stderr.into_string(),
        code,
        timed_out: over_budget.then_some(timeout.as_secs()),
        detached: None,
        interrupted: cancelled,
    })
}

/// The task a result of `execute` says its command moved to: the call returned and the command
/// did not, so a row for it must not read as finished. Read off the last line, which
/// [`render_command_result`] writes, so it holds for a resumed session too.
pub(crate) fn moved_to_background(content: &str) -> Option<u32> {
    let last = content.trim_end().rsplit('\n').next()?;
    let note = last.strip_prefix('[')?.strip_suffix("stops it.]")?;
    let (_, after) = note.split_once("; moved to background task #")?;
    after.split_once('.')?.0.parse().ok()
}

/// Render a [`CommandResult`] as the model-facing tool output: stdout, then a
/// labelled stderr section, then the exit code when non-zero. `is_error`
/// mirrors the exit status. A timed-out result is an error carrying the
/// partial output.
pub(crate) fn render_command_result(result: &CommandResult, ctx: &ToolContext) -> ToolOutput {
    let mut content = printed(result);

    // A handover is not a failure. Rendering it as one would teach the model
    // that the way out is a bigger `timeout_secs`, when the point of the
    // handover is that it does not need one: the command is still running, its
    // output is still coming, and the turn is free in the meantime. So it is
    // `ok`, with the id and the three things that can be done with it.
    if let Some(detached) = result.detached {
        if !content.is_empty() {
            content.push('\n');
        }
        // Enter on a queued message asks for the same move as Ctrl+B, and the message is still
        // waiting here to be read: do not claim a key the user never pressed.
        let why = if !detached.by_user {
            "still running"
        } else if ctx.inbox.urged() {
            "the user sent a message, and the command was moved to the background so that you \
             can read it now"
        } else {
            "the user moved it to the background (ctrl+b)"
        };
        content.push_str(&format!(
            "[{why} after {}s; moved to background task #{}. Output above is \
             what it had produced by then, and you will be notified when it exits. \
             task_output({}, wait=true) blocks until it lands; task_output({}) \
             reads the tail now; task_kill({}) stops it.]",
            detached.after, detached.id, detached.id, detached.id, detached.id
        ));
        return ToolOutput::ok(ctx.truncate(content, execute_cap()));
    }

    if let Some(secs) = result.timed_out {
        let note = if content.is_empty() {
            format!("command timed out after {secs}s and was killed (no output produced)")
        } else {
            content.push('\n');
            format!("command timed out after {secs}s and was killed; output above is partial")
        };
        content.push_str(&note);
        return ToolOutput::error(ctx.truncate(content, execute_cap()));
    }

    match result.code {
        Some(0) => {
            if content.is_empty() {
                content.push_str("(command succeeded with no output)");
            }
            ToolOutput::ok(ctx.truncate(content, execute_cap()))
        }
        Some(code) => {
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(&format!("exit code: {code}"));
            ToolOutput::error(ctx.truncate(content, execute_cap()))
        }
        None => {
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str("terminated by signal");
            ToolOutput::error(ctx.truncate(content, execute_cap()))
        }
    }
}

/// Byte cap on one `execute` result, past which the rest goes to a spill file
/// the result names: 12 KB under the `lean` token profile and above, 16 KB
/// under `safe`, and the shared [`MAX_OUTPUT_BYTES`](super::MAX_OUTPUT_BYTES)
/// under `stock`. `execute` is half of all result bytes in real sessions,
/// every inline byte rides along on each later request, and what a model uses
/// from a long log or a broad grep is its head and tail. In coding runs most
/// of the bytes `execute` added came from results between 16 and 30 KB.
const EXECUTE_CAP: usize = 16_000;

fn execute_cap() -> usize {
    let asked = crate::config::claude_env::bash_output_chars(
        &|n| std::env::var(n).ok(),
        std::env::var("WIZARD_BASH_OUTPUT_CHARS")
            .ok()
            .and_then(|v| v.parse().ok()),
    );
    if let Some(chars) = asked {
        chars
    } else {
        let profile = crate::agent::token_profile::current();
        if profile.lean() {
            12_000
        } else if profile.safe() {
            EXECUTE_CAP
        } else {
            super::MAX_OUTPUT_BYTES
        }
    }
}

/// Put stderr behind stdout in the one stream.
fn merge_streams(result: &mut CommandResult) {
    let stderr = std::mem::take(&mut result.stderr);
    if stderr.trim_end().is_empty() {
        return;
    }
    result.stdout.truncate(result.stdout.trim_end().len());
    if !result.stdout.is_empty() {
        result.stdout.push('\n');
    }
    result.stdout.push_str(&stderr);
}

/// Say where a failed pipeline's exit code came from.
///
/// Under `pipefail` (see [`shell::tokio_command_pipefail`])
/// `apt-get install ... | tail -20` reports apt's 100 rather than tail's 0. The
/// bare code reads as if the last command failed, which is the one thing that
/// did not happen. The note goes *above* `exit code: N` so that line stays the
/// last one, which is what the TUI splits on.
fn note_pipeline_failure(output: &mut ToolOutput, command: &str, result: &CommandResult) {
    if result.code.is_none_or(|code| code == 0) || result.detached.is_some() {
        return;
    }
    if !shell::pipefail_supported() || !has_pipeline(command) {
        return;
    }
    let Some((head, code)) = output.content.rsplit_once("exit code: ") else {
        return;
    };
    if code.trim().parse::<i32>().is_err() {
        return;
    }
    output.content = format!(
        "{head}a stage of the pipeline failed; the code below is that stage's, \
         not the last command's\nexit code: {code}"
    );
}

/// Whether `command` runs a pipeline at the top level. `||` is not a pipe, and
/// a `|` inside quotes is text.
fn has_pipeline(command: &str) -> bool {
    let mut chars = command.chars().peekable();
    let (mut single, mut double) = (false, false);
    while let Some(c) = chars.next() {
        match c {
            '\\' if !single => {
                chars.next();
            }
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '|' if !single && !double => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                } else {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// [`host_guard::refusal`](super::host_guard::refusal), on the platforms that
/// have signals to guard against.
fn host_signal_refusal(command: &str, background: bool) -> Option<String> {
    #[cfg(unix)]
    {
        super::host_guard::refusal(command, background)
    }
    #[cfg(not(unix))]
    {
        let _ = (command, background);
        None
    }
}

/// Arguments for [`ExecuteTool`].
#[derive(Debug, Deserialize)]
pub struct ExecuteArgs {
    /// Shell command line, run through the platform shell in the project root.
    pub command: String,
    /// Foreground budget in seconds, clamped to [`MAX_TIMEOUT`]. Unset takes
    /// [`ShellConfig::timeout_secs`](crate::config::ShellConfig). Ignored for
    /// background tasks, which use the fixed background timeout.
    ///
    /// Naming one also opts out of the early silent handover: a caller that
    /// has said how long it is prepared to wait has answered the question the
    /// silence test exists to guess at.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Run detached as a background task: returns immediately with a task
    /// id; the agent is notified when the command finishes.
    #[serde(default)]
    pub run_in_background: bool,
    /// Kill the command at `timeout_secs` instead of moving it to a
    /// background task. Claude Code's `timeout` means this; the `Bash` alias
    /// sets it when a timeout is named.
    #[serde(default)]
    pub kill_on_timeout: bool,
    /// Report stderr after stdout with no `stderr:` label, as Claude Code's
    /// `Bash` does. The alias sets it; the model is not offered it.
    #[serde(default)]
    pub merge_streams: bool,
}

/// `execute`, run a shell command, capturing stdout, stderr, and exit code.
pub struct ExecuteTool;

#[async_trait]
impl Tool for ExecuteTool {
    fn name(&self) -> &str {
        "execute"
    }

    fn description(&self) -> &str {
        if shell::language() != shell::Language::Posix {
            return r#"Run a shell command in the project root and return its stdout, stderr and exit code.

- The foreground wait is 120s by default (`timeout_secs`, up to 600). For a build or test whose result you need next, run it in the foreground with a `timeout_secs` that covers it; that is one call, where a background task and a wait are two. A command still running at the budget is not killed: it becomes a background task, you get its id, and `task_output(id, wait=true)` blocks until it ends.
- `run_in_background=true` is for work you can overlap with other calls, or that must keep running (a server, a watcher). A background task ends with the session and you get a note when it finishes, so do not poll it, `sleep`, or inspect it with `ps`. Something that must outlive the session is started with `Start-Process`.
- stdin is not yours: a prompt is answered by the user in an interactive session and reads EOF everywhere else. Use non-interactive flags (`-y`, `--yes`).
- A non-zero exit is information: read stderr and adapt.
- Never signal the process running you or its parents. Do not `Stop-Process -Name wizard`. Stop what you started by its own pid (`Start-Process -PassThru`) or with `task_kill`."#;
        }
        r#"Run a shell command in the project root and return its stdout, stderr and exit code.

- The foreground wait is 120s by default (`timeout_secs`, up to 600). For a build or test whose result you need next, run it in the foreground with a `timeout_secs` that covers it; that is one call, where a background task and a wait are two. A command still running at the budget is not killed: it becomes a background task, you get its id, and `task_output(id, wait=true)` blocks until it ends.
- `run_in_background=true` is for work you can overlap with other calls, or that must keep running (a server, a watcher). A background task ends with the session and you get a note when it finishes, so do not poll it, `sleep`, or inspect it with `ps`. Only something that must outlive the session goes under `nohup <cmd> > log 2>&1 &`.
- Pipelines run under `pipefail`: `apt-get install ... | tail` fails when apt fails. A probe you expect to come up empty needs `|| true`.
- stdin is not yours: a prompt is answered by the user in an interactive session and reads EOF everywhere else. Use non-interactive flags (`-y`, `--yes`).
- A non-zero exit is information: read stderr and adapt.
- Never signal the process running you or its parents. A `kill` of their pid, or a `pkill -f`/`killall` pattern that matches `wizard`, is refused. Stop what you started by its own pid (`$!`, a pidfile) or with `task_kill`."#
    }

    fn parameters(&self) -> Value {
        let command_text = match shell::language() {
            shell::Language::Posix => "Shell command line (run via sh -c, pipefail on)".to_string(),
            _ => format!("Command line, run by {}", shell::name()),
        };
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": command_text },
                "timeout_secs": { "type": "integer", "description": "Foreground budget in seconds (default 120, max 600). Past it the command moves to a background task instead of being killed; raise it to wait inline for a long build or test. Ignored for background tasks" },
                "run_in_background": { "type": "boolean", "description": "Detach as a background task and return immediately (default false)" }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let args: ExecuteArgs = parse_args(self.name(), args)?;
        if args.command.trim().is_empty() {
            return Err(ToolError::InvalidArgs {
                tool: self.name().to_string(),
                message: "command must not be empty".to_string(),
            });
        }

        // Before anything is spawned: the command that signals the host never
        // returns, so nothing afterwards could tell the model what happened.
        if let Some(reason) = host_signal_refusal(&args.command, args.run_in_background) {
            return Ok(ToolOutput::error(reason));
        }

        let timeout = match args.timeout_secs {
            Some(0) => {
                return Err(ToolError::InvalidArgs {
                    tool: self.name().to_string(),
                    message: "timeout_secs must be at least 1".to_string(),
                });
            }
            Some(secs) => Duration::from_secs(secs).min(MAX_TIMEOUT),
            None => Duration::from_secs(ctx.shell.timeout_secs.max(1)).min(MAX_TIMEOUT),
        };
        let timeout = crate::llm::warm::cap(timeout);

        let mut command = shell::tokio_command_pipefail(&args.command);
        ctx.apply_env(&mut command);
        command.current_dir(&ctx.cwd);

        if args.run_in_background {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                // Own process group so task_kill and the timeout reach the
                // whole tree: the shell may fork the command rather than exec
                // it, and a surviving grandchild would hold the output pipes
                // open.
                .own_process_group();
            let child = command.spawn().map_err(|err| ToolError::Execution {
                tool: self.name().to_string(),
                source: anyhow::Error::new(err).context("failed to spawn background process"),
            })?;
            let id = ctx.tasks.spawn(&args.command, child);
            // Mirror the new task to the UI dashboard (TaskFinished follows
            // when it ends). Surfaces that don't care just drop it.
            if let Some(events) = &ctx.events {
                let _ = events
                    .send(crate::agent::AgentEvent::TaskStarted {
                        id,
                        command: args.command.clone(),
                    })
                    .await;
            }
            return Ok(ToolOutput::ok(format!(
                "Background task #{id} started. You will be notified when it finishes; \
                 task_output({id}, wait=true) blocks until it does, task_kill({id}) stops it."
            )));
        }

        // A console is opened only when the surface said there is a human to
        // answer it. Everything else, headless, the gateway, ACP, fleet runs,
        // the browser GUI, every subagent, takes the path below unchanged,
        // `/dev/null` on fd 0 included, because a child blocked on a pipe
        // nobody will ever write to is strictly worse than one that reads EOF.
        // Every foreground `execute` runs under the handover policy: the
        // command is the model's, so there is somebody to hand a task id to,
        // and the alternative, killing it, throws the work away.
        let on_timeout = if args.kill_on_timeout {
            OnTimeout::Kill
        } else {
            OnTimeout::Detach {
                tasks: &ctx.tasks,
                label: &args.command,
            }
        };
        let mut result = match (ctx.console, &ctx.events) {
            (ConsoleAccess::Interactive, Some(events)) => {
                run_command_interactive(
                    self.name(),
                    command,
                    timeout,
                    &args.command,
                    events,
                    ctx.cancel.as_ref(),
                    on_timeout,
                )
                .await?
            }
            _ => {
                run_command_with(
                    self.name(),
                    command,
                    timeout,
                    on_timeout,
                    ctx.cancel.as_ref(),
                    ctx.events.as_ref(),
                )
                .await?
            }
        };
        // The last stage read all it wanted and exited 0; the stage feeding
        // it was killed for still writing. That is how `| head` ends, and it
        // was a success before `pipefail` made the producer's death the
        // pipeline's status.
        if result.code == Some(SIGPIPE_STATUS)
            && shell::pipefail_supported()
            && has_pipeline(&args.command)
        {
            result.code = Some(0);
        }
        // A handover creates a task the same way `run_in_background` does, so
        // the rail hears about it the same way. Without this the bash pane
        // would only learn of the task when it finished.
        if let (Some(detached), Some(events)) = (result.detached, &ctx.events) {
            let _ = events
                .send(crate::agent::AgentEvent::TaskStarted {
                    id: detached.id,
                    command: args.command.clone(),
                })
                .await;
        }
        // taken before the merge, which leaves nothing in `stderr`
        let streams = (!result.stderr.trim_end().is_empty()).then(|| {
            let cut = |text: &str| {
                crate::tools::truncate_output_without_spill(text.to_string(), execute_cap())
            };
            Box::new(crate::tools::Streams {
                stdout: cut(&result.stdout),
                stderr: cut(&result.stderr),
            })
        });
        if args.merge_streams {
            merge_streams(&mut result);
        }
        if result.interrupted {
            let printed = ctx.truncate(printed(&result), execute_cap());
            return Err(interrupted(self.name(), &printed));
        }
        let mut output = render_command_result(&result, ctx);
        note_pipeline_failure(&mut output, &args.command, &result);
        output.streams = streams;
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Temp project dir removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("wizard-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn ctx(&self) -> ToolContext {
            ToolContext::new(&self.0)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The capture is bounded, and it keeps both ends.
    ///
    /// The reader appends into a bounded buffer as chunks arrive, so a command
    /// that writes forever, `execute({"command": "yes", "timeout_secs": 600})`,
    /// cannot buy its whole timeout worth of memory inside the agent process.
    /// A *tail* alone would not do: the model is shown head + tail, and a
    /// failure usually announces itself on the first line.
    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_commands_run_in_the_project_with_both_streams() {
        let tmp = TempDir::new();
        let run = |command: &'static str| {
            let ctx = tmp.ctx();
            async move {
                ExecuteTool
                    .execute(json!({ "command": command }), &ctx)
                    .await
                    .unwrap()
            }
        };
        let out = run("(Get-Location).Path").await;
        let there = crate::platform::paths::canonicalize(out.content.trim()).unwrap();
        assert_eq!(there, crate::platform::paths::canonicalize(&tmp.0).unwrap());
        let out = run("cmd /c 'echo oops>&2& exit 3'").await;
        assert!(out.is_error);
        assert!(out.content.contains("stderr:\noops"), "{}", out.content);
        assert!(out.content.ends_with("exit code: 3"), "{}", out.content);
    }

    /// The program the shell started has to go too, or its pipe holds the call
    /// open and it runs on unseen.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_timeout_ends_what_powershell_started() {
        let tmp = TempDir::new();
        let started = Instant::now();
        ExecuteTool
            .execute(
                json!({
                    "command": "cmd /c 'ping -n 60 127.0.0.1 >nul & echo late>late.txt'",
                    "timeout_secs": 4,
                    "kill_on_timeout": true
                }),
                &tmp.ctx(),
            )
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(!tmp.0.join("late.txt").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn task_kill_ends_a_background_tree() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        ExecuteTool
            .execute(
                json!({
                    "command": "$p = Start-Process -PassThru -NoNewWindow ping '-n 60 127.0.0.1'; $p.Id | Out-File -Encoding ascii pid; Wait-Process $p.Id",
                    "run_in_background": true
                }),
                &ctx,
            )
            .await
            .unwrap();
        let wait = |done: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(20);
            while !done() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            done()
        };
        let pid = || -> Option<u32> {
            std::fs::read_to_string(tmp.0.join("pid"))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        assert!(wait(&|| pid().is_some()));
        let ping = pid().unwrap();
        assert!(crate::platform::process::alive(ping));
        assert!(ctx.tasks.kill(1));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(wait(&|| !crate::platform::process::alive(ping)));
    }

    #[test]
    fn a_command_that_writes_forever_cannot_grow_the_buffer_forever() {
        let mut buf = CappedBuffer::default();
        let chunk = vec![b'y'; 8192];
        // Twice the total cap, in the 8 KiB reads the pipe actually delivers.
        let rounds = 2 * (CAPTURE_HEAD_BYTES + CAPTURE_TAIL_BYTES) / chunk.len();
        for _ in 0..rounds {
            buf.append(&chunk);
        }
        assert_eq!(buf.head.len(), CAPTURE_HEAD_BYTES);
        assert_eq!(buf.tail.len(), CAPTURE_TAIL_BYTES);
        assert!(buf.dropped > 0, "the middle is what gets dropped");

        // Under the cap nothing is touched, and the two halves join without a
        // marker or a lost byte.
        let mut small = CappedBuffer::default();
        small.append(b"first line\n");
        small.append("second line \u{2014} with a dash\n".as_bytes());
        assert_eq!(
            small.into_string(),
            "first line\nsecond line \u{2014} with a dash\n"
        );

        // Over it, both ends survive and the gap says how much did not.
        let mut split = CappedBuffer::default();
        split.append(b"HEAD");
        split.append(&vec![b'.'; CAPTURE_HEAD_BYTES + CAPTURE_TAIL_BYTES]);
        split.append(b"TAIL");
        let text = split.into_string();
        assert!(text.starts_with("HEAD"), "the head is kept");
        assert!(text.ends_with("TAIL"), "the tail is kept");
        assert!(
            text.contains("bytes omitted from the middle"),
            "the gap is named rather than silently closed"
        );
    }

    /// Two sessions in one process each run commands with their own settings
    /// `env`; building the second used to replace the first's.
    #[cfg(unix)]
    #[tokio::test]
    async fn execute_runs_with_its_own_sessions_env() {
        let tmp = TempDir::new();
        let a = tmp.ctx().with_env(&[("WIZ_SESSION".into(), "a".into())]);
        let b = tmp.ctx().with_env(&[("WIZ_SESSION".into(), "b".into())]);
        for (ctx, want) in [(&a, "a"), (&b, "b"), (&a, "a")] {
            let out = ExecuteTool
                .execute(json!({ "command": "echo $WIZ_SESSION" }), ctx)
                .await
                .unwrap();
            assert_eq!(out.content, want);
        }
    }

    #[tokio::test]
    async fn execute_captures_stdout() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(json!({ "command": "echo spellbook" }), &tmp.ctx())
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "spellbook");
    }

    /// A 20 KB grep is under the shared 30 KB tool cap but past `execute`'s
    /// own, so it comes back cut to the head and tail.
    #[tokio::test]
    async fn execute_output_past_16_kb_is_cut() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(
                json!({ "command": "seq 1 1200 | sed 's/$/ matched line/'" }),
                &tmp.ctx(),
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(out.content.len() > 4_000, "{}", out.content.len());
        assert!(out.content.len() <= EXECUTE_CAP, "{}", out.content.len());
        // Another test may have a spill sink installed, which puts the notice
        // after the tail; either way the tail is kept.
        assert!(out.content.contains("1200 matched line"), "{}", out.content);
    }

    /// An `apt-get install` piped into `tail` that fails must fail the
    /// pipeline rather than report `tail`'s status, or the model goes on
    /// building against a package that was never installed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_pipeline_whose_first_stage_fails_reports_failure() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(
                json!({ "command": "sh -c 'echo boom >&2; exit 100' | tail -1" }),
                &tmp.ctx(),
            )
            .await
            .unwrap();
        assert!(out.is_error, "{}", out.content);
        assert!(out.content.ends_with("exit code: 100"), "{}", out.content);
        assert!(
            out.content.contains("a stage of the pipeline failed"),
            "the code is the stage's, and the result says so: {}",
            out.content
        );
    }

    #[tokio::test]
    async fn a_successful_pipeline_still_succeeds() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(
                json!({ "command": "printf 'a\\nb\\n' | grep b | tr b B" }),
                &tmp.ctx(),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "B");
    }

    /// `pipefail` changes what a pipeline's status is, not what the shell does
    /// with it. A stage that is *meant* to fail inside `||`, `if` or `!` is
    /// still handled by the command itself, and the tool still reports the
    /// success the command reached.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_handled_non_zero_stage_is_not_turned_into_a_failure() {
        let tmp = TempDir::new();
        for command in [
            "false | cat || echo handled",
            "if echo x | grep -q y; then echo found; else echo handled; fi",
            "! (false | cat) && echo handled",
            "echo handled | grep handled",
        ] {
            let out = ExecuteTool
                .execute(json!({ "command": command }), &tmp.ctx())
                .await
                .unwrap();
            assert!(!out.is_error, "{command}: {}", out.content);
            assert_eq!(out.content, "handled", "{command}");
        }
    }

    /// `head` closing the pipe under its producer is how the pattern the tool
    /// description recommends ends, not a failure to report.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_producer_killed_by_sigpipe_is_not_a_failure() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(json!({ "command": "yes | head -2" }), &tmp.ctx())
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "y\ny");
    }

    /// A command with no pipeline keeps its plain exit-code line: the note
    /// would be false, and the TUI splits the last line on it.
    #[tokio::test]
    async fn a_plain_command_failure_is_not_annotated() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(json!({ "command": "exit 3" }), &tmp.ctx())
            .await
            .unwrap();
        assert!(out.is_error);
        assert_eq!(out.content, "exit code: 3");
    }

    #[test]
    fn pipelines_are_told_from_or_lists_and_quoted_bars() {
        assert!(has_pipeline("apt-get install -y python3 | tail -20"));
        assert!(has_pipeline("a && b | c"));
        assert!(has_pipeline("x || y | z"));
        assert!(!has_pipeline("test -f a || echo no"));
        assert!(!has_pipeline("grep 'a|b' file"));
        assert!(!has_pipeline("echo \"a | b\""));
        assert!(!has_pipeline("echo a \\| b"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn execute_runs_in_project_root() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(json!({ "command": "pwd" }), &tmp.ctx())
            .await
            .unwrap();
        let reported = crate::platform::paths::canonicalize(out.content.trim()).unwrap();
        let expected = crate::platform::paths::canonicalize(&tmp.0).unwrap();
        assert_eq!(reported, expected);
    }

    /// Poll `id` until it stops running, or give up after `limit`.
    #[cfg(unix)]
    async fn settle(tasks: &Arc<super::super::tasks::TaskRegistry>, id: u32, limit: Duration) {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if tasks.status(id).is_some_and(|status| status.is_finished()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("background task #{id} never finished");
    }

    /// The budget is how long the *turn* waits, not how long the command is
    /// allowed to live. Reaching it hands the command to the background task
    /// registry, and the result says so as a success: there is a task id, the
    /// command is still running, and the model has something to do next
    /// besides re-run it under a bigger number.
    #[tokio::test]
    async fn a_command_that_outlives_its_budget_becomes_a_background_task() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        let out = ExecuteTool
            .execute(json!({ "command": "sleep 5", "timeout_secs": 1 }), &ctx)
            .await
            .unwrap();
        assert!(
            !out.is_error,
            "a handover is not a failure: {}",
            out.content
        );
        assert!(
            out.content.contains("background task #1"),
            "{}",
            out.content
        );
        assert_eq!(
            ctx.tasks.status(1),
            Some(super::super::tasks::TaskStatus::Running)
        );
        ctx.tasks.kill_all();
    }

    /// What the command said before the handover comes back with it, and what
    /// it says *after* keeps landing in the task's buffer. The reader survives
    /// the switch, it has to, because the pipe handle moved into it when the
    /// command started and cannot be handed over separately.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_handed_over_command_keeps_capturing_where_it_left_off() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        let out = ExecuteTool
            .execute(
                json!({
                    "command": "echo started; echo warn >&2; sleep 2; echo finished",
                    "timeout_secs": 1
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("started"), "{}", out.content);
        assert!(out.content.contains("stderr:\nwarn"), "{}", out.content);
        assert!(
            !out.content.contains("finished"),
            "the last line had not been written yet: {}",
            out.content
        );

        settle(&ctx.tasks, 1, Duration::from_secs(10)).await;
        let (task, output) = ctx.tasks.output(1, 20_000).expect("the task exists");
        assert_eq!(task.status, super::super::tasks::TaskStatus::Done(0));
        for expected in ["started", "warn", "finished"] {
            assert!(
                output.contains(expected),
                "{expected:?} missing from the task buffer: {output}"
            );
        }
    }

    /// The handover carries the whole process group with it, so `task_kill`
    /// reaches a grandchild the shell forked, the same guarantee a timeout
    /// kill gives.
    #[cfg(unix)]
    #[tokio::test]
    async fn task_kill_reaches_a_handed_over_process_group() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        // The subshell is a grandchild of the shell we spawned; without the
        // group kill it would survive and write the marker file.
        let out = ExecuteTool
            .execute(
                json!({
                    "command": "(sleep 2 && touch grandchild-survived) & echo spawned; sleep 30",
                    "timeout_secs": 1
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.content.contains("spawned"), "{}", out.content);
        assert!(ctx.tasks.kill(1), "the handed-over task is killable");
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(
            !tmp.0.join("grandchild-survived").exists(),
            "grandchild must be killed with the group"
        );
    }

    /// Every caller that is not `execute` gets the kill-at-budget contract: the
    /// budget ends the command, the partial output comes back, and the whole
    /// process group goes with it. A `git diff` or an `rg` that outlives its
    /// budget has nothing left to give and nobody to hand a task id to.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_internal_command_is_still_killed_at_its_budget() {
        let tmp = TempDir::new();
        let result = run_command(
            "search_files",
            sh(
                "(sleep 2 && touch grandchild-survived) & echo spawned; sleep 30",
                &tmp.0,
            ),
            Duration::from_secs(1),
        )
        .await
        .expect("the command ran");
        assert_eq!(result.timed_out, Some(1));
        assert!(result.detached.is_none());
        assert!(result.stdout.contains("spawned"), "{}", result.stdout);
        let out = render_command_result(&result, &ToolContext::new(std::env::temp_dir()));
        assert!(out.is_error);
        assert!(
            out.content.contains("output above is partial"),
            "{}",
            out.content
        );
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(
            !tmp.0.join("grandchild-survived").exists(),
            "grandchild must be killed with the group"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn execute_nonzero_exit_is_tool_output_error() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(json!({ "command": "echo oops >&2; exit 3" }), &tmp.ctx())
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("stderr:\noops"));
        assert!(out.content.contains("exit code: 3"));
    }

    #[tokio::test]
    async fn execute_success_with_no_output_says_so() {
        let tmp = TempDir::new();
        let out = ExecuteTool
            .execute(json!({ "command": "true" }), &tmp.ctx())
            .await
            .unwrap();
        assert!(!out.is_error);
        assert_eq!(out.content, "(command succeeded with no output)");
    }

    #[tokio::test]
    async fn execute_rejects_empty_command() {
        let tmp = TempDir::new();
        let err = ExecuteTool
            .execute(json!({ "command": "   " }), &tmp.ctx())
            .await
            .expect_err("blank command must be rejected");
        assert!(matches!(err, ToolError::InvalidArgs { .. }));
    }

    /// A command that signals the process running the agent is refused before
    /// anything runs, in the foreground and as a background task.
    ///
    /// `kill -0` sends nothing, so a failure of the guard fails this test instead of
    /// ending the run that reports it. The `touch` proves the refused line
    /// never started.
    #[cfg(unix)]
    #[tokio::test]
    async fn execute_refuses_a_command_that_signals_the_host() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        let host = std::process::id();
        for background in [false, true] {
            let out = ExecuteTool
                .execute(
                    json!({
                        "command": format!("touch ran; kill -0 {host}"),
                        "run_in_background": background,
                    }),
                    &ctx,
                )
                .await
                .expect("a refusal is a result the model reads, not a tool failure");
            assert!(out.is_error, "background={background}: {}", out.content);
            assert!(
                out.content.starts_with("Refused, and not run"),
                "{}",
                out.content
            );
            assert!(
                out.content.contains(&format!("pid {host}")),
                "the refusal names the process: {}",
                out.content
            );
            assert!(
                !tmp.0.join("ran").exists(),
                "background={background}: the refused line ran"
            );
        }

        // Signalling anything else still works.
        let out = ExecuteTool
            .execute(json!({ "command": "kill -0 $$ && echo alive" }), &ctx)
            .await
            .expect("execute");
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("alive"), "{}", out.content);
    }

    #[tokio::test]
    async fn execute_rejects_zero_timeout() {
        let tmp = TempDir::new();
        let err = ExecuteTool
            .execute(json!({ "command": "true", "timeout_secs": 0 }), &tmp.ctx())
            .await
            .expect_err("zero timeout must be rejected");
        assert!(matches!(err, ToolError::InvalidArgs { .. }));
    }

    #[tokio::test]
    async fn execute_rejects_missing_command_argument() {
        let tmp = TempDir::new();
        let err = ExecuteTool
            .execute(json!({}), &tmp.ctx())
            .await
            .expect_err("missing command must be rejected");
        assert!(matches!(err, ToolError::InvalidArgs { tool, .. } if tool == "execute"));
    }

    #[tokio::test]
    async fn execute_run_in_background_registers_a_task_and_returns_immediately() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        let out = ExecuteTool
            .execute(
                json!({ "command": "echo bg-marker", "run_in_background": true }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(
            out.content.contains("Background task #1 started."),
            "{}",
            out.content
        );

        // The task runs to completion in the registry and its output is
        // captured for the finished-task notification.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let status = ctx.tasks.status(1).expect("task registered");
            if status.is_finished() {
                assert_eq!(status, crate::tools::tasks::TaskStatus::Done(0));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "task finished");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let drained = ctx.tasks.drain_completed();
        assert_eq!(drained.len(), 1);
        assert!(drained[0].tail.contains("bg-marker"), "{}", drained[0].tail);
    }

    #[test]
    fn render_merges_stdout_and_stderr_sections() {
        let result = CommandResult {
            stdout: "out line\n".to_string(),
            stderr: "err line\n".to_string(),
            code: Some(0),
            timed_out: None,
            detached: None,
            interrupted: false,
        };
        let out = render_command_result(&result, &ToolContext::new(std::env::temp_dir()));
        assert!(!out.is_error);
        assert_eq!(out.content, "out line\nstderr:\nerr line");
    }

    #[test]
    fn render_signal_termination_is_an_error() {
        let result = CommandResult {
            stdout: String::new(),
            stderr: String::new(),
            code: None,
            timed_out: None,
            detached: None,
            interrupted: false,
        };
        let out = render_command_result(&result, &ToolContext::new(std::env::temp_dir()));
        assert!(out.is_error);
        assert_eq!(out.content, "terminated by signal");
    }

    // -- Consoles ---------------------------------------------------------
    //
    // Every test below drives a **real child process** through a real shell.
    // A mock cannot answer the question these are asking, which is whether a
    // program blocked in `read(0)` gets what a person typed: that is a fact
    // about pipes and process groups, not about our own types.

    /// `script` through the platform shell, in `dir`.
    #[cfg(unix)]
    fn sh(script: &str, dir: &std::path::Path) -> Command {
        let mut command = shell::tokio_command(script);
        command.current_dir(dir);
        command
    }

    /// Run `script` on the interactive path with `surface` consuming its event
    /// stream concurrently, which is the shape the TUI is in, and the only
    /// shape in which a console can be claimed at all.
    #[cfg(unix)]
    async fn interactive<T, Fut>(
        dir: &std::path::Path,
        script: &str,
        timeout: Duration,
        cancel: Option<crate::agent::CancelHandle>,
        surface: impl FnOnce(tokio::sync::mpsc::Receiver<crate::agent::AgentEvent>) -> Fut,
    ) -> (CommandResult, T)
    where
        Fut: std::future::Future<Output = T>,
    {
        let (events, stream) = tokio::sync::mpsc::channel(256);
        let run = run_command_interactive(
            "execute",
            sh(script, dir),
            timeout,
            script,
            &events,
            cancel.as_ref(),
            // These tests are about the console, not the handover: the budget
            // ending has to stay a kill here so the assertions can read
            // `timed_out` and the partial output off the result.
            OnTimeout::Kill,
        );
        let (result, out) = tokio::join!(run, surface(stream));
        (result.expect("the command ran"), out)
    }

    /// The console path hands over too. It is the surface a person is
    /// actually sitting in front of, so it is the one where a turn stuck
    /// behind a command is most visible, and the handover has to carry the
    /// live output stream with it, which is a different mechanism there (a
    /// channel both pumps feed) than on the plain path (two buffers).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_console_path_hands_over_at_its_budget_too() {
        let tmp = TempDir::new();
        let tasks = Arc::new(super::super::tasks::TaskRegistry::new());
        let (events, mut stream) = tokio::sync::mpsc::channel(256);
        let drain = tokio::spawn(async move { while stream.recv().await.is_some() {} });
        let result = run_command_interactive(
            "execute",
            sh("echo started; sleep 2; echo finished", &tmp.0),
            Duration::from_secs(1),
            "echo started; sleep 2; echo finished",
            &events,
            None,
            OnTimeout::Detach {
                tasks: &tasks,
                label: "echo started; sleep 2; echo finished",
            },
        )
        .await
        .expect("the command ran");

        let detached = result.detached.expect("handed over at the budget");
        assert!(result.timed_out.is_none());
        assert!(result.stdout.contains("started"), "{}", result.stdout);

        settle(&tasks, detached.id, Duration::from_secs(10)).await;
        let (task, output) = tasks.output(detached.id, 20_000).expect("the task exists");
        assert_eq!(task.status, super::super::tasks::TaskStatus::Done(0));
        assert!(output.contains("started"), "{output}");
        assert!(output.contains("finished"), "{output}");
        drop(events);
        let _ = drain.await;
    }

    /// A surface that claims the console and answers `reply` once it sees
    /// `cue` in the command's output, after thinking for `think` first.
    /// Returns every chunk it was shown, in order.
    #[cfg(unix)]
    async fn answering(
        mut stream: tokio::sync::mpsc::Receiver<crate::agent::AgentEvent>,
        cue: &'static str,
        reply: &'static str,
        think: Duration,
    ) -> Vec<String> {
        let mut writer = None;
        let mut seen = Vec::new();
        let mut answered = false;
        while let Some(event) = stream.recv().await {
            match event {
                AgentEvent::ConsoleOpened { gate, .. } => {
                    writer = Some(gate.claim().expect("the surface claims the console"));
                }
                AgentEvent::ConsoleOutput { chunk, .. } => {
                    seen.push(chunk.clone());
                    if !answered && chunk.contains(cue) {
                        answered = true;
                        tokio::time::sleep(think).await;
                        assert!(
                            writer.as_ref().expect("claimed").line(reply),
                            "the child is still reading"
                        );
                    }
                }
                AgentEvent::ConsoleClosed { .. } => break,
                _ => {}
            }
        }
        seen
    }

    /// A surface that renders and never claims: a watcher, a recorder, a peer.
    ///
    /// It returns on `ConsoleClosed` rather than on the channel closing,
    /// because the run's sender outlives the run, waiting for the channel
    /// would be waiting for the very future this one is joined with.
    #[cfg(unix)]
    async fn render_only(mut stream: tokio::sync::mpsc::Receiver<crate::agent::AgentEvent>) {
        while let Some(event) = stream.recv().await {
            if matches!(event, AgentEvent::ConsoleClosed { .. }) {
                break;
            }
        }
    }

    /// The user's whole side of a prompt: the answer is only sent once the
    /// question has actually been shown.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_interactive_command_gets_the_line_the_user_typed() {
        let tmp = TempDir::new();
        let (result, seen) = interactive(
            &tmp.0,
            r#"printf 'name? '; read answer; echo "hello $answer""#,
            Duration::from_secs(20),
            None,
            |stream| answering(stream, "name?", "wizard", Duration::ZERO),
        )
        .await;

        assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
        assert!(
            result.stdout.contains("hello wizard"),
            "the child read the typed line: {:?}",
            result.stdout
        );
        assert!(
            seen.iter().any(|chunk| chunk.contains("name?")),
            "the prompt reached the surface: {seen:?}"
        );
    }

    /// An empty line is an answer. Pressing Enter at `[Y/n]` is how a person
    /// accepts the default.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_bare_enter_answers_a_prompt_with_its_default() {
        let tmp = TempDir::new();
        let (result, _) = interactive(
            &tmp.0,
            r#"printf 'continue? [Y/n] '; read reply; echo "reply=[${reply:-Y}]""#,
            Duration::from_secs(20),
            None,
            |stream| answering(stream, "[Y/n]", "", Duration::ZERO),
        )
        .await;
        assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
        assert!(
            result.stdout.contains("reply=[Y]"),
            "an empty line reached the child and took the default: {:?}",
            result.stdout
        );
    }

    /// Output before exit. The command cannot exit until it is answered, so a
    /// surface that has been shown the prompt has been shown output from a
    /// process that is still running, which buffering until `wait()` could
    /// not do in any amount of time.
    #[cfg(unix)]
    #[tokio::test]
    async fn output_reaches_the_surface_before_the_command_exits() {
        let tmp = TempDir::new();
        let (result, prompt_seen) = interactive(
            &tmp.0,
            r#"printf 'ready? '; read x; echo "got $x""#,
            Duration::from_secs(8),
            None,
            |mut stream| async move {
                let mut writer = None;
                // Bounded: buffering until exit deadlocks here (the child is
                // waiting on us, we are waiting on the child), and the timeout
                // is what turns that deadlock into a failed assertion.
                let waited = tokio::time::timeout(Duration::from_secs(5), async {
                    while let Some(event) = stream.recv().await {
                        match event {
                            AgentEvent::ConsoleOpened { gate, .. } => writer = gate.claim(),
                            AgentEvent::ConsoleOutput { chunk, .. } if chunk.contains("ready?") => {
                                return true;
                            }
                            _ => {}
                        }
                    }
                    false
                })
                .await;
                let seen = waited.unwrap_or(false);
                if seen {
                    writer.expect("claimed").line("late");
                } else {
                    // Never shown the question. Let go, so the command stops
                    // counting as attended and its timeout can end the run,
                    // otherwise a build that buffered output until exit would
                    // hang this test instead of failing it.
                    drop(writer);
                }
                // Drain until the console *closes*, which is the run saying
                // it is done. Draining until the channel closes would
                // deadlock: the run's sender outlives the run itself.
                while let Some(event) = stream.recv().await {
                    if matches!(event, AgentEvent::ConsoleClosed { .. }) {
                        break;
                    }
                }
                seen
            },
        )
        .await;

        assert!(
            prompt_seen,
            "the prompt must be on screen while the command is still blocked on it"
        );
        assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
        assert!(result.stdout.contains("got late"), "{:?}", result.stdout);
    }

    /// The clock stops for a human. One second of budget, two and a half
    /// seconds of thinking, and the command still completes.
    #[cfg(unix)]
    #[tokio::test]
    async fn time_spent_waiting_for_the_user_is_not_spent_on_the_timeout() {
        let tmp = TempDir::new();
        let (result, _) = interactive(
            &tmp.0,
            r#"printf 'go? '; read x; echo "got $x""#,
            Duration::from_secs(1),
            None,
            |stream| answering(stream, "go?", "yes", Duration::from_millis(2_500)),
        )
        .await;
        assert_eq!(
            result.timed_out, None,
            "a command waiting on a person is not a hung command"
        );
        assert!(result.stdout.contains("got yes"), "{:?}", result.stdout);
    }

    /// And it stops only for a human. Nobody claims the console here, so there
    /// is nothing to wait for and the wall clock is the whole rule, which is
    /// what keeps this from being a way to make the timeout disappear.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unattended_prompt_still_times_out() {
        let tmp = TempDir::new();
        let (result, _) = interactive(
            &tmp.0,
            r#"printf 'go? '; read x; echo "got $x""#,
            Duration::from_secs(1),
            None,
            render_only,
        )
        .await;
        assert_eq!(result.timed_out, Some(1), "{result:?}");
    }

    /// Answering restarts the budget rather than resuming it. One and a half
    /// budgets' worth of work either side of a prompt: three seconds of
    /// unattended time in total, which one budget cannot cover and two can.
    #[cfg(unix)]
    #[tokio::test]
    async fn answering_restarts_the_timeout_budget() {
        let tmp = TempDir::new();
        let (result, _) = interactive(
            &tmp.0,
            r#"sleep 1; printf 'go? '; read x; sleep 1; echo "got $x""#,
            Duration::from_millis(1_600),
            None,
            |stream| answering(stream, "go?", "yes", Duration::ZERO),
        )
        .await;
        assert_eq!(result.timed_out, None, "{result:?}");
        assert!(result.stdout.contains("got yes"), "{:?}", result.stdout);
    }

    /// Ctrl-C reaches the process group from inside the parked call. The
    /// subshell is a grandchild of the shell we spawned; killing only the
    /// direct child would leave it to write its marker.
    #[cfg(unix)]
    #[tokio::test]
    async fn ctrl_c_during_an_interactive_command_kills_the_process_group() {
        let tmp = TempDir::new();
        let cancel = crate::agent::CancelHandle::default();
        let (result, _) = interactive(
            &tmp.0,
            "(sleep 2 && touch grandchild-survived) & printf 'go? '; read x",
            Duration::from_secs(30),
            Some(cancel.clone()),
            |mut stream| async move {
                let mut writer = None;
                while let Some(event) = stream.recv().await {
                    match event {
                        AgentEvent::ConsoleOpened { gate, .. } => writer = gate.claim(),
                        AgentEvent::ConsoleOutput { chunk, .. } if chunk.contains("go?") => {
                            // The user hits Ctrl-C instead of answering.
                            cancel.cancel();
                        }
                        AgentEvent::ConsoleClosed { .. } => break,
                        _ => {}
                    }
                }
                drop(writer);
            },
        )
        .await;

        assert_eq!(
            result.code, None,
            "killed by signal, not exited: {result:?}"
        );
        assert_eq!(result.timed_out, None, "an interrupt is not a timeout");
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert!(
            !tmp.0.join("grandchild-survived").exists(),
            "the whole process group must die with the interrupt"
        );
    }

    /// The overwhelmingly common case: a command that reads nothing, ends its
    /// output with a newline, and exits. A console costs it a pipe on fd 0 and
    /// nothing else, in particular not [`PROMPT_IDLE`], which only ever
    /// applies to output that stopped mid-line.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_reads_nothing_is_not_slowed_by_having_a_console() {
        let tmp = TempDir::new();
        let started = Instant::now();
        let (result, _) = interactive(
            &tmp.0,
            "echo spellbook",
            Duration::from_secs(20),
            None,
            render_only,
        )
        .await;
        assert_eq!(result.code, Some(0));
        assert_eq!(result.stdout.trim_end(), "spellbook");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "took {:?}",
            started.elapsed()
        );
    }

    /// A surface that records whether the command ever said it was waiting.
    /// Returns `true` if `ConsoleWaiting` arrived before the console closed.
    #[cfg(unix)]
    async fn waited(mut stream: tokio::sync::mpsc::Receiver<crate::agent::AgentEvent>) -> bool {
        let mut waiting = false;
        while let Some(event) = stream.recv().await {
            match event {
                AgentEvent::ConsoleWaiting { .. } => waiting = true,
                AgentEvent::ConsoleClosed { .. } => break,
                _ => {}
            }
        }
        waiting
    }

    /// The reported bug, at the tool: a command that finishes its line and
    /// exits is working, not asking. Announcing it as waiting is what took the
    /// composer away from the agent for the whole of every `ls`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_ends_its_line_never_says_it_is_waiting() {
        let tmp = TempDir::new();
        let (result, waiting) = interactive(
            &tmp.0,
            "echo spellbook",
            Duration::from_secs(20),
            None,
            waited,
        )
        .await;
        assert_eq!(result.code, Some(0));
        assert!(!waiting, "a whole line and an exit is not a question");
    }

    /// And the case the console exists for: output that stops mid-line and
    /// stays there is a question, and the surface is told so.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_parked_mid_line_says_it_is_waiting() {
        let tmp = TempDir::new();
        let (_result, waiting) = interactive(
            &tmp.0,
            r#"printf 'continue? [Y/n] '; read answer"#,
            Duration::from_secs(2),
            None,
            waited,
        )
        .await;
        assert!(
            waiting,
            "a cursor parked at the end of a line is the shape of a prompt"
        );
    }

    /// A run with no human keeps `/dev/null` on fd 0: the command reads EOF at
    /// once and finishes, rather than parking on a pipe nobody will write to
    /// until the timeout kills it. This is the headless shape, an event
    /// channel, but nobody reading it, and it is deliberately *not* derived
    /// from `events.is_some()`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_with_no_human_reads_eof_instead_of_blocking() {
        let tmp = TempDir::new();
        let (events, mut stream) = tokio::sync::mpsc::channel(64);
        let ctx = ToolContext::new(&tmp.0).with_events(events);
        assert_eq!(ctx.console, ConsoleAccess::None, "the default is no human");

        let started = Instant::now();
        let out = ExecuteTool
            .execute(
                json!({
                    "command": r#"printf 'go? '; read x; echo "[$x]""#,
                    "timeout_secs": 20
                }),
                &ctx,
            )
            .await
            .unwrap();

        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("[]"), "{}", out.content);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "it must not sit out the budget: {:?}",
            started.elapsed()
        );
        assert!(
            stream.try_recv().is_err(),
            "no console may be announced where nobody can answer it"
        );
    }

    /// `ConsoleAccess::Interactive` is not enough on its own: without an event
    /// channel there is nobody the console could be announced *to*, and a
    /// command that opened one would park on a question only the model could
    /// answer. That is the case a subagent is in, and the reason its context
    /// forces both fields.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_declared_console_with_no_event_stream_still_runs_unattended() {
        let tmp = TempDir::new();
        let mut ctx = ToolContext::new(&tmp.0);
        ctx.console = ConsoleAccess::Interactive;
        let out = ExecuteTool
            .execute(
                json!({ "command": r#"read x; echo "[$x]""#, "timeout_secs": 20 }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.content.contains("[]"), "{}", out.content);
    }

    /// The boundary that keeps the agent out of its own prompts: a console is
    /// claimable exactly once, by whoever gets there first, and the model never
    /// sees an [`AgentEvent`] at all.
    #[test]
    fn a_console_can_be_claimed_exactly_once() {
        let (gate, _host) = ConsoleGate::open();
        assert!(gate.claim().is_some(), "the first consumer gets the writer");
        assert!(
            gate.claim().is_none(),
            "a teed stream must not produce a second author of the child's input"
        );
    }

    /// A ticket that came off a wire (a recording voids `gate` to 0 on the way
    /// out) claims nothing, so watching a peer never becomes typing into a
    /// peer's shell.
    #[test]
    fn a_voided_console_ticket_claims_nothing() {
        let voided: ConsoleGate = serde_json::from_str("0").expect("a ticket is a number");
        assert!(voided.claim().is_none());
    }

    /// Whether `pid` is still a live process. A zombie is not: its parent has
    /// not reaped it yet, but it is not running anything.
    #[cfg(unix)]
    fn running(pid: i32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").starts_with(" Z"))
    }

    /// Poll until `path` holds a pid, then return it.
    #[cfg(unix)]
    async fn pid_in(path: &std::path::Path) -> i32 {
        for _ in 0..200 {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} never appeared", path.display());
    }

    #[cfg(unix)]
    async fn gone(pid: i32) -> bool {
        for _ in 0..200 {
            if !running(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// A deadline, an interrupt and a stopped sub-run all cancel a command by
    /// dropping the future waiting on it. `kill_on_drop` reaped the shell and
    /// left what the shell had forked.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropping_a_running_command_kills_everything_it_started() {
        let tmp = TempDir::new();
        let mut command = shell::tokio_command("sleep 300 & echo $! > child.pid; wait");
        command.current_dir(&tmp.0);
        let run = run_command("test", command, Duration::from_secs(300));
        let dropped = tokio::time::timeout(Duration::from_millis(500), run).await;
        assert!(dropped.is_err(), "the command was still running");
        let child = pid_in(&tmp.0.join("child.pid")).await;
        assert!(gone(child).await, "the forked sleep outlived the drop");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_two_streams_are_kept_apart_beside_the_merged_text() {
        for merge_streams in [false, true] {
            let out = ExecuteTool
                .execute(
                    serde_json::json!({
                        "command": "echo out; echo err >&2",
                        "merge_streams": merge_streams,
                    }),
                    &ToolContext::new("."),
                )
                .await
                .unwrap();
            let streams = out.streams.expect("something went to stderr");
            assert_eq!(streams.stdout.trim_end(), "out");
            assert_eq!(streams.stderr.trim_end(), "err");
            assert!(out.content.contains("err"), "{}", out.content);
        }
    }

    /// What the command had printed when the user stopped it stays in the
    /// result, on both capture paths.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_interrupt_keeps_what_the_command_printed() {
        for console in [ConsoleAccess::None, ConsoleAccess::Interactive] {
            let tmp = TempDir::new();
            let cancel = crate::agent::CancelHandle::default();
            let (events, mut seen) = tokio::sync::mpsc::channel(64);
            let ctx = ToolContext {
                cancel: Some(cancel.clone()),
                console,
                events: Some(events),
                ..tmp.ctx()
            };
            let marker = tmp.0.join("printed");
            let interrupt = async {
                while !marker.exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                cancel.cancel();
            };
            let drain = async { while seen.recv().await.is_some() {} };
            let run = async {
                let result = ExecuteTool
                    .execute(
                        json!({ "command": "echo to-out; echo to-err >&2; touch printed; sleep 30" }),
                        &ctx,
                    )
                    .await;
                drop(ctx);
                result
            };
            let (result, (), ()) = tokio::join!(run, interrupt, drain);
            let err = format!("{:#}", anyhow::Error::new(result.expect_err("stopped")));
            assert!(err.contains("interrupted by the user"), "{err}");
            assert!(
                err.contains("to-out\nstderr:\nto-err"),
                "{console:?}: {err}"
            );
        }
    }

    /// `execute` watches the turn's cancel handle outside a console too.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_interrupt_kills_a_foreground_command_and_what_it_forked() {
        let tmp = TempDir::new();
        let cancel = crate::agent::CancelHandle::default();
        let ctx = ToolContext {
            cancel: Some(cancel.clone()),
            ..tmp.ctx()
        };
        let pid_file = tmp.0.join("child.pid");
        let interrupt = async {
            let child = pid_in(&pid_file).await;
            cancel.cancel();
            child
        };
        let started = Instant::now();
        let (result, child) = tokio::join!(
            ExecuteTool.execute(
                json!({ "command": "sleep 300 & echo $! > child.pid; wait", "timeout_secs": 300 }),
                &ctx,
            ),
            interrupt,
        );
        let err = result.expect_err("an interrupted command has no result");
        assert!(format!("{:#}", anyhow::Error::new(err)).contains("interrupted by the user"));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(gone(child).await, "the forked sleep outlived the interrupt");
    }

    /// Something that left the group (`setsid`, double-forked) holds the pipe on
    /// past the kill. Waiting for it as long as the turn waits for a call lost
    /// everything the command had printed.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_interrupt_does_not_wait_for_what_left_the_group_holding_the_pipe() {
        for console in [ConsoleAccess::None, ConsoleAccess::Interactive] {
            let tmp = TempDir::new();
            let cancel = crate::agent::CancelHandle::default();
            let (events, mut seen) = tokio::sync::mpsc::channel(64);
            let ctx = ToolContext {
                cancel: Some(cancel.clone()),
                console,
                events: Some(events),
                ..tmp.ctx()
            };
            let left = tmp.0.join("left.pid");
            let interrupt = async {
                let left = pid_in(&left).await;
                cancel.cancel();
                (left, Instant::now())
            };
            let drain = async { while seen.recv().await.is_some() {} };
            let run = async {
                let result = ExecuteTool
                    .execute(
                        json!({ "command": "echo hello; (setsid sh -c 'echo $$ > left.pid; exec sleep 30' &); sleep 30" }),
                        &ctx,
                    )
                    .await;
                let ended = Instant::now();
                drop(ctx);
                (result, ended)
            };
            let ((result, ended), (left, cancelled), ()) = tokio::join!(run, interrupt, drain);
            // SAFETY: plain kill of the process this test started.
            unsafe { libc::kill(left, libc::SIGKILL) };
            let err = format!("{:#}", anyhow::Error::new(result.expect_err("stopped")));
            assert!(err.contains("hello"), "{console:?}: {err}");
            // the turn gives a call 2 s before it drops it
            let waited = ended - cancelled;
            assert!(
                waited < Duration::from_millis(1500),
                "{console:?}: {waited:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_moved_for_a_message_does_not_say_ctrl_b() {
        let tmp = TempDir::new();
        let cancel = crate::agent::CancelHandle::default();
        let ctx = ToolContext {
            cancel: Some(cancel.clone()),
            ..tmp.ctx()
        };
        let send = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            ctx.inbox
                .push(crate::tools::subagent_tasks::FROM_USER, "how is it going?");
            ctx.inbox.urge();
            cancel.background();
        };
        let (out, ()) = tokio::join!(
            ExecuteTool.execute(json!({ "command": "sleep 30", "timeout_secs": 300 }), &ctx),
            send
        );
        let out = out.unwrap();
        ctx.tasks.kill(1);
        assert!(
            out.content.contains("the user sent a message")
                && out.content.contains("background task #1"),
            "{}",
            out.content
        );
        assert!(!out.content.contains("ctrl+b"), "{}", out.content);
    }

    /// Ctrl+B: the running command becomes a task, the call returns at once, and the command
    /// keeps running. A request made while nothing waits does not reach the next command.
    #[cfg(unix)]
    #[tokio::test]
    async fn ctrl_b_moves_a_running_command_to_a_task_and_a_stray_one_is_dropped() {
        let tmp = TempDir::new();
        let cancel = crate::agent::CancelHandle::default();
        let ctx = ToolContext {
            cancel: Some(cancel.clone()),
            ..tmp.ctx()
        };
        cancel.background();
        let quick = ExecuteTool
            .execute(json!({ "command": "echo quick" }), &ctx)
            .await
            .unwrap();
        assert!(quick.content.contains("quick"), "{}", quick.content);
        assert!(!quick.content.contains("background task"));

        let press = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            cancel.background();
        };
        let started = Instant::now();
        let (out, ()) = tokio::join!(
            ExecuteTool.execute(
                json!({ "command": "echo started; sleep 30", "timeout_secs": 300 }),
                &ctx
            ),
            press
        );
        let out = out.unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(out.content.contains("started"), "{}", out.content);
        assert!(
            out.content.contains("moved it to the background (ctrl+b)")
                && out.content.contains("background task #1"),
            "{}",
            out.content
        );
        assert!(
            ctx.tasks.status(1).is_some_and(|s| !s.is_finished()),
            "the command keeps running"
        );
        ctx.tasks.kill(1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_running_command_reports_its_newest_output() {
        let tmp = TempDir::new();
        let (events, mut seen) = mpsc::channel(64);
        let ctx = tmp.ctx().with_events(events);
        let out = ExecuteTool
            .execute(
                json!({ "command": "echo one; sleep 4; echo two >&2" }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        let mut tails = Vec::new();
        while let Ok(AgentEvent::ToolOutputTail(tail)) = seen.try_recv() {
            tails.push(tail);
        }
        // A busy machine can be late enough to report the second line too.
        assert_eq!(tails.first().map(String::as_str), Some("one\n"));
        let sent = tails.len();
        tails.dedup();
        assert_eq!(tails.len(), sent, "nothing new, nothing sent");
    }

    /// Nobody reads the channel and the command prints far more than is kept: it still ends.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_flood_of_output_does_not_wait_for_the_surface() {
        let tmp = TempDir::new();
        let (events, mut seen) = mpsc::channel(1);
        let ctx = tmp.ctx().with_events(events);
        let started = Instant::now();
        let out = ExecuteTool
            .execute(json!({ "command": "seq 1000000; sleep 1" }), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error);
        assert!(started.elapsed() < Duration::from_secs(10));
        let Ok(AgentEvent::ToolOutputTail(tail)) = seen.try_recv() else {
            panic!("nothing was reported while the command ran");
        };
        assert!(tail.len() <= LIVE_TAIL_BYTES, "{}", tail.len());
        // Taken wherever the flood had got to, and cut at the start of a line.
        let mut lines = tail.lines().map(|line| line.parse::<u32>().unwrap());
        let (first, second) = (lines.next().unwrap(), lines.next().unwrap());
        assert_eq!(second, first + 1, "{tail:.40}");
    }

    /// A command whose budget is a kill (the git tools, scripted tools) is not the user's to move.
    #[cfg(unix)]
    #[tokio::test]
    async fn ctrl_b_leaves_a_kill_on_timeout_command_alone() {
        let cancel = crate::agent::CancelHandle::default();
        let press = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.background();
        };
        let mut command = Command::new("sleep");
        command.arg("1");
        let (result, ()) = tokio::join!(
            run_command_with(
                "t",
                command,
                Duration::from_millis(600),
                OnTimeout::Kill,
                Some(&cancel),
                None,
            ),
            press
        );
        let result = result.unwrap();
        assert!(result.detached.is_none(), "{result:?}");
        assert!(result.timed_out.is_some(), "{result:?}");
    }

    /// **The case that has to be allowed.** A service started the way the
    /// tool description says, `nohup <cmd> > log 2>&1 &`, belongs to nobody
    /// once its command has returned: not to the guard, not to a later
    /// interrupt, and not to the end of the run.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_service_started_with_nohup_outlives_its_command_and_the_run() {
        let tmp = TempDir::new();
        let cancel = crate::agent::CancelHandle::default();
        let ctx = ToolContext {
            cancel: Some(cancel.clone()),
            ..tmp.ctx()
        };
        let out = ExecuteTool
            .execute(
                json!({ "command": "nohup sleep 300 > /dev/null 2>&1 & echo $! > server.pid" }),
                &ctx,
            )
            .await
            .expect("the command returns at once");
        assert!(!out.is_error, "{}", out.content);
        let server = pid_in(&tmp.0.join("server.pid")).await;

        // The run is interrupted, and then ends.
        cancel.cancel();
        ctx.tasks.stop_all(Duration::from_secs(2)).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(running(server), "the service was killed with the run");
        // SAFETY: the pid is the sleep this test started a moment ago.
        unsafe { libc::kill(server, libc::SIGKILL) };
    }

    /// The other half: a background task is the run's own, and the end of the
    /// run takes it, waited for, with everything it forked.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn stopping_the_run_kills_its_background_tasks_before_returning() {
        let tmp = TempDir::new();
        let ctx = tmp.ctx();
        ExecuteTool
            .execute(
                json!({
                    "command": "sleep 300 & echo $! > child.pid; wait",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await
            .expect("started");
        let child = pid_in(&tmp.0.join("child.pid")).await;
        ctx.tasks.stop_all(Duration::from_secs(2)).await;
        assert!(
            !running(child),
            "stop_all returned with the task still alive"
        );
    }

    /// Told background tasks died at 30 minutes and that a job needing longer
    /// belonged under `nohup`, a model killed its queued build and restarted
    /// it detached, where it outlived the run. A long build is a background
    /// task like any other, and the way to wait for one is `wait=true`.
    #[test]
    fn a_long_job_is_waited_for_not_detached() {
        let moved = render_command_result(
            &CommandResult {
                stdout: String::new(),
                stderr: String::new(),
                code: None,
                timed_out: None,
                interrupted: false,
                detached: Some(Detached {
                    id: 1,
                    after: 30,
                    by_user: false,
                }),
            },
            &ToolContext::new("."),
        );
        for text in [ExecuteTool.description(), moved.content.as_str()] {
            assert!(!text.contains("killed after"), "{text}");
            assert!(!text.contains("needs longer"), "{text}");
            assert!(text.contains("wait=true"), "{text}");
        }
    }

    #[test]
    fn render_timeout_without_output_says_so() {
        let result = CommandResult {
            stdout: String::new(),
            stderr: String::new(),
            code: None,
            timed_out: Some(30),
            detached: None,
            interrupted: false,
        };
        let out = render_command_result(&result, &ToolContext::new(std::env::temp_dir()));
        assert!(out.is_error);
        assert_eq!(
            out.content,
            "command timed out after 30s and was killed (no output produced)"
        );
    }
}

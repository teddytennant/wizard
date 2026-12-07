//! `wizard acp` as an `agent_core::Backend`.
//!
//! The process speaks ACP (JSON-RPC 2.0, one message per line) on stdio.
//! [`core::Core`] holds all the protocol logic with no I/O; this file owns the
//! child process and the three tasks around it (stdout reader, stderr ring,
//! stdin writer) plus the actor loop that joins them to the frontend's channels.
//!
//! Choices that are not obvious from the event model:
//!
//! * **Slash commands.** A prompt that starts with `/` and names a command in
//!   the server's advertised list is a command turn: its message text is held
//!   back and delivered as one `Notice(Info)` just before `TurnEnd`, so the UI
//!   can show it as a result. Tool events inside the turn still stream live.
//!   Any other `/word` (paths, custom commands) goes to the model and streams
//!   as `TextDelta`.
//! * **Usage.** ACP carries no usage. After each ordinary turn (and `/compact`)
//!   the backend runs a hidden `/status`, which the server answers locally
//!   without a model call and without touching the transcript, and parses the
//!   session totals into `Usage { input_tokens, output_tokens, context_tokens }`
//!   (cumulative for the session; cache tokens, window size and cost stay
//!   zero/`None`). `~/.wizard/usage.jsonl` is not used: it is written once at
//!   process exit, with no session id.
//! * **Sessions.** `Ready` is emitted once per session switch, not once per
//!   process: after `NewSession` and `LoadSession` too. A load emits `History`
//!   first (and `Todos` if the replayed transcript had a todo list), then
//!   `Ready` with the loaded session's config. The server resets model, effort
//!   and mode to the config defaults on every load.
//! * **Prompts while busy** are queued and sent when the turn ends; the server
//!   leaves a prompt that arrives mid-turn unanswered forever. `Cancel` drops
//!   the queue. Session switches and option changes mid-turn give a
//!   `Notice(Warn)` and do nothing.
//! * **Steers** go to the running turn as a `_wizard/steer` notification. wizard reads one
//!   at the top of its next step and says so by sending the text back as a
//!   `user_message_chunk`, which becomes `Steered { read: true }`. One the turn ended
//!   without reading is sent as the next prompt, ahead of the queue, and a `Cancel` keeps
//!   it: stopping a turn after steering it means "read this now".
//! * **Subagents.** The backend asks wizard for `_wizard/subagents` in `initialize` and
//!   passes each one on as `Subagents`, again every second while a row's clock runs.
//! * **Interrupts.** `session/cancel` only lands at the next stream or tool
//!   boundary, so a running `sleep 40` would go on for 40 seconds. 300 ms after
//!   a `Cancel` the backend kills the process groups of the `execute` tools that
//!   are still running (wizard starts each as `sh -c <command>` in a group of
//!   its own; MCP servers are not touched), which makes the tool fail and the
//!   turn end. If the turn is still open `WIZARD_CANCEL_GRACE_MS` (10 s) after
//!   the cancel, or a second `Cancel` comes three seconds after the first, wizard
//!   is killed and started again on the same session (`History`, `Ready`, then a
//!   `Notice(Warn)` saying so).
//! * **Output bytes** are decoded lossily line by line; a stray non-UTF-8 byte
//!   does not end the session.
//! * **Edits.** wizard sends no diff blocks, so `ToolCall::diff` is rebuilt from
//!   the arguments: `edit_file` gives the replaced snippet (`old_string` to
//!   `new_string`), `write_file` gives the new content with `old: None`.
//! * **`[wizard] ...` chunks** (wizard's own notices and error lines, which it
//!   injects into the message stream) become `Notice(Info)` when the chunk's
//!   `_meta.wizard.level` is `info`, and `Notice(Warn)` otherwise.

pub mod core;
pub mod tools;
pub mod wire;

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

use agent_core::{Backend, BackendHandle, Event, Request};
use anyhow::Context;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::core::{Action, Core};

/// Slash commands `wizard acp` refuses by name. The frontend handles these
/// itself; they are never sent. Without the leading slash, like `SlashCommand::name`.
pub const FRONTEND_ONLY: &[&str] = &[
    "clear",
    "resume",
    "resume-claude",
    "login",
    "settings",
    "dashboard",
    "vim",
    "ui",
    "view",
    "quit",
    "exit",
];

pub struct WizardBackend;

const STDERR_LINES: usize = 64;
const STDERR_LINE_CHARS: usize = 400;
/// The longest stdout line kept. A tool result is one JSON line, so this is generous; a line
/// past it is dropped (half a JSON object parses to nothing) and reported.
const STDOUT_LINE_MAX: usize = 32 * 1024 * 1024;
/// stderr lines are only kept 400 characters of, so there is no reason to hold more.
const STDERR_LINE_MAX: usize = 16 * 1024;

/// Next `\n`-terminated line, holding at most `cap` bytes of it. What is past the cap is read
/// and thrown away, so a line without a newline in it costs `cap`, not its length. Returns the
/// text and how many bytes were dropped; `None` at the end of the stream.
async fn read_line_capped<R: AsyncBufRead + Unpin>(
    r: &mut R,
    cap: usize,
) -> std::io::Result<Option<(String, usize)>> {
    let mut line: Vec<u8> = Vec::new();
    let mut dropped = 0usize;
    let mut any = false;
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            if !any {
                return Ok(None);
            }
            break;
        }
        any = true;
        let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        let payload = if done { take - 1 } else { take };
        let keep = payload.min(cap.saturating_sub(line.len()));
        line.extend_from_slice(&chunk[..keep]);
        dropped += payload - keep;
        r.consume(take);
        if done {
            break;
        }
    }
    while matches!(line.last(), Some(b'\n' | b'\r')) {
        line.pop();
    }
    Ok(Some((String::from_utf8_lossy(&line).into_owned(), dropped)))
}
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Ring(VecDeque<String>);

impl Ring {
    fn push(&mut self, line: &str) {
        if self.0.len() == STDERR_LINES {
            self.0.pop_front();
        }
        self.0
            .push_back(line.chars().take(STDERR_LINE_CHARS).collect());
    }

    fn tail(&self, n: usize) -> String {
        let skip = self.0.len().saturating_sub(n);
        self.0
            .iter()
            .skip(skip)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The session `/ui` hands over when wizard starts this look from another one: `WIZARD_HANDOFF`
/// is JSON, and its `session` is what to resume. wizard reads the model and mode from it itself.
fn handoff_session(value: Option<&str>) -> Option<String> {
    let handoff: serde_json::Value = serde_json::from_str(value?).ok()?;
    handoff["session"].as_str().map(str::to_string)
}

/// `WIZARD_BIN`, or its old name `OPENW_WIZARD_BIN`, which the looks still set from their own
/// `*_WIZARD_BIN`.
fn wizard_bin() -> OsString {
    ["WIZARD_BIN", "OPENW_WIZARD_BIN"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .unwrap_or_else(|| OsString::from("wizard"))
}

/// `wizard --version` prints `wizard 3.7.1`. Empty when it fails or takes longer than two
/// seconds; the core then falls back to the version in the initialize answer. Runs inside the
/// backend task, so a slow binary cannot hold up the frontend's start.
async fn wizard_version(bin: &OsString) -> String {
    let run = Command::new(bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(2), run).await else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        String::new()
    } else if line.starts_with("wizard") {
        line.to_string()
    } else {
        format!("wizard {line}")
    }
}

/// How long an interrupted turn may keep running before wizard is restarted. A cooperative
/// cancel only lands at the next stream or tool boundary, so a stalled provider stream or a
/// tool that ignores its group being killed would otherwise leave the turn open forever.
/// `WIZARD_CANCEL_GRACE_MS` (or its old name `OPENW_CANCEL_GRACE_MS`) overrides it (tests).
fn cancel_grace() -> Duration {
    ["WIZARD_CANCEL_GRACE_MS", "OPENW_CANCEL_GRACE_MS"]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(10), Duration::from_millis)
}

/// Pause between `session/cancel` and killing the running tool, so wizard has seen the cancel
/// before the tool fails and cannot go on to start the next one.
const TOOL_KILL_DELAY: Duration = Duration::from_millis(300);
/// A second interrupt this long after the first one forces the restart.
const FORCE_AFTER: Duration = Duration::from_secs(3);

/// Between looks at what wizard runs while no tool does (see [`tools::Background`]). Off Linux
/// a look is a `ps` of everything.
const LOOK_EVERY: Duration = if cfg!(target_os = "linux") {
    Duration::from_secs(1)
} else {
    Duration::from_secs(5)
};
/// The least time between two cancels of one turn.
const CANCEL_EVERY: Duration = Duration::from_millis(150);
/// Between looks for something new to stop, until a turn that was cancelled ends: the agent
/// may start its command again before it sees the cancel.
const SWEEP_EVERY: Duration = Duration::from_secs(1);

/// Ask the kernel for SIGTERM when this process ends, however it ends. Runs between fork and
/// exec; if this process died before the call landed, the signal is sent now.
#[cfg(target_os = "linux")]
fn die_with_parent(command: &mut Command) {
    // SAFETY: a plain getter.
    let parent = unsafe { libc::getpid() };
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        command.pre_exec(move || {
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGTERM as libc::c_ulong,
                0,
                0,
                0,
            );
            if libc::getppid() != parent {
                libc::kill(libc::getpid(), libc::SIGTERM);
            }
            Ok(())
        });
    }
}

/// The child process and the tasks that feed it.
struct Proc {
    child: Child,
    writer: tokio::task::JoinHandle<()>,
    lines: UnboundedReceiver<Option<String>>,
    ring: Arc<Mutex<Ring>>,
    w_tx: Option<UnboundedSender<String>>,
}

fn launch(bin: &OsString, cwd: &std::path::Path) -> anyhow::Result<Proc> {
    let mut command = Command::new(bin);
    command
        .arg("acp")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // This process killed outright (`kill -9`) must not leave `wizard acp` running: SIGTERM from
    // the kernel on Linux (it drops its session files and tool processes on that), and the
    // pid in the environment so it notices by itself where there is no pdeathsig.
    command.env(agent_core::parent::ENV, std::process::id().to_string());
    #[cfg(target_os = "linux")]
    die_with_parent(&mut command);
    let mut child = command.spawn().with_context(|| {
        format!(
            "could not start `{} acp` (set WIZARD_BIN to the wizard binary)",
            bin.to_string_lossy()
        )
    })?;
    let stdin = child.stdin.take().context("no stdin on wizard acp")?;
    let stdout = child.stdout.take().context("no stdout on wizard acp")?;
    let stderr = child.stderr.take().context("no stderr on wizard acp")?;

    let ring = Arc::new(Mutex::new(Ring::default()));
    let (line_tx, lines) = unbounded_channel::<Option<String>>();
    let ring_o = ring.clone();
    tokio::spawn(async move {
        let mut r = BufReader::new(stdout);
        // `read_line_capped` decodes lossily, so one stray non-UTF-8 byte (a child that inherited
        // stdout and prints Latin-1) does not end the session, and bounds what one line costs.
        while let Ok(Some((l, dropped))) = read_line_capped(&mut r, STDOUT_LINE_MAX).await {
            if dropped > 0 {
                // half a JSON object parses to nothing; leave a trace for the crash tail
                if let Ok(mut ring) = ring_o.lock() {
                    ring.push(&format!(
                        "dropped a {} MB line from wizard",
                        (l.len() + dropped) >> 20
                    ));
                }
                continue;
            }
            if line_tx.send(Some(l)).is_err() {
                return;
            }
        }
        let _ = line_tx.send(None);
    });
    let ring_w = ring.clone();
    tokio::spawn(async move {
        let mut r = BufReader::new(stderr);
        while let Ok(Some((l, _))) = read_line_capped(&mut r, STDERR_LINE_MAX).await {
            if let Ok(mut ring) = ring_w.lock() {
                ring.push(&l);
            }
        }
    });
    let (w_tx, mut w_rx) = unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut stdin = stdin;
        while let Some(l) = w_rx.recv().await {
            if stdin.write_all(l.as_bytes()).await.is_err()
                || stdin.write_all(b"\n").await.is_err()
                || stdin.flush().await.is_err()
            {
                return;
            }
        }
        // Dropping stdin here is the EOF that tells wizard to clean up and exit.
    });
    Ok(Proc {
        child,
        writer,
        lines,
        ring,
        w_tx: Some(w_tx),
    })
}

impl Backend for WizardBackend {
    fn spawn(cwd: PathBuf, resume: Option<String>) -> anyhow::Result<BackendHandle> {
        Self::spawn_with(cwd, resume, true)
    }
}

impl WizardBackend {
    /// [`Backend::spawn`]. With `answer_unknown`, wizard answers a `/name` nothing runs as
    /// unknown rather than sending it to the model.
    pub fn spawn_with(
        cwd: PathBuf,
        resume: Option<String>,
        answer_unknown: bool,
    ) -> anyhow::Result<BackendHandle> {
        let cwd = std::path::absolute(&cwd).unwrap_or(cwd);
        let resume =
            resume.or_else(|| handoff_session(std::env::var("WIZARD_HANDOFF").ok().as_deref()));
        let bin = wizard_bin();
        let proc = launch(&bin, &cwd)?;
        let (req_tx, req_rx) = unbounded_channel();
        let (ev_tx, ev_rx) = unbounded_channel();
        agent_core::spawn_supervised(
            "the wizard driver",
            ev_tx.clone(),
            run(proc, bin, cwd, resume, req_rx, ev_tx, answer_unknown),
        );
        Ok(BackendHandle {
            tx: req_tx,
            rx: ev_rx,
        })
    }
}

/// Between the core and the frontend: turns [`Action`]s into writes and events, and keeps what
/// an interrupt needs to know about the tools that are running.
struct Link {
    ev_tx: UnboundedSender<Event>,
    /// Every tool call that has started and not finished, by id.
    running: HashSet<String>,
    /// What wizard runs that is no tool's.
    background: tools::Background,
    /// The model said or did something since this was last cleared.
    heard: bool,
    /// A `TurnEnd` went out since this was last cleared.
    turn_ended: bool,
    /// Sent right after the next `Ready`, once the transcript replay has replaced the screen.
    after_ready: Option<String>,
    /// What the session is doing, for the terminal's tab.
    status: agent_core::status::Tracker,
}

impl Link {
    /// Returns false once the frontend is gone or the backend reported Fatal.
    fn dispatch(&mut self, p: &mut Proc, actions: Vec<Action>) -> bool {
        let mut keep = true;
        for a in actions {
            match a {
                Action::Send(v) => {
                    if let Some(tx) = &p.w_tx {
                        let _ = tx.send(v.to_string());
                    }
                }
                Action::CloseStdin => p.w_tx = None,
                Action::Emit(Event::Fatal(msg)) => {
                    let t = p.ring.lock().map(|r| r.tail(6)).unwrap_or_default();
                    let text = if t.is_empty() {
                        msg
                    } else {
                        format!("{msg}\n{t}")
                    };
                    let fatal = Event::Fatal(text);
                    if self.status.on_event(&fatal) {
                        agent_core::status::post(self.status.status().clone());
                    }
                    let _ = self.ev_tx.send(fatal);
                    keep = false;
                }
                Action::Emit(e) => {
                    self.heard |= matches!(
                        e,
                        Event::TextDelta(_) | Event::ThoughtDelta(_) | Event::Tool(_)
                    );
                    match &e {
                        Event::Tool(call) => match call.status {
                            agent_core::ToolStatus::Pending | agent_core::ToolStatus::Running => {
                                if self.running.insert(call.id.clone()) {
                                    self.background.tool_started();
                                }
                            }
                            _ => {
                                self.running.remove(&call.id);
                            }
                        },
                        Event::TurnEnd(_) => {
                            self.running.clear();
                            self.turn_ended = true;
                        }
                        _ => {}
                    }
                    let ready = matches!(e, Event::Ready { .. });
                    // Before the event, so the status is there when the frontend wakes for it.
                    // `Ready` says so even with nothing changed: it is the first word from a
                    // session, and a restarted one has to say where it stands again.
                    if self.status.on_event(&e) || ready {
                        agent_core::status::post(self.status.status().clone());
                    }
                    if self.ev_tx.send(e).is_err() {
                        keep = false;
                    }
                    if ready {
                        if let Some(text) = self.after_ready.take() {
                            let _ = self.ev_tx.send(Event::Notice {
                                level: agent_core::NoticeLevel::Warn,
                                text,
                            });
                        }
                    }
                }
            }
        }
        keep
    }
}

enum End {
    /// The frontend asked for it (or went away).
    Shutdown,
    /// The backend is gone; `Fatal` has been delivered.
    Dead,
    /// An interrupt did not take: start over from the stored session.
    Restart,
}

/// Where an interrupt is: `Cancel` was sent at `at`, the tools were killed if `killed`.
struct Interrupt {
    at: Instant,
    killed: bool,
    /// When to look for more to stop.
    sweep: Instant,
    /// When the cancel was last sent.
    sent: Instant,
    /// The tools' processes, found when the cancel was sent: later their parent may be gone,
    /// and nothing would lead to them.
    found: Vec<tools::Proc>,
    /// Those that are being ended.
    ending: Vec<tools::Proc>,
}

impl Interrupt {
    /// Look again, and end everything found that is not being ended yet. What will not end is
    /// said: the turn shows as stopped.
    async fn stop(&mut self, wizard: Option<u32>, link: &Link) {
        self.found.extend(running_tools(wizard, link).await);
        let mut new: Vec<tools::Proc> = Vec::new();
        for p in std::mem::take(&mut self.found) {
            if !self.ending.contains(&p) && !new.contains(&p) {
                new.push(p);
            }
        }
        if new.is_empty() {
            return;
        }
        self.ending.extend(new.iter().cloned());
        let group = wizard.map_or(0, |w| tools::group_of(w as i32));
        let tx = link.ev_tx.clone();
        tokio::spawn(async move {
            let left = tools::end(new, group).await;
            if !left.is_empty() {
                let _ = tx.send(not_ended(&left));
            }
        });
    }
}

fn not_ended(left: &[tools::Proc]) -> Event {
    let pids: Vec<String> = left.iter().map(|p| p.pid.to_string()).collect();
    Event::Notice {
        level: agent_core::NoticeLevel::Error,
        text: format!(
            "could not stop everything: still running, pid {}",
            pids.join(", ")
        ),
    }
}

/// Everything wizard runs in groups of its own, and wizard's group.
async fn all_tools(wizard: Option<u32>) -> (Vec<tools::Proc>, i32) {
    let Some(w) = wizard.map(|w| w as i32) else {
        return (Vec::new(), 0);
    };
    let all = tools::of_tools(&tools::tree(w).await, w, &HashSet::new());
    (all, tools::group_of(w))
}

/// How long a wizard can take to list its sessions: it reads every one of them.
const LIST_WITHIN: Duration = Duration::from_secs(90);

/// The sessions, from a wizard of its own. The one the session is in answers one request at a
/// time, and a prompt or a cancel would wait behind this one. What it says besides comes too.
async fn list_sessions(bin: OsString, cwd: PathBuf) -> Vec<Event> {
    let failed = |why: String| Event::Notice {
        level: agent_core::NoticeLevel::Error,
        text: format!("Listing sessions failed: {why}"),
    };
    let mut p = match launch(&bin, &cwd) {
        Ok(p) => p,
        Err(e) => return vec![failed(format!("{e:#}"))],
    };
    let mut core = Core::listing(cwd.to_string_lossy().into_owned());
    let mut said = Vec::new();
    let listing = async {
        let mut actions = core.start();
        loop {
            for a in actions {
                match a {
                    Action::Send(v) => {
                        if let Some(tx) = &p.w_tx {
                            let _ = tx.send(v.to_string());
                        }
                    }
                    Action::CloseStdin => {}
                    Action::Emit(Event::Fatal(why)) => return said.push(failed(why)),
                    Action::Emit(e) => {
                        let failed = matches!(&e, Event::Notice { level, .. }
                            if *level == agent_core::NoticeLevel::Error);
                        let last = failed || matches!(e, Event::Sessions(_));
                        said.push(e);
                        if last {
                            return;
                        }
                    }
                }
            }
            match p.lines.recv().await {
                Some(Some(line)) => actions = core.on_line(&line),
                _ => return said.push(failed("wizard acp closed its output".into())),
            }
        }
    };
    if tokio::time::timeout(LIST_WITHIN, listing).await.is_err() {
        said.push(failed("wizard took too long".into()));
    }
    let _ = p.child.kill().await;
    said
}

/// The processes of the tools that are running now.
async fn running_tools(wizard: Option<u32>, link: &Link) -> Vec<tools::Proc> {
    match wizard.map(|w| w as i32) {
        Some(w) if !link.running.is_empty() => {
            tools::of_tools(&tools::tree(w).await, w, link.background.known())
        }
        _ => Vec::new(),
    }
}

/// The wizard that lists the sessions. It ends with this.
struct Lister(tokio::task::JoinHandle<Vec<Event>>);

impl Drop for Lister {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn listed(lister: &mut Option<Lister>) -> Vec<Event> {
    match lister {
        Some(l) => (&mut l.0).await.unwrap_or_default(),
        None => std::future::pending().await,
    }
}

async fn sleep_until_opt(t: Option<Instant>) {
    match t {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

async fn serve(
    p: &mut Proc,
    core: &mut Core,
    link: &mut Link,
    req_rx: &mut UnboundedReceiver<Request>,
    grace: Duration,
    (bin, cwd): (&OsString, &PathBuf),
    lister: &mut Option<Lister>,
) -> End {
    let actions = core.start();
    if !link.dispatch(p, actions) {
        return End::Dead;
    }
    let mut cancel: Option<Interrupt> = None;
    let mut look: Option<Instant> = None;
    loop {
        let wake = cancel.as_ref().map(|c| {
            if c.killed {
                (c.at + grace).min(c.sweep)
            } else {
                c.at + TOOL_KILL_DELAY
            }
        });
        tokio::select! {
            r = req_rx.recv() => match r {
                Some(Request::Shutdown) | None => return End::Shutdown,
                // one at a time; whoever asked meanwhile gets its answer too
                Some(Request::ListSessions) => {
                    if lister.is_none() {
                        *lister = Some(Lister(tokio::spawn(list_sessions(
                            bin.clone(),
                            cwd.clone(),
                        ))));
                    }
                }
                Some(Request::Cancel) => {
                    let active = core.turn_active();
                    let found = match &cancel {
                        None if active => running_tools(p.child.id(), link).await,
                        _ => Vec::new(),
                    };
                    let acts = core.on_request(Request::Cancel);
                    if !link.dispatch(p, acts) {
                        return End::Dead;
                    }
                    match &cancel {
                        None if active => {
                            cancel = Some(Interrupt {
                                at: Instant::now(),
                                killed: false,
                                sweep: Instant::now() + SWEEP_EVERY,
                                sent: Instant::now(),
                                found,
                                ending: Vec::new(),
                            });
                        }
                        Some(c) if c.killed && c.at.elapsed() >= FORCE_AFTER => {
                            return End::Restart;
                        }
                        _ => {}
                    }
                }
                Some(r) => {
                    if link.status.on_request(&r) {
                        agent_core::status::post(link.status.status().clone());
                    }
                    let acts = core.on_request(r);
                    if !link.dispatch(p, acts) {
                        return End::Dead;
                    }
                }
            },
            l = p.lines.recv() => match l {
                Some(Some(line)) => {
                    let acts = core.on_line(&line);
                    if !link.dispatch(p, acts) {
                        return End::Dead;
                    }
                }
                _ => {
                    let status = tokio::time::timeout(Duration::from_secs(1), p.child.wait()).await;
                    let how = match status {
                        Ok(Ok(s)) => format!("wizard acp exited ({s})"),
                        _ => "wizard acp closed its output".to_string(),
                    };
                    let acts = core.on_exit(&how);
                    link.dispatch(p, acts);
                    return End::Dead;
                }
            },
            _ = sleep_until_opt(wake) => match cancel.as_mut() {
                Some(c) if !c.killed => {
                    c.killed = true;
                    c.stop(p.child.id(), link).await;
                }
                Some(c) if c.at.elapsed() < grace => {
                    c.sweep = Instant::now() + SWEEP_EVERY;
                    c.sent = Instant::now();
                    let acts = core.cancel_again();
                    if !link.dispatch(p, acts) {
                        return End::Dead;
                    }
                    c.stop(p.child.id(), link).await;
                }
                Some(_) => return End::Restart,
                None => {}
            },
            said = listed(lister) => {
                *lister = None;
                for e in said {
                    if let Event::Sessions(s) = &e {
                        core.know_sessions(s);
                    }
                    if link.ev_tx.send(e).is_err() {
                        return End::Shutdown;
                    }
                }
                continue;
            }
            () = tokio::time::sleep(Duration::from_secs(1)), if core.subagents_live() => {
                let acts = core.tick_subagents();
                if !link.dispatch(p, acts) {
                    return End::Dead;
                }
                continue;
            }
            _ = sleep_until_opt(look) => {
                look = None;
                if let Some(w) = p.child.id().filter(|_| link.running.is_empty()) {
                    link.background.look(&tools::tree(w as i32).await, w as i32);
                    if !link.background.settled() {
                        look = Some(Instant::now() + LOOK_EVERY);
                    }
                }
                continue;
            }
        }
        // the turn goes on: it may have begun after the cancel was read
        let goes_on = std::mem::take(&mut link.heard) && !link.turn_ended;
        if let Some(c) = cancel.as_mut().filter(|_| goes_on) {
            if c.sent.elapsed() >= CANCEL_EVERY {
                c.sent = Instant::now();
                let acts = core.cancel_again();
                if !link.dispatch(p, acts) {
                    return End::Dead;
                }
            }
        }
        if link.turn_ended {
            link.turn_ended = false;
            // wizard can end the turn first and leave behind what its command started
            if let Some(mut c) = cancel.take() {
                c.stop(p.child.id(), link).await;
            }
        }
        if look.is_none() && link.running.is_empty() {
            look = Some(Instant::now() + LOOK_EVERY);
        }
    }
}

async fn run(
    mut p: Proc,
    bin: OsString,
    cwd: PathBuf,
    resume: Option<String>,
    mut req_rx: UnboundedReceiver<Request>,
    ev_tx: UnboundedSender<Event>,
    answer_unknown: bool,
) {
    let version = wizard_version(&bin).await;
    let grace = cancel_grace();
    let mut link = Link {
        ev_tx,
        running: HashSet::new(),
        heard: false,
        background: tools::Background::default(),
        turn_ended: false,
        after_ready: None,
        status: Default::default(),
    };
    let cwd_s = cwd.to_string_lossy().into_owned();
    let mut core = Core::new(cwd_s.clone(), resume, version.clone());
    core.set_answer_unknown(answer_unknown);
    let mut lister: Option<Lister> = None;
    let graceful = loop {
        match serve(
            &mut p,
            &mut core,
            &mut link,
            &mut req_rx,
            grace,
            (&bin, &cwd),
            &mut lister,
        )
        .await
        {
            End::Shutdown => break true,
            End::Dead => break false,
            End::Restart => {
                // all it runs goes with it, its background tasks too: nothing would own them
                let (all, group) = all_tools(p.child.id()).await;
                let _ = p.child.kill().await;
                let left = tools::end(all, group).await;
                if !left.is_empty() {
                    let _ = link.ev_tx.send(not_ended(&left));
                }
                link.background = tools::Background::default();
                let session = core.session_id().map(str::to_string);
                match launch(&bin, &cwd) {
                    Ok(np) => {
                        p = np;
                        link.running.clear();
                        link.turn_ended = false;
                        link.after_ready = Some(
                            "wizard did not stop after the interrupt, so it was restarted and the session reloaded"
                                .to_string(),
                        );
                        core = Core::new(cwd_s.clone(), session, version.clone());
                        core.set_answer_unknown(answer_unknown);
                    }
                    Err(e) => {
                        let _ = link.ev_tx.send(Event::Fatal(format!(
                            "wizard did not stop after the interrupt and could not be restarted: {e:#}"
                        )));
                        break false;
                    }
                }
            }
        }
    };

    // Close stdin, give wizard time to remove its empty sessions, then kill. A wizard that was
    // never ready has no session to clean up.
    let (all, group) = all_tools(p.child.id()).await;
    p.w_tx = None;
    let _ = tokio::time::timeout(Duration::from_secs(1), &mut p.writer).await;
    let wait = if !graceful {
        Duration::from_secs(1)
    } else if core.session_id().is_none() {
        Duration::from_millis(200)
    } else {
        SHUTDOWN_GRACE
    };
    if tokio::time::timeout(wait, p.child.wait()).await.is_err() {
        let _ = p.child.kill().await;
    }
    // what wizard did not end on its way out
    tools::end(all, group).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handoff_names_the_session_to_resume() {
        let json =
            r#"{"session":"2026-10-14T20-45-38","provider":"beta","model":"m","mode":"genie"}"#;
        assert_eq!(
            handoff_session(Some(json)).as_deref(),
            Some("2026-10-14T20-45-38")
        );
        assert_eq!(
            handoff_session(Some(r#"{"session":null,"provider":"beta"}"#)),
            None
        );
        assert_eq!(handoff_session(Some("not json")), None);
        assert_eq!(handoff_session(None), None);
    }
}

#[cfg(test)]
mod capped_line_tests {
    use super::*;

    #[tokio::test]
    async fn lines_are_split_and_a_long_one_is_cut_not_buffered() {
        let mut data = b"one\r\ntwo\n".to_vec();
        data.extend(std::iter::repeat_n(b'x', 1000));
        data.extend_from_slice(b"\nlast");
        let mut r = BufReader::with_capacity(16, &data[..]);
        let mut got = Vec::new();
        while let Some(l) = read_line_capped(&mut r, 8).await.unwrap() {
            got.push(l);
        }
        assert_eq!(
            got,
            vec![
                ("one".to_string(), 0),
                ("two".to_string(), 0),
                ("xxxxxxxx".to_string(), 992),
                ("last".to_string(), 0),
            ]
        );
    }

    /// Finding 22: one stderr line with no newline was held whole (400 MB in the report).
    #[tokio::test]
    async fn a_line_with_no_newline_is_held_at_the_cap() {
        let big = vec![b'e'; 5 * 1024 * 1024];
        let mut r = BufReader::new(&big[..]);
        let (l, dropped) = read_line_capped(&mut r, STDERR_LINE_MAX)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(l.len(), STDERR_LINE_MAX);
        assert_eq!(dropped, big.len() - STDERR_LINE_MAX);
        assert!(read_line_capped(&mut r, 8).await.unwrap().is_none());
    }
}

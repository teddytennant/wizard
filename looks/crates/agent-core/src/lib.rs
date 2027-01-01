//! Backend-neutral model of an agent session.
//!
//! A frontend (the looks) talks to a [`Backend`] only through
//! [`Request`] going in and [`Event`] coming out. `backend-wizard` maps
//! `wizard acp` onto this. Frontends never see protocol JSON.

pub mod ask;
pub mod commands;
pub mod export;
pub mod flags;
pub mod home;
pub mod mock;
pub mod parent;
pub mod permit;
pub mod procs;
pub mod provider_flow;
pub mod providers;
pub mod quiet;
pub mod reply;
pub mod status;
pub mod subagents;
pub mod transcript;
pub mod turn_keys;
#[cfg(windows)]
pub mod win;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SlashCommand {
    /// Without the leading slash.
    pub name: String,
    pub description: String,
    /// Hint for the argument, e.g. `<provider>/<model>`. Empty when it takes none.
    pub input_hint: String,
    /// What typing it while a turn runs does; wizard says, from the one table every surface reads.
    #[serde(default)]
    pub during_turn: DuringTurn,
}

/// What a command typed while a turn runs does. It is [`commands::during_turn`] that a look asks.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum DuringTurn {
    /// Touches neither the conversation nor the running model call: sent at once.
    Now,
    /// Changes what the agent is built from: sent at once, and wizard runs it when the turn ends.
    AtEnd,
    /// A message or a change to the conversation: it waits in the look's queue like a message.
    #[default]
    Wait,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelOption {
    /// Backend id, e.g. `xai-oauth/grok-4.6` or `claude-opus-5-5`.
    pub id: String,
    /// Human name, e.g. `grok-4.6`.
    pub name: String,
    /// Provider label, e.g. `xai-oauth`. Empty when the backend has no notion of one.
    pub provider: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// Unix seconds of the last update, 0 if unknown.
    pub updated: i64,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Search,
    Execute,
    Fetch,
    Think,
    #[default]
    Other,
}

/// The output of a `Failed` call that never finished: a replayed session whose transcript has a
/// call with no result, or one the user stopped. Frontends show it as interrupted, not as a
/// success or a refusal.
pub const INTERRUPTED_OUTPUT: &str = "interrupted before it finished";

/// The last line of a stopped command's output, under what it had printed. See [`command_said`].
pub const STOPPED_BY_USER: &str = "interrupted by the user before it finished";

/// Whether a failed call was cut off rather than having gone wrong.
pub fn interrupted(output: &str) -> bool {
    output == INTERRUPTED_OUTPUT || output.contains(STOPPED_BY_USER)
}

/// Whether a failed call was turned down (by the user, a rule, a hook or plan mode) rather
/// than having gone wrong: it never ran. Read from what it answered, so a replayed session says
/// the same as the live one did. Wizard keeps the same list in `permissions::denial`.
pub fn denied(output: &str) -> bool {
    let output = output.strip_prefix("Error: ").unwrap_or(output);
    [
        "The user doesn't want to proceed with this tool use.",
        "Claude requested permissions to ",
        "Auto mode refused ",
        "blocked by pre_tool_use hook: ",
        "blocked by plan mode: ",
    ]
    .iter()
    .any(|start| output.starts_with(start))
        || (output.starts_with("Permission to use ") && output.contains(" has been denied"))
        || (output.starts_with("Cannot write to ") && output.contains(" while in plan mode: "))
        || output.ends_with("Add an allow rule, or answer with a PermissionRequest hook.")
        || (output.starts_with("Workflow ") && output.ends_with(" blocked by permission rules"))
        || unoffered(output)
}

/// Whether a call that did not run was for a tool the turn never offered. [`denied`] counts it
/// too, as it never ran, but nobody turned it down.
pub fn unoffered(output: &str) -> bool {
    output.contains(" is not available in this turn; use only the tools you were given")
}

/// Whether `output` is what a person's "no" tells the model. It is instructions to the model, so
/// a look says `denied` instead of printing it.
pub fn rejected_by_person(output: &str) -> bool {
    output
        .strip_prefix("Error: ")
        .unwrap_or(output)
        .starts_with("The user doesn't want to proceed with this tool use.")
}

/// Why a call was turned down, when the refusal gave a reason: what the user typed, or what a
/// hook said.
pub fn denial_reason(output: &str) -> Option<&str> {
    let output = output.strip_prefix("Error: ").unwrap_or(output);
    let said = if let Some(rest) =
        output.strip_prefix("The user doesn't want to proceed with this tool use.")
    {
        rest.split_once("the user said:\n")?.1
    } else if let Some(reason) = output.strip_prefix("blocked by pre_tool_use hook: ") {
        reason
    } else if output.starts_with("Permission to use ") {
        output
            .split_once(" has been denied by ")?
            .1
            .split_once(": ")?
            .1
    } else {
        return None;
    };
    Some(said.trim()).filter(|said| !said.is_empty())
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    #[default]
    Pending,
    Running,
    Completed,
    Failed,
}

/// A file change a tool made or proposes. `old` is `None` for a new file.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FileDiff {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
}

/// An edit's diff with the whole file around it. Wizard sends only the replaced snippet, so
/// it is found in the file: the new text once the edit is made, the old text before. With the
/// file on both sides the diff shows real line numbers and the lines around the change.
pub fn place_diff(cwd: &std::path::Path, d: FileDiff) -> FileDiff {
    let Some(old) = d.old.clone().filter(|o| !o.is_empty() && !d.new.is_empty()) else {
        return d;
    };
    // An absolute path replaces `cwd` in the join.
    let Ok(file) = std::fs::read_to_string(cwd.join(&d.path)) else {
        return d;
    };
    if file == d.new || file == old {
        return d;
    }
    let (before, after) = if file.contains(&d.new) && !file.contains(&old) {
        (file.replacen(&d.new, &old, 1), file)
    } else if file.contains(&old) {
        let after = file.replacen(&old, &d.new, 1);
        (file, after)
    } else {
        return d;
    };
    FileDiff {
        path: d.path,
        old: Some(before),
        new: after,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    /// Backend tool name, e.g. `execute`, `read_file`, `Bash`.
    pub name: String,
    pub kind: ToolKind,
    /// Short human title the backend gave it (may be empty).
    pub title: String,
    /// Raw input arguments (best effort; `Null` if unknown).
    pub input: serde_json::Value,
    pub status: ToolStatus,
    /// Text output, possibly truncated by the backend.
    pub output: Option<String>,
    pub diff: Option<FileDiff>,
    /// Set when the call belongs to a subagent run.
    pub parent_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Todo {
    pub text: String,
    pub status: TodoStatus,
    /// Present-tense phrasing shown while the task is in progress ("Running the tests").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
}

/// A running shell. Task numbers are local to the session that started it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Shell {
    pub session: String,
    pub id: u64,
    pub command: String,
    pub elapsed: u64,
    pub tail: String,
}

/// One subagent run, as the backend reports it. [`subagents::rows`] words it for the screen.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Subagent {
    #[serde(default)]
    pub run: u64,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub recent: Vec<String>,
    pub name: String,
    /// What it is doing now: the tool it runs, or `thinking`.
    pub activity: String,
    /// It was started detached and outlives the turn that started it.
    pub background: bool,
    /// Unix seconds.
    pub started: u64,
    pub ended: Option<u64>,
    /// Why it did not finish its task, when it did not.
    pub failed: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    /// Tokens currently in context, when the backend reports it.
    pub context_tokens: u64,
    /// Context window size, 0 if unknown.
    pub context_window: u64,
    /// Running cost in USD, `None` if unknown.
    pub cost_usd: Option<f64>,
    /// Background shell commands still running, when the backend says.
    #[serde(default)]
    pub background_tasks: usize,
}

/// A tool call waiting for a person's decision. Answer it with [`Request::Decide`] using the
/// same `id`; the backend holds the call until then.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PermissionRequest {
    pub id: String,
    /// Backend tool name, e.g. `Bash` or `Edit`.
    pub tool: String,
    #[serde(default)]
    pub kind: ToolKind,
    /// Short target: the path, the first line of the command.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub input: serde_json::Value,
    /// The change an edit would make, when the tool is an edit.
    #[serde(default)]
    pub diff: Option<FileDiff>,
    /// What [`DecideScope::Always`] would allow in the future, e.g. `cargo test *` or `src/**`.
    /// Empty when the backend has no such rule, in which case the frontend hides the option.
    #[serde(default)]
    pub rule: String,
    /// How long the rule lasts, for the option's text: `this session` or
    /// `saved in .claude/settings.local.json`. Empty when the backend does not say.
    #[serde(default)]
    pub kept: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecideScope {
    /// This call only.
    #[default]
    Once,
    /// Also allow what [`PermissionRequest::rule`] describes for the rest of the session.
    Always,
}

/// What rewinding to the start of a user message would undo. Answer to
/// [`Request::RewindPreview`]; `turn` counts user messages from 0 as the session shows them.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RewindPreview {
    pub turn: usize,
    /// Files can be put back to how they were before that message.
    pub can_rewind_files: bool,
    /// The message the backend would go back to before, for a frontend to check against the
    /// one it shows. Empty when the backend does not say.
    #[serde(default)]
    pub message: String,
    /// Paths that would change, as the backend reports them: every edit since that message,
    /// by it and by the ones after it.
    pub files: Vec<String>,
    pub insertions: usize,
    pub deletions: usize,
    /// The conversation can be cut back to just before that message.
    pub can_rewind_conversation: bool,
    /// Why one of the two is not possible, empty when both are.
    pub note: String,
    /// The backend can only put the code and the conversation back together, so a
    /// frontend offers the one choice.
    #[serde(default)]
    pub together: bool,
    /// The backend can replace the conversation from that message on with a summary.
    #[serde(default)]
    pub can_summarize: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    Cancelled,
    MaxTurns,
    Error,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    Info,
    Warn,
    Error,
}

/// One entry of a replayed transcript (session load).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum HistoryItem {
    User(String),
    Assistant(String),
    Thought(String),
    Tool(ToolCall),
    /// The reply above was cut off: shown as one the user stopped.
    Interrupted,
}

/// Backend-reported selectable settings that are not the model.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Config {
    pub model: String,
    /// The model answering in place of `model`, after safeguards flagged a request. Empty when
    /// `model` itself is.
    #[serde(default)]
    pub served_by: String,
    pub models: Vec<ModelOption>,
    /// Reasoning effort / thought level, e.g. `high`. Empty if unsupported.
    pub effort: String,
    pub efforts: Vec<String>,
    /// Wizard's permission mode (`default`, `acceptEdits`, `auto`, ...) and the ones it offers.
    /// Both are empty while permissions are off, which is the default.
    #[serde(default)]
    pub permission_mode: String,
    #[serde(default)]
    pub permission_modes: Vec<String>,
    pub cwd: String,
    /// Backend name and version for the footer, e.g. `wizard 3.7.1`.
    pub backend: String,
}

impl Config {
    /// The backend's own version, the last word of `backend` (`wizard 3.8.12` gives `3.8.12`).
    /// Empty until the backend has said, never a look's crate version.
    pub fn version(&self) -> &str {
        self.backend.rsplit(' ').next().unwrap_or("")
    }
}

/// The look a `/ui <name>` notice from `wizard acp` says it saved, if `text` is that notice
/// (`saved [ui] skin = "grok". ...`). A look quits when this names a look other than itself:
/// its `wizard acp` has told the `wizard` that started it which one to start next.
pub fn switched_look(text: &str) -> Option<&str> {
    let rest = text.trim_start().strip_prefix("saved [ui] skin = \"")?;
    let (name, _) = rest.split_once('"')?;
    (!name.is_empty()).then_some(name)
}

/// What leaving now would end, for a look to say before it does: the background commands and
/// background subagents still running. `None` when there are none.
pub fn kills_on_quit(usage: &Usage, subagents: &[Subagent]) -> Option<String> {
    let commands = usage.background_tasks;
    let subagents = subagents
        .iter()
        .filter(|run| run.background && run.ended.is_none())
        .count();
    let named = |count: usize, noun: &str| match count {
        1 => format!("the background {noun}"),
        n => format!("the {n} background {noun}s"),
    };
    let what = match (commands, subagents) {
        (0, 0) => return None,
        (c, 0) => named(c, "command"),
        (0, s) => named(s, "subagent"),
        (c, s) => format!("{} and {}", named(c, "command"), named(s, "subagent")),
    };
    let running = if commands + subagents == 1 {
        "is"
    } else {
        "are"
    };
    Some(format!(
        "quitting kills {what} that {running} still running"
    ))
}

/// How to go on once wizard is not running: a look does not start another. `quit` is the key
/// that leaves the look.
pub fn how_to_go_on(quit: &str, session: &str) -> String {
    let resume = match session {
        "" => "start `wizard` again".to_string(),
        id => format!("`wizard --resume {id}` goes on from here"),
    };
    format!("{quit} to quit, then {resume}")
}

/// What puts wizard back in the plan state the look `/ui` left was in: `/omakase` or `/plan`,
/// from the `WIZARD_HANDOFF` wizard starts this look with. `None` when it was not planning.
pub fn handed_plan() -> Option<&'static str> {
    let handoff: serde_json::Value =
        serde_json::from_str(&std::env::var("WIZARD_HANDOFF").ok()?).ok()?;
    let on = |key: &str| handoff.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    if on("omakase") {
        Some("/omakase")
    } else if on("plan") {
        Some("/plan")
    } else {
        None
    }
}

/// Whether wizard is in plan mode after a `/plan` or `/omakase` notice, if `text` is one. Leaving
/// omakase goes back to plan mode, not out of it.
pub fn plan_mode(text: &str) -> Option<bool> {
    let text = text.trim_start();
    if text.starts_with("plan mode on") || text.starts_with("omakase") {
        Some(true)
    } else if text.starts_with("plan mode off") {
        Some(false)
    } else {
        None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Event {
    /// Backend is up; `session_id` is the active session.
    Ready {
        session_id: String,
        config: Config,
    },
    Commands(Vec<SlashCommand>),
    ConfigChanged(Config),
    Sessions(Vec<SessionInfo>),
    /// Replay of an existing session, sent before the UI shows it.
    History {
        session_id: String,
        items: Vec<HistoryItem>,
    },
    TurnStart,
    TextDelta(String),
    ThoughtDelta(String),
    /// New call, or a full replacement of one already announced (same id).
    Tool(ToolCall),
    Todos(Vec<Todo>),
    /// Every subagent run the backend knows of, running or just finished. Replaces the list.
    /// Sent again every second while [`subagents::live`], so a look that redraws on events
    /// keeps the clocks moving.
    Subagents(Vec<Subagent>),
    /// Live preview only, never appended to the conversation.
    Shells(Vec<Shell>),
    /// What the backend is waiting for before it can answer, and how far that has got: a
    /// local model on its way. It replaces the line before it, and an empty one ends it.
    /// [`Request::Cancel`] gives up on it.
    Loading(String),
    /// What became of a [`Request::Steer`]: accepted and waiting (`read` false), then read by
    /// the agent, at this point in the turn. A steer the turn ended too soon to read is sent
    /// as the next prompt, and is `read` when that turn starts.
    Steered {
        text: String,
        read: bool,
    },
    Usage(Usage),
    /// A message for the agent that did not come from the composer: a pi extension's
    /// `sendUserMessage`. A look sends it as it would a typed one, behind a running turn.
    UserMessage(String),
    TurnEnd(StopReason),
    /// Out-of-band text: slash-command output, retries, warnings.
    Notice {
        level: NoticeLevel,
        text: String,
    },
    /// Backend process died or the protocol broke. The frontend should say so and offer restart.
    Fatal(String),
    /// A browser sign-in is being waited for, or no longer is. A [`Request::Cancel`] with no
    /// turn running ends the wait.
    SigningIn(bool),
    /// A tool wants to run and needs a decision; see [`PermissionRequest`].
    Permission(PermissionRequest),
    /// Answer to [`Request::RewindPreview`].
    RewindPreview(RewindPreview),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Request {
    /// Plain prompt or `/command ...`; the backend decides which it is.
    Prompt(String),
    Cancel,
    NewSession,
    LoadSession(String),
    ListSessions,
    /// The user picked this model. wizard also saves it, with its provider, as the default.
    SetModel(String),
    /// The user picked this effort. wizard also saves it as the default.
    SetEffort(String),
    /// This model for this session only: a `--model` flag, or a session put back on the model
    /// the one before it had.
    UseModel(String),
    /// This effort for this session only.
    UseEffort(String),
    /// Change wizard's permission mode; only offered while permissions are on.
    SetPermissionMode(String),
    /// Ask for the current commands/config again.
    Refresh,
    Shutdown,
    /// Answer an [`Event::Permission`]. `note` is told to the model on a denial.
    Decide {
        id: String,
        allow: bool,
        #[serde(default)]
        scope: DecideScope,
        #[serde(default)]
        note: String,
    },
    /// Have the running turn read this text as soon as it can, without stopping it: wizard
    /// reads it at the top of its next step. Answered with [`Event::Steered`]. With no turn
    /// running it is a `Prompt`. Backends without such a mechanism treat it as `Cancel`
    /// followed by `Prompt`.
    Steer(String),
    /// Move the foreground commands the running turn waits on to background tasks (Ctrl+B), and
    /// let the turn go on. Backends without background tasks ignore it.
    Background,
    /// `!cmd`: run this command as the user's own, through the backend's permission rules,
    /// and keep it and its output in the conversation for the model's next turn. Shown like a
    /// tool call, and queued like a prompt while a turn runs.
    Shell(String),
    /// A prompt with images attached. Backends that cannot take images treat it as `Prompt(text)`.
    PromptWith {
        text: String,
        images: Vec<ImageData>,
    },
    /// Answer a question the model asked through a [`PermissionRequest`] whose `tool` is
    /// `AskUserQuestion`: `(question, answer)` pairs, several picks joined with `, `. The
    /// backend lets the call through with the answers filled in.
    Answer {
        id: String,
        answers: Vec<(String, String)>,
    },
    /// Ask what [`Request::Rewind`] to this user message would undo, without doing it.
    RewindPreview {
        turn: usize,
    },
    /// Go back to just before the `turn`th user message (0 based, as the session shows them):
    /// put files back, cut the conversation back, or both. A cut conversation arrives as a
    /// fresh [`Event::History`] under a new session id; the old session stays on disk.
    Rewind {
        turn: usize,
        conversation: bool,
        files: bool,
        /// Instead of cutting the conversation, replace it from that message on with a
        /// summary (`conversation` and `files` are then false). The history comes back like a
        /// cut one does.
        #[serde(default)]
        summarize: bool,
    },
}

/// An image sent along with a prompt.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ImageData {
    /// `image/png`, `image/jpeg`, `image/gif` or `image/webp`.
    pub media_type: String,
    /// Standard base64 of the file bytes.
    pub base64: String,
}

/// What a frontend holds. Dropping it shuts the backend down.
pub struct BackendHandle {
    pub tx: UnboundedSender<Request>,
    pub rx: UnboundedReceiver<Event>,
}

impl BackendHandle {
    /// Forward the backend's events into a frontend's own message queue as `wrap(event)`.
    /// Returns the request sender and the forwarding task, which ends when the backend does.
    pub fn forward<M: Send + 'static>(
        self,
        msg_tx: UnboundedSender<M>,
        wrap: fn(Event) -> M,
    ) -> (UnboundedSender<Request>, tokio::task::JoinHandle<()>) {
        let BackendHandle { tx, mut rx } = self;
        let fwd = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if msg_tx.send(wrap(ev)).is_err() {
                    break;
                }
            }
        });
        (tx, fwd)
    }
}

/// Implemented once per backend crate: `spawn(cwd, resume)` starts the process
/// and returns the channel pair. Must be callable from inside a tokio runtime.
pub trait Backend {
    fn spawn(cwd: std::path::PathBuf, resume: Option<String>) -> anyhow::Result<BackendHandle>;
}

/// Run a backend's driver task so that a panic in it reaches the UI. A bare `tokio::spawn`
/// swallows the panic: the task is gone, the event channel closes with nothing said, and the
/// frontend sits there drawing a session that can no longer answer.
pub fn spawn_supervised<F>(name: &'static str, ev_tx: UnboundedSender<Event>, fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let inner = tokio::spawn(fut);
    tokio::spawn(async move {
        if let Err(e) = inner.await {
            if e.is_panic() {
                let p = e.into_panic();
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "no message".into());
                let _ = ev_tx.send(Event::Fatal(format!("{name} crashed: {msg}")));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_roundtrip_json() {
        let e = Event::Tool(ToolCall {
            id: "1".into(),
            name: "execute".into(),
            kind: ToolKind::Execute,
            ..Default::default()
        });
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<Event>(&s).unwrap(), e);
    }

    #[tokio::test]
    async fn a_panicking_driver_task_becomes_a_fatal_event() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_supervised("test driver", tx, async {
            let v: Vec<u8> = Vec::new();
            let _ = v[3];
        });
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            Event::Fatal(m) => assert!(m.contains("test driver crashed"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_driver_that_returns_says_nothing() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_supervised("quiet", tx, async {});
        let r = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv()).await;
        // the sender inside the supervisor is dropped when it finishes: closed, not a Fatal
        assert!(matches!(r, Ok(None) | Err(_)), "{r:?}");
    }
}

#[cfg(test)]
mod switched_look_tests {
    use super::switched_look;

    #[test]
    fn reads_the_look_from_the_saved_notice() {
        let n = "saved [ui] skin = \"grok\". Quit this look to switch now.";
        assert_eq!(switched_look(n), Some("grok"));
    }

    #[test]
    fn other_notices_are_not_a_switch() {
        assert_eq!(switched_look("ui: codex (current)"), None);
        assert_eq!(switched_look("saved [ui] skin = \"\"."), None);
    }
}

#[cfg(test)]
mod plan_mode_tests {
    use super::plan_mode;

    #[test]
    fn reads_wizards_plan_and_omakase_notices() {
        let on = "plan mode on — the agent investigates read-only and presents a plan for approval";
        assert_eq!(plan_mode(on), Some(true));
        assert_eq!(plan_mode("plan mode off"), Some(false));
        assert_eq!(plan_mode("omakase on — chef's choice"), Some(true));
        assert_eq!(plan_mode("omakase off — back to plan mode"), Some(true));
        assert_eq!(plan_mode("switched to genie mode"), None);
    }
}

/// `text` with its first letter capital, for a label that starts a line.
pub fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The lines `execute` writes to the model about a command, said to a person, or left out
/// where the row already says it.
pub fn command_said(out: &str) -> String {
    if matches!(
        out.trim(),
        "(command succeeded with no output)" | "(Bash completed with no output)"
    ) {
        return String::new();
    }
    if let Some((_, rest)) = out.split_once(STOPPED_BY_USER) {
        if let Some(after) = rest.strip_prefix("; it may have run partly") {
            return match after.strip_prefix(". It had printed:\n") {
                Some(printed) => format!("{}\n{STOPPED_BY_USER}", printed.trim_end()),
                None => STOPPED_BY_USER.to_string(),
            };
        }
    }
    let number = |text: &str| -> String { text.chars().take_while(char::is_ascii_digit).collect() };
    if let Some(rest) = out.strip_prefix("Background task #") {
        let id = number(rest);
        if rest[id.len()..].starts_with(" started") {
            return format!("running in the background as task {id}");
        }
    }
    let (above, last) = out.rsplit_once('\n').unwrap_or(("", out));
    let Some((why, after)) = last
        .strip_prefix('[')
        .filter(|_| last.ends_with("stops it.]"))
        .and_then(|note| note.split_once("; moved to background task #"))
    else {
        return out.to_string();
    };
    let id = number(after);
    let said = match why.strip_prefix("the user moved it to the background (ctrl+b) after ") {
        Some(secs) => format!("you moved it to the background after {secs}, as task {id}"),
        None if why.starts_with("the user sent a message") => {
            format!("you sent a message, so it moved to the background as task {id}")
        }
        None => {
            let secs = why.rsplit(' ').next().unwrap_or(why);
            format!("still running after {secs}, so it moved to the background as task {id}")
        }
    };
    match above {
        "" => said,
        above => format!("{above}\n{said}"),
    }
}

/// What a command's row says when the call returned and the command goes on. It reads
/// [`command_said`]'s last line, so it holds live and after a resume. A row that has this shows
/// no time: the call's time is not the command's.
pub fn in_background(call: &ToolCall) -> Option<String> {
    if call.kind != ToolKind::Execute || call.status != ToolStatus::Completed {
        return None;
    }
    let out = call.output.as_deref()?.trim_end();
    let last = out.rsplit('\n').next()?;
    // a replayed one whose command went with the wizard that ran it
    if last == "ended when Wizard quit" {
        return Some(last.to_string());
    }
    let (said, id) = last.rsplit_once(" as task ")?;
    let moved = ["you moved ", "you sent a message, ", "still running after "]
        .iter()
        .any(|start| said.starts_with(start))
        && said.contains(" to the background");
    let ours = moved || said == "running in the background";
    (ours && id.parse::<u64>().is_ok()).then(|| format!("in background as task {id}"))
}

#[cfg(test)]
mod command_said_tests {
    use super::command_said;

    #[test]
    fn what_execute_tells_the_model_is_said_to_a_person() {
        assert_eq!(command_said("(command succeeded with no output)"), "");
        assert_eq!(
            command_said(
                "Background task #1 started. You will be notified when it finishes; \
                 task_output(1, wait=true) blocks until it does, task_kill(1) stops it."
            ),
            "running in the background as task 1"
        );
        let note = |why: &str| {
            format!(
                "one\n[{why} after 1s; moved to background task #2. Output above is what it had \
                 produced by then. task_kill(2) stops it.]"
            )
        };
        assert_eq!(
            command_said(&note("the user moved it to the background (ctrl+b)")),
            "one\nyou moved it to the background after 1s, as task 2"
        );
        assert_eq!(
            command_said(&note("still running")),
            "one\nstill running after 1s, so it moved to the background as task 2"
        );
        assert_eq!(
            command_said(&note(
                "the user sent a message, and the command was moved to the background so that \
                 you can read it now"
            )),
            "one\nyou sent a message, so it moved to the background as task 2"
        );
        assert_eq!(command_said("[1, 2]"), "[1, 2]");
        let stopped = "tool 'execute' failed: interrupted by the user before it finished; it may \
                       have run partly";
        assert_eq!(command_said(stopped), super::STOPPED_BY_USER);
        assert_eq!(
            command_said(&format!("Error: {stopped}. It had printed:\none\ntwo\n")),
            "one\ntwo\ninterrupted by the user before it finished"
        );
    }
}

#[cfg(test)]
mod in_background_tests {
    use super::{command_said, in_background, ToolCall, ToolKind, ToolStatus};

    fn call(output: &str) -> ToolCall {
        ToolCall {
            id: "a".into(),
            name: "execute".into(),
            kind: ToolKind::Execute,
            title: String::new(),
            input: serde_json::Value::Null,
            status: ToolStatus::Completed,
            output: Some(command_said(output)),
            diff: None,
            parent_id: None,
        }
    }

    #[test]
    fn every_way_to_the_background_is_told() {
        for why in [
            "still running",
            "the user moved it to the background (ctrl+b)",
            "the user sent a message, and the command was moved to the background so that you \
             can read it now",
        ] {
            let out = format!("one\n[{why} after 1s; moved to background task #2. It stops it.]");
            assert_eq!(
                in_background(&call(&out)).as_deref(),
                Some("in background as task 2"),
                "{out}"
            );
        }
        let started = call("Background task #7 started. You will be notified when it finishes;");
        assert_eq!(
            in_background(&started).as_deref(),
            Some("in background as task 7")
        );
        assert_eq!(in_background(&call("saved as task 3")), None);
        assert_eq!(in_background(&call("done")), None);
    }
}

#[cfg(test)]
mod denial_tests {
    use super::{denial_reason, denied};

    #[test]
    fn rules_hooks_and_plan_mode_are_all_refusals() {
        for said in [
            "Permission to use Bash has been denied by a hook: not today",
            "blocked by pre_tool_use hook: not today",
            "Error: blocked by plan mode: only read-only tools are allowed",
            "Cannot write to /p/a while in plan mode: only read-only tools are allowed",
            "Workflow ship blocked by permission rules",
        ] {
            assert!(denied(said), "{said}");
        }
        assert!(!denied("cp: Permission denied"));
        assert_eq!(
            denial_reason("blocked by pre_tool_use hook: not today"),
            Some("not today")
        );
    }
}

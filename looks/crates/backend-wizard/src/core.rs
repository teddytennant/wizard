//! The ACP client as a state machine with no I/O.
//!
//! Feed it `Request`s from the frontend and raw lines from `wizard acp`; it
//! returns [`Action`]s: JSON to write, `Event`s to deliver, or "close stdin".
//! `lib.rs` wires it to a child process; the fixture tests drive it directly.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use agent_core::{
    Config, DecideScope, DuringTurn, Event, HistoryItem, NoticeLevel, PermissionRequest, Request,
    RewindPreview, SessionInfo, SlashCommand, StopReason, Subagent, Todo, ToolCall,
};
use serde_json::{json, Value};

use crate::wire::{self, str_of};

/// `session/list` pages followed before the listing is cut and the user is told. Wizard pages 50
/// at a time, so this is 20,000 sessions.
const MAX_LIST_PAGES: u16 = 400;

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // handled as soon as it is made, never stored in bulk
pub enum Action {
    /// One JSON-RPC message to write to the child's stdin.
    Send(Value),
    Emit(Event),
    /// Close the child's stdin (graceful shutdown).
    CloseStdin,
}

/// A setting to change, once nothing runs. With `save` it becomes the default too.
struct Choice {
    id: &'static str,
    value: String,
    save: bool,
}

/// The `_meta` that has wizard save the provider, model or effort a request picks.
fn save_default() -> Value {
    json!({"wizard": {"saveDefault": true}})
}

enum Pending {
    Initialize,
    NewSession {
        startup: bool,
    },
    LoadSession {
        id: String,
        startup: bool,
    },
    List {
        acc: Vec<SessionInfo>,
        pages: u16,
    },
    SetConfig,
    /// `authenticate`, waiting on a browser.
    SignIn(&'static str),
    Prompt,
    /// A command that runs while a turn does; see [`Core::request_during_turn`].
    Command,
    /// Hidden `/status` run after a turn, only to read the usage lines.
    Probe,
    /// Hidden `/rewind`, for a rewind the frontend asked for.
    Rewind,
}

/// What a hidden `/rewind` is for.
#[derive(Clone, Copy, Debug)]
enum RewindJob {
    /// Bare `/rewind`, to answer [`Request::RewindPreview`] for this user message.
    Preview { turn: usize },
    /// `/rewind <n> [what]`: going back to before this user message. `reload` when the
    /// conversation changed, so the frontend gets it again.
    Run { turn: usize, reload: bool },
}

struct Turn {
    /// What was typed. Whether it is an advertised command is decided when
    /// output arrives, not when it is sent: a prompt queued during startup goes
    /// out before the commands list has been read, but the server writes that
    /// list before it reads the prompt, so it is in by the first chunk.
    text: String,
    /// Held-back message text of a command turn.
    buf: String,
    /// What wizard already said as notices this turn: when the turn's error repeats
    /// it, the error is only the label.
    said: Vec<String>,
}

#[derive(PartialEq, Clone, Copy)]
enum ReplayKind {
    User,
    Assistant,
    Thought,
}

#[derive(Default)]
struct Replay {
    id: String,
    items: Vec<HistoryItem>,
    cur: Option<(ReplayKind, String)>,
    tool_idx: HashMap<String, usize>,
    todos: Option<Vec<Todo>>,
}

impl Replay {
    fn text(&mut self, kind: ReplayKind, text: &str) {
        match &mut self.cur {
            // wizard replays each user message as one chunk, so a second one is a second
            // message (an interrupted turn leaves two in a row), not more of the first
            Some((k, buf)) if *k == kind && kind != ReplayKind::User => buf.push_str(text),
            _ => {
                self.flush();
                self.cur = Some((kind, text.to_string()));
            }
        }
    }

    fn flush(&mut self) {
        if let Some((kind, buf)) = self.cur.take() {
            if buf.is_empty() {
                return;
            }
            self.items.push(match kind {
                ReplayKind::User => HistoryItem::User(buf),
                ReplayKind::Assistant => HistoryItem::Assistant(buf),
                ReplayKind::Thought => HistoryItem::Thought(buf),
            });
        }
    }
}

pub struct Core {
    /// The `authenticate` being waited on, if a sign-in is.
    signing_in: Option<u64>,
    cwd: String,
    resume: Option<String>,
    backend: String,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    session: Option<String>,
    options: Vec<Value>,
    /// The model that was picked and the one answering in its place, from `session_info_update`.
    served_by: Option<(String, String)>,
    commands: Vec<SlashCommand>,
    /// The user's own commands among them: a prompt naming one is a model turn.
    custom: Vec<String>,
    tools: HashMap<String, ToolCall>,
    turn: Option<Turn>,
    probe: Option<String>,
    /// The last `/status` answer, which a change in background commands updates.
    usage: agent_core::Usage,
    /// Background commands running, by session, as `_wizard/tasks` last said.
    tasks_running: HashMap<String, usize>,
    shells: Vec<agent_core::Shell>,
    /// A session switch asked for while the hidden usage probe ran: made once it ends.
    /// `Some(None)` is a new session.
    switch_after_probe: Option<Option<String>>,
    /// The frontend wants a `/name` nothing runs answered as unknown (it says so to wizard in
    /// `initialize`); such a prompt is then a command turn too.
    answer_unknown: bool,
    /// A session was loaded and its context size has not been read yet.
    probe_after_load: bool,
    replay: Option<Replay>,
    /// Prompts held until the turn is over, and whether each is a `!` command.
    queue: VecDeque<(String, bool)>,
    /// Texts handed to the running turn (`_wizard/steer`) that it has not read yet. The
    /// ones still here when it ends are sent as prompts, before the queue.
    steers: VecDeque<String>,
    /// Wizard is getting something ready that a cancel can stop.
    loading: bool,
    subagents: Vec<Subagent>,
    session_cwds: HashMap<String, String>,
    /// This one only lists the sessions, and opens none.
    lists: bool,
    /// Questions waiting on the frontend: our id, then wizard's request id and its options.
    asks: HashMap<String, (Value, Vec<Value>)>,
    /// The user's messages in this session, in order: what a rewind's `turn` counts.
    prompts: Vec<String>,
    /// The hidden `/rewind` in flight and what it has said so far.
    rewind: Option<(RewindJob, String)>,
    /// Wizard's own turn number for a user message, from the last preview.
    rewind_turns: HashMap<usize, u64>,
    /// Settings to change once nothing runs, as wizard's option id and the value.
    settings: VecDeque<Choice>,
    /// What a rewind did to files, to say once the cut session is loaded.
    rewound: Option<String>,
    out: Vec<Action>,
}

impl Core {
    /// `backend` is the footer string (`wizard 3.7.1`); empty means "take it
    /// from the initialize answer".
    pub fn new(cwd: String, resume: Option<String>, backend: String) -> Self {
        Core {
            cwd,
            signing_in: None,
            resume,
            backend,
            next_id: 1,
            pending: HashMap::new(),
            session: None,
            options: Vec::new(),
            served_by: None,
            usage: Default::default(),
            tasks_running: Default::default(),
            shells: Vec::new(),
            commands: Vec::new(),
            custom: Vec::new(),
            tools: HashMap::new(),
            turn: None,
            probe: None,
            switch_after_probe: None,
            answer_unknown: false,
            probe_after_load: false,
            replay: None,
            queue: VecDeque::new(),
            steers: VecDeque::new(),
            loading: false,
            subagents: Vec::new(),
            session_cwds: HashMap::new(),
            lists: false,
            asks: HashMap::new(),
            prompts: Vec::new(),
            rewind: None,
            rewind_turns: HashMap::new(),
            settings: VecDeque::new(),
            rewound: None,
            out: Vec::new(),
        }
    }

    /// A turn (not the hidden `/status` probe) is in flight.
    pub fn turn_active(&self) -> bool {
        self.turn.is_some()
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// Id of the hidden `/rewind` request while it is in flight, for a test harness.
    pub fn rewind_request_id(&self) -> Option<u64> {
        self.pending
            .iter()
            .find(|(_, p)| matches!(p, Pending::Rewind))
            .map(|(id, _)| *id)
    }

    /// Id of the hidden `/status` request while it is in flight. Lets a test
    /// harness answer it; the frontend never sees it.
    pub fn probe_request_id(&self) -> Option<u64> {
        self.pending
            .iter()
            .find(|(_, p)| matches!(p, Pending::Probe))
            .map(|(id, _)| *id)
    }

    /// Ask wizard to answer a `/name` nothing runs as unknown, instead of sending it to the
    /// model.
    pub fn set_answer_unknown(&mut self, on: bool) {
        self.answer_unknown = on;
    }

    pub fn config(&self) -> Config {
        let mut c = wire::build_config(&self.options, &self.cwd, &self.backend);
        // a model picked since then has not been replaced
        if let Some((picked, served)) = &self.served_by {
            if *picked == c.model {
                c.served_by = served.clone();
            }
        }
        c
    }

    fn take(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.out)
    }

    fn emit(&mut self, e: Event) {
        self.out.push(Action::Emit(e));
    }

    fn notice(&mut self, level: NoticeLevel, text: impl Into<String>) {
        self.emit(Event::Notice {
            level,
            text: text.into(),
        });
    }

    fn fatal(&mut self, text: impl Into<String>) {
        self.emit(Event::Fatal(text.into()));
    }

    fn request(&mut self, method: &str, params: Value, p: Pending) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, p);
        self.out.push(Action::Send(
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        ));
        id
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.out.push(Action::Send(
            json!({"jsonrpc": "2.0", "method": method, "params": params}),
        ));
    }

    // ---- startup ----------------------------------------------------------

    pub fn start(&mut self) -> Vec<Action> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {"name": "wizard", "version": env!("CARGO_PKG_VERSION")},
                "_meta": {"wizard": {"unknownCommands": self.answer_unknown, "subagents": true, "questions": true, "tasks": true, "taskRows": true, "signIn": true}},
            }),
            Pending::Initialize,
        );
        self.take()
    }

    /// A core for a wizard that is asked for its sessions and nothing else.
    pub fn listing(cwd: String) -> Core {
        let mut core = Core::new(cwd, None, "wizard".into());
        core.lists = true;
        core
    }

    fn list_sessions(&mut self) {
        let cwd = self.cwd.clone();
        self.request(
            "session/list",
            json!({"cwd": cwd}),
            Pending::List {
                acc: Vec::new(),
                pages: 0,
            },
        );
    }

    /// Sessions another wizard listed: where each one is, for opening it.
    pub fn know_sessions(&mut self, sessions: &[SessionInfo]) {
        for s in sessions {
            self.session_cwds.insert(s.id.clone(), s.cwd.clone());
        }
    }

    /// Cancel the turn again. Wizard forgets a cancel that it reads before the turn begins.
    pub fn cancel_again(&mut self) -> Vec<Action> {
        if let (Some(sid), true) = (self.session.clone(), self.turn.is_some()) {
            self.notify("session/cancel", json!({"sessionId": sid}));
        }
        self.take()
    }

    fn open_new(&mut self, startup: bool) {
        let cwd = self.cwd.clone();
        self.request(
            "session/new",
            json!({"cwd": cwd, "mcpServers": []}),
            Pending::NewSession { startup },
        );
    }

    fn open_load(&mut self, id: String, startup: bool) {
        let cwd = self
            .session_cwds
            .get(&id)
            .cloned()
            .unwrap_or_else(|| self.cwd.clone());
        self.replay = Some(Replay {
            id: id.clone(),
            ..Default::default()
        });
        self.request(
            "session/load",
            json!({"sessionId": id, "cwd": cwd, "mcpServers": []}),
            Pending::LoadSession { id, startup },
        );
    }

    // ---- requests from the frontend ----------------------------------------

    fn opening(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p, Pending::NewSession { .. } | Pending::LoadSession { .. }))
    }

    fn idle(&self) -> bool {
        self.session.is_some()
            && self.turn.is_none()
            && self.probe.is_none()
            && self.rewind.is_none()
            && !self.opening()
            && !self
                .pending
                .values()
                .any(|p| matches!(p, Pending::SetConfig))
    }

    pub fn on_request(&mut self, r: Request) -> Vec<Action> {
        match r {
            Request::Prompt(text) | Request::PromptWith { text, .. } => {
                if self.turn.is_some() && self.runs_during_turn(&text) {
                    self.request_during_turn(text);
                } else if !text.trim().is_empty() {
                    // `wizard acp` never answers a prompt sent while a turn runs,
                    // so hold it until the turn is over.
                    self.queue.push_back((text, false));
                    self.pump();
                }
            }
            Request::Shell(cmd) => {
                if !cmd.trim().is_empty() {
                    self.queue.push_back((cmd, true));
                    self.pump();
                }
            }
            // a cancel while the session waits for a model is for that wait, and what was
            // typed meanwhile still goes once the session is there
            Request::Cancel if self.loading => {
                self.loading = false;
                self.notify("_wizard/stop_loading", json!({}));
            }
            Request::Cancel => {
                // ACP: a cancel answers every open question as cancelled
                for (_, (rpc, _)) in std::mem::take(&mut self.asks) {
                    self.answer_permission(rpc, None, "");
                }
                // those prompts are already in the transcript, so say they will not be answered
                let waiting = std::mem::take(&mut self.queue);
                let dropped = waiting.len();
                if dropped > 0 && self.turn.is_none() {
                    // the frontend shows these as sent, not as queued: say which they are
                    let which: Vec<String> = waiting
                        .iter()
                        .map(|(text, _)| {
                            format!("\u{201c}{}\u{201d}", text.lines().next().unwrap_or(""))
                        })
                        .collect();
                    self.notice(
                        NoticeLevel::Info,
                        format!("Interrupted before it was sent: {}", which.join(", ")),
                    );
                } else if dropped > 0 {
                    self.notice(
                        NoticeLevel::Info,
                        format!(
                            "Interrupted; {dropped} queued message{} not sent.",
                            if dropped == 1 { " was" } else { "s were" }
                        ),
                    );
                }
                // a prompt that never started has no turn here to end, but it has one in the
                // frontend, which would wait for its end forever
                if dropped > 0 && self.turn.is_none() {
                    self.emit(Event::TurnEnd(StopReason::Cancelled));
                }
                if self.turn.is_some() {
                    if let Some(sid) = self.session.clone() {
                        self.notify("session/cancel", json!({"sessionId": sid}));
                    }
                } else if self.signing_in.take().is_some() {
                    self.notify("_wizard/cancel_sign_in", json!({}));
                    self.notice(NoticeLevel::Info, "Sign-in cancelled.");
                    self.emit(Event::SigningIn(false));
                }
            }
            Request::NewSession => {
                if self.busy_for_switch(None) {
                    return self.take();
                }
                self.open_new(false);
            }
            Request::LoadSession(id) => {
                if self.busy_for_switch(Some(id.clone())) {
                    return self.take();
                }
                self.open_load(id, false);
            }
            Request::ListSessions => self.list_sessions(),
            Request::SetModel(v) => {
                let v = self.resolve_model(&v);
                self.set_option("model", v, true);
            }
            Request::UseModel(v) => {
                let v = self.resolve_model(&v);
                self.set_option("model", v, false);
            }
            Request::SetEffort(v) => self.set_option("thought_level", v, true),
            Request::UseEffort(v) => self.set_option("thought_level", v, false),
            Request::SetPermissionMode(v) => self.set_option("permission_mode", v, false),
            Request::Refresh => {
                if !self.commands.is_empty() {
                    let c = self.commands.clone();
                    self.emit(Event::Commands(c));
                }
                if self.session.is_some() {
                    let c = self.config();
                    self.emit(Event::ConfigChanged(c));
                }
            }
            Request::Shutdown => self.out.push(Action::CloseStdin),
            Request::Decide {
                id,
                allow,
                scope,
                note,
            } => {
                if let Some((rpc, options)) = self.asks.remove(&id) {
                    let of =
                        |kind: &str| options.iter().find(|o| str_of(o, "kind").starts_with(kind));
                    let pick = match (allow, scope) {
                        (false, _) => of("reject"),
                        (true, DecideScope::Always) => of("allow_always").or_else(|| of("allow")),
                        (true, DecideScope::Once) => of("allow_once").or_else(|| of("allow")),
                    };
                    let pick = pick.map(|o| str_of(o, "optionId").to_string());
                    // wizard reads a note beside a "no" or a plan's answer. Beside a "yes"
                    // to a tool it has nowhere to go, so it is sent as a message to the turn.
                    let plan = options.iter().any(|o| str_of(o, "optionId") == "approve");
                    if allow && !plan && !note.trim().is_empty() {
                        let steer = self.on_request(Request::Steer(note.trim().to_string()));
                        self.out.extend(steer);
                        self.answer_permission(rpc, pick, "");
                    } else {
                        self.answer_permission(rpc, pick, &note);
                    }
                }
            }
            // The running turn reads it at the top of its next step. Only a model turn can,
            // and a command is never for the model; those wait their turn in the queue.
            Request::Steer(text) => {
                let model_turn = self
                    .turn
                    .as_ref()
                    .is_some_and(|t| self.command_of(&t.text).is_none());
                if !model_turn || self.command_of(&text).is_some() || text.trim().is_empty() {
                    return self.on_request(Request::Prompt(text));
                }
                let sid = self.session.clone();
                self.notify("_wizard/steer", json!({"sessionId": sid, "text": text}));
                self.steers.push_back(text.clone());
                self.emit(Event::Steered { text, read: false });
            }
            Request::Background => {
                let sid = self.session.clone();
                self.notify("_wizard/background", json!({"sessionId": sid}));
            }
            Request::RewindPreview { turn } => self.rewind_preview(turn),
            Request::Rewind {
                turn,
                conversation,
                files,
                summarize,
            } => {
                let what = match (summarize, conversation, files) {
                    (true, ..) => Some("summary"),
                    (_, true, true) => Some("both"),
                    (_, true, false) => Some("conversation"),
                    (_, false, true) => Some("code"),
                    _ => None,
                };
                if let Some(what) = what {
                    self.rewind_run(turn, what);
                }
            }
            // `_meta.answers`, one per question in the order they were asked
            Request::Answer { id, answers } => {
                if let Some((rpc, options)) = self.asks.remove(&id) {
                    let pick = options
                        .iter()
                        .find(|o| str_of(o, "kind").starts_with("allow"))
                        .map(|o| str_of(o, "optionId").to_string());
                    let answers: Vec<&str> = answers.iter().map(|(_, a)| a.as_str()).collect();
                    let result = json!({
                        "outcome": {"outcome": "selected", "optionId": pick},
                        "_meta": {"answers": answers},
                    });
                    self.out.push(Action::Send(
                        json!({"jsonrpc": "2.0", "id": rpc, "result": result}),
                    ));
                }
            }
        }
        self.take()
    }

    fn busy_for_switch(&mut self, target: Option<String>) -> bool {
        // the hidden usage probe is ours, not the user's turn: the switch waits for it
        if self.probe.is_some() && self.turn.is_none() && !self.opening() {
            self.switch_after_probe = Some(target);
            return true;
        }
        if self.turn.is_some() || self.probe.is_some() || self.opening() {
            self.notice(
                NoticeLevel::Warn,
                "Finish or cancel the running turn before switching sessions.",
            );
            return true;
        }
        false
    }

    /// A bare model tag (`grok-4.6`) is resolved against the advertised ids.
    fn resolve_model(&self, v: &str) -> String {
        if v.contains('/') {
            return v.to_string();
        }
        let cfg = self.config();
        let mut hits = cfg.models.iter().filter(|m| m.name == v);
        match (hits.next(), hits.next()) {
            (Some(m), None) => m.id.clone(),
            // Several providers carry it: prefer the one already in use.
            (Some(_), Some(_)) => {
                let (cur, _) = wire::split_model(&cfg.model);
                cfg.models
                    .iter()
                    .find(|m| m.name == v && m.provider == cur)
                    .map(|m| m.id.clone())
                    .unwrap_or_else(|| v.to_string())
            }
            _ => v.to_string(),
        }
    }

    /// With `save`, wizard makes the value the default too.
    fn set_option(&mut self, id: &'static str, value: String, mut save: bool) {
        // wizard changes nothing while a turn runs, its hidden probe included. The choice waits
        // for the end, the last one of each kind, and is made before the next message
        self.settings.retain(|c| {
            // a pick put back on a session before it was made is still a pick
            save |= c.id == id && c.value == value && c.save;
            c.id != id
        });
        self.settings.push_back(Choice { id, value, save });
        self.pump();
    }

    fn pump(&mut self) {
        if !self.idle() {
            return;
        }
        if let Some(Choice { id, value, save }) = self.settings.pop_front() {
            let sid = self.session.clone();
            let mut params = json!({"sessionId": sid, "configId": id, "value": value});
            if save {
                params["_meta"] = save_default();
            }
            self.request("session/set_config_option", params, Pending::SetConfig);
            return;
        }
        if let Some(target) = self.switch_after_probe.take() {
            match target {
                Some(id) => self.open_load(id, false),
                None => self.open_new(false),
            }
            return;
        }
        // a steer the last turn ended too soon to read (or was stopped to make way for)
        if !self.steers.is_empty() {
            let text = Vec::from(std::mem::take(&mut self.steers)).join("\n\n");
            self.emit(Event::Steered {
                text: text.clone(),
                read: true,
            });
            self.start_prompt(text, false);
        } else if let Some((text, shell)) = self.queue.pop_front() {
            self.start_prompt(text, shell);
        }
    }

    /// Whether a subagent row is still changing; see [`Event::Subagents`].
    pub fn subagents_live(&self) -> bool {
        agent_core::subagents::live(&self.subagents, agent_core::subagents::now())
    }

    /// The subagent rows again, so the looks redraw their clocks.
    pub fn tick_subagents(&mut self) -> Vec<Action> {
        self.emit(Event::Subagents(self.subagents.clone()));
        self.take()
    }

    /// The command a prompt runs, when wizard answers it rather than the model. A listed
    /// command that is not the user's own (those, and skills, are expanded and go to the
    /// model). With unknown names answered by wizard, any other `/name` that is not a path too.
    fn command_of(&self, text: &str) -> Option<String> {
        let word = text
            .trim_start()
            .strip_prefix('/')?
            .split_whitespace()
            .next()?;
        if self.custom.iter().any(|c| c == word) {
            return None;
        }
        if let Some(c) = self
            .commands
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(word))
        {
            return Some(c.name.to_lowercase());
        }
        let plain = word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'));
        let path = std::path::Path::new("/").join(word).exists();
        (self.answer_unknown && plain && !path).then(|| word.to_lowercase())
    }

    /// Whether `text` is a command wizard runs, or records to run at the turn's end, while a turn
    /// runs, as the commands it advertised say.
    fn runs_during_turn(&self, text: &str) -> bool {
        self.command_of(text).is_some()
            && agent_core::commands::during_turn(&self.commands, text) != DuringTurn::Wait
    }

    /// Send a command without waiting for the turn: it is answered on its own, with no turn of its
    /// own in the frontend, and what it says arrives marked as a notice.
    fn request_during_turn(&mut self, text: String) {
        let Some(sid) = self.session.clone() else {
            return;
        };
        self.request(
            "session/prompt",
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": text}],
                "_meta": save_default(),
            }),
            Pending::Command,
        );
    }

    /// Send `text` as the next prompt; with `shell`, as a command wizard runs for the user,
    /// which is not a turn of the model's.
    fn start_prompt(&mut self, text: String, shell: bool) {
        let Some(sid) = self.session.clone() else {
            return;
        };
        // a preview from before this turn no longer lists all that a rewind would undo
        self.rewind_turns.clear();
        if !shell && self.command_of(&text).is_none() {
            self.prompts.push(text.clone());
        }
        self.turn = Some(Turn {
            text: text.clone(),
            buf: String::new(),
            said: Vec::new(),
        });
        self.request(
            "session/prompt",
            // for the `/provider use`, `/model` or `/effort` it may be
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": text}],
                "_meta": if shell { json!({"wizard": {"shell": true}}) } else { save_default() },
            }),
            Pending::Prompt,
        );
        self.emit(Event::TurnStart);
    }

    // ---- lines from the child ------------------------------------------------

    pub fn on_line(&mut self, line: &str) -> Vec<Action> {
        if let Ok(msg) = serde_json::from_str::<Value>(line) {
            let method = msg.get("method").and_then(Value::as_str);
            let id = msg.get("id");
            match (method, id) {
                (Some(m), Some(id)) => self.on_server_request(m, id.clone(), &msg),
                (Some(m), None) => self.on_notification(m, &msg),
                (None, Some(id)) => {
                    if let Some(id) = id.as_u64() {
                        self.on_response(id, &msg);
                    }
                }
                _ => {}
            }
        }
        self.take()
    }

    fn answer_permission(&mut self, rpc: Value, option: Option<String>, note: &str) {
        let outcome = match option {
            Some(o) => json!({"outcome": "selected", "optionId": o}),
            None => json!({"outcome": "cancelled"}),
        };
        let mut result = json!({"outcome": outcome});
        // what the user typed beside the answer: why a plan was turned down, or a word with
        // the approval
        if !note.trim().is_empty() {
            result["_meta"] = json!({"feedback": note.trim()});
        }
        self.out.push(Action::Send(
            json!({"jsonrpc": "2.0", "id": rpc, "result": result}),
        ));
    }

    /// The agent calling us. `session/request_permission` (a tool call to approve, a finished
    /// plan) goes to the frontend as [`Event::Permission`] and is answered by its
    /// [`Request::Decide`]: a look draws the screen, it does not answer for the person.
    /// Everything else is answered "not found" so a turn can never wedge on us.
    fn on_server_request(&mut self, method: &str, id: Value, msg: &Value) {
        if method == "session/request_permission" {
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
            let options = params
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let key = match &id {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let tool = self
                .tools
                .get(str_of(&call, "toolCallId"))
                .map(|t| t.name.clone());
            let input = call.get("rawInput").cloned().unwrap_or(Value::Null);
            let mut title = str_of(&call, "title").to_string();
            let tool = tool.unwrap_or_else(|| {
                // a call is asked about before it starts: only the title names its tool
                let name = wire::tool_name(&title);
                if !name.is_empty() {
                    title = wire::tool_title(&name, &title, &input);
                }
                name
            });
            // What "always" would allow: the rule out of wizard's sentence, `git commit:*` from
            // "Yes, and don't ask again for git commit:* commands in /proj".
            let (rule, kept) = options
                .iter()
                .find(|o| str_of(o, "kind") == "allow_always")
                .map(|o| always_rule(str_of(o, "name")))
                .unwrap_or_default();
            self.asks.insert(key.clone(), (id, options));
            // every look shows what an edit or a write would do to its file
            let diff = agent_core::permit::proposed(&tool, &input, Path::new(&self.cwd)).0;
            self.emit(Event::Permission(PermissionRequest {
                id: key,
                tool,
                kind: wire::tool_kind(str_of(&call, "kind")),
                title,
                input,
                diff,
                rule,
                kept,
            }));
            return;
        }
        self.out.push(Action::Send(
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}),
        ));
    }

    fn on_notification(&mut self, method: &str, msg: &Value) {
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "session/update" => self.on_update(&params),
            "_wizard/subagents"
                if self.session.as_deref() == Some(str_of(&params, "sessionId")) =>
            {
                self.subagents = wire::subagents(&params);
                self.emit(Event::Subagents(self.subagents.clone()));
            }
            // of every session: a command goes on after `/clear`, and quitting ends it too
            "_wizard/tasks" => {
                self.on_tasks(&params);
            }
            // a pi extension called `sendUserMessage`
            "_wizard/message" if self.session.as_deref() == Some(str_of(&params, "sessionId")) => {
                let text = str_of(&params, "text");
                if !text.trim().is_empty() {
                    self.emit(Event::UserMessage(text.to_string()));
                }
            }
            "_wizard/sign_in" if self.session.as_deref() == Some(str_of(&params, "sessionId")) => {
                let method = str_of(&params, "methodId");
                let who = if method == "chatgpt-oauth" {
                    "ChatGPT"
                } else {
                    "xAI"
                };
                // Wizard ends a wait already running when the next one starts.
                let id = self.request(
                    "authenticate",
                    json!({
                        "methodId": method,
                        "_meta": {"sessionId": params["sessionId"], "force": params["force"]},
                    }),
                    Pending::SignIn(who),
                );
                self.signing_in = Some(id);
                self.notice(
                    NoticeLevel::Info,
                    format!("Signing in to {who}; your browser should open."),
                );
                self.emit(Event::SigningIn(true));
            }
            "_wizard/loading" => {
                let text = str_of(&params, "text").to_string();
                self.loading = !text.is_empty();
                if params.get("start").and_then(Value::as_bool) == Some(true) {
                    self.notice(NoticeLevel::Info, text.clone());
                }
                self.emit(Event::Loading(text));
            }
            "_wizard/auth_url" => {
                let url = str_of(&params, "url");
                self.notice(NoticeLevel::Warn, format!("Sign in to continue: {url}"));
            }
            _ => {}
        }
    }

    /// Tell a frontend that started a session over what still runs from the ones before.
    fn recount_tasks(&mut self) {
        if self.usage.background_tasks > 0 {
            self.emit(Event::Usage(self.usage.clone()));
        }
    }

    /// The session's background commands changed: the count to show, and a line for each
    /// that ended.
    fn on_tasks(&mut self, params: &Value) {
        for task in params
            .get("ended")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let id = task.get("id").and_then(Value::as_u64).unwrap_or(0);
            let command = str_of(task, "command").lines().next().unwrap_or("");
            let status = str_of(task, "status");
            self.notice(
                NoticeLevel::Info,
                format!("background task {id} ended: {status} · {command}"),
            );
        }
        let running = params.get("running").and_then(Value::as_u64).unwrap_or(0) as usize;
        let session = str_of(params, "sessionId");
        if let Some(active) = params["active"].as_array() {
            self.shells.retain(|shell| shell.session != session);
            self.shells
                .extend(active.iter().map(|row| agent_core::Shell {
                    session: session.into(),
                    id: row["id"].as_u64().unwrap_or_default(),
                    command: str_of(row, "command").into(),
                    elapsed: row["elapsed"].as_u64().unwrap_or_default(),
                    tail: str_of(row, "tail").into(),
                }));
            self.shells
                .sort_by(|a, b| (&a.session, a.id).cmp(&(&b.session, b.id)));
            self.emit(Event::Shells(self.shells.clone()));
        }
        if self.tasks_running.insert(session.into(), running) == Some(running) {
            return;
        }
        self.usage.background_tasks = self.tasks_running.values().sum();
        // the status answer that is on its way counts them too
        if self.probe.is_none() {
            self.emit(Event::Usage(self.usage.clone()));
        }
    }

    fn on_response(&mut self, id: u64, msg: &Value) {
        let Some(p) = self.pending.remove(&id) else {
            return;
        };
        let err = msg.get("error");
        let result = msg.get("result").cloned().unwrap_or(Value::Null);
        match p {
            // Not the one being waited for: cancelled, or replaced by a newer one.
            Pending::SignIn(_) if self.signing_in != Some(id) => {}
            Pending::SignIn(who) => {
                self.signing_in = None;
                self.emit(Event::SigningIn(false));
                match err {
                    Some(e) => self.notice(
                        NoticeLevel::Error,
                        match e["data"].as_str() {
                            Some(why) => format!("{who} sign-in failed: {why}"),
                            None => format!("{who} sign-in failed: {}", wire::rpc_error_text(e)),
                        },
                    ),
                    None => match result["_meta"]["wizard"]["switchError"].as_str() {
                        Some(why) => self.notice(
                            NoticeLevel::Warn,
                            format!("Signed in to {who}, but could not switch to it: {why}"),
                        ),
                        None => self.notice(NoticeLevel::Info, format!("Signed in to {who}.")),
                    },
                }
            }
            Pending::Initialize => {
                if let Some(e) = err {
                    return self.fatal(format!("initialize failed: {}", wire::rpc_error_text(e)));
                }
                if self.backend.is_empty() {
                    let v = result
                        .pointer("/agentInfo/version")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    self.backend = if v.is_empty() {
                        "wizard".into()
                    } else {
                        format!("wizard {v}")
                    };
                }
                if self.lists {
                    return self.list_sessions();
                }
                match self.resume.take() {
                    Some(id) => self.open_load(id, true),
                    None => self.open_new(true),
                }
            }
            Pending::NewSession { startup } => {
                if let Some(e) = err {
                    let text = wire::rpc_error_text(e);
                    if startup {
                        // no session means no config; say at least which wizard this is
                        let c = self.config();
                        self.emit(Event::ConfigChanged(c));
                        return self.fatal(format!("could not start a session: {text}"));
                    }
                    return self.notice(NoticeLevel::Error, format!("New session failed: {text}"));
                }
                self.session = Some(str_of(&result, "sessionId").to_string());
                self.enter_session(&result);
                let (session_id, config) =
                    (self.session.clone().unwrap_or_default(), self.config());
                self.emit(Event::Ready { session_id, config });
                self.recount_tasks();
                self.pump();
            }
            Pending::LoadSession { id, startup } => {
                let replay = self.replay.take();
                let rewound = self.rewound.take();
                if let Some(e) = err {
                    if let Some(text) = rewound {
                        self.notice(NoticeLevel::Info, text);
                    }
                    let text = wire::rpc_error_text(e);
                    if startup {
                        self.notice(
                            NoticeLevel::Warn,
                            format!("Could not resume {id}: {text}. Starting a new session."),
                        );
                        return self.open_new(true);
                    }
                    return self.notice(
                        NoticeLevel::Error,
                        format!("Could not load session {id}: {text}"),
                    );
                }
                self.session = Some(id.clone());
                self.enter_session(&result);
                let mut replay = replay.unwrap_or_default();
                replay.flush();
                self.prompts = replay
                    .items
                    .iter()
                    .filter_map(|i| match i {
                        HistoryItem::User(t) => Some(t.clone()),
                        _ => None,
                    })
                    .collect();
                self.emit(Event::History {
                    session_id: id.clone(),
                    items: std::mem::take(&mut replay.items),
                });
                if let Some(t) = replay.todos.take() {
                    self.emit(Event::Todos(t));
                }
                let config = self.config();
                self.emit(Event::Ready {
                    session_id: id,
                    config,
                });
                self.recount_tasks();
                if let Some(text) = rewound {
                    self.notice(NoticeLevel::Info, text);
                }
                // wizard keeps no usage for a loaded session, but `/status` answers with the
                // size of the loaded context; without it the sidebar says 0 tokens
                self.probe_after_load = true;
                if !self.start_probe() {
                    self.pump();
                }
            }
            Pending::List { mut acc, pages } => {
                if let Some(e) = err {
                    return self.notice(
                        NoticeLevel::Error,
                        format!("Listing sessions failed: {}", wire::rpc_error_text(e)),
                    );
                }
                for s in result
                    .get("sessions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let info = wire::parse_session(s);
                    self.session_cwds.insert(info.id.clone(), info.cwd.clone());
                    acc.push(info);
                }
                match result.get("nextCursor").and_then(Value::as_str) {
                    Some(c) if pages < MAX_LIST_PAGES => {
                        let cwd = self.cwd.clone();
                        self.request(
                            "session/list",
                            json!({"cwd": cwd, "cursor": c}),
                            Pending::List {
                                acc,
                                pages: pages + 1,
                            },
                        );
                    }
                    cut => {
                        if cut.is_some() {
                            self.notice(
                                NoticeLevel::Warn,
                                format!(
                                    "Listing stopped after {} sessions; older ones are not shown.",
                                    acc.len()
                                ),
                            );
                        }
                        self.emit(Event::Sessions(acc));
                    }
                }
            }
            Pending::SetConfig => {
                if let Some(e) = err {
                    if wire::is_turn_running_error(e) {
                        self.notice(
                            NoticeLevel::Warn,
                            "Options can only be changed between turns.",
                        );
                    } else {
                        self.notice(
                            NoticeLevel::Error,
                            format!("Could not change the setting: {}", wire::rpc_error_text(e)),
                        );
                    }
                    return self.pump();
                }
                if let Some(o) = result.get("configOptions").and_then(Value::as_array) {
                    self.options = o.clone();
                }
                let c = self.config();
                self.emit(Event::ConfigChanged(c));
                if let Some(e) = result["_meta"]["wizard"]["saveError"].as_str() {
                    self.notice(
                        NoticeLevel::Error,
                        format!("Not saved as your default: {e}"),
                    );
                }
                self.pump();
            }
            Pending::Prompt => self.end_turn(err, &result),
            Pending::Command => {
                if let Some(e) = err {
                    self.notice(NoticeLevel::Error, wire::rpc_error_text(e));
                }
            }
            Pending::Rewind => {
                let Some((job, text)) = self.rewind.take() else {
                    return self.pump();
                };
                if let Some(e) = err {
                    self.notice(
                        NoticeLevel::Error,
                        format!("rewind failed: {}", wire::rpc_error_text(e)),
                    );
                    return self.pump();
                }
                match job {
                    RewindJob::Preview { turn } => {
                        let cands = wire::parse_rewind_list(&text);
                        let mut p = RewindPreview {
                            turn,
                            can_summarize: true,
                            ..Default::default()
                        };
                        match wire::rewind_target(turn, &self.prompts, &cands) {
                            Some(c) => {
                                self.rewind_turns.insert(turn, c.turn);
                                p.can_rewind_conversation = true;
                                p.can_rewind_files = true;
                                p.files = wire::rewind_files(c, &self.prompts, &cands);
                                p.message = self.prompts[turn].clone();
                            }
                            None => {
                                p.note = "wizard's list has no turn that is certainly this message"
                                    .into()
                            }
                        }
                        self.emit(Event::RewindPreview(p));
                        self.pump();
                    }
                    RewindJob::Run { turn, reload } => {
                        let said = text.trim();
                        if said.starts_with("rewound") || said.starts_with("summarized") {
                            if !reload {
                                return self.pump();
                            }
                            self.prompts.truncate(turn);
                            self.rewind_turns.clear();
                            // said after the reload, which starts the transcript over
                            let here = format!("{}/", self.cwd);
                            self.rewound =
                                wire::rewind_report(said, |f| std::path::Path::new(f).exists())
                                    .map(|t| t.replace(&here, ""));
                            // the session file was cut: load it again so the frontend gets the
                            // conversation as it now is
                            match self.session.clone() {
                                Some(sid) => self.open_load(sid, false),
                                None => self.pump(),
                            }
                        } else {
                            let msg = if said.is_empty() {
                                "rewind failed".to_string()
                            } else {
                                said.to_string()
                            };
                            self.notice(NoticeLevel::Error, msg);
                            self.pump();
                        }
                    }
                }
            }
            Pending::Probe => {
                let text = self.probe.take().unwrap_or_default();
                if err.is_none() {
                    if let Some(u) = wire::parse_usage(&text, &self.usage) {
                        self.usage = u.clone();
                        self.emit(Event::Usage(u));
                    }
                }
                self.pump();
            }
        }
    }

    fn enter_session(&mut self, result: &Value) {
        self.served_by = None;
        self.usage = Default::default();
        self.usage.background_tasks = self.tasks_running.values().sum();
        self.prompts.clear();
        self.rewind_turns.clear();
        if let Some(o) = result.get("configOptions").and_then(Value::as_array) {
            self.options = o.clone();
        }
        self.tools.clear();
        self.turn = None;
        self.probe = None;
        self.steers.clear();
        // a run of the session before this one is not this session's to show
        if !std::mem::take(&mut self.subagents).is_empty() {
            self.emit(Event::Subagents(Vec::new()));
        }
    }

    fn end_turn(&mut self, err: Option<&Value>, result: &Value) {
        let command = self.turn.as_ref().and_then(|t| self.command_of(&t.text));
        let Some(turn) = self.turn.take() else { return };
        let slash = command.is_some();
        let text = turn.buf.trim_end().to_string();
        if slash && !text.is_empty() {
            self.notice(NoticeLevel::Info, text.clone());
        }
        let reason = match err {
            Some(e) => {
                let text = wire::rpc_error_text(e);
                let label = str_of(e, "message");
                // the detail is already above, as the turn printed it: say what kind it was
                let repeats = text
                    .strip_prefix(label)
                    .and_then(|data| data.strip_prefix(": "))
                    .is_some_and(|data| turn.said.iter().any(|said| said.contains(data)));
                if !repeats {
                    self.notice(NoticeLevel::Error, text);
                }
                StopReason::Error
            }
            None => wire::stop_reason(str_of(result, "stopReason")),
        };
        self.emit(Event::TurnEnd(reason));
        if matches!(command.as_deref(), Some("status" | "cost")) {
            if let Some(u) = wire::parse_usage(&text, &self.usage) {
                self.usage = u.clone();
                self.emit(Event::Usage(u));
            }
        }
        let wants_probe = !slash || command.as_deref() == Some("compact");
        if wants_probe && err.is_none() && self.start_probe() {
            return;
        }
        self.pump();
    }

    /// Answer a [`Request::RewindPreview`]: wizard's bare `/rewind` lists the turns it can go
    /// back to, run hidden like the usage probe.
    fn rewind_preview(&mut self, turn: usize) {
        let refuse = |core: &mut Core, note: &str| {
            core.emit(Event::RewindPreview(RewindPreview {
                turn,
                note: note.into(),
                together: true,
                ..Default::default()
            }));
        };
        if !self.commands.iter().any(|c| c.name == "rewind") {
            return refuse(self, "this wizard has no /rewind");
        }
        if !self.idle() {
            return refuse(self, "finish or stop the turn first");
        }
        self.start_rewind("/rewind".into(), RewindJob::Preview { turn });
    }

    /// `/rewind <n>` for the user message a preview mapped to wizard's turn `n`.
    fn rewind_run(&mut self, turn: usize, what: &str) {
        let Some(n) = self.rewind_turns.get(&turn).copied() else {
            return self.notice(NoticeLevel::Warn, "Nothing to rewind to for that message.");
        };
        if !self.idle() {
            return self.notice(
                NoticeLevel::Warn,
                "Finish or stop the turn before rewinding.",
            );
        }
        let reload = what != "code";
        self.start_rewind(
            format!("/rewind {n} {what}"),
            RewindJob::Run { turn, reload },
        );
    }

    fn start_rewind(&mut self, text: String, job: RewindJob) {
        let Some(sid) = self.session.clone() else {
            return;
        };
        self.rewind = Some((job, String::new()));
        self.request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}),
            Pending::Rewind,
        );
    }

    /// Run the hidden `/status` to read the usage lines. False when it cannot run now.
    fn start_probe(&mut self) -> bool {
        if !self.commands.iter().any(|c| c.name == "status") {
            return false;
        }
        let Some(sid) = self.session.clone() else {
            return false;
        };
        self.probe_after_load = false;
        self.probe = Some(String::new());
        self.request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": "/status"}]}),
            Pending::Probe,
        );
        true
    }

    // ---- session/update ------------------------------------------------------

    fn on_update(&mut self, params: &Value) {
        let sid = str_of(params, "sessionId");
        let update = params.get("update").unwrap_or(&Value::Null);
        let is_replay = params
            .pointer("/_meta/isReplay")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || update
                .pointer("/_meta/isReplay")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let kind = str_of(update, "sessionUpdate");

        if is_replay {
            if self.replay.as_ref().is_some_and(|r| r.id == sid) {
                self.on_replay(kind, update);
            }
            return;
        }
        if let Some(active) = &self.session {
            if active != sid {
                return;
            }
        }
        let chunk_text = || {
            update
                .pointer("/content/text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        match kind {
            // wizard read a steer here: it says so with the message itself
            "user_message_chunk" => {
                let text = chunk_text();
                if let Some(at) = self.steers.iter().position(|s| *s == text) {
                    self.steers.remove(at);
                    self.prompts.push(text.clone());
                    self.emit(Event::Steered { text, read: true });
                }
            }
            // what a command run during the turn says: not the turn's text
            "agent_message_chunk"
                if update
                    .pointer("/_meta/wizard/command")
                    .and_then(Value::as_bool)
                    == Some(true) =>
            {
                self.notice(NoticeLevel::Info, chunk_text());
            }
            "agent_message_chunk"
                if update
                    .pointer("/_meta/wizard/answer")
                    .and_then(Value::as_bool)
                    == Some(true) =>
            {
                self.on_answer(chunk_text());
            }
            "agent_message_chunk" => self.on_text(
                chunk_text(),
                update
                    .pointer("/_meta/wizard/level")
                    .and_then(Value::as_str),
            ),
            "agent_thought_chunk" if self.probe.is_none() => {
                self.emit(Event::ThoughtDelta(chunk_text()));
            }
            "tool_call" => {
                let call = wire::tool_from_update(update);
                self.tools.insert(call.id.clone(), call.clone());
                self.emit(Event::Tool(call));
            }
            "tool_call_update" => {
                let id = str_of(update, "toolCallId").to_string();
                let call = self.tools.entry(id.clone()).or_insert_with(|| ToolCall {
                    id,
                    ..Default::default()
                });
                wire::apply_tool_update(call, update);
                let call = call.clone();
                let todos = wire::todos_of(&call);
                self.emit(Event::Tool(call));
                if let Some(t) = todos {
                    self.emit(Event::Todos(t));
                }
            }
            "plan" => self.emit(Event::Todos(wire::todos_of_plan(update))),
            "available_commands_update" => {
                self.commands = wire::parse_commands(update);
                self.custom = wire::custom_commands(update);
                let c = self.commands.clone();
                self.emit(Event::Commands(c));
                // a session opened at startup hears about the commands after it loads
                if self.probe_after_load && self.idle() {
                    self.start_probe();
                }
            }
            "config_option_update" => {
                if let Some(o) = update.get("configOptions").and_then(Value::as_array) {
                    self.options = o.clone();
                }
                let c = self.config();
                self.emit(Event::ConfigChanged(c));
            }
            "session_info_update" => {
                if let Some(served) = update.pointer("/_meta/wizard/servedBy") {
                    let picked = self.config().model;
                    self.served_by = served.as_str().map(|s| (picked, s.to_string()));
                    let c = self.config();
                    self.emit(Event::ConfigChanged(c));
                }
            }
            "usage_update" => {
                // Not sent by wizard 3.7.1; the ACP draft shape is {used, size}.
                let used = update.get("used").and_then(Value::as_u64).unwrap_or(0);
                let size = update.get("size").and_then(Value::as_u64).unwrap_or(0);
                if used > 0 || size > 0 {
                    self.emit(Event::Usage(agent_core::Usage {
                        context_tokens: used,
                        context_window: size,
                        ..Default::default()
                    }));
                }
            }
            _ => {}
        }
    }

    /// One command's whole answer. It can be another command's than the turn's: one typed
    /// right after, which wizard answered first.
    fn on_answer(&mut self, text: String) {
        // the hidden runs collect theirs, and a `[wizard]` line is a notice already
        if self.rewind.is_some()
            || self.probe.is_some()
            || wire::wizard_notice(&text, None).is_some()
        {
            return self.on_text(text, None);
        }
        let own = self
            .turn
            .as_ref()
            .is_some_and(|t| self.command_of(&t.text).is_some());
        let Some(turn) = self.turn.as_mut().filter(|_| own) else {
            return self.notice(NoticeLevel::Info, text);
        };
        // the last one is held, for the usage a `/cost` turn reads out of it
        let before = std::mem::replace(&mut turn.buf, text);
        if !before.trim().is_empty() {
            self.notice(NoticeLevel::Info, before.trim_end().to_string());
        }
    }

    fn on_text(&mut self, text: String, level: Option<&str>) {
        if let Some((level, t)) = wire::wizard_notice(&text, level) {
            if let Some(turn) = self.turn.as_mut() {
                turn.said.push(t.clone());
            }
            return self.notice(level, t);
        }
        if let Some((_, buf)) = &mut self.rewind {
            buf.push_str(&text);
        } else if let Some(buf) = &mut self.probe {
            buf.push_str(&text);
        } else if self
            .turn
            .as_ref()
            .is_some_and(|t| self.command_of(&t.text).is_some())
        {
            if let Some(turn) = self.turn.as_mut() {
                turn.buf.push_str(&text);
            }
        } else {
            self.emit(Event::TextDelta(text));
        }
    }

    fn on_replay(&mut self, kind: &str, u: &Value) {
        let Some(r) = self.replay.as_mut() else {
            return;
        };
        let text = u
            .pointer("/content/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "user_message_chunk" => r.text(ReplayKind::User, text),
            "agent_message_chunk" => {
                r.text(ReplayKind::Assistant, text);
                if u.pointer("/_meta/wizard/interrupted") == Some(&Value::Bool(true)) {
                    r.flush();
                    r.items.push(HistoryItem::Interrupted);
                }
            }
            "agent_thought_chunk" => r.text(ReplayKind::Thought, text),
            "tool_call" => {
                r.flush();
                let call = wire::tool_from_update(u);
                r.tool_idx.insert(call.id.clone(), r.items.len());
                r.items.push(HistoryItem::Tool(call));
            }
            "tool_call_update" => {
                let id = str_of(u, "toolCallId");
                if let Some(&i) = r.tool_idx.get(id) {
                    if let HistoryItem::Tool(call) = &mut r.items[i] {
                        wire::apply_tool_update(call, u);
                        if let Some(t) = wire::todos_of(call) {
                            r.todos = Some(t);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ---- process end -----------------------------------------------------------

    /// The child's stdout closed without us asking.
    pub fn on_exit(&mut self, detail: &str) -> Vec<Action> {
        self.fatal(detail.to_string());
        self.take()
    }
}

/// The rule in wizard's "don't ask again" option and how long it lasts:
/// `git commit:*` and `saved in ...` out of "Yes, and don't ask again for git
/// commit:* commands in /proj (saved in ...)".
fn always_rule(name: &str) -> (String, String) {
    let (name, saved) = match name.split_once(" (saved in ") {
        Some((name, file)) => (name, format!("saved in {}", file.trim_end_matches(')'))),
        None => (name, String::new()),
    };
    let Some(rule) = name.strip_prefix("Yes, and don't ask again for ") else {
        return (
            name.strip_prefix("Yes, ").unwrap_or(name).to_string(),
            saved,
        );
    };
    let kept = match saved.is_empty() && rule.ends_with(" during this session") {
        true => "this session".to_string(),
        false => saved,
    };
    let rule = rule.split(" commands ").next().unwrap_or(rule);
    (rule.to_string(), kept)
}

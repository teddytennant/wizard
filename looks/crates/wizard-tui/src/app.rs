//! The session as the TUI sees it, and what each backend event does to it.
//!
//! The rule everything here follows: a thing goes into the scrollback the moment it is final,
//! and nothing that is final stays in the live region. The live region is only what is still
//! moving (the block being written, the calls still running, the reel) and the composer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_core::{
    Config, DuringTurn, Event, HistoryItem, NoticeLevel, PermissionRequest, Request, RewindPreview,
    SessionInfo, SlashCommand, StopReason, Todo, TodoStatus, ToolCall, ToolKind, ToolStatus, Usage,
};
use tokio::sync::mpsc::UnboundedSender;
use tuikit::editor::Editor;

use crate::edits;
use crate::feel::{self, Odometer};
use crate::menu::Menu;
use crate::piece::Piece;
use crate::style;
use crate::termcap::{self, Caps, Progress};
use crate::text::{plain, span, Line};
use crate::transcript::{self, INDENT};

/// What the loop needs done that the app cannot do from inside an event: things that take
/// the terminal away for a while.
#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Open the session in a Rex split beside us.
    PopOut,
    /// Edit the draft in `$EDITOR`.
    EditDraft,
    /// Attach the image on the clipboard.
    PasteImage,
    /// Wipe the live region and draw it again (ctrl+l).
    Redraw,
    /// ctrl+z, or a SIGTSTP from anywhere.
    Suspend,
    /// SIGCONT: take the terminal back and draw it all.
    Continue,
}

pub struct Turn {
    pub started: Instant,
    /// Since when it waits for the user, and how long it has before that.
    pub waiting: Option<Instant>,
    pub waited: Duration,
    pub seed: u64,
    /// The verb this turn landed on, an index into [`feel::VERBS`].
    pub verb: usize,
    /// The prompt, for the notification and the payout.
    pub prompt: String,
    /// A `/command`: no reel and no payout, its answer is a notice.
    pub command: bool,
    /// the TUI's own command, which nobody typed: nothing shows it, and nothing stops it.
    pub quiet: bool,
    /// Text of the block being streamed since the last tool call.
    pub text: String,
    /// Bytes of `text` already in the scrollback as whole blocks.
    pub text_done: usize,
    /// Rows of the block after `text_done` already in the scrollback, because the block grew
    /// taller than the live region has room for.
    pub tail_done: usize,
    pub thought: String,
    /// Bytes of `thought` already in the log.
    pub thought_logged: usize,
    pub thought_started: Option<Instant>,
    /// Calls at the top level, in the order they started, until they finish.
    pub running: Vec<String>,
    /// Every call at the top level that is not in the conversation yet, in the order they
    /// started, and those of them that have ended: each keeps its row until the ones above
    /// it have ended too.
    pub order: Vec<String>,
    pub ended: HashMap<String, crate::piece::CallPiece>,
    /// How it moves, and what it says it is doing.
    pub motion: crate::motion::Motion,
    pub tool_started: HashMap<String, Instant>,
    /// Steps a subagent has taken, by its call id, and the last one.
    pub children: HashMap<String, (usize, String)>,
    pub streamed_chars: usize,
    pub tokens: Odometer,
    pub edits: usize,
    pub added: usize,
    pub removed: usize,
    /// Not all that its edits did is known.
    pub unsure: bool,
    pub runs: usize,
    /// What its tests, builds and linters say about the tree.
    pub checks: crate::checks::Ledger,
    /// When a file last changed.
    pub edited: Option<Instant>,
    /// Esc was pressed: whatever ends from here on was stopped, not failed.
    pub stopping: bool,
    pub tools: usize,
    pub usage_before: Usage,
    /// The model wrote its task list during this turn. A list left over from an earlier
    /// turn is not drawn: models often stop without ticking off the last item.
    pub todos_written: bool,
    /// The backend is retrying: what to say about it, and its last full message.
    pub retry: Option<String>,
    pub retry_text: String,
    /// A warning or an error was put in the transcript during this turn.
    warned: bool,
}

impl Turn {
    fn new(prompt: &str, command: bool, usage: &Usage, seed: u64, verb: usize) -> Turn {
        Turn {
            started: Instant::now(),
            waiting: None,
            waited: Duration::ZERO,
            seed,
            verb,
            prompt: prompt.to_string(),
            command,
            quiet: false,
            text: String::new(),
            text_done: 0,
            tail_done: 0,
            thought: String::new(),
            thought_logged: 0,
            thought_started: None,
            running: Vec::new(),
            order: Vec::new(),
            ended: HashMap::new(),
            motion: crate::motion::Motion::new(0),
            tool_started: HashMap::new(),
            children: HashMap::new(),
            streamed_chars: 0,
            tokens: Odometer::default(),
            edits: 0,
            added: 0,
            removed: 0,
            unsure: false,
            runs: 0,
            checks: Default::default(),
            edited: None,
            stopping: false,
            tools: 0,
            usage_before: usage.clone(),
            todos_written: false,
            retry: None,
            retry_text: String::new(),
            warned: false,
        }
    }
}

impl Turn {
    /// How long it has worked. The time the user takes to answer is not part of it.
    pub fn worked(&self) -> Duration {
        let now = self.waiting.unwrap_or_else(Instant::now);
        let since = now.saturating_duration_since(self.started);
        since.saturating_sub(self.waited)
    }

    /// `worked`, in milliseconds.
    pub fn ms(&self) -> u64 {
        self.worked().as_millis() as u64
    }

    fn wait_begins(&mut self) {
        self.waiting.get_or_insert_with(Instant::now);
    }

    fn wait_ends(&mut self) {
        if let Some(since) = self.waiting.take() {
            let waited = since.elapsed();
            self.waited += waited;
            // nor is it part of the calls' time
            for t in self.tool_started.values_mut() {
                *t += waited;
            }
            let now = self.ms();
            self.motion.resume(now);
        }
    }

    fn file_changed(&mut self) {
        self.edited = Some(Instant::now());
        self.checks.edited();
    }
}

/// A command that returned before it ended: started in the background, or moved there when its
/// time ran out.
fn in_background(call: &ToolCall) -> bool {
    let asked = |k: &str| call.input.get(k).and_then(|v| v.as_bool()) == Some(true);
    asked("run_in_background") || agent_core::in_background(call).is_some()
}

/// A `/command`, and not the path that a message starts with.
pub fn is_command(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or("");
    word.strip_prefix('/').is_some_and(|w| !w.contains('/'))
}

/// The command of a `!cmd` message, which wizard runs rather than the model.
pub fn shell_command(text: &str) -> Option<&str> {
    let cmd = text.strip_prefix('!')?.trim();
    (!cmd.is_empty()).then_some(cmd)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Model,
    Effort,
    Mode,
}

/// A command wizard lists only to say that it does not have it.
fn is_unavailable(c: &SlashCommand) -> bool {
    c.description.contains("(not available here)")
}

/// What messages wait for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// The session the TUI was started with. It is there, or a new one in its place, at `Ready`.
    Start,
    /// Another session, or this one being cut: a refusal comes as a notice and nothing more.
    Switch,
    Rewind,
}

/// What kind of thing went into the scrollback last, for the spacing between things.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// Nothing, or a row that already ends in a blank (the user's message).
    None,
    Text,
    Tool,
    /// A call with what it changed under it.
    Change,
    Notice,
    Plan,
    Payout,
}

impl Block {
    pub fn of(call: &ToolCall) -> Block {
        match call.diff {
            Some(_) => Block::Change,
            None => Block::Tool,
        }
    }
}

/// The line a finished turn leaves, while its glyph is still landing.
#[derive(Clone)]
pub struct Payout {
    pub ended: Instant,
    pub seed: u64,
    pub landing: feel::Landing,
    pub past: &'static str,
    pub took: Duration,
    pub edits: usize,
    pub added: usize,
    pub removed: usize,
    /// Those two are not all of it.
    pub unsure: bool,
    pub runs: usize,
    /// Commands whose last run failed.
    pub failed_runs: usize,
    /// Commands that failed and then passed.
    pub went_green: usize,
    /// Output tokens, and whether that is the backend's count or an estimate from the text.
    pub tokens: u64,
    pub tokens_exact: bool,
    pub cost: Option<f64>,
    pub ok: bool,
    pub stop: StopReason,
    /// Waiting this long at most for the backend's usage before landing without it.
    pub usage_wait: bool,
    /// The wall clock when it ended, `3:42 PM`, empty if the local time could not be read.
    pub at: String,
}

/// The prompt the model is holding for an answer.
pub struct Pending {
    pub req: PermissionRequest,
    /// It replaces a file whose text cannot be shown.
    pub replaces: bool,
    /// When it arrived.
    pub since: Instant,
    /// When all of it came on screen, `None` while any of it is not. Keys answer only what
    /// the user can see, so this is what arms them, and not `since`.
    pub shown: Option<Instant>,
    /// Picks for a multi-select question, by question index.
    pub picked: Vec<Vec<bool>>,
    /// The pick for one that takes only one, and what was typed, by question index.
    pub chosen: Vec<Option<usize>>,
    pub typed: Vec<String>,
    /// Which question is on screen. After the last of several come the answers, to look over
    /// before they are sent.
    pub question: usize,
    /// The highlighted option.
    pub sel: usize,
    /// Tab was pressed: the composer holds a reason (or a typed answer), not a message.
    pub note: bool,
}

/// How long a question has to be on screen before a key answers it. Keys typed in the
/// moment it appears were meant for something else.
pub const ARM: Duration = Duration::from_millis(350);

/// How long nothing has to be typed before a question takes the keys from a message that was
/// being written when it came.
pub const PAUSE: Duration = Duration::from_millis(1000);

pub use agent_core::permit::Answer;

/// The options of a permission or plan prompt, in the order they are numbered.
pub fn answer_options(req: &PermissionRequest) -> Vec<(Answer, String)> {
    if is_plan_request(req) {
        return vec![
            (Answer::Allow, "build it".into()),
            (Answer::Deny, "keep planning".into()),
        ];
    }
    agent_core::permit::choices(req)
        .into_iter()
        .map(|(answer, _, label)| (answer, label))
        .collect()
}

impl Pending {
    /// The answer to question `i` so far, empty when there is none.
    pub fn answer_to(&self, i: usize, q: &Question) -> String {
        let on = |o: usize| match q.multi {
            true => self.picked.get(i).and_then(|v| v.get(o)) == Some(&true),
            false => self.chosen.get(i) == Some(&Some(o)),
        };
        let picks = q.options.iter().enumerate().filter(|(o, _)| on(*o));
        let typed = self.typed.get(i).filter(|t| !t.is_empty());
        let all = picks.map(|(_, o)| &o.0).chain(typed);
        all.map(String::as_str).collect::<Vec<_>>().join(", ")
    }

    pub fn armed(&self) -> bool {
        self.shown.is_some_and(|t| t.elapsed() >= ARM)
    }
}

/// A mouse selection in the composer, in bytes of the draft: where the press was, where the
/// pointer is, and whether the button is still down.
#[derive(Clone, Copy, Debug)]
pub struct Pick {
    pub anchor: usize,
    pub head: usize,
    pub held: bool,
}

pub struct App {
    pub caps: Caps,
    pub cwd: PathBuf,
    pub cfg: Config,
    pub session_id: String,
    pub commands: Vec<SlashCommand>,
    pub sessions: Vec<SessionInfo>,
    pub tx: UnboundedSender<Request>,
    /// Finished pieces for the transcript, laid out on the next frame.
    pub commits: Vec<Piece>,
    pub turn: Option<Turn>,
    pub payout: Option<Payout>,
    pub calls: HashMap<String, ToolCall>,
    pub todos: Vec<Todo>,
    pub subagents: Vec<agent_core::Subagent>,
    pub usage: Usage,
    pub pending: Option<Pending>,
    /// Prompts typed while a turn runs, sent in order when it ends.
    pub queue: Vec<String>,
    /// The composer holds a message taken back out of the queue, so it is newer than the rest.
    pub taken_back: bool,
    pub turn_keys: agent_core::turn_keys::TurnKeys,
    pub editor: Editor,
    pub vim: crate::vim::VimState,
    /// Wizard's config, where `/vim` is kept. `None` keeps it nowhere.
    pub vim_config: Option<PathBuf>,
    pub menu: Option<Menu>,
    pub edits: edits::Edits,
    pub kept: crate::kept::Kept,
    /// The user was shown the questions of the call that is running.
    asked: bool,
    /// Finds files for `@`, on its own thread.
    pub finder: Option<std::sync::mpsc::Sender<crate::finder::Ask>>,
    /// A short message on the status line that goes away by itself.
    pub flash: Option<(String, Instant)>,
    pub quit_armed: Option<Instant>,
    /// `/quit` has said what it would kill.
    quit_warned: bool,
    pub focused: bool,
    pub quit: bool,
    /// Columns a row may use.
    pub cols: usize,
    /// Rows the terminal has.
    pub rows: usize,
    pub clock: Instant,
    pub help: bool,
    pub last_reply: String,
    /// The last finished call, for ctrl+o.
    pub last_call: Option<ToolCall>,
    pub effects: Vec<Effect>,
    pub branch: String,
    pub fatal: Option<String>,
    pub history_file: Option<PathBuf>,
    /// Something has been said this session: the empty-state hint is gone.
    pub spoken: bool,
    pub plan: bool,
    /// The look the user switched to with `/ui`. The loop quits so wizard can start it.
    pub switch_to: Option<String>,
    seq: u64,
    /// The session's usage when the turn now paying out started.
    turn_usage_before: Option<Usage>,
    pub version: String,
    /// Claude Code's `statusLine`: its command and the rows it printed last.
    pub status_line: crate::statusline_run::State,
    pub(crate) statusline_seen_last: crate::statusline::Seen,
    /// The home its settings were read from.
    pub(crate) status_home: Option<PathBuf>,
    pub progress: Progress,
    header_done: bool,
    pub last_block: Block,
    /// Messages sent to the running turn that the agent has not read yet. They are drawn
    /// above the composer and join the conversation when it does.
    pub steering: Vec<String>,
    /// What the user said this session, in order: the turns a rewind can go back to.
    pub user_turns: Vec<String>,
    /// The rewind being decided: which message, and what the backend says it would undo.
    pub rewind: Option<Rewind>,
    /// A rewind cut the conversation: the history that follows is already in the scrollback.
    skip_history: bool,
    /// The rewind that was asked for, until the cut conversation says that it happened:
    /// what it is, and whether of the conversation and of the files.
    rewinding: Option<(Rewind, bool, bool)>,
    /// The session is loading or being cut, and messages wait for it: one that went out first
    /// would be out of the list that a rewind counts messages in.
    pub hold: Option<Hold>,
    /// When Esc was last pressed with nothing to stop, for Esc Esc.
    pub esc_at: Option<Instant>,
    /// A browser sign-in is being waited for, which Esc ends.
    pub signing_in: bool,
    /// What wizard waits for before it can answer, a model download, as last reported.
    pub loading: Option<String>,
    /// The viewer in a Rex split, and the socket it is fed over.
    pub pop: Option<crate::pop::Pop>,
    pub pop_listener: Option<crate::pop::Listener>,
    /// Everything finished this session, whole, for ctrl+o.
    pub log: Vec<LogEntry>,
    pub feel: FeelState,
    /// Commands for keys pressed mid-turn, run when it ends.
    pub quiet_queue: std::collections::VecDeque<String>,
    /// The provider picker: `/provider`, drawn as the open list.
    pub providers: tuikit::provider_picker::Picker,
    /// ctrl+o's view, while it is open.
    pub view: Option<crate::view::View>,
    /// Where the current session's entries start in `log`.
    pub session_log_start: usize,
    /// Calls that ended failed because the user stopped or refused them, by id, and which.
    pub quiet_calls: HashMap<String, &'static str>,
    /// Denials answered whose call has not reported its end yet.
    pub denials: usize,
    /// The session list has been asked for, and has come back.
    pub sessions_loaded: bool,
    /// Drawn on the whole screen (the default) rather than inline.
    pub fullscreen: bool,
    /// The hat drawn in the empty start of a session.
    pub splash: crate::splash::Splash,
    /// What is new in this release, on the first launch after an update, for under the hat.
    pub news: Option<String>,
    /// How the last turn ended, when that was out of sight and still is.
    pub missed: Option<Payout>,
    /// Rows of the transcript below the window, when full screen is scrolled up.
    pub below: usize,
    /// How many sessions there were before this one.
    sessions_before: usize,
    /// Full screen starts over with the next frame: what it has is another session's.
    pub start_over: bool,
    /// When something was last typed.
    pub typed_at: Instant,
    /// The message that was being written when a question came, whole, until it is answered.
    pub stash: Option<Box<Editor>>,
    /// Settings that were picked and that wizard has not made yet.
    pub wanted: Vec<(Setting, String)>,
    /// The panel of `/status` is open.
    pub status: bool,
    /// Rows drawn over the end of the conversation in full screen: a menu, or the keys.
    pub overlay: Vec<Line>,
    /// Long pastes, which stand in the draft as markers.
    pub pastes: crate::paste::Pastes,
    /// When the terminal was last told the progress.
    pub progress_at: Instant,
    /// Finished calls that only looked around, for the one row that says so, until something
    /// else goes into the conversation.
    pub fold: Vec<ToolCall>,
    /// Commands that finished one after another, each with a row of its own so far.
    pub commands_in_a_row: usize,
    /// Where the composer was drawn: its first row counted from the top of the pinned rows,
    /// the first row of the draft shown there, and how many are. `None` while it is hidden.
    pub composer_at: Option<(usize, usize, usize)>,
    /// What the mouse is selecting or selected in the composer.
    pub composer_pick: Option<Pick>,
    /// Scroll back to the end before the next frame.
    pub to_end: bool,
}

/// What the reels remember between turns and between sessions: the verbs used lately, so one
/// does not come back soon.
#[derive(Clone, Debug, Default)]
pub struct FeelState {
    pub recent_verbs: Vec<usize>,
    pub file: Option<PathBuf>,
}

impl FeelState {
    /// Fewer than there are, or every word would be one used lately.
    const VERBS_KEPT: usize = feel::VERBS.len() * 2 / 3;

    pub fn load(file: PathBuf) -> FeelState {
        let v: serde_json::Value = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let words = v
            .get("verbs")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        FeelState {
            recent_verbs: words
                .iter()
                .filter_map(|x| x.as_str())
                .filter_map(|w| feel::VERBS.iter().position(|v| v.0 == w))
                .collect(),
            file: Some(file),
        }
    }

    pub fn record(&mut self, verb: usize) {
        self.recent_verbs.push(verb);
        let over = self.recent_verbs.len().saturating_sub(Self::VERBS_KEPT);
        self.recent_verbs.drain(..over);
        let Some(file) = &self.file else { return };
        let words: Vec<&str> = self
            .recent_verbs
            .iter()
            .map(|&i| feel::VERBS[i % feel::VERBS.len()].0)
            .collect();
        let body = serde_json::json!({ "verbs": words });
        let _ = tuikit::private::write_replace(file, body.to_string().as_bytes());
    }
}

/// One finished thing of the session, kept whole for the full transcript.
#[derive(Clone, Debug)]
pub enum LogEntry {
    User(String),
    Text(String),
    Thought(String),
    Notice(NoticeLevel, String),
    Call(Box<ToolCall>),
    /// A question and what came of it.
    Answer(Line),
    /// A divider: where a rewind cut the conversation, where a new session began.
    Mark(String),
}

pub struct Rewind {
    pub turn: usize,
    pub text: String,
    pub preview: Option<RewindPreview>,
    /// The conversation from there on was summarized, not cut.
    pub summarized: bool,
}

pub const QUEUE_SHOWN: usize = 3;

/// A turn shorter than this would be timed as `0.0s`.
pub const TOO_QUICK_TO_TIME: Duration = Duration::from_millis(50);
/// The flash ctrl+b leaves until the turn goes on or ends.
const MOVING_TO_BACKGROUND: &str = "moving the running command to the background";
const QUEUED: &str = "queued · the agent reads it at its next step";

/// How many commands in a row keep a row of their own before the rest fold into one.
const COMMAND_ROWS_KEPT: usize = 3;

/// What a replayed call that never ran or never finished is said as. Live, the
/// turn it ran in tells; a saved one only has what the call answered.
fn replayed_verdict(call: &ToolCall) -> Option<&'static str> {
    let out = call.output.as_deref()?;
    if call.status != ToolStatus::Failed {
        return None;
    }
    if out.starts_with("not run:") {
        Some("not run")
    } else if agent_core::unoffered(out) {
        Some("not offered")
    } else if agent_core::interrupted(out) {
        Some("stopped")
    } else if agent_core::denied(out) {
        Some("denied")
    } else {
        None
    }
}

impl App {
    pub fn new(caps: Caps, cwd: PathBuf, tx: UnboundedSender<Request>) -> App {
        let branch = tuikit::git::head(&cwd).map_or_else(String::new, |h| h.short());
        App {
            caps,
            cwd,
            cfg: Config::default(),
            session_id: String::new(),
            commands: Vec::new(),
            sessions: Vec::new(),
            tx,
            commits: Vec::new(),
            turn: None,
            payout: None,
            calls: HashMap::new(),
            todos: Vec::new(),
            subagents: Vec::new(),
            usage: Usage::default(),
            pending: None,
            queue: Vec::new(),
            taken_back: false,
            turn_keys: Default::default(),
            editor: Editor::new(),
            vim: Default::default(),
            vim_config: None,
            menu: None,
            edits: edits::Edits::default(),
            kept: crate::kept::Kept::default(),
            asked: false,
            finder: None,
            flash: None,
            quit_armed: None,
            quit_warned: false,
            focused: true,
            quit: false,
            cols: 79,
            rows: 24,
            clock: Instant::now(),
            help: false,
            last_reply: String::new(),
            last_call: None,
            effects: Vec::new(),
            branch,
            fatal: None,
            history_file: None,
            spoken: false,
            status_line: Default::default(),
            statusline_seen_last: Default::default(),
            status_home: None,
            plan: false,
            switch_to: None,
            seq: 0,
            turn_usage_before: None,
            version: String::new(),
            progress: Progress::Off,
            header_done: false,
            last_block: Block::None,
            steering: Vec::new(),
            user_turns: Vec::new(),
            rewind: None,
            skip_history: false,
            rewinding: None,
            hold: None,
            esc_at: None,
            signing_in: false,
            loading: None,
            pop: None,
            pop_listener: None,
            log: Vec::new(),
            feel: FeelState::default(),
            quiet_queue: std::collections::VecDeque::new(),
            view: None,
            providers: Default::default(),
            session_log_start: 0,
            quiet_calls: HashMap::new(),
            denials: 0,
            sessions_loaded: false,
            fullscreen: true,
            splash: Default::default(),
            news: None,
            missed: None,
            below: 0,
            sessions_before: 0,
            start_over: false,
            typed_at: Instant::now(),
            stash: None,
            wanted: Vec::new(),
            status: false,
            overlay: Vec::new(),
            pastes: Default::default(),
            progress_at: Instant::now(),
            fold: Vec::new(),
            commands_in_a_row: 0,
            composer_at: None,
            composer_pick: None,
            to_end: false,
        }
    }

    /// What the session is doing, for the terminal's tab (OSC 7501 in Rex): working, blocked
    /// on a permission or a question, done, or failed. The TUI says it itself, from what is on
    /// screen, whatever the backend tells the terminal or does not.
    pub fn tab_status(&self) -> agent_core::status::Status {
        use agent_core::status::{Kind, State, Status};
        let title = self.user_turns.first().cloned().unwrap_or_default();
        let (state, msg) = if self.fatal.is_some() {
            (State::Error, self.fatal.clone().unwrap_or_default())
        } else if let Some(p) = &self.pending {
            let kind = if questions(&p.req).is_empty() {
                Kind::Permission
            } else {
                Kind::Question
            };
            let what = if is_plan_request(&p.req) {
                "plan ready".to_string()
            } else {
                transcript::target_of_request(&p.req)
            };
            (State::Blocked(kind), what)
        } else if let Some(t) = &self.turn {
            let doing = t
                .running
                .last()
                .and_then(|id| self.calls.get(id))
                .map(|c| format!("{} {}", transcript::label(c), transcript::target(c)))
                .unwrap_or_default();
            (State::Working, doing)
        } else if self.user_turns.is_empty() {
            (State::Idle, String::new())
        } else {
            (State::Done, String::new())
        };
        Status { state, msg, title }
    }

    /// Wizard is in another session, and has nothing of the one before. Everything that
    /// belonged to that one goes, so that nothing here says otherwise. One nobody asked for (it
    /// could not be read back after a restart) leaves the conversation as the record of what
    /// happened, under a row that says so, and so does inline, where it is the terminal's.
    fn begin_session(&mut self, asked: bool) {
        self.sessions_before += 1;
        self.payout = None;
        self.missed = None;
        self.usage = Usage::default();
        self.turn_usage_before = None;
        self.todos.clear();
        self.user_turns.clear();
        self.last_reply.clear();
        self.last_call = None;
        (self.rewind, self.rewinding) = (None, None);
        self.skip_history = false;
        self.spoken = false;
        self.set_progress(Progress::Off);
        if asked && self.fullscreen {
            self.log.clear();
            self.calls.clear();
            self.quiet_calls.clear();
            self.fold.clear();
            self.commits.clear();
            self.view = None;
            self.start_over = true;
            self.last_block = Block::None;
            self.header_done = false;
            self.commit_header();
        } else if !self.log.is_empty() {
            const TEXT: &str = "another session · the model does not have what is above";
            self.gap(Block::Notice);
            let row = crate::view::divider(TEXT, self.cols);
            self.commits.push(Piece::Rows(vec![row]));
            self.log.push(LogEntry::Mark(TEXT.into()));
        }
        self.session_log_start = self.log.len();
    }

    /// The one row the TUI starts with, written before anything else.
    pub fn commit_header(&mut self) {
        if !self.header_done {
            self.header_done = true;
            let home = std::env::var("HOME").unwrap_or_default();
            let dir = self.cwd.display().to_string();
            let dir = match dir.strip_prefix(&home) {
                Some(rest) if !home.is_empty() => format!("~{rest}"),
                _ => dir,
            };
            let version = self.version.clone();
            self.commits.push(Piece::Header { version, dir });
        }
    }

    pub fn ms(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }

    fn next_seed(&mut self) -> u64 {
        self.seq += 1;
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        feel::mix(t ^ self.seq.wrapping_mul(0x9e3779b97f4a7c15))
    }

    pub fn send(&self, r: Request) {
        let _ = self.tx.send(r);
    }

    pub fn flash(&mut self, msg: impl Into<String>) {
        self.flash = Some((msg.into(), Instant::now()));
    }

    /// Rows that are laid out already.
    pub fn commit(&mut self, rows: Vec<Line>) {
        self.commits.push(Piece::Rows(rows));
    }

    /// The finished pieces as rows at this width, taking them. What the inline view writes
    /// into the scrollback, and what a test reads.
    pub fn take_rows(&mut self) -> Vec<Line> {
        let ctx = crate::piece::Ctx {
            caps: &self.caps,
            cwd: &self.cwd,
        };
        std::mem::take(&mut self.commits)
            .iter()
            .flat_map(|p| p.render(self.cols, &ctx))
            .collect()
    }

    pub fn reduced(&self) -> bool {
        self.caps.reduced_motion
    }

    /// Something on screen is moving and the loop has to keep drawing.
    pub fn animating(&self) -> bool {
        // a question waiting on the person has nothing moving: the status row is hidden
        (self.turn.is_some() && self.pending.is_none())
            || self.payout.is_some()
            || self.flash.is_some()
            || self.quit_armed.is_some()
            || self.splash.moving()
    }

    /// How long until the next frame, while something moves.
    pub fn frame(&self) -> Duration {
        let turn = self.turn.as_ref().filter(|t| !t.stopping);
        let glides = self.payout.is_some()
            || turn.is_some_and(|t| t.motion.glides(t.ms(), !t.running.is_empty()))
            || self.splash.moving();
        match glides && !self.caps.reduced_motion {
            true => feel::GLIDE,
            false => feel::TICK,
        }
    }

    // -----------------------------------------------------------------------------------
    // backend events
    // -----------------------------------------------------------------------------------

    pub fn on_event(&mut self, ev: Event) {
        // wizard's answer to the picker's own command is the picker's; its turn is the TUI's
        let own = self.providers.event(&ev) && matches!(ev, Event::Notice { .. });
        if !own {
            self.handle_event(ev);
        }
        self.pump_providers();
    }

    /// Send what the provider picker asks wizard, draw its screen as the open list, and show
    /// what wizard said when it closed.
    pub fn pump_providers(&mut self) {
        let out = self.providers.drain();
        for line in out.prompts {
            self.quiet_command(&line);
        }
        match self.providers.view() {
            Some(view) => self.menu = Some(crate::menu::List::from_picker(&view)),
            None => {
                let ours = |m: &crate::menu::List| {
                    matches!(
                        m.kind,
                        crate::menu::Kind::Providers | crate::menu::Kind::Field
                    )
                };
                self.menu = self.menu.take().filter(|m| !ours(m));
            }
        }
        if let Some(said) = out.said {
            self.on_event(tuikit::provider_picker::Picker::notice(said));
        }
    }

    fn handle_event(&mut self, ev: Event) {
        match ev {
            Event::Ready { session_id, config } => {
                let another = !self.session_id.is_empty() && self.session_id != session_id;
                let asked = self.hold == Some(Hold::Switch);
                // what the old one never read waits its turn again
                self.queue.splice(0..0, self.steering.drain(..));
                // a session that starts while a turn is stopping is a wizard that was killed
                // and started again: the old one can no longer say that the turn ended
                if self.turn.as_ref().is_some_and(|t| t.stopping) {
                    // what was queued waits for `release`, to go to the session that there is
                    self.hold = self.hold.or(Some(Hold::Switch));
                    self.end_turn(StopReason::Cancelled);
                }
                // one with a past began when that came
                if another {
                    self.begin_session(asked);
                }
                self.session_id = session_id;
                self.set_config(config);
                self.release();
            }
            Event::Commands(c) => {
                self.commands = c;
                self.commands.retain(|c| !is_unavailable(c));
                // a list opened before wizard said what it runs is built again, query kept
                if let Some(m) = self
                    .menu
                    .as_ref()
                    .filter(|m| m.kind == crate::menu::Kind::Slash)
                {
                    let q = m.query.clone();
                    let mut fresh = crate::menu::List::slash(&self.commands, crate::keys::LOCAL);
                    fresh.filter(&q);
                    self.menu = Some(fresh);
                }
            }
            Event::ConfigChanged(c) => self.set_config(c),
            Event::Sessions(s) => {
                self.sessions = s;
                self.sessions_loaded = true;
                if let Some(m) = self
                    .menu
                    .as_ref()
                    .filter(|m| m.kind == crate::menu::Kind::Sessions)
                {
                    // keep what was typed while the list was loading
                    let q = m.query.clone();
                    let mut fresh = Menu::sessions(&self.sessions, &self.cwd);
                    fresh.filter(&q);
                    self.menu = Some(fresh);
                }
            }
            Event::History { session_id, items } => {
                // the same session read back after a restart is on screen already
                let restarted =
                    self.session_id == session_id && self.turn.as_ref().is_some_and(|t| t.stopping);
                if std::mem::take(&mut self.skip_history) || restarted {
                    // the conversation before the cut is already above; only the count changes
                    self.user_turns = items
                        .iter()
                        .filter_map(|i| match i {
                            HistoryItem::User(t) => Some(t.clone()),
                            _ => None,
                        })
                        .collect();
                    self.finish_rewind();
                } else {
                    let asked = matches!(self.hold, Some(Hold::Start | Hold::Switch));
                    self.begin_session(asked);
                    let kept = self.kept.of(&session_id, &items);
                    self.replay(items, kept);
                }
                self.session_id = session_id;
            }
            Event::TurnStart => {
                self.edits.turn(&self.cwd);
                self.asked = false;
                // a turn that ended just before the message reached it: the message is the
                // next one's prompt, and no `Steered` says so
                if self.turn.is_none() && !self.steering.is_empty() {
                    let text = self.steering[0].clone();
                    self.steered(text);
                }
                if self.turn.is_none() {
                    let seed = self.next_seed();
                    let verb = feel::pick_verb(seed, &self.feel.recent_verbs);
                    self.turn = Some(Turn::new("", false, &self.usage, seed, verb));
                }
                self.set_progress(Progress::Busy);
            }
            Event::TextDelta(t) => {
                self.end_thought();
                if !t.trim().is_empty() {
                    self.commit_ended(true);
                    self.close_fold();
                    // the reply can be stopped for what waits now, and the footer says so
                    self.flash.take_if(|(f, _)| f == QUEUED);
                }
                if let Some(turn) = &mut self.turn {
                    turn.motion.wrote(turn.ms());
                }
                if let Some(turn) = &mut self.turn {
                    turn.retry = None;
                    turn.streamed_chars += t.chars().count();
                    turn.text.push_str(&t);
                    let est = (turn.streamed_chars as u64).div_ceil(4);
                    turn.tokens.set(est.max(turn.tokens.target()));
                }
            }
            Event::ThoughtDelta(t) => {
                if let Some(turn) = &mut self.turn {
                    turn.motion.thought(turn.ms());
                    if turn.thought_started.is_none() {
                        turn.thought_started = Some(Instant::now());
                    }
                    turn.streamed_chars += t.chars().count();
                    turn.thought.push_str(&t);
                    let est = (turn.streamed_chars as u64).div_ceil(4);
                    turn.tokens.set(est.max(turn.tokens.target()));
                }
            }
            Event::Tool(call) => self.on_tool(call),
            Event::Todos(t) => {
                if let Some(turn) = &mut self.turn {
                    turn.todos_written = true;
                }
                self.todos = t;
                if self.turn.is_some() && self.pending.is_none() {
                    self.set_progress(self.todo_progress());
                }
            }
            Event::Usage(u) => self.on_usage(u),
            Event::UserMessage(text) => self.send_or_queue(text),
            Event::TurnEnd(stop) => self.end_turn(stop),
            Event::Notice { level, text } => self.on_notice(level, text),
            // drawn above the composer, not in the transcript
            Event::Subagents(runs) => self.subagents = runs,
            Event::Loading(text) => self.loading = (!text.is_empty()).then_some(text),
            Event::SigningIn(on) => {
                self.signing_in = on;
                if on {
                    self.on_notice(
                        NoticeLevel::Info,
                        "Esc stops waiting for the sign-in.".into(),
                    );
                }
            }
            Event::Steered { text, read } => {
                if read {
                    self.steered(text);
                }
                let waiting = self.flash.as_ref().is_some_and(|(f, _)| f == QUEUED);
                if !read && self.flash.is_none() {
                    self.flash(QUEUED);
                } else if read && waiting {
                    self.flash = None;
                }
            }
            Event::Fatal(e) => {
                self.flush_text(true);
                self.gap(Block::Notice);
                self.commits.push(Piece::Notice(
                    NoticeLevel::Error,
                    format!("wizard stopped: {e}"),
                ));
                self.clear_pending();
                self.fatal = Some(e);
                self.turn = None;
                self.loading = None;
                self.hold = None;
                self.gap(Block::Notice);
                self.commits
                    .push(Piece::Notice(NoticeLevel::Warn, self.how_to_go_on()));
                // nothing will send what was queued: it goes back to be copied or kept
                self.queue.splice(0..0, self.steering.drain(..));
                if !self.queue.is_empty() {
                    let text = std::mem::take(&mut self.queue).join("\n\n");
                    let text = self.pastes.collapse(&text);
                    self.editor.set_text(&text);
                }
                self.set_progress(Progress::Error);
            }
            Event::Permission(mut req) => {
                self.flush_text(true);
                let (diff, replaces) =
                    agent_core::permit::proposed(&req.tool, &req.input, &self.cwd);
                req.diff = diff.or(req.diff.take());
                if is_plan_request(&req) {
                    let plan = plan_text(&req);
                    if !plan.is_empty() {
                        self.gap(Block::Plan);
                        self.commits.push(Piece::Rows(vec![Line::new(vec![
                            plain(" ".repeat(INDENT)),
                            span("plan", style::bold()),
                        ])]));
                        self.commits.push(Piece::Markdown(plan.clone()));
                        self.log.push(LogEntry::Text(format!("**plan**\n\n{plan}")));
                    }
                }
                let picked: Vec<Vec<bool>> = questions(&req)
                    .iter()
                    .map(|q| vec![false; q.options.len()])
                    .collect();
                self.asked |= !questions(&req).is_empty();
                let what = transcript::target_of_request(&req);
                self.pending = Some(Pending {
                    replaces,
                    req,
                    since: Instant::now(),
                    shown: None,
                    chosen: vec![None; picked.len()],
                    typed: vec![String::new(); picked.len()],
                    picked,
                    question: 0,
                    sel: 0,
                    note: false,
                });
                if let Some(turn) = &mut self.turn {
                    turn.wait_begins();
                }
                self.set_progress(Progress::Paused(self.todo_percent()));
                if !self.focused {
                    self.notify("wizard needs an answer", &what);
                }
            }
            Event::RewindPreview(p) => {
                if let Some(r) = self.rewind.as_mut().filter(|r| r.turn == p.turn) {
                    let mut p = p;
                    // a shell command's output may have gone out in front of it
                    if !p.message.is_empty() && !p.message.trim().ends_with(r.text.trim()) {
                        (p.can_rewind_files, p.can_rewind_conversation) = (false, false);
                        p.files.clear();
                        p.note = "wizard counts these messages differently, so it could go back \
                                  to another one; nothing was changed"
                            .into();
                    }
                    r.preview = Some(p);
                }
            }
        }
    }

    fn set_config(&mut self, c: Config) {
        // what was asked for is so
        self.wanted.retain(|(what, value)| match what {
            Setting::Model => *value != c.model,
            Setting::Effort => *value != c.effort,
            Setting::Mode => *value != c.mode,
        });
        if !c.backend.is_empty() {
            self.version = c.version().to_string();
        }
        self.cfg = c;
    }

    fn on_usage(&mut self, u: Usage) {
        if let Some(p) = &mut self.payout {
            if p.usage_wait {
                if let Some(turn_before) = &self.turn_usage_before {
                    let out = u.output_tokens.saturating_sub(turn_before.output_tokens);
                    if out > 0 {
                        p.tokens = out;
                        p.tokens_exact = true;
                    }
                    if let (Some(now), before) = (u.cost_usd, turn_before.cost_usd) {
                        p.cost = Some(now - before.unwrap_or(0.0));
                    }
                }
                p.usage_wait = false;
            }
        }
        self.usage = u;
    }

    /// What messages were waiting for is over: the next one goes.
    fn release(&mut self) {
        // still here, so the cut conversation never came
        self.rewinding = None;
        self.skip_history = false;
        if self.hold.take().is_some() && self.turn.is_none() {
            self.after_turn();
        }
    }

    fn on_notice(&mut self, level: NoticeLevel, text: String) {
        if level != NoticeLevel::Info {
            if let Some(turn) = self.turn.as_mut() {
                turn.warned = true;
            }
        }
        let refused = !matches!(level, NoticeLevel::Info)
            && matches!(self.hold, Some(Hold::Switch | Hold::Rewind));
        if !matches!(level, NoticeLevel::Info) && self.turn.is_none() {
            // the one that was being made was refused, and the notice says why
            self.wanted.clear();
        }
        if text.starts_with("Listing sessions failed") {
            // the list that is open has nothing to wait for
            self.menu = self.menu.take().filter(|m| !m.loading);
        }
        self.show_notice(level, text);
        if refused {
            self.release();
        }
    }

    fn show_notice(&mut self, level: NoticeLevel, text: String) {
        // a retry is a passing state of the turn, not a record: it shows on the reel line, and
        // only goes into the scrollback if the turn fails on it
        if self.turn.is_some() && is_retry(&text) {
            if let Some(turn) = &mut self.turn {
                turn.retry = Some(retry_summary(&text));
                turn.retry_text = text;
                // the answer starts over: what the failed try wrote and is not yet in the
                // scrollback goes, or the next try is written after it
                if turn.tail_done == 0 {
                    turn.text.truncate(turn.text_done);
                }
            }
            return;
        }
        // a notice that is not a retry is the news now, not the retry before it
        if !matches!(level, NoticeLevel::Info) {
            if let Some(turn) = &mut self.turn {
                turn.retry_text.clear();
            }
        }
        if let Some(look) = agent_core::switched_look(&text) {
            if !matches!(look, "wizard" | "rune") {
                self.switch_to = Some(look.to_string());
                self.quit = true;
                return;
            }
        }
        if let Some(on) = agent_core::plan_mode(&text) {
            self.plan = on;
        }
        self.flush_text(true);
        if text.trim().is_empty() {
            return;
        }
        // a fence with nothing in it: there was nothing to show
        let shown = text.replace("```diff\n```", "").replace("```\n```", "");
        let text = match shown.trim() {
            "" => "nothing to show".to_string(),
            _ if shown.len() != text.len() => shown,
            _ => text,
        };
        self.log.push(LogEntry::Notice(level, text.clone()));
        self.gap(Block::Notice);
        // `/diff` answers with one diff fence: drawn like an edit, not as a code block
        let diff = text
            .trim()
            .strip_prefix("```diff\n")
            .and_then(|t| t.strip_suffix("```"))
            .filter(|t| t.contains("diff --git ") && !t.contains("```"));
        self.commits.push(match diff {
            Some(d) => Piece::Diff(d.to_string()),
            None if text.contains("```") => Piece::Markdown(text),
            None => Piece::Notice(level, text),
        });
    }

    fn on_tool(&mut self, mut call: ToolCall) {
        let id = call.id.clone();
        let known = self.calls.contains_key(&id);
        let finished = matches!(call.status, ToolStatus::Completed | ToolStatus::Failed);
        if !known {
            self.edits.start(&call, &self.cwd);
        }
        self.edits.fill(&mut call);
        let before = self.calls.get(&id).filter(|c| c.status == call.status);
        if let Some(before) = before.filter(|_| finished) {
            // said again: what it did was worked out when it happened
            call.diff = before.diff.clone();
        } else if finished {
            self.edits.finish(&mut call, &self.cwd);
            let turn = self.user_turns.len();
            self.kept.add(&self.session_id, turn, &call);
        }
        if let Some(parent) = call.parent_id.clone() {
            // a subagent's step: counted under its parent, never a row of its own
            if let Some(turn) = &mut self.turn {
                let e = turn.children.entry(parent).or_insert((0, String::new()));
                if !known {
                    e.0 += 1;
                }
                e.1 = format!("{} {}", transcript::label(&call), transcript::target(&call));
                if finished && call.kind == ToolKind::Edit {
                    turn.file_changed();
                }
            }
            self.calls.insert(id, call);
            return;
        }
        // a task list is drawn from Event::Todos, and a question or a plan is the prompt that
        // asked it: neither is a row of its own
        if is_todo_call(&call) || is_prompt_call(&call) {
            let first = !self.calls.get(&id).is_some_and(|c| c.status == call.status);
            if finished && first && is_question_call(&call) {
                // the rows of an answer that was given are there already
                if !std::mem::take(&mut self.asked) {
                    self.flush_text(true);
                    for row in unasked_rows(&call, true) {
                        self.note_answer(row);
                    }
                }
            }
            self.calls.insert(id, call);
            return;
        }
        if !known {
            self.flush_text(true);
            self.end_thought();
            if let Some(turn) = &mut self.turn {
                turn.tool_started.insert(id.clone(), Instant::now());
                turn.order.push(id.clone());
                // wizard says nothing while the model writes a call, so what that took is
                // counted once it is here
                let input = match &call.input {
                    serde_json::Value::Null => 0,
                    v => v.to_string().len(),
                };
                let diff = call.diff.as_ref().map_or(0, |d| d.new.len());
                turn.streamed_chars += input.max(diff);
                let est = (turn.streamed_chars as u64).div_ceil(4);
                turn.tokens.set(est.max(turn.tokens.target()));
                if !finished {
                    turn.running.push(id.clone());
                }
            }
        }
        if let Some(turn) = &mut self.turn {
            turn.motion.tool(turn.ms());
        }
        let was_running = self.turn.as_ref().is_some_and(|t| t.running.contains(&id));
        self.calls.insert(id.clone(), call.clone());
        if finished && (was_running || !known) {
            self.finish_call(&call);
        }
        if !finished && self.turn.is_some() && self.pending.is_none() {
            self.set_progress(self.todo_progress());
        }
    }

    fn finish_call(&mut self, call: &ToolCall) {
        let id = call.id.clone();
        let (elapsed, children) = match &mut self.turn {
            Some(turn) => {
                turn.running.retain(|r| r != &id);
                turn.tools += 1;
                // a call the user stopped (Esc, then wizard kills it) or refused did not fail:
                // it is said as what it was and counts for nothing
                let failed = call.status == ToolStatus::Failed;
                let verdict = if !failed {
                    None
                } else if call
                    .output
                    .as_deref()
                    .is_some_and(|o| o.starts_with("not run:"))
                {
                    Some("not run")
                } else if call.output.as_deref().is_some_and(agent_core::unoffered) {
                    Some("not offered")
                } else if turn.stopping
                    || call.output.as_deref() == Some(agent_core::INTERRUPTED_OUTPUT)
                {
                    Some("stopped")
                } else if self.denials > 0 {
                    self.denials -= 1;
                    Some("denied")
                } else if call.output.as_deref().is_some_and(|o| {
                    agent_core::denied(o) || o.to_ascii_lowercase().contains("user denied")
                }) {
                    Some("denied")
                } else {
                    None
                };
                if let Some(v) = verdict {
                    self.quiet_calls.insert(id.clone(), v);
                }
                match call.kind {
                    ToolKind::Execute if verdict.is_none() => {
                        turn.runs += 1;
                        // only checks (tests, builds, linters) say whether the turn left
                        // things green; a grep that found nothing is not a failure
                        let cmd = call
                            .input
                            .get("command")
                            .and_then(|v| v.as_str())
                            .map(str::to_string);
                        let cmd = cmd.unwrap_or_else(|| transcript::target(call));
                        if let Some(run) = crate::checks::parse(&cmd, &self.cwd) {
                            let across = turn.edited > turn.tool_started.get(&id).copied();
                            let ended = if across || in_background(call) {
                                crate::checks::Ended::Unknown
                            } else if call.status == ToolStatus::Failed {
                                crate::checks::Ended::Failed
                            } else {
                                crate::checks::Ended::Passed
                            };
                            turn.checks.record(&run, ended);
                        }
                    }
                    ToolKind::Edit if call.status == ToolStatus::Completed => {
                        turn.edits += 1;
                        turn.file_changed();
                        turn.unsure |= edits::partial(call).is_some();
                        if let Some(d) = &call.diff {
                            let (a, r) = transcript::diff_counts(d);
                            turn.added += a;
                            turn.removed += r;
                        }
                    }
                    _ => {}
                }
                (
                    turn.tool_started.get(&id).map(Instant::elapsed),
                    turn.children.get(&id).map_or(0, |c| c.0),
                )
            }
            None => (None, 0),
        };
        self.commit_call(crate::piece::CallPiece {
            call: call.clone(),
            elapsed,
            children,
            quiet: self.quiet_calls.get(&id).copied(),
        });
        self.last_call = Some(call.clone());
        self.log.push(LogEntry::Call(Box::new(call.clone())));
    }

    /// The thinking ended. The status row said so while it went on, and the thought itself is
    /// in the pop-out.
    fn end_thought(&mut self) {
        let Some(turn) = &mut self.turn else { return };
        if turn.thought_started.take().is_none() {
            return;
        }
        let fresh = turn.thought[turn.thought_logged..].to_string();
        turn.thought_logged = turn.thought.len();
        if !fresh.trim().is_empty() {
            self.log.push(LogEntry::Thought(fresh));
        }
    }

    /// A call ended. One that only looked around joins the calls before it in a single quiet
    /// row; anything else has a row of its own, where it ran.
    fn commit_call(&mut self, piece: crate::piece::CallPiece) {
        let id = piece.call.id.clone();
        // a long run of commands that worked is one row after the first few: 300 steps are not
        // 300 rows
        let long_run = self.commands_in_a_row >= COMMAND_ROWS_KEPT
            && piece.call.kind == ToolKind::Execute
            && piece.call.status == ToolStatus::Completed
            && piece.call.diff.is_none()
            && agent_core::in_background(&piece.call).is_none();
        if piece.quiet.is_none() && (transcript::is_routine(&piece.call) || long_run) {
            let mut call = piece.call;
            // the row only names it, and the log has its output
            call.output = None;
            self.fold.push(call);
            if let Some(turn) = &mut self.turn {
                turn.order.retain(|o| *o != id);
            }
        } else if let Some(turn) = self.turn.as_mut().filter(|t| t.order.contains(&id)) {
            turn.ended.insert(id, piece);
        } else {
            self.push_call(piece);
            return;
        }
        self.commit_ended(false);
    }

    /// A call's own row goes into the scrollback.
    fn push_call(&mut self, piece: crate::piece::CallPiece) {
        self.gap(Block::of(&piece.call));
        self.commands_in_a_row = match piece.call.kind {
            ToolKind::Execute => self.commands_in_a_row + 1,
            _ => 0,
        };
        self.commits.push(Piece::Call(Box::new(piece)));
    }

    /// Calls that ended go into the conversation, up to the first that is still running;
    /// with `all`, past it, because something else comes after them.
    fn commit_ended(&mut self, all: bool) {
        let mut i = 0;
        while let Some(turn) = &mut self.turn {
            let Some(id) = turn.order.get(i) else { break };
            if let Some(piece) = turn.ended.remove(id) {
                turn.order.remove(i);
                self.push_call(piece);
                continue;
            }
            // one that may fold has no row of its own to keep
            let folds = self.calls.get(id).is_some_and(transcript::may_be_routine);
            if !all && !folds {
                break;
            }
            i += 1;
        }
    }

    /// The row of routine calls is done growing: something else comes next.
    pub fn close_fold(&mut self) {
        let calls = std::mem::take(&mut self.fold);
        if !calls.is_empty() {
            self.gap(Block::Tool);
            self.commits.push(Piece::Fold(calls));
        }
    }

    /// Rows of kind `b` are about to go into the scrollback: a blank row goes first when the
    /// kind changes. Tool rows in a run stay together; everything else is set apart.
    pub fn gap(&mut self, b: Block) {
        self.close_fold();
        if b != Block::Tool {
            self.commands_in_a_row = 0;
        }
        if self.last_block != Block::None && !(b == Block::Tool && self.last_block == Block::Tool) {
            self.commits.push(Piece::Blank);
        }
        self.last_block = b;
    }

    /// Put finished markdown blocks of the streaming text into the scrollback. With `all`, the
    /// block still being written goes too, and the segment ends (a tool call, a notice or the
    /// end of the turn comes next).
    pub fn flush_text(&mut self, all: bool) {
        let cols = self.cols;
        loop {
            let Some(turn) = &mut self.turn else { return };
            let rest = &turn.text[turn.text_done..];
            let cut = if all {
                (!rest.trim().is_empty()).then_some(rest.len())
            } else {
                tuikit::markdown::stable_boundary(rest).filter(|&b| b > 0)
            };
            let Some(cut) = cut else { break };
            let chunk = rest[..cut].to_string();
            let rows = transcript::markdown(&chunk, cols);
            let skip = turn.tail_done.min(rows.len());
            turn.text_done += cut;
            turn.tail_done = 0;
            if skip == 0 && !rows.is_empty() {
                // the start of a block: its rows have not been seen yet
                self.gap(Block::Text);
                self.commits.push(Piece::Markdown(chunk));
            } else if skip < rows.len() {
                // the rest of a block whose top already went (inline only)
                self.commits
                    .push(Piece::Rows(rows.into_iter().skip(skip).collect()));
            }
            if all {
                break;
            }
        }
        if all {
            if let Some(turn) = &mut self.turn {
                if !turn.text.trim().is_empty() {
                    self.last_reply = turn.text.clone();
                    self.log.push(LogEntry::Text(turn.text.clone()));
                }
                turn.text.clear();
                turn.text_done = 0;
                turn.tail_done = 0;
            }
        }
    }

    /// The rows of the block still being written, minus what already overflowed into the
    /// scrollback. Rows past `room` go to the scrollback now.
    pub fn tail_rows(&mut self, room: usize) -> Vec<Line> {
        self.flush_text(false);
        let cols = self.cols;
        let lead = self.last_block != Block::None;
        let Some(turn) = &mut self.turn else {
            return Vec::new();
        };
        let rest = &turn.text[turn.text_done..];
        if rest.trim().is_empty() {
            return Vec::new();
        }
        let first = turn.tail_done == 0;
        let mut rows: Vec<Line> = transcript::markdown(rest, cols)
            .into_iter()
            .skip(turn.tail_done)
            .collect();
        // full screen scrolls the whole conversation, so the block being written is all of
        // it, never cut early
        if self.fullscreen {
            if first && lead {
                rows.insert(0, Line::blank());
            }
            return rows;
        }
        let room = room.saturating_sub(usize::from(first && lead)).max(2);
        if rows.len() > room {
            // keep the last rows live, the rest are final enough: a paragraph only ever
            // changes in its last row
            let over = rows.len() - room;
            let gone: Vec<Line> = rows.drain(..over).collect();
            turn.tail_done += over;
            if first {
                self.gap(Block::Text);
            }
            self.commits.push(Piece::Rows(gone));
            return rows;
        }
        if first && lead {
            rows.insert(0, Line::blank());
        }
        rows
    }

    fn end_turn(&mut self, stop: StopReason) {
        self.flush_text(true);
        self.end_thought();
        // nothing of this turn is left to answer, whoever ended it
        self.clear_pending();
        let Some(mut turn) = self.turn.take() else {
            self.after_turn();
            return;
        };
        // calls that never reported an end
        for id in std::mem::take(&mut turn.running) {
            if let Some(mut c) = self.calls.get(&id).cloned() {
                c.status = ToolStatus::Failed;
                if c.output.as_deref().unwrap_or("").is_empty() {
                    c.output = Some(agent_core::INTERRUPTED_OUTPUT.into());
                }
                self.calls.insert(id, c.clone());
                self.turn = Some(turn);
                self.finish_call(&c);
                turn = self.turn.take().expect("put back above");
            }
        }
        self.turn = Some(turn);
        self.commit_ended(true);
        self.close_fold();
        turn = self.turn.take().expect("put back above");
        // a refusal whose call never came back is not the next turn's
        self.denials = 0;
        let ok = stop == StopReason::EndTurn;
        if stop == StopReason::Error && !turn.retry_text.is_empty() {
            self.gap(Block::Notice);
            self.commits
                .push(Piece::Notice(NoticeLevel::Warn, turn.retry_text.clone()));
        }
        if turn.command {
            if self.caps.semantic_prompts() {
                self.commits.push(Piece::Mark(termcap::mark_done(ok)));
            }
        } else {
            let past = feel::past(turn.verb);
            let finished = matches!(stop, StopReason::EndTurn);
            if finished {
                self.feel.record(turn.verb);
            }
            let still_red = turn.checks.red();
            turn.tokens.step(true);
            self.turn_usage_before = Some(turn.usage_before.clone());
            // an instant answer, or a call refused at the door, has nothing to add up;
            // a stop or an error is always said, but an instant error that the transcript
            // already explains needs no second line
            let nothing = (finished || stop == StopReason::Error && turn.warned)
                && turn.worked() < Duration::from_secs(1)
                && turn.edits == 0
                && turn.runs == 0;
            self.payout = (!nothing).then(|| Payout {
                ended: Instant::now(),
                seed: turn.seed,
                landing: feel::landing(
                    turn.edits,
                    turn.checks.passing(),
                    still_red,
                    match stop {
                        StopReason::EndTurn => feel::Finish::Done,
                        StopReason::Cancelled => feel::Finish::Stopped,
                        StopReason::MaxTurns | StopReason::Error => feel::Finish::Failed,
                    },
                ),
                past,
                took: turn.worked(),
                edits: turn.edits,
                added: turn.added,
                removed: turn.removed,
                unsure: turn.unsure,
                runs: turn.runs,
                failed_runs: still_red,
                went_green: turn.checks.green(),
                tokens: turn.tokens.target(),
                tokens_exact: false,
                cost: None,
                ok,
                stop,
                usage_wait: true,
                at: feel::clock_now(),
            });
        }
        if !self.focused && !turn.command {
            let body = match stop {
                StopReason::EndTurn => "done",
                StopReason::Cancelled => "stopped",
                StopReason::MaxTurns => "hit the turn limit",
                StopReason::Error => "failed",
            };
            let title = Line::new(vec![plain(turn.prompt.clone())])
                .truncate(60)
                .text();
            self.notify(&format!("wizard {body}"), &title);
        }
        self.set_progress(if ok || stop == StopReason::Cancelled {
            Progress::Off
        } else {
            Progress::Error
        });
        // the command is on its way, and the footer says how many shells run
        let moving = self
            .flash
            .as_ref()
            .is_some_and(|(f, _)| f == MOVING_TO_BACKGROUND);
        // nothing is stopping any more, however the turn came to end
        let stopping = self
            .flash
            .as_ref()
            .is_some_and(|(f, _)| f.starts_with("stopping"));
        if stop == StopReason::Cancelled || moving || stopping {
            self.flash = None;
        }
        self.branch = tuikit::git::head(&self.cwd).map_or_else(String::new, |h| h.short());
        self.after_turn();
    }

    /// The payout has landed: into the scrollback with it.
    pub fn land_payout(&mut self) {
        if let Some(p) = self.payout.take() {
            let row = crate::live::payout_row(&p, u64::MAX, true, self.cols);
            self.gap(Block::Payout);
            self.commits.push(Piece::Rows(vec![row]));
            if self.caps.semantic_prompts() {
                self.commits.push(Piece::Mark(termcap::mark_done(p.ok)));
            }
        }
    }

    fn after_turn(&mut self) {
        // what the turn never read is the next one, and what waits here follows it
        if !self.steering.is_empty() {
            return;
        }
        if self.fatal.is_none() {
            if let Some(cmd) = self.quiet_queue.pop_front() {
                return self.quiet_command(&cmd);
            }
        }
        if !self.queue.is_empty() && self.fatal.is_none() {
            let next = self.queue.remove(0);
            self.start_prompt(next);
        }
    }

    pub fn notify(&self, title: &str, body: &str) {
        if self.caps.notifications() {
            termcap::emit(&termcap::notify_seq(&self.caps, title, body));
        }
    }

    pub fn set_progress(&mut self, p: Progress) {
        if self.progress == p {
            return;
        }
        self.progress = p;
        self.send_progress();
    }

    /// Tell the terminal where things are, again if need be: it forgets after a while, and
    /// when it was handed to something else.
    pub fn send_progress(&mut self) {
        if self.caps.progress() {
            tuikit::term::note_progress(self.progress != Progress::Off);
            termcap::emit(&termcap::progress_seq(self.progress));
            self.progress_at = Instant::now();
        }
    }

    /// How long until the report on the terminal has to be sent again. `None` when there is
    /// none, or it is an error that nobody is waiting on.
    pub fn progress_due(&self) -> Option<Duration> {
        let live = !matches!(self.progress, Progress::Off | Progress::Error);
        (live && self.caps.progress())
            .then(|| termcap::PROGRESS_EVERY.saturating_sub(self.progress_at.elapsed()))
    }

    pub fn todo_percent(&self) -> u8 {
        let total = self.todos.len();
        if total == 0 {
            return 0;
        }
        let done = self
            .todos
            .iter()
            .filter(|t| t.status == TodoStatus::Completed)
            .count();
        (done * 100 / total) as u8
    }

    /// The task list is worth showing: written this turn and not all done yet.
    pub fn todos_live(&self) -> bool {
        self.turn.as_ref().is_some_and(|t| t.todos_written)
            && self.todos.iter().any(|t| t.status != TodoStatus::Completed)
    }

    fn todo_progress(&self) -> Progress {
        if !self.todos_live() {
            Progress::Busy
        } else {
            Progress::Percent(self.todo_percent().max(1))
        }
    }

    /// Ask wizard for another session. A refusal is its notice, and this one stays.
    pub(crate) fn open_session(&mut self, id: String) {
        if self.turn.is_some() || self.hold.is_some() {
            self.flash(match self.hold {
                Some(_) => "the session is still loading",
                None => "finish or stop the turn first (esc)",
            });
            return;
        }
        self.land_payout();
        self.hold = Some(Hold::Switch);
        self.send(Request::LoadSession(id));
    }

    /// A resumed session: everything it said, straight into the scrollback.
    fn replay(&mut self, items: Vec<HistoryItem>, mut kept: crate::kept::Found) {
        for item in items {
            match item {
                HistoryItem::User(t) => {
                    self.user_turns.push(t.clone());
                    self.log.push(LogEntry::User(t.clone()));
                    self.close_fold();
                    self.commits.push(Piece::Blank);
                    self.commits.push(Piece::User(t.clone()));
                    self.push_images(&t.clone());
                    self.commits.push(Piece::Blank);
                    self.last_block = Block::None;
                }
                HistoryItem::Assistant(t) => {
                    self.gap(Block::Text);
                    self.commits.push(Piece::Markdown(t.clone()));
                    self.log.push(LogEntry::Text(t.clone()));
                    self.last_reply = t;
                }
                HistoryItem::Thought(t) => self.log.push(LogEntry::Thought(t)),
                HistoryItem::Tool(mut c) => {
                    let turn = self.user_turns.len();
                    let known = kept.take(turn, &c);
                    let known = known.or_else(|| edits::rebuilt(&c, &self.cwd));
                    c.diff = known.or(c.diff.take());
                    if c.parent_id.is_none() && is_question_call(&c) {
                        for row in unasked_rows(&c, false) {
                            self.note_answer(row);
                        }
                    }
                    if c.parent_id.is_some() || is_todo_call(&c) || is_prompt_call(&c) {
                        self.calls.insert(c.id.clone(), c);
                        continue;
                    }
                    let quiet = replayed_verdict(&c);
                    if let Some(v) = quiet {
                        self.quiet_calls.insert(c.id.clone(), v);
                    }
                    self.commit_call(crate::piece::CallPiece {
                        call: c.clone(),
                        elapsed: None,
                        children: 0,
                        quiet,
                    });
                    self.log.push(LogEntry::Call(Box::new(c)));
                }
                // the payout line of a stopped turn, with no time: none was saved
                HistoryItem::Interrupted => {
                    self.gap(Block::Payout);
                    self.commits.push(Piece::Rows(vec![Line::new(vec![
                        plain(" ".repeat(INDENT)),
                        span(feel::Landing::Stopped.glyph(), style::dim()),
                        plain(" Stopped"),
                    ])]));
                }
            }
        }
        self.close_fold();
        self.spoken = true;
    }

    // -----------------------------------------------------------------------------------
    // sending
    // -----------------------------------------------------------------------------------

    /// The draft, to be sent: its pastes whole. History keeps it as it looked.
    pub fn take_draft(&mut self) -> String {
        let draft = self.editor.submit();
        self.editor.forget_kill();
        self.vim.reset_to_insert();
        self.pastes.expand(&draft)
    }

    /// A prompt from the composer: sent now, or queued behind the running turn.
    pub fn submit(&mut self, text: String) {
        let text = text.trim_end().to_string();
        self.taken_back = false;
        if text.trim().is_empty() {
            // an empty Enter while something is queued sends it now, cutting in
            self.cut_in();
            return;
        }
        self.remember(&text);
        // with wizard gone only the commands the TUI answers alone still work
        let word = text.split_whitespace().next().unwrap_or("");
        let local = word
            .strip_prefix('/')
            .is_some_and(|name| ["quit", "exit", "q", "help", "copy"].contains(&name));
        if self.fatal.is_some() && !local {
            let draft = self.pastes.collapse(&text);
            self.editor.set_text(&draft);
            // the line is in the scrollback already
            self.flash(self.how_to_go_on());
            return;
        }
        if is_command(&text) && self.hold.is_some() {
            self.flash("the session is still loading");
            self.editor.set_text(&text);
            return;
        }
        if is_command(&text) && self.local_command(&text) {
            return;
        }
        // wizard's table says which commands run beside a turn; its answer comes as a notice
        let beside = self.turn.is_some()
            && is_command(&text)
            && agent_core::commands::during_turn(&self.commands, &text) != DuringTurn::Wait;
        if beside {
            self.echo_user(&text);
            self.send(Request::Prompt(text));
            return;
        }
        self.send_or_queue(text);
    }

    /// Wizard is not running any more, and this TUI does not start another.
    fn how_to_go_on(&self) -> String {
        agent_core::how_to_go_on("ctrl+c twice", &self.session_id)
    }

    /// A message that is not a command: sent now, or queued behind the running turn.
    fn send_or_queue(&mut self, text: String) {
        if self.turn.is_some() || self.pending.is_some() || self.hold.is_some() {
            self.queue.push(text);
        } else {
            self.start_prompt(text);
        }
    }

    /// ctrl+enter: the draft joins the queue and all of it reaches the running turn now, and a
    /// command the turn waits on moves to the background so that the next step comes at once.
    pub fn send_now(&mut self, text: String) {
        if !text.trim().is_empty() {
            self.submit(text);
        }
        self.cut_in();
    }

    /// The queued messages go to the running turn as soon as they can. A command the turn
    /// waits on moves to the background. A reply that is only being written is stopped, and
    /// they go next. Anything else finishes first, and no further call of the step starts;
    /// asked again, a model still thinking is stopped too.
    /// A `!` command or a `/` command has no model to read them: they follow it.
    fn cut_in(&mut self) {
        // a second stop would be read as "end it now"
        let going = self.turn.as_ref().is_some_and(|t| !t.stopping);
        if !going || !self.waits() {
            return;
        }
        let own = self.turn.as_ref().is_some_and(|t| t.command);
        if self.command_running() {
            if !own {
                self.steer_queue();
            }
            self.background();
        } else if self.sends_now() {
            self.interrupt();
        } else if !own && self.message_queued() {
            self.steer_queue();
            self.send(Request::Background);
            self.flash(QUEUED);
        }
    }

    pub fn command_running(&self) -> bool {
        self.turn.as_ref().is_some_and(|t| {
            t.running
                .iter()
                .filter_map(|id| self.calls.get(id))
                .any(|c| c.kind == ToolKind::Execute)
        })
    }

    /// The model is writing its reply and nothing is running: stopping loses only what it
    /// had not said yet.
    pub fn writing(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|t| !t.command && t.running.is_empty() && !t.text.trim().is_empty())
    }

    /// Enter on an empty line stops the model for what waits: its reply, or its thinking when
    /// all that waits has been handed to it, which it reads only if there is a next step.
    pub fn sends_now(&self) -> bool {
        let model = self
            .turn
            .as_ref()
            .is_some_and(|t| !t.command && t.running.is_empty());
        self.waits() && (self.writing() || model && !self.message_queued())
    }

    /// A message waits for the model, here or handed to it and not read yet.
    pub fn waits(&self) -> bool {
        self.message_queued() || !self.steering.is_empty()
    }

    /// Commands wait in the same queue, for the turn to end.
    pub fn message_queued(&self) -> bool {
        let known = |q: &String| agent_core::commands::is_known(&self.commands, q);
        !self.queue.iter().all(known)
    }

    /// ctrl+b: the command the turn waits on keeps running as a background task.
    pub fn background(&mut self) {
        // sent either way: a call may have begun that has no row yet
        self.send(Request::Background);
        self.flash(match self.command_running() {
            true => MOVING_TO_BACKGROUND,
            false => "no command is running to move to the background",
        });
    }

    /// The queued messages reach the running turn at its next step; queued commands stay.
    fn steer_queue(&mut self) -> bool {
        let messages = agent_core::commands::take_messages(&self.commands, &mut self.queue, |q| q);
        let any = !messages.is_empty();
        if any {
            self.steer(messages.join("\n\n"));
        }
        any
    }

    fn steer(&mut self, text: String) {
        self.steering.push(text.clone());
        self.send(Request::Steer(text));
    }

    /// The agent has read a steered message: it joins the conversation here.
    fn steered(&mut self, text: String) {
        if agent_core::commands::take_read(&mut self.steering, &text) == 0 {
            return;
        }
        self.user_turns.push(text.clone());
        // what has ended goes above the message; what still runs keeps its row below it
        self.commit_ended(true);
        self.echo_user(&text);
        let seed = self.next_seed();
        let verb = feel::pick_verb(seed, &self.feel.recent_verbs);
        match &mut self.turn {
            Some(turn) => {
                turn.prompt = text;
                (turn.seed, turn.verb) = (seed, verb);
                turn.retry = None;
                turn.stopping = false;
                turn.motion = crate::motion::Motion::new(turn.ms());
            }
            // the turn ended before it was read, and it is the next one's prompt
            None => self.turn = Some(Turn::new(&text, false, &self.usage, seed, verb)),
        }
    }

    /// The images a message names, each under it.
    fn push_images(&mut self, text: &str) {
        for p in crate::picture::paths(text) {
            self.commits.push(Piece::Image(p));
        }
    }

    pub fn echo_user(&mut self, text: &str) {
        self.log.push(LogEntry::User(text.to_string()));
        self.flush_text(true);
        self.close_fold();
        self.commits.push(Piece::Blank);
        self.commits.push(Piece::User(text.to_string()));
        self.push_images(text);
        let mut gap = Line::blank();
        if self.caps.semantic_prompts() {
            gap.raw.push_str(termcap::mark_output());
        }
        self.commits.push(Piece::Rows(vec![gap]));
        self.last_block = Block::None;
        self.spoken = true;
    }

    /// What leaving now would end, said before it does.
    pub fn kills_on_quit(&self) -> Option<String> {
        agent_core::kills_on_quit(&self.usage, &self.subagents)
    }

    pub fn start_prompt(&mut self, text: String) {
        self.quit_warned = false;
        self.land_payout();
        self.echo_user(&text);
        // `!cmd` runs in wizard, under its permission rules, and stays in the conversation
        let shell = shell_command(&text);
        let command = is_command(&text) || shell.is_some();
        if !command {
            self.user_turns.push(text.clone());
        }
        let seed = self.next_seed();
        let verb = feel::pick_verb(seed, &self.feel.recent_verbs);
        self.turn = Some(Turn::new(&text, command, &self.usage, seed, verb));
        self.set_progress(Progress::Busy);
        self.send(match shell {
            Some(cmd) => Request::Shell(cmd.to_string()),
            None => Request::Prompt(text),
        });
    }

    /// Commands the TUI answers itself. Returns false for one wizard should get.
    fn local_command(&mut self, text: &str) -> bool {
        let mut it = text[1..].splitn(2, char::is_whitespace);
        let name = it.next().unwrap_or("");
        let arg = it.next().unwrap_or("").trim();
        match name {
            "quit" | "exit" | "q" => {
                match self.kills_on_quit().filter(|_| !self.quit_warned) {
                    Some(warning) => {
                        self.quit_warned = true;
                        self.on_notice(
                            NoticeLevel::Warn,
                            format!("{warning}. /quit again to quit."),
                        );
                    }
                    None => self.quit = true,
                }
                true
            }
            "clear" | "new" | "reset" => {
                if self.turn.is_some() {
                    self.flash("finish or stop the turn first (esc)");
                    return true;
                }
                if self.hold.is_some() {
                    self.flash("the session is still loading");
                    return true;
                }
                // it is another session once wizard says so, and messages wait for that
                self.land_payout();
                self.hold = Some(Hold::Switch);
                self.send(Request::NewSession);
                true
            }
            "resume" | "sessions" | "continue" if !arg.is_empty() => {
                self.open_session(arg.to_string());
                true
            }
            "resume" | "sessions" | "continue" => {
                self.send(Request::ListSessions);
                let mut m = Menu::sessions(&self.sessions, &self.cwd);
                m.loading = !self.sessions_loaded;
                self.menu = Some(m);
                true
            }
            "provider" | "providers" | "login" if arg.is_empty() => {
                if self.turn.is_some() || self.pending.is_some() {
                    self.flash("finish or stop the turn first (esc)");
                    return true;
                }
                self.providers.open();
                self.pump_providers();
                true
            }
            "help" | "keys" => {
                self.help = true;
                true
            }
            "vim" if arg.is_empty() => {
                crate::modal::toggle(self);
                true
            }
            "status" if arg.is_empty() => {
                self.status = true;
                true
            }
            "effort" if arg.is_empty() && !self.cfg.efforts.is_empty() => {
                self.menu = Some(Menu::efforts(&self.cfg));
                true
            }
            "mode" if arg.is_empty() && !self.cfg.modes.is_empty() => {
                self.menu = Some(Menu::modes(&self.cfg));
                true
            }
            "effort" if self.cfg.efforts.iter().any(|e| e == arg) => {
                self.set(Setting::Effort, arg);
                true
            }
            "mode" if self.cfg.modes.iter().any(|m| m == arg) => {
                self.set(Setting::Mode, arg);
                true
            }
            "model" if arg.is_empty() => {
                self.menu = Some(Menu::models(&self.cfg));
                true
            }
            "copy" => {
                self.copy_reply();
                true
            }
            "view" | "last" => {
                self.pop_out();
                true
            }
            "rewind" | "undo" | "checkpoint" => {
                self.open_rewind();
                true
            }
            _ => false,
        }
    }

    pub fn copy_reply(&mut self) {
        if self.last_reply.trim().is_empty() {
            self.flash("nothing to copy yet");
            return;
        }
        termcap::emit(&termcap::copy_seq(&self.caps, &self.last_reply));
        let n = self.last_reply.chars().count();
        self.flash(format!(
            "copied the last reply · {} chars",
            feel::compact(n as u64)
        ));
    }

    /// Text selected with the mouse goes to the clipboard when the button comes up.
    pub fn copy_selected(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        termcap::emit(&termcap::copy_seq(&self.caps, text));
        self.flash(transcript::copied(text));
    }

    /// The last call, whole: output, diff or subagent notes. Opens beside us in Rex, or in a
    /// pager.
    /// ctrl+o: the whole session. In Rex it opens in a split beside this pane, wrapped to the
    /// split's width; elsewhere in the TUI's own view, which stays live while it is open.
    /// ctrl+f: the whole session, with a search started.
    pub fn find(&mut self) {
        if self.log.is_empty() {
            self.flash("nothing to search yet");
            return;
        }
        let mut view = crate::view::View::default();
        view.typing = Some(String::new());
        self.view = Some(view);
    }

    pub fn pop_out(&mut self) {
        if self.log.is_empty() && self.pending.is_none() {
            self.flash("nothing to show yet");
            return;
        }
        if cfg!(unix) && self.caps.in_rex() {
            // it is live, so there is one, and the same key closes it
            if self.pop_listener.take().is_some() {
                self.pop = None;
            } else {
                self.effects.push(Effect::PopOut);
            }
        } else {
            // the loop enters the alternate screen before it draws the first frame of it
            self.view = Some(crate::view::View::default());
        }
    }

    /// A frame was drawn, or something else took the screen. `whole` is whether every row of
    /// the waiting question is on it.
    pub fn question_drawn(&mut self, whole: bool) {
        let away = self.plan_away() || self.held();
        if let Some(p) = &mut self.pending {
            if !whole || away {
                p.shown = None;
            } else if p.shown.is_none() {
                p.shown = Some(Instant::now());
            }
        }
    }

    /// A question waits while a message is being written: the keys are the message's.
    pub fn held(&self) -> bool {
        let asks = self.pending.as_ref().is_some_and(|p| !p.note);
        asks && !self.editor.is_empty()
    }

    /// How long until the question takes the keys.
    pub fn hold_due(&self) -> Option<Duration> {
        let left = PAUSE.saturating_sub(self.typed_at.elapsed());
        self.held().then(|| left.max(Duration::from_millis(10)))
    }

    /// Put the message aside, as it is, for the question to have the keys.
    pub fn set_aside(&mut self) {
        self.menu = None;
        let draft = std::mem::replace(&mut self.editor, Editor::new());
        match &mut self.stash {
            Some(kept) => kept.paste(draft.text()),
            None => self.stash = Some(Box::new(draft)),
        }
        // the question is another now, and has to be seen as it is
        self.question_drawn(false);
    }

    /// The message back, as it was, and what was typed since after it.
    pub fn take_back(&mut self) {
        if let Some(kept) = self.stash.take() {
            let since = std::mem::replace(&mut self.editor, *kept);
            if !since.is_empty() {
                self.editor.paste(since.text());
            }
        }
    }

    /// Nothing waits for an answer any more, however that came about.
    pub fn clear_pending(&mut self) {
        let Some(p) = self.pending.take() else { return };
        if let Some(turn) = &mut self.turn {
            turn.wait_ends();
        }
        if p.note && self.stash.is_some() {
            // a reason that was not given is not part of the message
            self.editor.clear();
        }
        self.take_back();
    }

    /// A plan waits for approval and its text, which is in the conversation and not in the
    /// question, is scrolled out of view.
    pub fn plan_away(&self) -> bool {
        self.below > 0
            && self
                .pending
                .as_ref()
                .is_some_and(|p| is_plan_request(&p.req))
    }

    /// The whole session with nothing cut, at `cols`: every call's full output and diff, each
    /// subagent's steps, the thinking, and where a rewind cut the conversation. The scrollback
    /// keeps a few lines of each call; this is where the rest is.
    pub fn transcript_rows(&self, cols: usize) -> Vec<Line> {
        let mut rows = self.logged_rows(cols);
        rows.extend(self.live_rows(cols));
        rows
    }

    /// The part that is done. It takes long to lay out in a long session, and only changes
    /// when [`App::logged_stamp`] does.
    pub fn logged_rows(&self, cols: usize) -> Vec<Line> {
        let mut rows: Vec<Line> = Vec::new();
        for entry in &self.log {
            match entry {
                LogEntry::User(t) => {
                    rows.push(Line::blank());
                    rows.extend(transcript::user(t, cols, false));
                    rows.push(Line::blank());
                }
                LogEntry::Text(t) => {
                    rows.extend(transcript::markdown(t, cols));
                    rows.push(Line::blank());
                }
                LogEntry::Thought(t) => {
                    rows.extend(thought_rows(t, cols));
                    rows.push(Line::blank());
                }
                LogEntry::Notice(level, t) => {
                    rows.extend(transcript::notice(*level, t, cols));
                    rows.push(Line::blank());
                }
                LogEntry::Answer(l) => {
                    rows.extend(crate::text::wrap(l, cols, INDENT + 2));
                    rows.push(Line::blank());
                }
                LogEntry::Mark(t) => {
                    rows.push(crate::view::divider(t, cols));
                    rows.push(Line::blank());
                }
                LogEntry::Call(c) => rows.extend(self.call_rows(c, cols)),
            }
        }
        rows
    }

    /// The part that is still going on: what is being thought and written, what is running
    /// and what it has printed and done so far, and what waits for an answer.
    pub fn live_rows(&self, cols: usize) -> Vec<Line> {
        let mut rows: Vec<Line> = Vec::new();
        if let Some(turn) = &self.turn {
            let thought = &turn.thought[turn.thought_logged..];
            if !thought.trim().is_empty() {
                rows.extend(thought_rows(thought, cols));
                rows.push(Line::blank());
            }
            if !turn.text.trim().is_empty() {
                rows.extend(transcript::markdown(&turn.text, cols));
                rows.push(Line::blank());
            }
            for c in turn.running.iter().filter_map(|id| self.calls.get(id)) {
                rows.extend(self.call_rows(c, cols));
            }
        }
        // what waits for an answer, whole: the prompt may have had to cut it
        if let Some(p) = self
            .pending
            .as_ref()
            .filter(|p| questions(&p.req).is_empty())
        {
            rows.push(crate::view::divider("waiting for your answer", cols));
            rows.extend(transcript::request_rows(&p.req, cols));
            rows.extend(transcript::proposed_rows(p, cols, usize::MAX));
        }
        rows
    }

    /// Changes whenever `transcript_rows` does.
    pub fn transcript_stamp(&self) -> (usize, usize, usize) {
        let turn = self.turn.as_ref();
        let running = turn.map_or(0, |t| t.running.len());
        let said = turn.map_or(0, |t| t.text.len() + t.thought.len());
        (
            self.log.len() + usize::from(self.pending.is_some()) + self.sessions_before * SESSION,
            self.calls.values().map(call_size).sum::<usize>() + said,
            self.calls.len() * 64 + running,
        )
    }

    /// Changes whenever `logged_rows` does: with an entry, or a step of a subagent that is in
    /// one.
    pub fn logged_stamp(&self) -> (usize, usize, usize) {
        let running = self.turn.as_ref().map_or(&[][..], |t| &t.running);
        let steps = self.calls.values().filter(|c| {
            let parent = c.parent_id.as_ref();
            parent.is_some_and(|p| !running.contains(p))
        });
        let steps = steps.fold((0, 0), |(n, size), c| (n + 1, size + call_size(c)));
        (
            self.log.len() + self.sessions_before * SESSION,
            steps.1,
            steps.0 * 64 + self.quiet_calls.len(),
        )
    }

    /// A call with nothing cut: its whole command, output or diff, and under a subagent its
    /// own steps.
    fn call_rows(&self, c: &ToolCall, cols: usize) -> Vec<Line> {
        let one = |c: &ToolCall, cols: usize| {
            let running = matches!(c.status, ToolStatus::Running | ToolStatus::Pending);
            let glyph = if running { "◐" } else { "●" };
            let mut head = transcript::tool_header(c, glyph, None, 0, cols, &self.cwd);
            if let Some(v) = self.quiet_calls.get(&c.id) {
                transcript::mark_quiet(&mut head, v, cols);
            }
            let mut rows = Vec::new();
            let cmd = crate::text::clean(&transcript::command(c));
            if c.kind == ToolKind::Execute && !head.text().contains(cmd.trim()) {
                for l in cmd.trim_end().lines() {
                    let row = Line::new(vec![plain(" ".repeat(INDENT + 2)), plain(l.to_string())]);
                    rows.extend(crate::text::wrap(&row, cols, INDENT + 2));
                }
            }
            rows.insert(0, head);
            rows.extend(transcript::tool_body(c, cols, true));
            rows
        };
        let mut rows = one(c, cols);
        if rows.len() == 1 && transcript::is_agent(c) {
            let out = c.output.as_deref().unwrap_or("");
            rows.extend(transcript::notice(NoticeLevel::Info, out, cols));
        }
        // a subagent's own steps, in full, under it
        let mut kids: Vec<&ToolCall> = self
            .calls
            .values()
            .filter(|k| k.parent_id.as_deref() == Some(c.id.as_str()))
            .collect();
        kids.sort_by(|a, b| a.id.cmp(&b.id));
        for k in kids {
            let steps = one(k, cols.saturating_sub(4));
            rows.extend(steps.into_iter().map(|r| r.indent(4)));
        }
        rows
    }

    /// Change a setting: at once, or after the turn that is running. The footer says which,
    /// and shows it as made only once wizard says that it is.
    pub fn set(&mut self, what: Setting, value: &str) {
        self.wanted.retain(|(w, _)| *w != what);
        let now = match what {
            Setting::Model => &self.cfg.model,
            Setting::Effort => &self.cfg.effort,
            Setting::Mode => &self.cfg.mode,
        };
        if now != value {
            self.wanted.push((what, value.to_string()));
        }
        // sent even when it is so now: it takes back one that was going to change it
        self.send(match what {
            Setting::Model => Request::SetModel(value.to_string()),
            Setting::Effort => Request::SetEffort(value.to_string()),
            Setting::Mode => Request::SetMode(value.to_string()),
        });
    }

    /// Run a `/command` for a key, without echoing it as a message. It gets a turn of its
    /// own, with no payout: mid-turn it waits for the end, and goes before queued messages,
    /// so its end is never taken for theirs.
    pub fn quiet_command(&mut self, text: &str) {
        if self.turn.is_some() || self.pending.is_some() || self.hold.is_some() {
            self.quiet_queue.push_back(text.to_string());
            return;
        }
        self.land_payout();
        let seed = self.next_seed();
        let mut turn = Turn::new(text, true, &self.usage, seed, 0);
        turn.quiet = true;
        self.turn = Some(turn);
        self.send(Request::Prompt(text.to_string()));
    }

    /// Plan mode after the turn that is running, when shift+tab asked to change it. Wizard
    /// cannot change it while a turn runs.
    pub fn plan_next(&self) -> Option<bool> {
        self.quiet_queue
            .iter()
            .any(|c| c == "/plan")
            .then_some(!self.plan)
    }

    /// shift+tab: ask first (which turns permissions on, if they were off), then accept edits,
    /// then plan, then back to asking, as in Claude Code.
    pub fn cycle_mode(&mut self) {
        let ask = |app: &mut Self, mode: &str, said: &str| {
            app.send(Request::SetPermissionMode(mode.into()));
            app.flash(said);
        };
        // a plan change that has not landed: the press takes it back
        if self.plan_next().is_some() {
            return self.toggle_plan();
        }
        match (self.plan, self.cfg.permission_mode.as_str()) {
            (true, _) => {
                self.toggle_plan();
                ask(self, "default", "leaving plan mode, asking first");
            }
            (false, "default") => ask(self, "acceptEdits", "accept edits"),
            (false, "acceptEdits") => self.toggle_plan(),
            (false, _) => ask(self, "default", "asking before edits and commands"),
        }
    }

    /// What the footer says is what wizard last said, never what was asked for.
    pub fn toggle_plan(&mut self) {
        if let Some(i) = self.quiet_queue.iter().position(|c| c == "/plan") {
            self.quiet_queue.remove(i);
            self.flash("plan mode stays as it is");
            return;
        }
        self.quiet_command("/plan");
        if let Some(on) = self.plan_next() {
            self.flash(match on {
                true => "not until this turn ends · it can still edit · esc stops it",
                false => "plan mode goes off after this turn",
            });
        }
    }

    /// There is a turn for Esc and ctrl+c to stop. Not one of the TUI's own commands: it takes a
    /// moment, and wizard can be restarted over a cancel that it is slow to answer.
    pub fn stoppable(&self) -> bool {
        self.turn.as_ref().is_some_and(|t| !t.quiet)
    }

    pub fn interrupt(&mut self) {
        if let Some(t) = &mut self.turn {
            t.stopping = true;
        }
        if self.turn.is_some() {
            self.send(Request::Cancel);
            self.flash(if self.queue.is_empty() && self.steering.is_empty() {
                "stopping…"
            } else {
                "stopping · the queue goes next"
            });
        }
    }

    /// ctrl+c: stop, and send nothing after it. What was queued comes back to the composer,
    /// unsent. A second ctrl+c while the turn is still winding down asks again, which the
    /// backend takes as "end it now".
    pub fn hard_stop(&mut self) {
        let again = self.turn.as_ref().is_some_and(|t| t.stopping);
        if let Some(t) = &mut self.turn {
            t.stopping = true;
        }
        self.clear_pending();
        self.send(Request::Cancel);
        if !self.queue.is_empty() {
            let mut text = std::mem::take(&mut self.queue).join("\n\n");
            if !self.editor.is_empty() {
                // a message being changed was the last one queued, and goes back last
                text = match std::mem::take(&mut self.taken_back) {
                    true => format!("{text}\n\n{}", self.editor.text()),
                    false => format!("{}\n\n{text}", self.editor.text()),
                };
            }
            let text = self.pastes.collapse(&text);
            self.editor.set_text(&text);
        }
        self.flash(if again { "stopping now" } else { "stopping" });
    }

    /// Esc Esc: pick an earlier message to go back to.
    pub fn open_rewind(&mut self) {
        if self.hold.is_some() {
            self.flash("the session is still loading");
            return;
        }
        if self.user_turns.is_empty() {
            self.flash("nothing to rewind yet");
            return;
        }
        self.menu = Some(crate::menu::List::rewind(&self.user_turns));
    }

    /// A message was picked: ask the backend what going back to it would undo.
    pub fn preview_rewind(&mut self, turn: usize) {
        let text = self.user_turns.get(turn).cloned().unwrap_or_default();
        self.rewind = Some(Rewind {
            turn,
            text,
            preview: None,
            summarized: false,
        });
        self.send(Request::RewindPreview { turn });
    }

    /// Go back: the conversation, the files, or both. The scrollback keeps what happened
    /// (it is the terminal's, and it is true); a mark says where the session went back to, and
    /// the message comes back to the composer to be sent again or changed.
    pub fn do_rewind(&mut self, conversation: bool, files: bool) {
        self.rewind_with(conversation, files, false);
    }

    /// Go back by summary: the messages from the picked one on become a short note, the
    /// code stays. The conversation comes back like a cut one does.
    pub fn do_summarize(&mut self) {
        self.rewind_with(true, false, true);
    }

    fn rewind_with(&mut self, conversation: bool, files: bool, summarize: bool) {
        let Some(mut r) = self.rewind.take() else {
            return;
        };
        if !conversation && !files {
            return;
        }
        r.summarized = summarize;
        self.land_payout();
        self.kept.forget(&self.session_id);
        self.send(Request::Rewind {
            turn: r.turn,
            conversation: conversation && !summarize,
            files,
            summarize,
        });
        self.rewinding = Some((r, conversation, files));
        if conversation {
            // it has happened when the cut conversation comes back
            self.skip_history = true;
            self.hold = Some(Hold::Rewind);
        } else {
            self.finish_rewind();
        }
    }

    fn draft_under(&self, text: &str) -> String {
        match self.editor.text() {
            "" => text.to_string(),
            draft => format!("{text}\n\n{draft}"),
        }
    }

    /// The rewind happened.
    fn finish_rewind(&mut self) {
        let Some((r, conversation, files)) = self.rewinding.take() else {
            return;
        };
        let what = match (conversation, files) {
            _ if r.summarized => "summarized the conversation from",
            (true, true) => "rewound the code and conversation to before",
            (true, false) => "rewound the conversation to before",
            _ => "rewound the code to before",
        };
        let mut row = Line::new(vec![
            plain(" ".repeat(INDENT)),
            plain("↶ "),
            span(format!("{what} "), style::dim()),
        ]);
        let first = crate::text::clean(r.text.lines().next().unwrap_or(""));
        row.push(span(format!("“{first}”"), style::bold()));
        if let Some(p) = r.preview.as_ref().filter(|_| files) {
            if !p.files.is_empty() {
                let mut said = transcript::count(p.files.len(), "file", "files");
                // a backend that does not count lines says nothing rather than +0 −0
                if p.insertions + p.deletions > 0 {
                    said.push_str(&format!(" · +{} −{}", p.insertions, p.deletions));
                }
                row.push(span(format!("  {said}"), style::dim()));
            }
        }
        self.gap(Block::Notice);
        self.commits.push(Piece::Rows(vec![row]));
        if conversation {
            // anything typed meanwhile stays, under the message
            let draft = self.draft_under(&self.pastes.collapse(&r.text));
            self.editor.set_text(&draft);
            // in the full transcript, say where the conversation the model still has ends
            let users: Vec<usize> = (self.session_log_start..self.log.len())
                .filter(|&i| matches!(self.log[i], LogEntry::User(_)))
                .collect();
            if let Some(&at) = users.get(r.turn) {
                self.log.insert(
                    at,
                    LogEntry::Mark(
                        "rewound: from here down is no longer in the conversation".into(),
                    ),
                );
            }
            self.log
                .push(LogEntry::Mark(format!("↶ rewound to before “{first}”")));
        }
        self.todos.clear();
    }

    fn remember(&mut self, text: &str) {
        let text = agent_core::commands::for_history(text);
        self.editor.history_push(&self.pastes.collapse(text));
        let Some(file) = &self.history_file else {
            return;
        };
        let line = serde_json::json!({"text": text, "cwd": self.cwd.display().to_string()});
        // every message is in it, and what was pasted
        let _ = tuikit::private::append(file, format!("{line}\n").as_bytes());
    }

    pub fn load_history(&mut self, file: PathBuf) {
        if let Ok(bytes) = std::fs::read(&file) {
            let entries: Vec<String> = bytes
                .split(|b| *b == b'\n')
                .filter_map(|l| serde_json::from_slice::<serde_json::Value>(l).ok())
                .filter_map(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
                .collect();
            let skip = entries.len().saturating_sub(500);
            self.editor.set_history(entries.into_iter().skip(skip));
        }
        self.history_file = Some(file);
    }
}

/// More entries than a session has, so that two sessions never have the same stamp.
const SESSION: usize = 1 << 32;

/// Grows with what a call shows.
fn call_size(c: &ToolCall) -> usize {
    let input = c.title.len() + c.diff.as_ref().map_or(0, |d| d.new.len());
    input + c.output.as_ref().map_or(0, String::len) + c.status as usize
}

fn thought_rows(text: &str, cols: usize) -> Vec<Line> {
    let row = |l: &str| {
        Line::new(vec![
            plain(" ".repeat(INDENT)),
            span("∴ ", style::dim()),
            span(l.to_string(), style::italic_dim()),
        ])
    };
    let text = crate::text::clean(text);
    let rows = text.lines().map(row);
    rows.flat_map(|r| crate::text::wrap(&r, cols, INDENT + 2))
        .collect()
}

/// The rows of the session at one width, kept up to date without laying out again what is
/// done.
#[derive(Debug, Default)]
pub struct Rows {
    pub all: Vec<Line>,
    /// How many of them are of what is done, and what they are of.
    done: usize,
    of: Option<((usize, usize, usize), usize)>,
}

impl Rows {
    /// Bring it up to date. The first row that is different.
    pub fn update(&mut self, app: &App, cols: usize) -> usize {
        let same = |a: &[Line], b: &[Line]| a.iter().zip(b).take_while(|(a, b)| a == b).count();
        let of = Some((app.logged_stamp(), cols));
        let mut new = Vec::new();
        let mut from = self.done;
        if self.of != of {
            new = app.logged_rows(cols);
            (from, self.done, self.of) = (0, new.len(), of);
        }
        new.extend(app.live_rows(cols));
        let keep = same(&self.all[from..], &new);
        self.all.truncate(from + keep);
        self.all.extend(new.drain(keep..));
        from + keep
    }
}

/// Wizard's retry chatter: a dropped stream, a provider that is down for a moment.
pub fn is_retry(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("retrying (attempt") || t.contains("stream dropped") || t.contains("then retrying")
}

/// `retrying · attempt 2` and the reason in a few words, when the message has one.
pub fn retry_summary(text: &str) -> String {
    let t = crate::text::clean(text);
    let attempt = t
        .rsplit_once("(attempt ")
        .and_then(|(_, r)| r.split(')').next())
        .map(|n| format!(" · attempt {n}"))
        .unwrap_or_default();
    let reason = t
        .strip_prefix("LLM unavailable (")
        .and_then(|r| r.rsplit_once("); sleeping "))
        .map(|(reason, _)| reason);
    let why = if t.to_ascii_lowercase().contains("authentication") || t.contains("login") {
        " · the provider wants a login".to_string()
    } else if t.contains("429") || t.to_ascii_lowercase().contains("rate limit") {
        " · rate limited".to_string()
    } else {
        reason.map(|r| format!(" · {r}")).unwrap_or_default()
    };
    format!("retrying{attempt}{why}")
}

/// `0.4s` under ten seconds, `14s`, `1m 04s` above.
pub fn short_secs(d: Duration) -> String {
    if d < Duration::from_secs(10) {
        format!("{:.1}s", d.as_secs_f64())
    } else {
        feel::duration(d)
    }
}

fn is_question_call(c: &ToolCall) -> bool {
    matches!(c.name.as_str(), "AskUserQuestion" | "interview")
}

/// What a call asked when no question was on screen for it, and what came of it: `live`, the
/// user was not asked, whatever the model was told. In a session from before that is not
/// known, but the answers are.
fn unasked_rows(c: &ToolCall, live: bool) -> Vec<Line> {
    let output = c.output.as_deref().unwrap_or("");
    let given = |q: &str| {
        let (_, rest) = output.split_once(&format!("\nQ: {q}\nA: "))?;
        Some(rest.split("\n\n").next().unwrap_or(rest).to_string())
    };
    let none = match live {
        true if output.contains("The user dismissed") => {
            "not shown to you; the model was told you dismissed it"
        }
        true => "not shown to you",
        false => "no answer",
    };
    let req = PermissionRequest {
        tool: c.name.clone(),
        input: c.input.clone(),
        ..Default::default()
    };
    let row = |q: &Question| {
        let said = given(&q.question);
        let said = said.as_deref().map_or(none, str::trim);
        crate::keys::answer_row(
            "?",
            &crate::text::clean(&q.question),
            &crate::text::clean(said),
        )
    };
    questions(&req).iter().map(row).collect()
}

/// A call that is a question to the user or a plan for approval.
pub fn is_prompt_call(c: &ToolCall) -> bool {
    matches!(
        c.name.as_str(),
        "AskUserQuestion" | "interview" | "ExitPlanMode" | "exit_plan" | "exit_plan_mode"
    )
}

/// A todo-list call. Its list is drawn from `Event::Todos`, so the call itself is not a row.
pub fn is_todo_call(c: &ToolCall) -> bool {
    matches!(
        c.name.as_str(),
        "todo_write" | "TodoWrite" | "update_plan" | "todo"
    )
}

/// The task list: `◉` is the one in progress, `●` done, `○` waiting.
pub fn todo_rows(todos: &[Todo], cols: usize, live: bool) -> Vec<Line> {
    let mut rows = Vec::new();
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    rows.push(Line::new(vec![
        plain(" ".repeat(INDENT)),
        span("tasks", style::bold()),
        span(format!("  {done}/{}", todos.len()), style::dim()),
    ]));
    let limit = if live { 6 } else { usize::MAX };
    for t in todos.iter().take(limit) {
        let (glyph, st, text) = match t.status {
            TodoStatus::Completed => ("●", style::dim(), t.text.clone()),
            TodoStatus::InProgress => (
                "◉",
                style::bold(),
                t.active
                    .clone()
                    .filter(|a| !a.is_empty())
                    .unwrap_or_else(|| t.text.clone()),
            ),
            TodoStatus::Pending => ("○", Default::default(), t.text.clone()),
        };
        let gs = if t.status == TodoStatus::InProgress {
            style::bold()
        } else {
            style::dim()
        };
        rows.push(
            Line::new(vec![
                plain(" ".repeat(INDENT + 1)),
                span(glyph, gs),
                plain(" "),
                span(crate::text::clean(&text), st),
            ])
            .truncate(cols),
        );
    }
    if todos.len() > limit {
        rows.push(Line::new(vec![
            plain(" ".repeat(INDENT + 3)),
            span(format!("… +{} more", todos.len() - limit), style::dim()),
        ]));
    }
    rows
}

/// The questions of an `AskUserQuestion` request.
pub struct Question {
    pub question: String,
    pub header: String,
    pub multi: bool,
    pub options: Vec<(String, String)>,
}

/// A finished plan waiting for approval: Claude Code's `ExitPlanMode`, wizard's `exit_plan`.
pub fn is_plan_request(req: &PermissionRequest) -> bool {
    matches!(
        req.tool.as_str(),
        "ExitPlanMode" | "exit_plan" | "exit_plan_mode"
    )
}

/// The plan's text, from whichever field the tool put it in.
pub fn plan_text(req: &PermissionRequest) -> String {
    ["plan", "text", "content", "summary"]
        .iter()
        .find_map(|k| {
            req.input
                .get(*k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
        })
        .map(str::to_string)
        .unwrap_or_default()
}

/// Clarifying questions: Claude Code's `AskUserQuestion` (options are objects with a label and
/// a description) and wizard's `interview` (options may be plain strings).
pub fn questions(req: &PermissionRequest) -> Vec<Question> {
    if !matches!(req.tool.as_str(), "AskUserQuestion" | "interview") {
        return Vec::new();
    }
    let Some(qs) = req.input.get("questions").and_then(|q| q.as_array()) else {
        return Vec::new();
    };
    qs.iter()
        .map(|q| {
            let s = |k: &str| q.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            Question {
                question: s("question"),
                header: s("header"),
                multi: q
                    .get("multiSelect")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                options: q
                    .get("options")
                    .and_then(|o| o.as_array())
                    .into_iter()
                    .flatten()
                    .map(|o| match o.as_str() {
                        Some(plain) => (plain.to_string(), String::new()),
                        None => {
                            let s = |k: &str| {
                                o.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
                            };
                            (s("label"), s("description"))
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}

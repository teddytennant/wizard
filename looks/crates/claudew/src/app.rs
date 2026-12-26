//! App state, backend events and keys.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::term::Terminal;
use agent_core::commands::LOOKS;
use agent_core::{
    place_diff, Backend, Config, DecideScope, DuringTurn, Event, HistoryItem, NoticeLevel,
    PermissionRequest, Request, SessionInfo, SlashCommand, StopReason, Todo, ToolCall, ToolKind,
    ToolStatus, Usage,
};
use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tuikit::editor::{Editor, KeyOutcome};
use tuikit::term::{Event as TermEvent, EventPump, TermGuard};

use crate::keybindings::Keymap;
use crate::theme::Theme;
use crate::vim::VimState;

mod modal;
pub use modal::editor_mode_is_vim;
mod statusline;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The Claude Code release this look reproduces.
pub const CLAUDE_VERSION: &str = "2.1.314";
pub const LOOK: &str = "claude";

pub const SPINNER_FRAMES: [&str; 6] = ["·", "✢", "*", "✶", "✻", "✽"];
pub const VERBS: [&str; 12] = [
    "Deliberating",
    "Sublimating",
    "Considering",
    "Imagining",
    "Combobulating",
    "Lollygagging",
    "Cogitating",
    "Brewing",
    "Pondering",
    "Simmering",
    "Conjuring",
    "Percolating",
];
pub const DONE_VERBS: [&str; 6] = [
    "Worked",
    "Brewed",
    "Baked",
    "Cogitated",
    "Sautéed",
    "Churned",
];
pub const PLACEHOLDERS: [&str; 4] = [
    "Try \"fix lint errors\"",
    "Try \"how does <filepath> work?\"",
    "Try \"create a util logging.py that...\"",
    "Try \"write a test for <filepath>\"",
];
/// How long a footer hint stays up, and how quickly a second press must follow to count.
/// What to do when wizard cannot start a session, below why.
pub const SETUP_HINT: &str =
    "Fix that and start `wizard` again. `wizard setup` chooses another provider or model.";
/// Prompt history entries kept on disk and loaded.
const HISTORY_KEEP: usize = 1000;
/// Past this size the history file is cut back to its last entries.
const HISTORY_TRIM_BYTES: u64 = 512 * 1024;
/// The wait before a refused mode change is sent again, and how many times it is.
const MODE_RETRY: Duration = Duration::from_millis(400);
const MODE_RETRIES: u32 = 15;
const HINT_TTL: Duration = Duration::from_millis(800);
/// How long the effort notice stays after a model is picked.
const NOTICE_TTL: Duration = Duration::from_secs(10);
/// How long the effort notice stays after the session opens (2.1.314 drops it ten seconds in,
/// shows it again for as long as a turn runs, and does not put it back when the turn ends).
const START_NOTICE: Duration = Duration::from_secs(10);
const DOUBLE_PRESS: Duration = Duration::from_millis(800);
const FRAME: Duration = Duration::from_millis(120);

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Msg {
    Backend(Event),
    Files(Vec<String>),
    Shell {
        command: String,
        output: String,
        ok: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct AppOpts {
    pub cwd: PathBuf,
    pub resume: Option<String>,
    pub continue_latest: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub plan: bool,
    pub prompts: Vec<String>,
    pub backend: BackendKind,
    pub light: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum BackendKind {
    #[default]
    Wizard,
    Mock,
    Replay(PathBuf),
}

/// Monotonic time the tests can pin.
#[derive(Debug)]
pub struct Clock {
    start: Instant,
    frozen: Option<Duration>,
}

impl Default for Clock {
    fn default() -> Self {
        Clock {
            start: Instant::now(),
            frozen: None,
        }
    }
}

impl Clock {
    pub fn elapsed(&self) -> Duration {
        self.frozen.unwrap_or_else(|| self.start.elapsed())
    }

    pub fn freeze(&mut self, at: Duration) {
        self.frozen = Some(at);
    }
}

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Block {
    User {
        text: String,
        bash: bool,
    },
    /// The result of a local or backend command, hanging under the user row before it. `dim`
    /// is the SGR dim attribute, `muted` the grey of secondary text.
    Output {
        text: String,
        accent: String,
        dim: bool,
        muted: bool,
    },
    Assistant {
        text: String,
        time: (u32, u32),
    },
    /// Thinking: its text, when it began and how many seconds it took (0 when not known, as in
    /// a session read back from disk).
    Thought {
        text: String,
        began: Duration,
        secs: u64,
    },
    Tool(ToolCall),
    TurnEnd {
        verb: usize,
        secs: u64,
        time: (u32, u32),
    },
    Notice {
        level: NoticeLevel,
        text: String,
    },
    /// A paragraph the look prints for itself: a bullet and grey text (the first time
    /// shift+tab reaches auto mode).
    Note(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Menu {
    None,
    /// Indexes into `App::commands`.
    Slash {
        items: Vec<usize>,
        sel: usize,
    },
    Mention {
        items: Vec<String>,
        sel: Option<usize>,
    },
}

/// The rewind confirm step's options.
pub const REWIND_CHOICES: [&str; 2] = ["Restore conversation", "Never mind"];

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Dialog {
    Help {
        tab: usize,
        sel: usize,
        focus: bool,
    },
    Model {
        sel: usize,
    },
    /// `/mode`: wizard's modes, the one in use ticked.
    Mode {
        sel: usize,
    },
    /// `/effort`: the reasoning efforts the model takes.
    Effort {
        sel: usize,
    },
    Resume {
        sel: usize,
        query: String,
    },
    Permission {
        req: PermissionRequest,
        sel: usize,
    },
    /// Esc Esc on an empty prompt: pick a prompt to go back to before.
    Rewind {
        sel: usize,
    },
    /// `/btw`: a side question and its answer, in a panel; nothing goes in the transcript.
    Btw {
        question: String,
        answer: Option<String>,
        scroll: usize,
    },
    /// The rewind's confirm step for the `nth` prompt.
    RewindConfirm {
        nth: usize,
        sel: usize,
    },
    /// `/workflows`: the live panel of workflow runs.
    Workflows(crate::ui::workflows::State),
    /// ctrl+r: earlier prompts, filtered by what is typed.
    Search {
        query: String,
        sel: usize,
    },
}

#[derive(Clone, Debug)]
pub struct Busy {
    pub since: Duration,
    pub verb: usize,
    pub chars: usize,
    pub thinking: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModeStep {
    Plan,
    Mode(String),
    /// With `true`, the user's pick, which wizard keeps as the default. Otherwise a flag, or
    /// what the session before this one ran on.
    Model(String, bool),
    Effort(String, bool),
    /// `/omakase`, sent silently like the plan toggle; it turns plan mode on with it.
    Omakase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    CtrlC,
    CtrlD,
    Esc,
    /// Esc on an empty prompt; a second opens the rewind picker.
    Rewind,
}

pub struct App {
    pub opts: AppOpts,
    /// The links on screen, written as OSC 8 after each frame.
    pub link_pass: tuikit::link::Links,
    pub tx: UnboundedSender<Request>,
    /// The conversation as `/export` writes it.
    pub export: agent_core::export::Log,
    pub msg_tx: UnboundedSender<Msg>,
    pub size: (u16, u16),
    pub theme: Theme,
    /// Draw the reference's RGB instead of its 256-colour indexes: the terminal takes 24-bit.
    pub truecolor: bool,
    pub clock: Clock,
    /// Wall clock override for tests: hour and minute.
    pub fixed_hm: Option<(u32, u32)>,
    /// Unix seconds for relative times; tests pin it.
    pub now_unix: i64,
    /// The time the resume picker counts session ages from: when it opened, since the
    /// reference does not move them while it is up.
    pub resume_now: i64,
    pub cfg: Config,
    pub session_id: String,
    pub commands: Vec<SlashCommand>,
    pub sessions: Vec<SessionInfo>,
    pub files: Vec<String>,
    pub blocks: Vec<Block>,
    pub todos: Vec<Todo>,
    pub subagents: Vec<agent_core::Subagent>,
    /// Keeps what was being typed from answering a permission prompt that opens under it.
    pub quiet: agent_core::quiet::Quiet,
    pub show_todos: bool,
    pub usage: Usage,
    pub editor: Editor,
    pub bash_mode: bool,
    pub stash: Option<String>,
    pub prompts: Vec<String>,
    pub history_at: Option<usize>,
    pub draft: String,
    pub busy: Option<Busy>,
    pub queued: Vec<String>,
    pub plan: bool,
    /// Omakase on: plan mode whose plan is approved without asking. Put back on a new session
    /// like plan mode.
    pub omakase: bool,
    pub menu: Menu,
    pub shortcuts: bool,
    pub dialog: Option<Dialog>,
    /// The provider picker, `/provider`.
    pub providers: tuikit::provider_picker::Picker,
    pub detail: bool,
    /// Rows the transcript is scrolled up from its end.
    pub scroll: usize,
    pub hint: Option<(Hint, Duration)>,
    pub notice: Option<String>,
    pub placeholder: usize,
    pub ready: bool,
    pub turns: usize,
    pub fatal: Option<String>,
    pub quit: bool,
    /// `/exit` has said what it would end.
    quit_warned: bool,
    /// Quitting for a `/ui` switch: the look taking over is where the session goes on, so
    /// no resume hint is left behind.
    pub switched: bool,
    pub dirty: bool,
    pub repaint: bool,
    pub suspend: bool,
    pub edit_request: bool,
    /// Open the transcript in the editor (`v` in the detailed view).
    pub view_request: bool,
    /// The resume picker lists every project's sessions, not just this directory's.
    pub resume_all: bool,
    /// Where the terminal cursor goes, set by the last draw.
    pub cursor: Option<(u16, u16)>,
    /// Rows of the last transcript draw: content height and viewport height.
    pub last_view: (usize, usize),
    /// Transcript text selected with the mouse.
    pub sel: tuikit::selection::Selection,
    pending_prompts: Vec<String>,
    /// Link texts and their targets in the last transcript draw, wrapped in OSC 8 after it.
    pub links: std::cell::RefCell<Vec<(String, String)>>,
    /// Where those links landed in the last frame: column, row, text, url, colour.
    pub link_spots: Vec<(u16, u16, String, String, ratatui::style::Color)>,
    /// When the notice above the prompt goes away; `None` keeps it.
    pub notice_until: Option<Duration>,
    /// Names of the commands that come from `~/.wizard/commands`.
    pub custom: Vec<String>,
    /// Subagents from `~/.wizard/subagents`: name and description.
    pub agents: Vec<(String, String)>,
    /// When each entry of `prompts` was sent, Unix seconds.
    pub prompt_times: Vec<i64>,
    rewind_answer: Option<String>,
    /// A note being typed for a permission answer (Tab on the prompt).
    pub amend: Option<String>,
    /// What is typed on the plan review's "Tell Wizard what to change" line, and the cursor in it.
    pub feedback: String,
    pub feedback_cur: usize,
    /// The plan was edited in the editor from the review (ctrl+g) and saved.
    pub plan_saved: bool,
    /// ctrl+g on the plan review: the loop opens the editor on the plan.
    pub plan_edit_request: bool,
    /// The prompt a `/rewind` is going back to, put back in the input when it lands.
    rewinding: Option<String>,
    /// shift+tab steps not yet sent, the one wizard has not answered, and where they lead.
    mode_steps: std::collections::VecDeque<ModeStep>,
    mode_waiting: Option<ModeStep>,
    mode_target: Option<(String, bool)>,
    /// The effort the model picker shows; applied only when the pick is confirmed.
    pub effort_preview: Option<String>,
    /// Prompt history kept across sessions, and where.
    history_file: Option<PathBuf>,
    /// A newline has been typed with backslash and Enter before, here or in an earlier run: the
    /// shortcuts table then says `\⏎ for newline` instead of how to do it.
    pub backslash_used: bool,
    /// The explanation of auto mode has been printed, here or in an earlier run.
    auto_explained: bool,
    /// When the explanation of auto mode is due: it follows a pause on auto mode, and is not
    /// printed if the cycle moves on first.
    auto_explain_at: Option<Duration>,
    /// The directory each entry of `prompts` was sent from.
    pub prompt_dirs: Vec<String>,
    /// The history search shows this project's prompts only.
    pub search_here: bool,
    /// ctrl+x was pressed: ctrl+s next sends the queued prompts now.
    chord: bool,
    /// The clock is pinned (tests).
    pub fixed_now: bool,
    /// Blocks holding a prompt that waited in the queue.
    pub from_queue: Vec<usize>,
    /// When to send a mode change wizard turned down again, and how often it has been.
    mode_retry: Option<Duration>,
    mode_retries: u32,
    /// Wizard said there is no session to change: mode presses wait for the next Ready.
    no_session: bool,
    /// shift+tab presses made before the first session came up.
    early_presses: usize,
    /// A session load or a new session asked for and not yet open: prompts wait for it and
    /// for the choices carried into it.
    loading: bool,
    /// The turn running was started by a command wizard answers itself.
    command_turn: bool,
    /// The running turn is wizard answering /btw.
    btw_turn: bool,
    /// A typed /rewind went through: the transcript is rebuilt when its turn ends.
    reload_after_turn: bool,
    /// The ctrl+r hint: from the second step through history until something is typed.
    pub search_hint: bool,
    /// Something was sent this session, a local command included: no placeholder after it.
    pub submitted: bool,
    /// `/plan` toggles sent for shift+tab whose turn and answer stay out of the transcript.
    silent: usize,
    /// When the session opened, on the clock: `← for agents` is in the footer for ten seconds
    /// after it.
    pub opened_at: Duration,
    /// Vim mode for the prompt (`editorMode: "vim"`).
    pub vim: VimState,
    /// The bindings from `keybindings.json`.
    pub keymap: Keymap,
    /// Claude Code's `statusLine`: the command, its rows and when it runs next.
    pub status_line: crate::statusline_run::State,
    sl_seen: statusline::Seen,
    /// Images pasted into the prompt, staged under `~/.wizard/attachments`. Sent as `@path`
    /// so wizard attaches the file, shown as `[Image #N]`.
    pub pastes: Vec<std::path::PathBuf>,
}

impl App {
    pub fn new(opts: AppOpts, tx: UnboundedSender<Request>, msg_tx: UnboundedSender<Msg>) -> App {
        let theme = if opts.light {
            Theme::light()
        } else {
            Theme::dark()
        };
        // plan mode also comes over from the look `/ui` left, through wizard's handoff
        let handed = agent_core::handed_plan();
        let plan = opts.plan || handed.is_some();
        let pending_prompts = opts.prompts.clone();
        let mut app = App {
            link_pass: tuikit::link::Links::default(),
            truecolor: crate::truecolor::supported(),
            opts,
            tx,
            msg_tx,
            size: (80, 24),
            theme,
            clock: Clock::default(),
            fixed_hm: None,
            now_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
            resume_now: 0,
            cfg: Config::default(),
            session_id: String::new(),
            commands: agent_core::commands::menu(&[], &claude_extras()),
            sessions: Vec::new(),
            files: Vec::new(),
            blocks: Vec::new(),
            todos: Vec::new(),
            subagents: Vec::new(),
            quiet: Default::default(),
            show_todos: true,
            usage: Usage::default(),
            editor: Editor::new(),
            bash_mode: false,
            stash: None,
            prompts: Vec::new(),
            history_at: None,
            draft: String::new(),
            busy: None,
            queued: Vec::new(),
            plan,
            omakase: handed == Some("/omakase"),
            menu: Menu::None,
            shortcuts: false,
            dialog: None,
            providers: Default::default(),
            detail: false,
            scroll: 0,
            hint: None,
            notice: None,
            placeholder: 0,
            ready: false,
            turns: 0,
            fatal: None,
            quit: false,
            quit_warned: false,
            switched: false,
            export: Default::default(),
            dirty: true,
            repaint: false,
            suspend: false,
            edit_request: false,
            view_request: false,
            resume_all: false,
            cursor: None,
            last_view: (0, 0),
            sel: Default::default(),
            pending_prompts,
            links: Default::default(),
            link_spots: Vec::new(),
            notice_until: None,
            custom: Vec::new(),
            agents: Vec::new(),
            prompt_times: Vec::new(),
            amend: None,
            feedback: String::new(),
            feedback_cur: 0,
            plan_saved: false,
            plan_edit_request: false,
            rewind_answer: None,
            rewinding: None,
            silent: 0,
            opened_at: Duration::ZERO,
            vim: VimState::default(),
            keymap: Keymap::new(),
            status_line: Default::default(),
            sl_seen: Default::default(),
            mode_steps: Default::default(),
            mode_waiting: None,
            mode_target: None,
            effort_preview: None,
            history_file: None,
            backslash_used: false,
            auto_explained: false,
            auto_explain_at: None,
            prompt_dirs: Vec::new(),
            search_here: false,
            chord: false,
            fixed_now: false,
            from_queue: Vec::new(),
            mode_retry: None,
            mode_retries: 0,
            no_session: false,
            early_presses: 0,
            loading: false,
            command_turn: false,
            btw_turn: false,
            reload_after_turn: false,
            search_hint: false,
            submitted: false,
            pastes: Vec::new(),
        };
        app.load_home();
        app
    }

    /// Custom commands (`~/.wizard/commands`, then the project's) and subagents. Wizard lists
    /// and expands the commands too; they are read here so help can show them in their own
    /// tab and the menu has them before wizard says.
    fn load_home(&mut self) {
        self.load_history();
        let Some(wizard) = agent_core::home::dir() else {
            return;
        };
        let mut files = read_dir_sorted(&wizard.join("commands"), "md");
        for (name, text) in read_dir_sorted(&self.opts.cwd.join(".wizard/commands"), "md") {
            files.retain(|(n, _)| *n != name);
            files.push((name, text));
        }
        for (name, text) in files {
            let description = front_matter(&text, "description").unwrap_or_else(|| {
                text.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty() && *l != "---")
                    .unwrap_or("")
                    .trim_start_matches('#')
                    .trim()
                    .to_string()
            });
            if !self.commands.iter().any(|c| c.name == name) {
                self.commands.push(SlashCommand {
                    name: name.clone(),
                    description,
                    input_hint: String::new(),
                    ..Default::default()
                });
            }
            if !self.custom.contains(&name) {
                self.custom.push(name);
            }
        }
        for (stem, text) in read_dir_sorted(&wizard.join("subagents"), "toml") {
            let name = toml_str(&text, "name").unwrap_or(stem);
            let description = toml_str(&text, "description").unwrap_or_default();
            self.agents.push((name, description));
        }
    }

    /// Where the look keeps what it remembers between runs: `CLAUDEW_STATE_DIR`, else
    /// `$XDG_STATE_HOME/claudew` or `~/.local/state/claudew`.
    fn state_dir() -> Option<PathBuf> {
        match std::env::var_os("CLAUDEW_STATE_DIR") {
            Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
            _ => std::env::var_os("XDG_STATE_HOME")
                .filter(|s| !s.is_empty())
                .map(|s| PathBuf::from(s).join("claudew"))
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/claudew"))
                }),
        }
    }

    /// Prompts sent from any directory before, oldest first, from `history.jsonl` in the state
    /// directory: `CLAUDEW_STATE_DIR`, else `$XDG_STATE_HOME/claudew` or
    /// `~/.local/state/claudew`. The scripted backends keep none unless the variable is set.
    fn load_history(&mut self) {
        self.backslash_used =
            Self::state_dir().is_some_and(|d| d.join("backslash-return").exists());
        self.auto_explained =
            Self::state_dir().is_some_and(|d| d.join("auto-mode-explained").exists());
        let dir = match std::env::var_os("CLAUDEW_STATE_DIR") {
            Some(d) if !d.is_empty() => Some(PathBuf::from(d)),
            _ if self.opts.backend != BackendKind::Wizard => None,
            _ => std::env::var_os("XDG_STATE_HOME")
                .filter(|s| !s.is_empty())
                .map(|s| PathBuf::from(s).join("claudew"))
                .or_else(|| {
                    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/claudew"))
                }),
        };
        let Some(file) = dir.map(|d| d.join("history.jsonl")) else {
            return;
        };
        // read as bytes and decode each line on its own: one bad line costs that line only
        if let Ok(bytes) = std::fs::read(&file) {
            let lines: Vec<String> = bytes
                .split(|b| *b == b'\n')
                .map(|l| String::from_utf8_lossy(l).into_owned())
                .collect();
            let skip = lines.len().saturating_sub(HISTORY_KEEP);
            for line in &lines[skip..] {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                let Some(p) = v.get("text").and_then(|t| t.as_str()) else {
                    continue;
                };
                self.prompts.push(p.to_string());
                self.prompt_times
                    .push(v.get("at").and_then(|t| t.as_i64()).unwrap_or(0));
                self.prompt_dirs.push(
                    v.get("cwd")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string(),
                );
            }
        }
        self.history_file = Some(file);
    }

    fn remember(&mut self, text: &str) {
        let text = agent_core::commands::for_history(text);
        let cwd = self.opts.cwd.to_string_lossy().into_owned();
        self.prompts.push(text.to_string());
        self.prompt_times.push(self.now_unix);
        self.prompt_dirs.push(cwd.clone());
        let Some(file) = &self.history_file else {
            return;
        };
        let line = serde_json::json!({ "text": text, "at": self.now_unix, "cwd": cwd });
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // a file cut off mid-line gets its new line on a line of its own
        let len = std::fs::metadata(file).map_or(0, |m| m.len());
        let mut lead = "";
        if len > 0 {
            use std::io::{Read, Seek, SeekFrom};
            if let Ok(mut f) = std::fs::File::open(file) {
                let mut last = [0u8; 1];
                if f.seek(SeekFrom::End(-1)).is_ok()
                    && f.read_exact(&mut last).is_ok()
                    && last[0] != b'\n'
                {
                    lead = "\n";
                }
            }
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
        {
            use std::io::Write;
            let _ = writeln!(f, "{lead}{line}");
        }
        // keep the file to the last HISTORY_KEEP entries
        if len > HISTORY_TRIM_BYTES {
            if let Ok(bytes) = std::fs::read(file) {
                let lines: Vec<&[u8]> = bytes
                    .split(|b| *b == b'\n')
                    .filter(|l| !l.is_empty())
                    .collect();
                if lines.len() > HISTORY_KEEP {
                    let mut kept = lines[lines.len() - HISTORY_KEEP..].join(&b'\n');
                    kept.push(b'\n');
                    let tmp = file.with_extension("jsonl.tmp");
                    if std::fs::write(&tmp, kept).is_ok() {
                        let _ = std::fs::rename(&tmp, file);
                    }
                }
            }
        }
    }

    /// Wizard's version, as the backend reports it (`wizard 3.8.10`).
    /// The reply's text is coming in. The text is the progress then, so the spinner and the
    /// row above it step aside.
    pub fn streaming(&self) -> bool {
        self.busy.is_some() && matches!(self.blocks.last(), Some(Block::Assistant { .. }))
    }

    /// An edit's diff placed in its file, unless the edit failed: then nothing changed there.
    fn placed(&self, mut call: ToolCall) -> ToolCall {
        if call.status != ToolStatus::Failed {
            if let Some(d) = call.diff.take() {
                call.diff = Some(place_diff(&self.opts.cwd, d));
            }
        }
        call
    }

    /// Empty until wizard has said which it is; never this crate's own version.
    pub fn wizard_version(&self) -> String {
        self.cfg
            .backend
            .strip_prefix("wizard ")
            .unwrap_or("")
            .to_string()
    }

    pub fn send(&self, req: Request) {
        let _ = self.tx.send(req);
    }

    pub fn now_hm(&self) -> (u32, u32) {
        self.fixed_hm.unwrap_or_else(local_hm)
    }

    /// The model's display name, as the backend lists it.
    pub fn model_name(&self) -> String {
        if self.cfg.model.is_empty() {
            return self.configured("model");
        }
        self.cfg
            .models
            .iter()
            .find(|m| m.id == self.cfg.model)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.cfg.model.clone())
    }

    /// The model as a notice names it. Claude Code's description starts with the model's full
    /// name (`Haiku 5.5 · Fastest for quick answers`), and that is what it prints; another
    /// backend's description is not a name, and the model's own name stands.
    pub fn model_display(m: &agent_core::ModelOption) -> String {
        match m.provider.split_once(" \u{b7} ") {
            Some((head, _)) if head.starts_with(&format!("{} ", m.name)) => head.to_string(),
            _ => m.name.clone(),
        }
    }

    fn current_model_display(&self) -> String {
        self.cfg
            .models
            .iter()
            .find(|m| m.id == self.cfg.model)
            .map_or_else(|| self.model_name(), Self::model_display)
    }

    pub fn provider(&self) -> String {
        if self.cfg.model.is_empty() {
            return self.configured("active_provider");
        }
        self.cfg
            .models
            .iter()
            .find(|m| m.id == self.cfg.model)
            .map(|m| m.provider.clone())
            .unwrap_or_default()
    }

    /// A top-level setting from wizard's config, for when no session came up to say it.
    fn configured(&self, key: &str) -> String {
        agent_core::home::dir()
            .map(|d| d.join("config.toml"))
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| toml_str(&t, key))
            .unwrap_or_default()
    }

    /// Whether wizard has permissions on. Its permission modes are then what shift+tab steps
    /// through (manual, accept edits, plan, auto), as in Claude Code, in place of wizard's own.
    pub fn permissions(&self) -> bool {
        !self.cfg.permission_modes.is_empty()
    }

    /// The modes `/mode` lists: wizard's, or its permission modes while permissions are on.
    pub fn modes(&self) -> &[String] {
        if self.permissions() {
            &self.cfg.permission_modes
        } else {
            &self.cfg.modes
        }
    }

    /// The mode wizard confirmed, in the same list as [`App::modes`].
    pub fn current_mode(&self) -> String {
        mode_of(&self.cfg)
    }

    /// The entries of the shift+tab cycle, plan among them: (mode, plan). Plan comes after
    /// accept edits when there are permission modes, after the last mode otherwise. The
    /// permission modes that skip every check are for `/mode`, not for a stray key press.
    fn stops(&self) -> Vec<(String, bool)> {
        let skip = |m: &String| {
            self.permissions() && matches!(m.as_str(), "dontAsk" | "bypassPermissions")
        };
        let modes: Vec<String> = self.modes().iter().filter(|m| !skip(m)).cloned().collect();
        if modes.is_empty() {
            let now = self.current_mode();
            return vec![(now.clone(), false), (now, true)];
        }
        let plan_after = if self.permissions() {
            modes
                .iter()
                .position(|m| m == "acceptEdits")
                .unwrap_or(modes.len() - 1)
        } else {
            modes.len() - 1
        };
        let mut stops = Vec::new();
        for (i, m) in modes.iter().enumerate() {
            stops.push((m.clone(), false));
            if i == plan_after {
                stops.push((m.clone(), true));
            }
        }
        stops
    }

    /// Which entry of the shift+tab cycle is on: an index into the modes, or `None` for plan
    /// mode. This is where the presses so far lead.
    pub fn shown_index(&self) -> Option<usize> {
        let (mode, plan) = self.shown_mode();
        if plan {
            return None;
        }
        Some(self.modes().iter().position(|m| *m == mode).unwrap_or(0))
    }

    /// Where wizard confirmed it is.
    pub fn mode_index(&self) -> Option<usize> {
        let (mode, plan) = (self.current_mode(), self.plan);
        if plan {
            return None;
        }
        Some(self.modes().iter().position(|m| *m == mode).unwrap_or(0))
    }

    fn output(&mut self, text: impl Into<String>, accent: impl Into<String>) {
        self.blocks.push(Block::Output {
            text: text.into(),
            accent: accent.into(),
            dim: false,
            muted: false,
        });
        self.scroll = 0;
    }

    // ---- backend ------------------------------------------------------------------------

    pub fn update(&mut self, msg: Msg) {
        self.dirty = true;
        match msg {
            Msg::Backend(ev) => self.on_event(ev),
            Msg::Files(f) => {
                self.files = f;
                self.refresh_menu();
            }
            Msg::Shell {
                command,
                output,
                ok,
            } => {
                self.blocks.push(Block::Tool(ToolCall {
                    id: format!("shell-{}", self.blocks.len()),
                    name: "Bash".into(),
                    kind: ToolKind::Execute,
                    title: command.clone(),
                    input: serde_json::json!({ "command": command, "local": true }),
                    status: if ok {
                        ToolStatus::Completed
                    } else {
                        ToolStatus::Failed
                    },
                    output: Some(output),
                    ..Default::default()
                }));
                self.busy = None;
            }
        }
    }

    pub fn on_event(&mut self, ev: Event) {
        self.dirty = true;
        if self.providers.event(&ev) {
            return self.pump_providers();
        }
        self.export.apply(&ev);
        match ev {
            Event::Ready { session_id, config } => {
                // wizard opens every session, new, loaded or rewound, on its config's defaults:
                // what the user chose (flags at first, then picks and presses) goes back on it
                let first = !self.ready;
                // the `← for agents` hint counts from the start; /clear does not bring it back
                if first {
                    self.opened_at = self.clock.elapsed();
                }
                let (mode, plan) = if first {
                    (mode_of(&config), self.plan)
                } else {
                    self.shown_mode()
                };
                let omakase = std::mem::take(&mut self.omakase);
                let (model, effort) = if first {
                    (self.opts.model.clone(), self.opts.effort.clone())
                } else {
                    (Some(self.cfg.model.clone()), Some(self.cfg.effort.clone()))
                };
                self.session_id = session_id;
                self.cfg = config;
                self.plan = false;
                self.loading = false;
                self.no_session = false;
                self.silent = 0;
                // picks wizard has not been sent yet are still picks
                let steps = std::mem::take(&mut self.mode_steps);
                self.mode_waiting = None;
                self.mode_target = None;
                self.mode_retries = 0;
                self.mode_retry = None;
                if first {
                    self.ready = true;
                    self.notice = self.effort_notice();
                    self.notice_until = Some(self.clock.elapsed() + START_NOTICE);
                }
                // a model switch rebuilds wizard's agent, so it goes before mode and plan
                let model = model.map(|m| self.model_id(&m));
                if let Some(m) = model.filter(|m| !m.is_empty() && *m != self.cfg.model) {
                    let pick = steps.contains(&ModeStep::Model(m.clone(), true));
                    self.mode_steps.push_back(ModeStep::Model(m, pick));
                }
                if let Some(e) = effort.filter(|e| !e.is_empty() && *e != self.cfg.effort) {
                    let pick = steps.contains(&ModeStep::Effort(e.clone(), true));
                    self.mode_steps.push_back(ModeStep::Effort(e, pick));
                }
                if omakase {
                    // `/omakase` turns plan mode on itself
                    self.go_to((mode, false));
                    self.mode_steps.push_back(ModeStep::Omakase);
                    let base = self.shown_mode().0;
                    self.mode_target = Some((base, true));
                    self.pump_modes();
                } else {
                    self.go_to((mode, plan));
                }
                // shift+tab pressed before the session existed
                for _ in 0..std::mem::take(&mut self.early_presses) {
                    self.cycle_mode();
                }
                // prompts given before the session: held until all of the above is confirmed
                for p in std::mem::take(&mut self.pending_prompts) {
                    self.submit(p);
                }
                self.pump_modes();
            }
            Event::Commands(mut c) => {
                for custom in self
                    .commands
                    .iter()
                    .filter(|x| self.custom.contains(&x.name))
                {
                    if !c.iter().any(|x| x.name == custom.name) {
                        c.push(custom.clone());
                    }
                }
                self.commands = agent_core::commands::menu(&c, &claude_extras());
                self.refresh_menu();
            }
            Event::ConfigChanged(c) => {
                self.cfg = c;
                // only the change asked for answers the wait, not some other config update
                let answered = match &self.mode_waiting {
                    Some(ModeStep::Mode(m)) => *m == self.current_mode(),
                    Some(ModeStep::Model(m, _)) => *m == self.cfg.model,
                    Some(ModeStep::Effort(e, _)) => *e == self.cfg.effort,
                    _ => false,
                };
                if answered {
                    self.mode_waiting = None;
                    self.mode_retries = 0;
                    self.pump_modes();
                }
            }
            Event::Sessions(s) => {
                self.sessions = s;
                // the ages count from the moment the list arrives
                self.refresh_now();
                self.resume_now = self.now_unix;
            }
            Event::History { session_id, items } => {
                self.session_id = session_id;
                self.blocks.clear();
                self.from_queue.clear();
                let time = self.now_hm();
                for item in items {
                    match item {
                        HistoryItem::User(text) => {
                            self.turns += 1;
                            self.blocks.push(Block::User { text, bash: false })
                        }
                        HistoryItem::Assistant(text) => {
                            self.blocks.push(Block::Assistant { text, time })
                        }
                        HistoryItem::Thought(t) => self.blocks.push(Block::Thought {
                            text: t,
                            began: Duration::ZERO,
                            secs: 0,
                        }),
                        HistoryItem::Tool(t) => {
                            let t = self.placed(t);
                            self.blocks.push(Block::Tool(t))
                        }
                        HistoryItem::Interrupted => self.blocks.push(stopped_block()),
                    }
                }
                self.scroll = 0;
            }
            // the side question's turn is not the user's: no spinner, nothing to interrupt
            Event::TurnStart if self.btw_turn => {}
            Event::TurnStart if self.silent > 0 && self.busy.is_none() => {}
            Event::TurnStart => {
                if self.busy.is_none() {
                    self.start_busy();
                }
            }
            Event::TextDelta(t) if self.btw_turn => {
                if let Some(Dialog::Btw { answer, .. }) = &mut self.dialog {
                    answer.get_or_insert_with(String::new).push_str(&t);
                }
            }
            Event::TextDelta(t) => {
                if let Some(b) = &mut self.busy {
                    b.chars += t.len();
                    b.thinking = false;
                }
                let time = self.now_hm();
                match self.blocks.last_mut() {
                    Some(Block::Assistant { text, .. }) => text.push_str(&t),
                    _ => self.blocks.push(Block::Assistant { text: t, time }),
                }
            }
            Event::ThoughtDelta(t) => {
                if let Some(b) = &mut self.busy {
                    b.chars += t.len();
                    b.thinking = true;
                }
                let now = self.clock.elapsed();
                match self.blocks.last_mut() {
                    Some(Block::Thought { text, began, secs }) => {
                        text.push_str(&t);
                        *secs = thought_secs(now.saturating_sub(*began));
                    }
                    _ => self.blocks.push(Block::Thought {
                        text: t,
                        began: now,
                        secs: 1,
                    }),
                }
            }
            Event::Tool(call) => {
                let call = self.placed(call);
                if let Some(b) = &mut self.busy {
                    b.thinking = false;
                }
                let at = self.blocks.iter().position(|b| match b {
                    Block::Tool(t) => t.id == call.id,
                    _ => false,
                });
                match at {
                    Some(i) => self.blocks[i] = Block::Tool(call),
                    None => {
                        // what the model wrote into the call counts as tokens in the spinner
                        if let Some(b) = &mut self.busy {
                            b.chars += call.input.to_string().len();
                        }
                        self.blocks.push(Block::Tool(call));
                    }
                }
            }
            // the tasks sit in a panel above the prompt, not in the transcript
            Event::Todos(t) => self.todos = t,
            // only the Wizard TUI sends a pi extension's message on
            Event::UserMessage(_) => {}
            Event::Usage(u) => self.usage = u,
            // the side question's turn: it never ends the user's turn, and nothing was sent
            // behind it, so a held prompt or a mode change goes next
            Event::TurnEnd(_) if self.btw_turn => {
                self.btw_turn = false;
                self.pump_modes();
            }
            Event::TurnEnd(_) if self.silent > 0 && self.busy.is_none() => {
                self.silent -= 1;
                if matches!(self.mode_waiting, Some(ModeStep::Plan | ModeStep::Omakase)) {
                    self.mode_waiting = None;
                }
                self.pump_modes();
            }
            Event::TurnEnd(reason) => {
                self.end_turn(reason);
                self.pump_modes();
            }
            // wizard turned a mode change down because something was running; try it again
            // wizard turned a mode change down because a turn or its follow-up was still in
            // flight: try again shortly, and again, until it takes
            Event::Notice { text, .. }
                if text.starts_with("Options can only be changed") && self.waiting_on_option() =>
            {
                if let Some(step) = self.mode_waiting.take() {
                    self.mode_steps.push_front(step);
                }
                self.mode_retries += 1;
                if self.mode_retries > MODE_RETRIES {
                    self.mode_failed("wizard stayed busy");
                } else {
                    self.mode_retry = Some(self.clock.elapsed() + MODE_RETRY);
                }
            }
            // no session yet: hold the change until there is one
            Event::Notice { text, .. } if text == "No session yet." && self.waiting_on_option() => {
                if let Some(step) = self.mode_waiting.take() {
                    self.mode_steps.push_front(step);
                }
                self.no_session = true;
            }
            // drawn above the prompt, not in the transcript
            Event::Subagents(runs) => self.subagents = runs,
            Event::Steered { text, read } => self.blocks.push(Block::Notice {
                level: NoticeLevel::Info,
                text: agent_core::subagents::steer_note(&text, read),
            }),
            Event::Notice { text, .. }
                if text.starts_with("Could not change the setting") && self.waiting_on_option() =>
            {
                let why = text.trim_start_matches("Could not change the setting: ");
                // a model or effort carried into a session that will not take it is skipped;
                // the mode and plan steps after it still go
                let what = match self.mode_waiting.take() {
                    Some(ModeStep::Model(..)) => Some("Model"),
                    Some(ModeStep::Effort(..)) => Some("Effort"),
                    other => {
                        self.mode_waiting = other;
                        None
                    }
                };
                match what {
                    Some(what) => {
                        self.mode_retries = 0;
                        self.blocks.push(Block::Notice {
                            level: NoticeLevel::Warn,
                            text: format!("{what} not changed: {why}"),
                        });
                        self.pump_modes();
                    }
                    None => self.mode_failed(why),
                }
            }
            // a load or a new session that failed: nothing is coming to wait for
            Event::Notice { text, .. }
                if self.loading
                    && (text.starts_with("Could not load session")
                        || text.starts_with("New session failed")
                        || text.starts_with("Finish or cancel the running turn")) =>
            {
                self.loading = false;
                self.blocks.push(Block::Notice {
                    level: NoticeLevel::Error,
                    text,
                });
                self.pump_modes();
            }
            Event::Notice { text, .. }
                if agent_core::switched_look(&text).is_some_and(|l| l != LOOK) =>
            {
                self.quit = true;
                self.switched = true;
            }
            // a typed /rewind: once its turn ends the transcript is rebuilt from the session
            Event::Notice { text, .. }
                if self.rewinding.is_none() && text.starts_with("rewound to before turn") =>
            {
                self.reload_after_turn = true;
            }
            Event::Notice { text, .. } if self.rewinding.is_some() => {
                self.rewind_answer = Some(text);
            }
            // the answer to /btw goes in its panel
            Event::Notice { text, .. }
                if self.btw_turn
                    || matches!(&self.dialog, Some(Dialog::Btw { answer: None, .. })) =>
            {
                if let Some(Dialog::Btw { answer, .. }) = &mut self.dialog {
                    *answer = Some(text);
                }
            }
            Event::Notice { level, text } => {
                let low = text.to_lowercase();
                // /plan and /omakase answers say where plan mode is; leaving omakase stays in it
                if let Some(on) = agent_core::plan_mode(&text) {
                    self.plan = on;
                    let t = text.trim();
                    if t.starts_with("omakase on") {
                        self.omakase = true;
                    } else if t.starts_with("omakase off") || !on {
                        self.omakase = false;
                    }
                    // the line wizard sends when an approved plan leaves plan mode mid-turn: the
                    // approval already shows. A typed command's answer is always shown
                    if t == "plan mode off" && self.busy.is_some() && !self.slash_turn() {
                        return;
                    }
                }
                if self.silent > 0 && level == NoticeLevel::Info {
                    return;
                }
                let after_command = matches!(
                    self.blocks.last(),
                    Some(Block::User { text, .. }) if text.starts_with('/')
                );
                if after_command && level == NoticeLevel::Info {
                    let dim = low.starts_with("compact");
                    self.blocks.push(Block::Output {
                        text,
                        accent: String::new(),
                        dim,
                        muted: false,
                    });
                } else {
                    let setup = text.starts_with("could not start a session");
                    self.blocks.push(Block::Notice { level, text });
                    if setup {
                        self.busy = None;
                        self.blocks.push(Block::Notice {
                            level: NoticeLevel::Info,
                            text: SETUP_HINT.into(),
                        });
                    }
                }
            }
            Event::SigningIn(_) | Event::Loading(_) => {}
            // wizard is gone: nothing is running any more, and nothing typed can reach it
            Event::Fatal(e) => {
                self.busy = None;
                self.queued.clear();
                self.notice = None;
                self.blocks.push(Block::Notice {
                    level: NoticeLevel::Error,
                    text: e.clone(),
                });
                self.blocks.push(Block::Notice {
                    level: NoticeLevel::Info,
                    text: match self.session_id.as_str() {
                        "" => SETUP_HINT.into(),
                        id => agent_core::how_to_go_on("ctrl+c twice", id),
                    },
                });
                self.fatal = Some(e);
            }
            Event::Permission(req) => {
                self.feedback.clear();
                self.feedback_cur = 0;
                self.plan_saved = false;
                self.dialog = Some(Dialog::Permission { req, sel: 0 });
                self.quiet.opened();
            }
            Event::RewindPreview(_) => {}
        }
    }

    fn effort_notice(&self) -> Option<String> {
        effort_notice_text(&self.cfg.effort)
    }

    fn start_busy(&mut self) {
        let n = self.turns + self.blocks.len();
        self.busy = Some(Busy {
            since: self.clock.elapsed(),
            verb: n % VERBS.len(),
            chars: 0,
            thinking: false,
        });
    }

    fn end_turn(&mut self, reason: StopReason) {
        if std::mem::take(&mut self.reload_after_turn) {
            self.busy = None;
            self.blocks.clear();
            self.from_queue.clear();
            self.load(Some(self.session_id.clone()));
            return;
        }
        if let Some(text) = self.rewinding.take() {
            self.finish_rewind(text);
            return;
        }
        let Some(busy) = self.busy.take() else { return };
        let secs = (self.clock.elapsed().saturating_sub(busy.since)).as_secs();
        // a slash line wizard ran as a command; one it handed to the model gets the done line
        let since: Vec<&Block> = self
            .blocks
            .iter()
            .rev()
            .take_while(|b| !matches!(b, Block::User { .. }))
            .collect();
        let command_turn = self
            .blocks
            .iter()
            .rev()
            .find_map(|b| match b {
                Block::User { text, bash } => Some(text.starts_with('/') && !bash),
                _ => None,
            })
            .unwrap_or(false)
            && !since
                .iter()
                .any(|b| matches!(b, Block::Assistant { .. } | Block::Tool(_)));
        match reason {
            StopReason::Cancelled => {
                // calls still out when the turn stopped fold away like finished ones
                for b in &mut self.blocks {
                    if let Block::Tool(t) = b {
                        if matches!(t.status, ToolStatus::Pending | ToolStatus::Running) {
                            t.status = ToolStatus::Failed;
                            t.output = Some(agent_core::INTERRUPTED_OUTPUT.into());
                        }
                    }
                }
                // Esc on a plan is a rejection, not an interruption: the plan stays, boxed
                let rejected_plan = self
                    .blocks
                    .iter()
                    .rev()
                    .take_while(|b| !matches!(b, Block::User { .. }))
                    .find_map(|b| match b {
                        Block::Tool(t) => Some(crate::ui::transcript::is_plan_call(t)),
                        _ => None,
                    })
                    .unwrap_or(false);
                if rejected_plan {
                    self.blocks.push(Block::TurnEnd {
                        verb: busy.verb % DONE_VERBS.len(),
                        secs,
                        time: self.now_hm(),
                    });
                    return;
                }
                self.blocks.push(stopped_block());
                let used_tools = self
                    .blocks
                    .iter()
                    .rev()
                    .take_while(|b| !matches!(b, Block::User { .. }))
                    .any(|b| matches!(b, Block::Tool(_)));
                if used_tools {
                    self.blocks.push(Block::TurnEnd {
                        verb: busy.verb % DONE_VERBS.len(),
                        secs,
                        time: self.now_hm(),
                    });
                }
            }
            _ if command_turn => {}
            _ => self.blocks.push(Block::TurnEnd {
                verb: busy.verb % DONE_VERBS.len(),
                secs,
                time: self.now_hm(),
            }),
        }
    }

    // ---- prompts ------------------------------------------------------------------------

    /// Send `text` as the user typed it: a local command, a shell line or a prompt.
    /// Open the provider picker.
    pub fn open_providers(&mut self) {
        self.providers.open();
        self.pump_providers();
    }

    /// Send what the picker asks wizard, and show what wizard said when it closed.
    fn pump_providers(&mut self) {
        let out = self.providers.drain();
        for line in out.prompts {
            self.send(Request::Prompt(line));
        }
        if let Some(said) = out.said {
            self.on_event(tuikit::provider_picker::Picker::notice(said));
        }
    }

    pub fn submit(&mut self, text: String) {
        let text = text.trim_end().to_string();
        if text.is_empty() {
            return;
        }
        self.scroll = 0;
        self.submitted = true;
        self.search_hint = false;
        self.history_at = None;
        if self.bash_mode {
            self.bash_mode = false;
            if self.prompts.last() != Some(&text) {
                self.remember(&text);
            }
            self.run_shell(text);
            return;
        }
        let (name, arg) = match text.strip_prefix('/') {
            Some(rest) => {
                let (n, a) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                (n.to_string(), a.trim().to_string())
            }
            None => (String::new(), String::new()),
        };
        if matches!(name.as_str(), "exit" | "quit") {
            self.ask_quit();
            return;
        }
        self.quit_warned = false;
        if self.fatal.is_some() {
            self.blocks.push(Block::User { text, bash: false });
            self.blocks.push(Block::Notice {
                level: NoticeLevel::Error,
                text: "Not sent: there is no session to send it to.".into(),
            });
            return;
        }
        if agent_core::provider_flow::opens(&text) {
            match self.busy {
                Some(_) => self.output("Providers open when the turn ends.", String::new()),
                None => self.open_providers(),
            }
            return;
        }
        // a turn running, or a mode change not yet confirmed: the prompt waits for it, so it
        // never runs in a mode on the way to the one pressed
        // panels the look opens itself (help and the pickers) need no wizard mode
        let local = matches!(name.as_str(), "help" | "resume")
            || (matches!(name.as_str(), "model" | "mode" | "rewind" | "effort") && arg.is_empty());
        // a message, or a command that changes the conversation, waits for the turn; the rest
        // (wizard's table says which) run beside it
        let waits = agent_core::commands::during_turn(&self.commands, &text) == DuringTurn::Wait;
        if (self.busy.is_some() && waits) || (self.modes_pending() && !local) {
            let queued = crate::paste::prompt_with_images(&text, &self.pastes);
            self.pastes.clear();
            self.queued.push(queued);
            return;
        }
        // history is what was sent: a queued prompt counts once it goes, not when typed
        if self.prompts.last() != Some(&text) {
            self.remember(&text);
        }
        match name.as_str() {
            "exit" | "quit" => {
                self.ask_quit();
                return;
            }
            // a side question: answered in a panel, kept out of the conversation
            "btw" if !arg.is_empty() => {
                self.dialog = Some(Dialog::Btw {
                    question: arg.clone(),
                    answer: None,
                    scroll: 0,
                });
                // beside a running turn it is answered as a notice and owns no turn
                self.btw_turn = self.busy.is_none();
                self.send(Request::Prompt(text));
                return;
            }
            // plan mode through the same steps as shift+tab, so it is never entered on chat
            "plan" if arg.is_empty() && !self.modes().is_empty() => {
                self.blocks.push(Block::User { text, bash: false });
                let (mode, plan) = self.shown_mode();
                if plan {
                    self.output("Already in plan mode.", String::new());
                } else {
                    self.go_to((mode, true));
                    self.output("Enabled plan mode", String::new());
                }
                return;
            }
            "plan" if matches!(arg.as_str(), "on" | "off") && !self.modes().is_empty() => {
                self.blocks.push(Block::User { text, bash: false });
                let (mode, plan) = self.shown_mode();
                let on = arg == "on";
                if on != plan {
                    self.go_to((mode, on));
                }
                let said = if on {
                    "Enabled plan mode"
                } else {
                    "Disabled plan mode"
                };
                self.output(said, String::new());
                return;
            }
            // `/plan <text>`: plan mode stays on (or goes on) and the text is the prompt, sent
            // once wizard is in plan mode
            "plan" if !self.modes().is_empty() => {
                let (mode, plan) = self.shown_mode();
                if !plan {
                    self.go_to((mode, true));
                }
                self.submit(arg);
                return;
            }
            // the same picker as Esc Esc
            "rewind" if arg.is_empty() => {
                if self.rewind_targets().is_empty() {
                    self.blocks.push(Block::User { text, bash: false });
                    self.output("Nothing to rewind to yet", String::new());
                } else {
                    self.dialog = Some(Dialog::Rewind { sel: usize::MAX });
                }
                return;
            }
            // a model or effort typed out goes the picker's way, with the picker's answer
            "model" if self.model_index(&arg).is_some() => {
                if let Some(i) = self.model_index(&arg) {
                    self.apply_model(i, text);
                }
                return;
            }
            "effort" if arg.is_empty() && !self.cfg.efforts.is_empty() => {
                let sel = self
                    .cfg
                    .efforts
                    .iter()
                    .position(|e| *e == self.cfg.effort)
                    .unwrap_or(0);
                self.dialog = Some(Dialog::Effort { sel });
                return;
            }
            "effort" if self.cfg.efforts.contains(&arg) => {
                self.blocks.push(Block::User { text, bash: false });
                self.set_effort(arg);
                return;
            }
            "mode" if arg.is_empty() && !self.modes().is_empty() => {
                let (mode, _) = self.shown_mode();
                let sel = self.modes().iter().position(|m| *m == mode).unwrap_or(0);
                self.dialog = Some(Dialog::Mode { sel });
                return;
            }
            "mode" if self.modes().contains(&arg) => {
                self.blocks.push(Block::User { text, bash: false });
                self.pick_mode_named(arg);
                return;
            }
            "vim" if arg.is_empty() => {
                self.toggle_vim(text);
                return;
            }
            "clear" => {
                self.notice = None;
                self.from_queue.clear();
                self.blocks.clear();
                self.todos.clear();
                self.turns = 0;
                self.usage = Usage::default();
                self.blocks.push(Block::User { text, bash: false });
                self.load(None);
                return;
            }
            "export" => {
                self.blocks.push(Block::User { text, bash: false });
                match agent_core::export::run(self.export.transcript(), &arg, &self.opts.cwd) {
                    (NoticeLevel::Error, text) => self.blocks.push(Block::Notice {
                        level: NoticeLevel::Error,
                        text,
                    }),
                    (_, said) => self.output(said, String::new()),
                }
                return;
            }
            "settings" | "config" => {
                self.blocks.push(Block::User { text, bash: false });
                self.output(agent_core::commands::no_settings(), String::new());
                return;
            }
            "help" => {
                self.dialog = Some(Dialog::Help {
                    tab: 0,
                    sel: 0,
                    focus: false,
                });
                return;
            }
            "model" if arg.is_empty() && !self.cfg.models.is_empty() => {
                self.open_model();
                return;
            }
            "workflows" if arg.is_empty() => {
                self.dialog = Some(Dialog::Workflows(crate::ui::workflows::State::open()));
                return;
            }
            "resume" if arg.is_empty() => {
                self.resume_now = self.now_unix;
                self.sessions.clear();
                self.send(Request::ListSessions);
                self.dialog = Some(Dialog::Resume {
                    sel: 0,
                    query: String::new(),
                });
                return;
            }
            "resume" => {
                self.blocks.push(Block::User { text, bash: false });
                self.load(Some(arg));
                return;
            }
            _ => {}
        }
        let sent = crate::paste::prompt_with_images(&text, &self.pastes);
        let shown = crate::paste::shown_with_chips(&text, self.pastes.len());
        self.pastes.clear();
        self.blocks.push(Block::User {
            text: shown,
            bash: false,
        });
        // beside a running turn: its answer arrives as a notice, and it owns no turn
        if self.busy.is_some() {
            self.send(Request::Prompt(sent));
            return;
        }
        self.turns += 1;
        // the user's own commands are prompts for the model once wizard expands them
        self.command_turn = !name.is_empty() && !self.custom.contains(&name);
        self.start_busy();
        self.export.push_user(&sent);
        self.send(Request::Prompt(sent));
    }

    fn run_shell(&mut self, command: String) {
        self.blocks.push(Block::User {
            text: command.clone(),
            bash: true,
        });
        self.start_busy();
        let tx = self.msg_tx.clone();
        let cwd = self.opts.cwd.clone();
        std::thread::spawn(move || {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&command)
                .current_dir(cwd)
                .stdin(std::process::Stdio::null())
                .output();
            let (output, ok) = match out {
                Ok(o) => {
                    let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                    s.push_str(&String::from_utf8_lossy(&o.stderr));
                    (s.trim_end().to_string(), o.status.success())
                }
                Err(e) => (e.to_string(), false),
            };
            let _ = tx.send(Msg::Shell {
                command,
                output,
                ok,
            });
        });
    }

    fn open_model(&mut self) {
        let sel = self
            .cfg
            .models
            .iter()
            .position(|m| m.id == self.cfg.model)
            .unwrap_or(0);
        self.dialog = Some(Dialog::Model { sel });
    }

    // ---- menus --------------------------------------------------------------------------

    /// The `@token` the cursor is in or just after, as (byte start, query).
    fn mention_at_cursor(&self) -> Option<(usize, String)> {
        let text = self.editor.text();
        let upto = &text[..self.editor.cursor().min(text.len())];
        let start = upto.rfind(|c: char| c.is_whitespace()).map_or(0, |i| i + 1);
        let token = &upto[start..];
        token.strip_prefix('@').map(|q| (start, q.to_string()))
    }

    pub fn refresh_menu(&mut self) {
        let text = self.editor.text().to_string();
        // a recalled `/help` is history, not a command being typed
        if self.bash_mode || self.history_at.is_some() {
            self.menu = Menu::None;
            return;
        }
        if let Some(q) = text.strip_prefix('/') {
            if !q.contains(char::is_whitespace) {
                let items = slash_matches(&self.commands, q);
                let sel = match &self.menu {
                    Menu::Slash { sel, items: old } if *old == items => *sel,
                    _ => 0,
                };
                self.menu = Menu::Slash { items, sel };
                return;
            }
        }
        if let Some((_, q)) = self.mention_at_cursor() {
            let items = mention_matches(&self.files, &self.agents, &q);
            let sel = match &self.menu {
                Menu::Mention { sel, items: old } if *old == items => *sel,
                _ => None,
            };
            self.menu = Menu::Mention { items, sel };
            return;
        }
        self.menu = Menu::None;
    }

    fn menu_move(&mut self, down: bool) {
        match &mut self.menu {
            Menu::Slash { items, sel } if !items.is_empty() => {
                let n = items.len();
                *sel = if down {
                    (*sel + 1) % n
                } else {
                    (*sel + n - 1) % n
                };
            }
            Menu::Mention { items, sel } if !items.is_empty() => {
                let n = items.len();
                *sel = Some(match *sel {
                    None if down => 0,
                    None => n - 1,
                    Some(i) if down => (i + 1) % n,
                    Some(i) => (i + n - 1) % n,
                });
            }
            _ => {}
        }
    }

    /// Put the selected menu entry into the input. Returns whether there was one to take.
    fn menu_accept(&mut self, first_if_none: bool) -> bool {
        match self.menu.clone() {
            Menu::Slash { items, sel } => {
                let Some(cmd) = items.get(sel).and_then(|i| self.commands.get(*i)) else {
                    return false;
                };
                self.editor.set_text(&format!("/{} ", cmd.name));
                self.menu = Menu::None;
                true
            }
            Menu::Mention { items, sel } => {
                let pick = match sel {
                    Some(i) => items.get(i),
                    None if first_if_none => items.first(),
                    None => None,
                };
                let (Some(path), Some((start, _))) = (pick.cloned(), self.mention_at_cursor())
                else {
                    return false;
                };
                let text = self.editor.text().to_string();
                let cursor = self.editor.cursor().min(text.len());
                let path = match path.strip_prefix(AGENT) {
                    Some(a) => format!("agent-{}", a.split('\t').next().unwrap_or("")),
                    None => path,
                };
                let dir = path.ends_with('/');
                let insert = if dir {
                    format!("@{path}")
                } else {
                    format!("@{path} ")
                };
                let new = format!("{}{}{}", &text[..start], insert, &text[cursor..]);
                self.editor.set_text(&new);
                self.editor.set_cursor(start + insert.len());
                self.menu = Menu::None;
                if dir {
                    self.refresh_menu();
                }
                true
            }
            Menu::None => false,
        }
    }

    // ---- keys ---------------------------------------------------------------------------

    pub fn on_key(&mut self, key: KeyEvent) {
        self.dirty = true;
        self.sel.clear();
        if self.providers.key(key) {
            return self.pump_providers();
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let now = self.clock.elapsed();
        let chord = std::mem::take(&mut self.chord);
        let prev_hint = self
            .hint
            .filter(|(_, at)| now.saturating_sub(*at) < DOUBLE_PRESS)
            .map(|(h, _)| h);
        if matches!(key.code, KeyCode::Esc)
            || (ctrl && matches!(key.code, KeyCode::Char('c' | 'd')))
        {
            self.hint = None;
        }

        if !(ctrl && key.code == KeyCode::Char('c')) && self.keymap_key(key) {
            return;
        }
        if ctrl && key.code == KeyCode::Char('c') {
            self.ctrl_c(prev_hint);
            if self.dialog.is_none() {
                self.flush_queue();
            }
            return;
        }
        if self.detail {
            return self.detail_key(key);
        }
        if self.dialog.is_some() {
            self.dialog_key(key);
            // a picker a queued command opened is answered: the rest of the queue goes on
            if self.dialog.is_none() {
                self.flush_queue();
            }
            return;
        }
        if self.vim.enabled && !self.bash_mode && self.vim_key(key) {
            return;
        }
        match key.code {
            KeyCode::Char('d') if ctrl && self.editor.is_empty() => {
                if prev_hint == Some(Hint::CtrlD) {
                    self.quit = true;
                } else {
                    self.hint = Some((Hint::CtrlD, self.clock.elapsed()));
                }
            }
            KeyCode::Char('o') if ctrl => {
                self.detail = true;
                self.scroll = 0;
            }
            KeyCode::Char('t') if ctrl => self.show_todos = !self.show_todos,
            KeyCode::Char('r') if ctrl => {
                self.dialog = Some(Dialog::Search {
                    query: String::new(),
                    sel: 0,
                })
            }
            KeyCode::End if ctrl => self.scroll = 0,
            KeyCode::Char('l') if ctrl => self.repaint = true,
            KeyCode::Char('z') if ctrl && !shift => self.suspend = true,
            KeyCode::Char('g') if ctrl => self.edit_request = true,
            KeyCode::Char('s') if ctrl && chord => {
                self.chord = false;
                self.send_now();
            }
            // the command the turn waits on keeps running as a background task; ctrl+x ctrl+b
            // is the same for tmux, which takes the first ctrl+b
            KeyCode::Char('b') if ctrl && self.busy.is_some() => self.send(Request::Background),
            KeyCode::Char('x') if ctrl => self.chord = true,
            // ctrl+enter, where the terminal reports it, sends the queue now too
            KeyCode::Enter if ctrl && self.busy.is_some() => self.send_now(),
            KeyCode::Char('s') if ctrl => self.toggle_stash(),
            KeyCode::Char('p') if alt => self.open_model(),
            KeyCode::BackTab => self.cycle_mode(),
            KeyCode::PageUp => self.scroll_by(self.page() as isize),
            KeyCode::PageDown => self.scroll_by(-(self.page() as isize)),
            KeyCode::Esc => self.escape(prev_hint),
            KeyCode::Enter if shift || alt => self.insert_newline(),
            KeyCode::Char('j') if ctrl => self.insert_newline(),
            KeyCode::Enter => self.enter(),
            KeyCode::Tab => {
                if !self.complete_ui() {
                    self.menu_accept(true);
                }
            }
            KeyCode::Up if self.menu_open() => self.menu_move(false),
            KeyCode::Down if self.menu_open() => self.menu_move(true),
            KeyCode::Char('?') if self.editor.is_empty() && !self.bash_mode => {
                self.shortcuts = !self.shortcuts;
            }
            KeyCode::Char('!') if self.editor.is_empty() && !self.bash_mode => {
                self.bash_mode = true;
                self.shortcuts = false;
            }
            // the left arrow on an empty prompt opens the agents view, as the footer says
            KeyCode::Left if self.editor.is_empty() && !self.bash_mode && !self.shortcuts => {
                self.submit("/agents".into())
            }
            KeyCode::Backspace if self.editor.is_empty() && !self.pastes.is_empty() => {
                self.pastes.pop();
                self.dirty = true;
            }
            KeyCode::Backspace if self.editor.is_empty() && (self.bash_mode || self.shortcuts) => {
                self.bash_mode = false;
                self.shortcuts = false;
            }
            _ => {
                self.shortcuts = false;
                match self.editor.apply_key(key) {
                    KeyOutcome::AtTop if key.code == KeyCode::Up && !self.queued.is_empty() => {
                        let back = std::mem::take(&mut self.queued).join("\n");
                        self.editor.set_text(&back);
                    }
                    KeyOutcome::AtTop if key.code == KeyCode::Up => self.history(-1),
                    KeyOutcome::AtBottom if key.code == KeyCode::Down => self.history(1),
                    _ => {
                        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
                            self.history_at = None;
                            self.search_hint = false;
                        }
                    }
                }
                self.refresh_menu();
            }
        }
    }

    fn menu_open(&self) -> bool {
        match &self.menu {
            Menu::None => false,
            Menu::Slash { items, .. } => !items.is_empty(),
            Menu::Mention { items, .. } => !items.is_empty(),
        }
    }

    fn page(&self) -> usize {
        (self.last_view.1 / 2).max(1)
    }

    pub fn scroll_by(&mut self, up: isize) {
        let max = self.last_view.0.saturating_sub(self.last_view.1) as isize;
        self.scroll = (self.scroll as isize + up).clamp(0, max.max(0)) as usize;
    }

    /// `/exit`: said twice when it would end work running in the background. The keys that
    /// quit are pressed twice anyway, and their hint says the same.
    fn ask_quit(&mut self) {
        match self.kills_on_quit().filter(|_| !self.quit_warned) {
            Some(warning) => {
                self.quit_warned = true;
                self.blocks.push(Block::Notice {
                    level: NoticeLevel::Warn,
                    text: format!("{warning}. /exit again to quit."),
                });
            }
            None => self.quit = true,
        }
    }

    /// What leaving now would end.
    pub fn kills_on_quit(&self) -> Option<String> {
        agent_core::kills_on_quit(&self.usage, &self.subagents)
    }

    fn ctrl_c(&mut self, prev: Option<Hint>) {
        if self.dialog.is_some() {
            self.close_dialog();
            return;
        }
        if self.detail {
            self.detail = false;
            return;
        }
        if prev == Some(Hint::CtrlC) && self.editor.is_empty() {
            self.quit = true;
            return;
        }
        if self.editor.is_empty() && self.busy.is_some() {
            self.send(Request::Cancel);
            self.hint = Some((Hint::CtrlC, self.clock.elapsed()));
            return;
        }
        self.editor.clear();
        self.bash_mode = false;
        self.shortcuts = false;
        self.history_at = None;
        self.menu = Menu::None;
        self.hint = Some((Hint::CtrlC, self.clock.elapsed()));
    }

    fn escape(&mut self, prev: Option<Hint>) {
        if self.shortcuts {
            self.shortcuts = false;
        } else if self.menu_open() {
            self.menu = Menu::None;
        } else if self.bash_mode && self.editor.is_empty() {
            self.bash_mode = false;
        } else if self.busy.is_some() {
            self.send(Request::Cancel);
        } else if !self.editor.is_empty() {
            if prev == Some(Hint::Esc) {
                self.editor.clear();
                self.menu = Menu::None;
            } else {
                self.hint = Some((Hint::Esc, self.clock.elapsed()));
            }
        } else if prev == Some(Hint::Rewind) {
            if !self.rewind_targets().is_empty() {
                self.dialog = Some(Dialog::Rewind { sel: usize::MAX });
            }
        } else {
            self.hint = Some((Hint::Rewind, self.clock.elapsed()));
        }
    }

    /// Remember that backslash and Enter made a newline, as Claude Code does in its config.
    fn note_backslash_return(&mut self) {
        if std::mem::replace(&mut self.backslash_used, true) {
            return;
        }
        if let Some(dir) = Self::state_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("backslash-return"), "");
        }
    }

    fn insert_newline(&mut self) {
        self.editor.insert_newline();
        self.refresh_menu();
    }

    /// ctrl+enter: what is typed and what is queued reach the running turn at its next step, and
    /// the command the turn waits on moves to the background so that step comes at once.
    pub(crate) fn send_now(&mut self) {
        if self.busy.is_none() {
            return;
        }
        if !self.editor.text().trim().is_empty() {
            self.enter();
        }
        let messages = agent_core::commands::take_messages(&self.commands, &mut self.queued, |q| q);
        if messages.is_empty() {
            return;
        }
        let all = messages.join("\n\n");
        self.blocks.push(Block::User {
            text: all.clone(),
            bash: false,
        });
        self.send(Request::Steer(all));
        self.send(Request::Background);
    }

    fn enter(&mut self) {
        use agent_core::commands::MenuEnter;
        if self.editor.text().ends_with('\\') && self.editor.cursor() == self.editor.text().len() {
            self.editor.backspace();
            self.editor.insert_newline();
            self.note_backslash_return();
            return;
        }
        // what was typed wins when it names a command, or when nothing's name matches it (a
        // description match is a suggestion, not something to run on Enter)
        let typed = self.editor.text().trim().to_string();
        let word = typed
            .strip_prefix('/')
            .map(|r| r.split_whitespace().next().unwrap_or("").to_lowercase());
        let named = word.as_ref().is_some_and(|w| {
            self.commands.iter().any(|c| c.name.to_lowercase() == *w)
                || !self
                    .commands
                    .iter()
                    .any(|c| c.name.to_lowercase().contains(w.as_str()))
        });
        if named && matches!(self.menu, Menu::Slash { .. }) {
            self.editor.clear();
            self.menu = Menu::None;
            self.submit(typed);
            return;
        }
        if let Menu::Slash { items, sel } = &self.menu {
            if let Some((idx, cmd)) = items
                .get(*sel)
                .and_then(|i| Some((*i, self.commands.get(*i)?)))
            {
                let mut text = format!("/{}", cmd.name);
                if let Some(word) = &word {
                    let alias = slash_alias(&self.commands, idx, word);
                    let chosen = alias.as_deref().unwrap_or(&cmd.name);
                    match agent_core::commands::menu_enter(word, chosen, *sel != 0, false) {
                        MenuEnter::Chosen => {}
                        MenuEnter::Typed => text = typed,
                        MenuEnter::Complete => {
                            self.editor.set_text(&format!("{text} "));
                            self.menu = Menu::None;
                            return;
                        }
                    }
                }
                self.editor.clear();
                self.menu = Menu::None;
                self.submit(text);
                return;
            }
        }
        if matches!(self.menu, Menu::Mention { sel: Some(_), .. }) && self.menu_accept(false) {
            return;
        }
        let text = self.editor.text().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.editor.clear();
        self.menu = Menu::None;
        self.submit(text);
        if let Some(s) = self.stash.take() {
            self.editor.set_text(&s);
        }
    }

    /// `/ui <part>` + Tab: the next look whose name starts with what is typed, round the list.
    fn complete_ui(&mut self) -> bool {
        let text = self.editor.text().to_string();
        let Some(part) = text.strip_prefix("/ui ") else {
            return false;
        };
        let part = part.trim();
        let at = LOOKS.iter().position(|l| *l == part);
        let next = match at {
            // already a full name: Tab moves on to the next look
            Some(i) => LOOKS[(i + 1) % LOOKS.len()],
            None => match LOOKS.iter().find(|l| l.starts_with(part)) {
                Some(l) => l,
                None => return false,
            },
        };
        self.editor.set_text(&format!("/ui {next}"));
        self.menu = Menu::None;
        true
    }

    fn toggle_stash(&mut self) {
        if self.editor.is_empty() {
            if let Some(s) = self.stash.take() {
                self.editor.set_text(&s);
            }
        } else {
            self.stash = Some(self.editor.text().to_string());
            self.editor.clear();
        }
        self.refresh_menu();
    }

    /// The prompts Up and Down step through: this project's, oldest first. History from other
    /// directories stays out of the arrows (ctrl+r can reach it).
    pub fn arrow_history(&self) -> Vec<usize> {
        let here = self.opts.cwd.to_string_lossy();
        (0..self.prompts.len())
            .filter(|&i| {
                self.prompt_dirs
                    .get(i)
                    .is_none_or(|d| d.is_empty() || *d == here)
            })
            .collect()
    }

    fn history(&mut self, step: isize) {
        let list = self.arrow_history();
        if list.is_empty() {
            return;
        }
        let n = list.len();
        let next = match (self.history_at, step) {
            (None, s) if s < 0 => {
                self.draft = self.editor.text().to_string();
                Some(n - 1)
            }
            (None, _) => None,
            (Some(0), s) if s < 0 => Some(0),
            (Some(i), s) if s < 0 => Some(i - 1),
            (Some(i), _) if i + 1 >= n => None,
            (Some(i), _) => Some(i + 1),
        };
        if next == self.history_at {
            return;
        }
        // the reference shows it once you are moving through history, not on the first step
        if self.history_at.is_some() {
            self.search_hint = true;
        }
        self.history_at = next;
        match next {
            Some(i) => {
                let t = self.prompts[list[i]].clone();
                self.editor.set_text(&t);
            }
            None => {
                let d = std::mem::take(&mut self.draft);
                self.editor.set_text(&d);
            }
        }
        self.menu = Menu::None;
    }

    /// Flip wizard's plan mode without a transcript entry.
    fn toggle_plan(&mut self) {
        self.silent += 1;
        self.send(Request::Prompt("/plan".into()));
    }

    /// Where the presses so far lead, not yet all confirmed by wizard.
    pub fn shown_mode(&self) -> (String, bool) {
        self.mode_target
            .clone()
            .unwrap_or_else(|| (self.current_mode(), self.plan))
    }

    /// shift+tab: the next stop of the cycle (see [`App::stops`]). Wizard takes one change at
    /// a time and none during a turn, so the steps queue and each waits for its answer.
    fn cycle_mode(&mut self) {
        // no session yet, so no modes to step through: count the press and replay it on Ready
        if !self.ready {
            self.early_presses += 1;
            return;
        }
        let stops = self.stops();
        let here = self.shown_mode();
        // not on a stop (plan on a mode with no stop of its own): plan's, else the first
        let at = stops
            .iter()
            .position(|s| *s == here)
            .or_else(|| here.1.then(|| stops.iter().position(|s| s.1)).flatten());
        // from a mode with no stop (bypass), the next press is the first one, so that
        // asking is not stepped over
        let next = stops[at.map_or(0, |at| (at + 1) % stops.len())].clone();
        let on_auto = next.0 == "auto" && !next.1;
        self.auto_explain_at =
            (on_auto && !self.auto_explained).then(|| self.clock.elapsed() + AUTO_EXPLAIN_AFTER);
        self.go_to(next);
    }

    /// The first time shift+tab rests on auto mode 2.1.314 says what it does in the transcript,
    /// and does not again, in this or a later run.
    fn explain_auto_mode(&mut self) {
        self.auto_explain_at = None;
        let (mode, plan) = self.shown_mode();
        if mode != "auto" || plan || std::mem::replace(&mut self.auto_explained, true) {
            return;
        }
        self.blocks
            .push(Block::Note(AUTO_MODE_EXPLAINED.to_string()));
        self.scroll = 0;
        self.dirty = true;
        if let Some(dir) = Self::state_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("auto-mode-explained"), "");
        }
    }

    /// Queue the steps from where the presses so far lead to `next` (mode, plan).
    fn go_to(&mut self, next: (String, bool)) {
        let modes = self.cfg.modes.clone();
        let (mode, plan) = self.shown_mode();
        // plan mode reads the project, so it never sits on chat, which has no project tools
        let next = if next.1 && next.0 == "chat" {
            let base = modes
                .iter()
                .find(|m| *m != "chat")
                .cloned()
                .unwrap_or(next.0);
            (base, true)
        } else {
            next
        };
        // into plan: the base mode first, so plan sits on it; out of plan: plan off first
        let base = (next.0 != mode).then(|| ModeStep::Mode(next.0.clone()));
        let toggle = (next.1 != plan).then_some(ModeStep::Plan);
        let steps = if next.1 {
            [base, toggle]
        } else {
            [toggle, base]
        };
        self.mode_steps.extend(steps.into_iter().flatten());
        self.mode_target = Some(next);
        self.pump_modes();
    }

    /// A mode change wizard would not make: the rest of the presses go too, the footer goes
    /// back to the mode wizard is in, and a prompt held for them returns to the input unsent.
    fn mode_failed(&mut self, why: &str) {
        self.mode_waiting = None;
        self.mode_steps.clear();
        self.mode_target = None;
        self.mode_retries = 0;
        self.mode_retry = None;
        self.blocks.push(Block::Notice {
            level: NoticeLevel::Warn,
            text: format!("Mode not changed: {why}"),
        });
        if !self.queued.is_empty() && self.editor.is_empty() {
            let back = std::mem::take(&mut self.queued).join("\n");
            self.editor.set_text(&back);
        }
    }

    /// A mode change is pressed and not yet confirmed: prompts wait for it.
    pub fn modes_pending(&self) -> bool {
        self.mode_waiting.is_some()
            || !self.mode_steps.is_empty()
            || self.silent > 0
            || self.early_presses > 0
            || self.loading
            || self.btw_turn
    }

    /// The id wizard reports for `m`, a model id or a name (`--model grok-4`), so the wait for
    /// it is answered by the config update that follows.
    fn model_id(&self, m: &str) -> String {
        let models = &self.cfg.models;
        if m.contains('/') || models.iter().any(|x| x.id == m) {
            return m.to_string();
        }
        let current = self.cfg.model.split('/').next().unwrap_or("");
        models
            .iter()
            .filter(|x| x.name == m)
            .max_by_key(|x| x.provider == current)
            .map_or_else(|| m.to_string(), |x| x.id.clone())
    }

    /// The turn running is one wizard answers as a command, not a prompt for the model.
    fn slash_turn(&self) -> bool {
        self.command_turn
    }

    /// Waiting on a session option (mode, model or effort), not on a plan toggle.
    fn waiting_on_option(&self) -> bool {
        matches!(
            self.mode_waiting,
            Some(ModeStep::Mode(_) | ModeStep::Model(..) | ModeStep::Effort(..))
        )
    }

    /// Open a saved session, or a new one with `None`; prompts wait until it is open.
    fn load(&mut self, id: Option<String>) {
        self.loading = true;
        self.send(match id {
            Some(id) => Request::LoadSession(id),
            None => Request::NewSession,
        });
    }

    fn pump_modes(&mut self) {
        // before the session exists there is nothing to change; Ready runs this again
        if self.mode_waiting.is_some()
            || self.busy.is_some()
            || self.btw_turn
            || self.loading
            || !self.ready
            || self.no_session
        {
            return;
        }
        match self.mode_steps.pop_front() {
            Some(ModeStep::Plan) => {
                self.mode_waiting = Some(ModeStep::Plan);
                self.toggle_plan();
            }
            Some(ModeStep::Mode(m)) => {
                self.mode_waiting = Some(ModeStep::Mode(m.clone()));
                self.send(if self.permissions() {
                    Request::SetPermissionMode(m)
                } else {
                    Request::SetMode(m)
                });
            }
            Some(ModeStep::Omakase) => {
                self.mode_waiting = Some(ModeStep::Omakase);
                self.silent += 1;
                self.send(Request::Prompt("/omakase".into()));
            }
            Some(ModeStep::Model(m, pick)) => {
                self.mode_waiting = Some(ModeStep::Model(m.clone(), pick));
                self.send(if pick {
                    Request::SetModel(m)
                } else {
                    Request::UseModel(m)
                });
            }
            Some(ModeStep::Effort(e, pick)) => {
                self.mode_waiting = Some(ModeStep::Effort(e.clone(), pick));
                self.send(if pick {
                    Request::SetEffort(e)
                } else {
                    Request::UseEffort(e)
                });
            }
            None => {
                self.mode_target = None;
                self.flush_queue();
            }
        }
    }

    /// Send the next queued prompt, once the turn is over and every mode change pressed
    /// before it has been confirmed: a prompt queued after shift+tab runs in that mode.
    fn flush_queue(&mut self) {
        // one the look answers itself (a picker, /config) starts no turn: the next goes too
        // nor past a picker one of them opened: the rest wait until it is answered
        while self.busy.is_none()
            && self.dialog.is_none()
            && !self.modes_pending()
            && !self.queued.is_empty()
        {
            let next = self.queued.remove(0);
            let at = self.blocks.len();
            self.submit(next);
            if matches!(self.blocks.get(at), Some(Block::User { .. })) {
                self.from_queue.push(at);
            }
        }
    }

    fn detail_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('o') if ctrl => self.detail = false,
            KeyCode::Esc | KeyCode::Char('q') => self.detail = false,
            KeyCode::Char('?') => self.shortcuts = !self.shortcuts,
            KeyCode::Char('v') => self.view_request = true,
            KeyCode::Up | KeyCode::Char('k') => self.scroll_by(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_by(-1),
            KeyCode::PageUp => self.scroll_by(self.page() as isize),
            KeyCode::PageDown => self.scroll_by(-(self.page() as isize)),
            _ => {}
        }
        if !self.detail {
            self.scroll = 0;
        }
    }

    /// What the rewind's confirm step offers. Wizard's /rewind restores the conversation (and
    /// the files the later turns changed); its /compact summarizes everything, not from or up
    /// to a point, so the reference's two summarize options have nothing behind them here.
    fn rewind_choice(&mut self, nth: usize, choice: usize) {
        self.dialog = None;
        if REWIND_CHOICES[choice] == "Restore conversation" {
            self.start_rewind(nth);
        }
    }

    fn close_dialog(&mut self) {
        match self.dialog.take() {
            Some(Dialog::RewindConfirm { nth, .. }) => {
                self.dialog = Some(Dialog::Rewind { sel: nth });
            }
            Some(Dialog::Model { .. }) => {
                self.effort_preview = None;
                self.show_effort_notice();
                self.blocks.push(Block::User {
                    text: "/model ".into(),
                    bash: false,
                });
                let name = self.current_model_display();
                self.output(format!("Kept model as {name}"), name);
            }
            Some(Dialog::Effort { .. }) => {
                self.blocks.push(Block::User {
                    text: "/effort ".into(),
                    bash: false,
                });
                let e = self.cfg.effort.clone();
                self.output(format!("Kept effort level as {e}"), String::new());
            }
            Some(Dialog::Mode { .. }) => {
                self.blocks.push(Block::User {
                    text: "/mode ".into(),
                    bash: false,
                });
                let (mode, _) = self.shown_mode();
                self.output(format!("Kept mode as {mode}"), String::new());
            }
            Some(Dialog::Resume { .. }) => {
                self.show_effort_notice();
                self.resume_all = false;
                self.blocks.push(Block::User {
                    text: "/resume ".into(),
                    bash: false,
                });
                self.output("Resume cancelled", "");
            }
            // the help panel gives the notice back too
            Some(Dialog::Help { .. }) => self.show_effort_notice(),
            // Esc on a permission prompt turns the call down and stops the turn
            Some(Dialog::Permission { req, .. }) => {
                self.show_effort_notice();
                self.amend = None;
                self.send(Request::Decide {
                    id: req.id,
                    allow: false,
                    scope: DecideScope::Once,
                    note: String::new(),
                });
                self.send(Request::Cancel);
            }
            _ => {}
        }
    }

    /// Sessions the resume picker lists for `query`: this directory's first.
    pub fn resume_list(&self, query: &str) -> Vec<&SessionInfo> {
        let q = query.to_lowercase();
        let cwd = self.opts.cwd.to_string_lossy();
        let mut v: Vec<&SessionInfo> = self
            .sessions
            .iter()
            .filter(|s| s.id != self.session_id)
            .filter(|s| self.resume_all || s.cwd.is_empty() || s.cwd == cwd)
            .filter(|s| q.is_empty() || s.title.to_lowercase().contains(&q))
            .collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.updated));
        v
    }

    fn dialog_key(&mut self, key: KeyEvent) {
        let Some(dialog) = self.dialog.clone() else {
            return;
        };
        // Esc turns a permission prompt down at once; any other key waits for a quiet moment.
        // A paste never reaches a dialog at all.
        let asks = matches!(dialog, Dialog::Permission { .. });
        if asks && key.code != KeyCode::Esc && !self.quiet.allows() {
            return;
        }
        if let Dialog::Permission { req, sel } = &dialog {
            if is_plan(req) {
                return self.plan_key(req.clone(), *sel, key);
            }
        }
        if let (Some(mut note), Dialog::Permission { req, sel }) = (self.amend.clone(), &dialog) {
            match key.code {
                KeyCode::Esc => self.amend = None,
                KeyCode::Enter => {
                    let choice = permission_options(req, self.auto_offered())[*sel].1;
                    self.decide(req.clone(), choice);
                }
                KeyCode::Backspace => {
                    note.pop();
                    self.amend = Some(note);
                }
                KeyCode::Char(c) => {
                    note.push(c);
                    self.amend = Some(note);
                }
                _ => {}
            }
            return;
        }
        if key.code == KeyCode::Esc {
            return self.close_dialog();
        }
        match dialog {
            Dialog::Help { tab, sel, focus } => {
                let n = crate::ui::dialogs::sorted_commands(self)
                    .iter()
                    .filter(|c| self.custom.contains(&c.name) == (tab == 2))
                    .count();
                let (tab, sel, focus) = match key.code {
                    KeyCode::Tab | KeyCode::Right => ((tab + 1) % 3, 0, false),
                    KeyCode::BackTab | KeyCode::Left => ((tab + 2) % 3, 0, false),
                    KeyCode::Down if tab > 0 && n > 0 && !focus => (tab, sel, true),
                    KeyCode::Down if tab > 0 && n > 0 => (tab, (sel + 1) % n, true),
                    KeyCode::Up if tab > 0 && focus && sel == 0 => (tab, 0, false),
                    KeyCode::Up if tab > 0 && focus => (tab, sel - 1, true),
                    _ => (tab, sel, focus),
                };
                self.dialog = Some(Dialog::Help { tab, sel, focus });
            }
            Dialog::Model { sel } => {
                let n = self.cfg.models.len().max(1);
                match key.code {
                    KeyCode::Down => self.dialog = Some(Dialog::Model { sel: (sel + 1) % n }),
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::Model {
                            sel: (sel + n - 1) % n,
                        })
                    }
                    KeyCode::Left => self.step_effort(-1),
                    KeyCode::Right => self.step_effort(1),
                    KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < n => {
                        self.pick_model(c as usize - '1' as usize)
                    }
                    KeyCode::Enter => self.pick_model(sel),
                    _ => {}
                }
            }
            Dialog::Mode { sel } => {
                let n = self.modes().len().max(1);
                match key.code {
                    KeyCode::Down => self.dialog = Some(Dialog::Mode { sel: (sel + 1) % n }),
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::Mode {
                            sel: (sel + n - 1) % n,
                        })
                    }
                    KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < n => {
                        self.pick_mode(c as usize - '1' as usize)
                    }
                    KeyCode::Enter => self.pick_mode(sel),
                    _ => {}
                }
            }
            Dialog::Effort { sel } => {
                let n = self.cfg.efforts.len().max(1);
                match key.code {
                    KeyCode::Down => self.dialog = Some(Dialog::Effort { sel: (sel + 1) % n }),
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::Effort {
                            sel: (sel + n - 1) % n,
                        })
                    }
                    KeyCode::Enter => {
                        if let Some(e) = self.cfg.efforts.get(sel).cloned() {
                            self.dialog = None;
                            self.blocks.push(Block::User {
                                text: "/effort ".into(),
                                bash: false,
                            });
                            self.set_effort(e);
                        }
                    }
                    _ => {}
                }
            }
            Dialog::Resume { sel, mut query } => {
                let ids: Vec<String> = self
                    .resume_list(&query)
                    .iter()
                    .map(|s| s.id.clone())
                    .collect();
                let n = ids.len().max(1);
                let mut sel = sel.min(n - 1);
                match key.code {
                    KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::Up => sel = (sel + n - 1) % n,
                    KeyCode::Backspace => {
                        query.pop();
                        sel = 0;
                    }
                    KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.resume_all = !self.resume_all;
                        sel = 0;
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        query.push(c);
                        sel = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(id) = ids.get(sel) {
                            self.dialog = None;
                            self.blocks.clear();
                            self.from_queue.clear();
                            self.load(Some(id.clone()));
                        }
                        return;
                    }
                    _ => {}
                }
                self.dialog = Some(Dialog::Resume { sel, query });
            }
            Dialog::Permission { req, sel } => {
                let options = permission_options(&req, self.auto_offered());
                let n = options.len();
                match key.code {
                    KeyCode::Down => {
                        self.dialog = Some(Dialog::Permission {
                            req,
                            sel: (sel + 1) % n,
                        })
                    }
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::Permission {
                            req,
                            sel: (sel + n - 1) % n,
                        })
                    }
                    KeyCode::Char(c @ '1'..='4') if (c as usize - '1' as usize) < n => {
                        self.decide(req, options[c as usize - '1' as usize].1)
                    }
                    // the letters every look takes: y allow, a always allow, n deny
                    KeyCode::Char(c @ ('y' | 'a' | 'n')) => {
                        let want = match c {
                            'y' => Choice::Yes,
                            'a' => Choice::Always,
                            _ => Choice::No,
                        };
                        if options.iter().any(|(_, o)| *o == want) {
                            self.decide(req, want)
                        }
                    }
                    KeyCode::Enter => self.decide(req, options[sel].1),
                    KeyCode::Tab => self.amend = Some(String::new()),
                    _ => {}
                }
            }
            Dialog::Rewind { sel } => {
                let n = self.rewind_targets().len() + 1;
                let at = sel.min(n - 1);
                match key.code {
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::Rewind {
                            sel: at.saturating_sub(1),
                        })
                    }
                    KeyCode::Down => {
                        self.dialog = Some(Dialog::Rewind {
                            sel: (at + 1).min(n - 1),
                        })
                    }
                    KeyCode::Enter if at + 1 < n => {
                        self.dialog = Some(Dialog::RewindConfirm { nth: at, sel: 0 });
                    }
                    KeyCode::Enter => self.dialog = None,
                    _ => {}
                }
            }
            Dialog::Workflows(state) => {
                self.dialog = crate::ui::workflows::key(state, key).map(Dialog::Workflows);
            }
            Dialog::Btw {
                question,
                answer,
                scroll,
            } => {
                let scroll = match key.code {
                    KeyCode::Up => scroll.saturating_sub(1),
                    KeyCode::Down => scroll + 1,
                    _ => scroll,
                };
                self.dialog = Some(Dialog::Btw {
                    question,
                    answer,
                    scroll,
                });
            }
            Dialog::RewindConfirm { nth, sel } => {
                let n = REWIND_CHOICES.len();
                match key.code {
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::RewindConfirm {
                            nth,
                            sel: sel.saturating_sub(1),
                        })
                    }
                    KeyCode::Down => {
                        self.dialog = Some(Dialog::RewindConfirm {
                            nth,
                            sel: (sel + 1).min(n - 1),
                        })
                    }
                    KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < n => {
                        self.rewind_choice(nth, c as usize - '1' as usize)
                    }
                    KeyCode::Enter => self.rewind_choice(nth, sel),
                    _ => {}
                }
            }
            Dialog::Search { mut query, sel } => {
                let n = self.search_hits(&query).len();
                match key.code {
                    KeyCode::Up => {
                        self.dialog = Some(Dialog::Search {
                            query,
                            sel: (sel + 1).min(n.saturating_sub(1)),
                        })
                    }
                    KeyCode::Down => {
                        self.dialog = Some(Dialog::Search {
                            query,
                            sel: sel.saturating_sub(1),
                        })
                    }
                    KeyCode::Enter => {
                        let hit = self
                            .search_hits(&query)
                            .get(sel)
                            .map(|&i| self.prompts[i].clone());
                        self.dialog = None;
                        if let Some(text) = hit {
                            self.editor.set_text(&text);
                            self.refresh_menu();
                        }
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        self.dialog = Some(Dialog::Search { query, sel: 0 });
                    }
                    KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.search_here = !self.search_here;
                        self.dialog = Some(Dialog::Search { query, sel: 0 });
                    }
                    KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                        query.push(c);
                        self.dialog = Some(Dialog::Search { query, sel: 0 });
                    }
                    _ => {}
                }
            }
        }
    }

    /// Earlier prompts matching `query`, newest first, as indexes into `prompts`.
    pub fn search_hits(&self, query: &str) -> Vec<usize> {
        let q = query.to_lowercase();
        let here = self.opts.cwd.to_string_lossy();
        (0..self.prompts.len())
            .rev()
            .filter(|&i| self.prompts[i].to_lowercase().contains(&q))
            .filter(|&i| !self.search_here || self.prompt_dirs.get(i).is_some_and(|d| *d == here))
            .collect()
    }

    /// The prompts the rewind picker offers, oldest first: what was typed, and `/plan`, which
    /// 2.1.314 keeps as a point of its own. Other commands are not.
    pub fn rewind_targets(&self) -> Vec<String> {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::User { text, bash: false } if is_rewind_prompt(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The files the `nth` rewind prompt's turn changed: name, lines added, lines removed.
    pub fn changes_after(&self, nth: usize) -> Vec<(String, usize, usize)> {
        let mut seen = 0;
        let mut inside = false;
        let mut out: Vec<(String, usize, usize)> = Vec::new();
        for b in &self.blocks {
            match b {
                Block::User { text, bash: false } if is_rewind_prompt(text) => {
                    if inside {
                        break;
                    }
                    inside = seen == nth;
                    seen += 1;
                }
                Block::Tool(t) if inside => {
                    let Some(d) = &t.diff else { continue };
                    let old = d.old.clone().unwrap_or_default();
                    let diff = similar::TextDiff::from_lines(&old, &d.new);
                    let (mut a, mut r) = (0, 0);
                    for ch in diff.iter_all_changes() {
                        match ch.tag() {
                            similar::ChangeTag::Insert => a += 1,
                            similar::ChangeTag::Delete => r += 1,
                            similar::ChangeTag::Equal => {}
                        }
                    }
                    let name = d.path.rsplit('/').next().unwrap_or(&d.path).to_string();
                    match out.iter_mut().find(|(n, _, _)| *n == name) {
                        Some(e) => {
                            e.1 += a;
                            e.2 += r;
                        }
                        None => out.push((name, a, r)),
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Ask wizard to go back to before the `nth` prompt the picker lists. Wizard numbers its
    /// turns in the session file; the prompt is found there by its first line.
    fn start_rewind(&mut self, nth: usize) {
        let targets = self.rewind_targets();
        let Some(text) = targets.get(nth).cloned() else {
            return;
        };
        let markers = agent_core::home::dir()
            .map(|d| rewind_markers(&d.join(format!("sessions/{}.jsonl", self.session_id))))
            .unwrap_or_default();
        let first = |s: &str| s.lines().next().unwrap_or("").trim().to_string();
        let earlier = targets[..nth]
            .iter()
            .filter(|t| first(t) == first(&text))
            .count();
        // wizard keeps no turn for `/plan`: going back to before it is going back to the turn
        // that follows it, the one after the typed prompts that came before
        let turn = if text.trim() == "/plan" {
            let typed = targets[..nth]
                .iter()
                .filter(|t| t.trim() != "/plan")
                .count();
            markers.get(typed).map(|(t, _)| *t)
        } else {
            markers
                .iter()
                .filter(|(_, p)| first(p) == first(&text))
                .nth(earlier)
                .map(|(t, _)| *t)
        };
        match turn {
            Some(turn) => {
                self.rewinding = Some(text);
                self.rewind_answer = None;
                self.start_busy();
                self.send(Request::Prompt(format!("/rewind {turn}")));
            }
            None => self.blocks.push(Block::Notice {
                level: NoticeLevel::Error,
                text: "Cannot rewind: wizard has no checkpoint for that prompt".into(),
            }),
        }
    }

    fn finish_rewind(&mut self, text: String) {
        self.busy = None;
        let answer = self.rewind_answer.take().unwrap_or_default();
        if answer.starts_with("rewound to before turn") {
            self.blocks.clear();
            self.from_queue.clear();
            self.load(Some(self.session_id.clone()));
            // the rewound prompt comes back to the input, unless something is typed there now
            if self.editor.is_empty() {
                self.editor.set_text(&text);
            }
        } else {
            let why = if answer.is_empty() {
                "wizard did not answer".to_string()
            } else {
                answer
            };
            self.blocks.push(Block::Notice {
                level: NoticeLevel::Error,
                text: format!("Rewind failed: {why}"),
            });
        }
    }

    /// Wizard's mode that approves for itself (Claude's auto mode), when it is not the one on.
    fn auto_mode(&self) -> Option<String> {
        let now = self.shown_mode().0;
        self.modes()
            .iter()
            .find(|m| matches!(m.as_str(), "sovereign" | "auto") && **m != now)
            .cloned()
    }

    /// Whether a permission prompt offers "switch to auto mode".
    pub fn auto_offered(&self) -> bool {
        self.auto_mode().is_some()
    }

    /// Keys on the plan review. The third answer is a line of text: while it is picked, what is
    /// typed goes into it.
    fn plan_key(&mut self, req: PermissionRequest, sel: usize, key: KeyEvent) {
        let options = permission_options(&req, self.auto_offered());
        let n = options.len();
        let on_text = options[sel.min(n - 1)].1 == Choice::Feedback;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let go = |app: &mut App, sel: usize| {
            if options[sel].1 == Choice::Feedback {
                app.feedback_cur = 0;
            }
            app.dialog = Some(Dialog::Permission {
                req: req.clone(),
                sel,
            });
        };
        let len = self.feedback.chars().count();
        match key.code {
            KeyCode::Esc => {
                self.feedback.clear();
                self.close_dialog();
            }
            KeyCode::Down => go(self, (sel + 1) % n),
            KeyCode::Up => go(self, (sel + n - 1) % n),
            KeyCode::Char(c @ '1'..='9') if !on_text => {
                let i = c as usize - '1' as usize;
                if i < n {
                    if options[i].1 == Choice::Feedback {
                        go(self, i);
                    } else {
                        self.decide(req, options[i].1);
                    }
                }
            }
            KeyCode::Char('g') if ctrl => self.plan_edit_request = true,
            // approve, and the model hears what is typed
            KeyCode::BackTab => {
                let yes = options
                    .iter()
                    .find(|o| o.1 == Choice::Yes)
                    .map_or(Choice::Yes, |o| o.1);
                self.decide(req, yes);
            }
            KeyCode::Enter => self.decide(req, options[sel.min(n - 1)].1),
            KeyCode::Char(c) if on_text && !ctrl => {
                let at = self
                    .feedback
                    .char_indices()
                    .nth(self.feedback_cur)
                    .map_or(self.feedback.len(), |(i, _)| i);
                self.feedback.insert(at, c);
                self.feedback_cur += 1;
            }
            KeyCode::Backspace if on_text && self.feedback_cur > 0 => {
                let at = self.feedback.char_indices().nth(self.feedback_cur - 1);
                if let Some((i, _)) = at {
                    self.feedback.remove(i);
                    self.feedback_cur -= 1;
                }
            }
            KeyCode::Delete if on_text && self.feedback_cur < len => {
                if let Some((i, _)) = self.feedback.char_indices().nth(self.feedback_cur) {
                    self.feedback.remove(i);
                }
            }
            KeyCode::Left if on_text => self.feedback_cur = self.feedback_cur.saturating_sub(1),
            KeyCode::Right if on_text => self.feedback_cur = (self.feedback_cur + 1).min(len),
            KeyCode::Home if on_text => self.feedback_cur = 0,
            KeyCode::End if on_text => self.feedback_cur = len,
            KeyCode::Char('a') if on_text && ctrl => self.feedback_cur = 0,
            KeyCode::Char('e') if on_text && ctrl => self.feedback_cur = len,
            _ => {}
        }
    }

    /// The plan after it was edited, as the dialog shows and the model is told.
    pub fn set_plan_text(&mut self, text: String) {
        if let Some(Dialog::Permission { req, sel }) = self.dialog.clone() {
            let mut req = req;
            req.input["plan"] = serde_json::Value::String(text);
            self.plan_saved = true;
            self.dialog = Some(Dialog::Permission { req, sel });
        }
    }

    fn decide(&mut self, req: PermissionRequest, choice: Choice) {
        self.dialog = None;
        self.show_effort_notice();
        let allow = choice != Choice::No && choice != Choice::Feedback;
        // an approved plan ends plan mode in wizard
        if is_plan(&req) && allow {
            self.plan = false;
        }
        let mut note = self.amend.take().unwrap_or_default();
        if is_plan(&req) {
            note = std::mem::take(&mut self.feedback).trim().to_string();
            self.feedback_cur = 0;
            if allow && self.plan_saved {
                let edited = req.input.get("plan").and_then(|p| p.as_str()).unwrap_or("");
                note = format!("{note}\nThe user edited the plan before approving it; this is the approved version:\n{edited}")
                    .trim()
                    .to_string();
            }
            self.plan_saved = false;
        }
        if choice == Choice::Auto {
            if let Some(auto) = self.auto_mode() {
                let plan = self.shown_mode().1;
                self.go_to((auto, plan));
            }
        }
        self.send(Request::Decide {
            id: req.id,
            allow,
            scope: if choice == Choice::Always {
                DecideScope::Always
            } else {
                DecideScope::Once
            },
            note,
        });
    }

    fn show_effort_notice(&mut self) {
        self.notice = self.effort_notice();
        self.notice_until = Some(self.clock.elapsed() + NOTICE_TTL);
    }

    fn pick_mode(&mut self, i: usize) {
        let Some(m) = self.modes().get(i).cloned() else {
            return;
        };
        self.dialog = None;
        self.blocks.push(Block::User {
            text: "/mode ".into(),
            bash: false,
        });
        self.pick_mode_named(m);
    }

    /// Through the same steps as shift+tab, so a prompt sent next waits for it. Plan mode stays
    /// on unless the mode is chat, which has no project tools to plan with.
    fn pick_mode_named(&mut self, m: String) {
        let (mode, plan) = self.shown_mode();
        if m == mode {
            self.output(format!("Kept mode as {m}"), String::new());
            return;
        }
        let plan = plan && m != "chat";
        self.output(format!("Set mode to {m}"), String::new());
        self.go_to((m, plan));
    }

    /// Where `m`, an id or a name, is in the model list.
    fn model_index(&self, m: &str) -> Option<usize> {
        let id = self.model_id(m);
        self.cfg.models.iter().position(|x| x.id == id)
    }

    fn pick_model(&mut self, i: usize) {
        self.apply_model(i, "/model ".into());
    }

    /// Effort, through the same queue as a mode change, so a refusal while wizard is busy is
    /// retried and a prompt sent next waits for it. Sent even when it is so now: that may be a
    /// flag's, and not the default yet.
    fn set_effort(&mut self, e: String) {
        self.mode_steps.push_back(ModeStep::Effort(e.clone(), true));
        self.cfg.effort = e.clone();
        self.pump_modes();
        self.show_effort_notice();
        self.output(
            format!("Set effort level to {e} (saved as your default for new sessions)"),
            String::new(),
        );
    }

    /// The model picked at `i` (and the effort the picker shows), answered as the picker does;
    /// `typed` is the line echoed above the answer.
    fn apply_model(&mut self, i: usize, typed: String) {
        let Some(m) = self.cfg.models.get(i).cloned() else {
            return;
        };
        self.dialog = None;
        self.show_effort_notice();
        let effort = self.effort_preview.take().filter(|e| *e != self.cfg.effort);
        self.blocks.push(Block::User {
            text: typed,
            bash: false,
        });
        let name = Self::model_display(&m);
        if m.id == self.cfg.model && effort.is_none() {
            self.output(format!("Kept model as {name}"), name);
            return;
        }
        // queued like a mode change: retried while wizard is busy, and a prompt waits for it
        if m.id != self.cfg.model {
            self.mode_steps
                .push_back(ModeStep::Model(m.id.clone(), true));
            self.cfg.model = m.id;
        }
        let mut text = format!("Set model to {name}");
        if let Some(e) = effort {
            self.mode_steps.push_back(ModeStep::Effort(e.clone(), true));
            self.cfg.effort = e.clone();
            self.show_effort_notice();
            text.push_str(&format!(" with {e} effort"));
        }
        text.push_str(" and saved as your default for new sessions");
        self.output(text, name);
        self.pump_modes();
    }

    /// ←/→ in the model picker: only what the picker shows changes until a pick is confirmed.
    fn step_effort(&mut self, step: isize) {
        let n = self.cfg.efforts.len() as isize;
        if n == 0 {
            return;
        }
        let current = self
            .effort_preview
            .clone()
            .unwrap_or_else(|| self.cfg.effort.clone());
        let at = self
            .cfg
            .efforts
            .iter()
            .position(|e| *e == current)
            .unwrap_or(0) as isize;
        self.effort_preview = Some(self.cfg.efforts[(at + step).clamp(0, n - 1) as usize].clone());
    }

    /// The wheel scrolls; a drag over the transcript selects, and the text it returns is for the
    /// clipboard.
    pub fn on_mouse(&mut self, m: MouseEvent) -> Option<String> {
        use crossterm::event::MouseButton::Left;
        let view = self.last_view.1;
        let (row, col) = (m.row as usize, m.column as usize);
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll_by(3),
            MouseEventKind::ScrollDown => self.scroll_by(-3),
            MouseEventKind::Down(Left) => {
                self.sel.clear();
                if row < view {
                    self.sel.down((self.top_row() + row, col));
                }
            }
            MouseEventKind::Drag(Left) => {
                // a drag held at the top or bottom edge takes the transcript along
                match row {
                    0 => self.scroll_by(1),
                    r if r >= view => self.scroll_by(-1),
                    _ => {}
                }
                let row = row.min(view.saturating_sub(1));
                self.sel.drag((self.top_row() + row, col));
            }
            MouseEventKind::Up(Left) => {
                self.dirty = true;
                if !self.sel.up() {
                    return None;
                }
                let text = self.selected_text();
                return (!text.trim().is_empty()).then_some(text);
            }
            _ => return None,
        }
        self.dirty = true;
        None
    }

    /// The transcript row on screen row 0 of the last draw.
    fn top_row(&self) -> usize {
        let (rows, view) = self.last_view;
        rows.saturating_sub(view).saturating_sub(self.scroll)
    }

    fn selected_text(&self) -> String {
        let w = self.size.0 as usize;
        let rows = crate::ui::transcript::rows(self, w, self.detail);
        let first = self.sel.first_row();
        // rows are wrapped to the width less the bullet's column
        let text = rows.iter().skip(first).map(|r| r.text());
        self.sel.text(text, w.saturating_sub(1))
    }

    pub fn on_paste(&mut self, s: &str) {
        if self.providers.paste(s) {
            return;
        }
        if self.dialog.is_some() || self.detail {
            return;
        }
        if self.attach_pasted_image(s) {
            self.shortcuts = false;
            self.refresh_menu();
            self.dirty = true;
            return;
        }
        self.editor.paste(s);
        self.shortcuts = false;
        self.refresh_menu();
        self.dirty = true;
    }

    /// A pasted image becomes a chip, not a filename (and not the file's icon).
    fn attach_pasted_image(&mut self, s: &str) -> bool {
        let Some(src) = crate::paste::pasted_image(s) else {
            return false;
        };
        let Some(staged) = crate::paste::stage_file(&src) else {
            return false;
        };
        self.pastes.push(staged);
        true
    }

    pub fn on_resize(&mut self, w: u16, h: u16) {
        self.size = (w, h);
        self.scroll = 0;
        self.sel.clear();
        self.dirty = true;
    }

    /// Expire the footer hint and advance the spinner. Returns nothing; sets `dirty`.
    fn refresh_now(&mut self) {
        if !self.fixed_now {
            self.now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(self.now_unix, |d| d.as_secs() as i64);
        }
    }

    pub fn on_tick(&mut self) {
        if self.mode_retry.is_some_and(|at| self.clock.elapsed() >= at) {
            self.mode_retry = None;
            self.pump_modes();
        }
        self.refresh_now();
        let now = self.clock.elapsed();
        if self.auto_explain_at.is_some_and(|at| now >= at) {
            self.explain_auto_mode();
        }
        // the footer's `← for agents` goes away ten seconds in
        if now.saturating_sub(self.opened_at) >= AGENTS_HINT_FOR
            && now.saturating_sub(self.opened_at) < AGENTS_HINT_FOR + Duration::from_secs(1)
        {
            self.dirty = true;
        }
        if self.notice_until.is_some_and(|until| now >= until) {
            self.notice = None;
            self.notice_until = None;
            self.dirty = true;
        }
        if let Some((_, at)) = self.hint {
            if now.saturating_sub(at) >= HINT_TTL {
                self.hint = None;
                self.dirty = true;
            }
        }
        if self.busy.is_some() && self.dialog.is_none() {
            self.dirty = true;
        }
        self.statusline_tick();
    }

    pub fn next_wake(&self, now: Instant) -> Option<Instant> {
        if self.busy.is_some() && self.dialog.is_none() {
            return Some(now + FRAME);
        }
        let elapsed = self.clock.elapsed();
        let hint = self.hint.map(|(_, at)| at + HINT_TTL);
        let timed = [
            hint,
            self.notice_until,
            self.mode_retry,
            self.auto_explain_at,
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|at| now + at.saturating_sub(elapsed).max(Duration::from_millis(10)));
        [timed, self.statusline_due(now)]
            .into_iter()
            .flatten()
            .min()
    }

    /// What is printed to the normal screen after the UI is gone.
    pub fn epilogue(&self) -> String {
        if self.blocks.is_empty() || self.session_id.is_empty() || self.switched {
            return "\n".to_string();
        }
        // wizard can only reopen the latest session, so it is named as that
        let lead = if self.started_by_wizard() {
            "Resume the most recent session with:"
        } else {
            "Resume this session with:"
        };
        format!(
            "\n\x1b[2m{lead}\x1b[0m\n\x1b[2m{}\x1b[0m\n",
            self.resume_command()
        )
    }

    fn started_by_wizard(&self) -> bool {
        std::env::var_os("WIZARD_BIN").is_some_and(|b| !b.is_empty())
    }

    /// What the user types to come back. Started by `wizard` (it sets WIZARD_BIN),
    /// that is `wizard --resume`, which opens the session just closed, the latest in this
    /// directory. Run on its own, it is this binary with the id.
    pub fn resume_command(&self) -> String {
        if self.started_by_wizard() {
            "wizard --resume".to_string()
        } else {
            format!("wizard-ui-claude --resume {}", self.session_id)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Yes,
    Always,
    /// Allow this once and move wizard to its self-approving mode, Claude's "auto mode".
    Auto,
    No,
    /// Turn a plan down with what the user typed: "Tell Wizard what to change".
    Feedback,
}

/// Where wizard saved the plan under review, relative to the project.
pub fn plan_file_of(req: &PermissionRequest) -> String {
    req.input
        .get("plan_file")
        .and_then(|p| p.as_str())
        .unwrap_or(".wizard/plan.md")
        .to_string()
}

/// The numbered answers a permission prompt offers.
/// Wizard's one question: a finished plan from `exit_plan`.
pub fn is_plan(req: &PermissionRequest) -> bool {
    req.input.get("plan").is_some_and(|p| p.is_string())
}

/// How long after a session opens the footer says `← for agents` (2.1.314 hides it then).
pub const AGENTS_HINT_FOR: Duration = Duration::from_secs(10);

/// "Thought for 3s": whole seconds, and never less than one.
fn thought_secs(took: Duration) -> u64 {
    ((took.as_millis() as u64 + 500) / 1000).max(1)
}

pub fn permission_options(req: &PermissionRequest, auto: bool) -> Vec<(String, Choice)> {
    if is_plan(req) {
        let mut v = Vec::new();
        if auto {
            v.push(("Yes, and use auto mode".to_string(), Choice::Auto));
        }
        v.push(("Yes, manually approve edits".to_string(), Choice::Yes));
        v.push(("Tell Wizard what to change".to_string(), Choice::Feedback));
        return v;
    }
    let mut v = vec![("Yes".to_string(), Choice::Yes)];
    if !req.rule.is_empty() {
        let what = match req.kind {
            ToolKind::Edit => "Yes, and switch to accept edits (auto-approve file edits and common file commands) for this session (shift+tab)".to_string(),
            _ if req.kept.is_empty() => {
                format!("Yes, and don\u{2019}t ask again for: {}", req.rule)
            }
            _ => format!(
                "Yes, and don\u{2019}t ask again for: {} ({})",
                req.rule, req.kept
            ),
        };
        v.push((what, Choice::Always));
    }
    if auto && req.diff.is_none() {
        v.push((
            "Yes, and switch to auto mode \u{b7} auto mode handles these prompts for you"
                .to_string(),
            Choice::Auto,
        ));
    }
    v.push(("No".to_string(), Choice::No));
    v
}

/// `(turn, prompt)` pairs from a wizard session file, for `/rewind <turn>`.
pub fn rewind_markers(path: &Path) -> Vec<(u64, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).ok()?;
            Some((
                v.get("turn")?.as_u64()?,
                v.get("prompt")?.as_str()?.to_string(),
            ))
        })
        .collect()
}

/// Files in `dir` ending in `.{ext}`, by name: (stem, contents).
fn read_dir_sorted(dir: &Path, ext: &str) -> Vec<(String, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<(String, String)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension()? != ext {
                return None;
            }
            let stem = p.file_stem()?.to_string_lossy().into_owned();
            Some((stem, std::fs::read_to_string(&p).ok()?))
        })
        .collect();
    v.sort();
    v
}

/// `key: value` from a markdown file's front matter.
fn front_matter(text: &str, key: &str) -> Option<String> {
    let body = text.strip_prefix("---")?;
    let end = body.find("\n---")?;
    body[..end].lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
    })
}

/// A top-level `key = "value"` from a TOML file.
fn toml_str(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        let v = v.trim();
        (k.trim() == key && v.starts_with('"')).then(|| v.trim_matches('"').to_string())
    })
}

/// What a reply that was cut off ends with.
fn stopped_block() -> Block {
    Block::Output {
        text: "Interrupted · What should Wizard do instead?".into(),
        accent: String::new(),
        dim: false,
        muted: true,
    }
}

/// `◐ medium · /effort`, the notice over the prompt; none for wizard's unnamed default.
pub fn effort_notice_text(effort: &str) -> Option<String> {
    if matches!(effort, "" | "default") {
        return None;
    }
    Some(format!("{} {effort} · /effort", effort_glyph(effort)))
}

/// A prompt the rewind picker lists: anything typed that is not a command, and `/plan`.
fn is_rewind_prompt(text: &str) -> bool {
    !text.starts_with('/') || text.trim() == "/plan"
}

/// The mode the look steps through: the permission mode while permissions are on, wizard's own
/// otherwise.
fn mode_of(cfg: &agent_core::Config) -> String {
    if cfg.permission_modes.is_empty() {
        cfg.mode.clone()
    } else {
        cfg.permission_mode.clone()
    }
}

/// How long shift+tab has to rest on auto mode before the explanation is printed.
const AUTO_EXPLAIN_AFTER: Duration = Duration::from_millis(800);

/// What 2.1.314 prints the first time shift+tab reaches auto mode, in Wizard's own words: what
/// its judge is, and what it is not.
pub const AUTO_MODE_EXPLAINED: &str = "Auto mode lets Wizard handle permission prompts automatically \u{2014} a short model call judges each tool call against your request before it runs. Calls it judges safe are executed, while calls it judges risky are refused and the reason goes back to the model, which may try a different approach. Deny and ask rules and hooks still run first. Ideal for long-running tasks. Every judged call costs one more model request. The judge can be wrong, so it is recommended to only use in isolated environments. Shift+Tab to change mode.";

pub fn effort_glyph(effort: &str) -> &'static str {
    match effort {
        "low" | "minimal" | "none" => "○",
        "high" => "●",
        "xhigh" | "max" => "◉",
        _ => "◐",
    }
}

/// Claude Code's names for commands this look answers itself.
fn claude_extras() -> Vec<SlashCommand> {
    agent_core::commands::extras(&[("config", "", "open the config panel")])
}

/// The other names a command answers to: Claude Code's, unless the menu has a command of that
/// name already.
fn aliases_in(commands: &[SlashCommand], name: &str) -> Vec<&'static str> {
    crate::fuse::aliases_of(name)
        .iter()
        .copied()
        .filter(|a| !commands.iter().any(|c| c.name == *a))
        .collect()
}

/// Commands for what is typed after the slash, ranked the way Claude Code ranks them
/// ([`crate::fuse`]); everything, in the menu's order, when nothing is typed.
pub fn slash_matches(commands: &[SlashCommand], query: &str) -> Vec<usize> {
    if query.is_empty() {
        return (0..commands.len()).collect();
    }
    let aliases: Vec<Vec<&str>> = commands
        .iter()
        .map(|c| aliases_in(commands, &c.name))
        .collect();
    let items: Vec<crate::fuse::Item> = commands
        .iter()
        .zip(&aliases)
        .map(|(c, a)| crate::fuse::Item {
            name: &c.name,
            description: &c.description,
            aliases: a,
        })
        .collect();
    crate::fuse::rank(&items, query)
}

/// The alias of `commands[idx]` the query starts, which the menu writes after its name.
pub fn slash_alias(commands: &[SlashCommand], idx: usize, query: &str) -> Option<String> {
    let c = &commands[idx];
    let aliases = aliases_in(commands, &c.name);
    let item = crate::fuse::Item {
        name: &c.name,
        description: "",
        aliases: &aliases,
    };
    crate::fuse::matched_alias(&item, query)
}

/// Paths for an `@` query: the top level when nothing is typed, otherwise every path that
/// matches, best first.
/// A mention entry that names a subagent: the marker, then name and description joined by a
/// tab.
pub const AGENT: char = '\u{1}';

/// Paths and subagents for an `@` query: the top level and then the agents when nothing is
/// typed, otherwise directories that start with it, up to two agents that match, then the
/// other paths.
pub fn mention_matches(files: &[String], agents: &[(String, String)], query: &str) -> Vec<String> {
    const MAX: usize = 15;
    let agent = |(n, d): &(String, String)| format!("{AGENT}{n}\t{d}");
    if query.is_empty() {
        let mut top: Vec<&String> = files
            .iter()
            .filter(|f| !f.trim_end_matches('/').contains('/'))
            .collect();
        // hidden entries after the rest
        top.sort_by_key(|f| (f.starts_with('.'), !f.ends_with('/'), f.to_lowercase()));
        let mut out: Vec<String> = top.into_iter().cloned().collect();
        out.extend(agents.iter().map(agent));
        out.truncate(MAX);
        return out;
    }
    let q = query.to_lowercase();
    let mut ranked: Vec<(u8, usize, String)> = files
        .iter()
        .filter_map(|f| {
            let low = f.to_lowercase();
            let base = low.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            let rank = if low.starts_with(&q) && f.ends_with('/') {
                0
            } else if low.starts_with(&q) {
                3
            } else if base.starts_with(&q) {
                4
            } else if low.contains(&q) {
                5
            } else {
                return None;
            };
            Some((rank, f.len(), f.clone()))
        })
        .collect();
    // at most two agents between the paths that start with the query and the rest
    let mut found: Vec<(u8, String)> = agents
        .iter()
        .filter_map(|a| {
            let low = a.0.to_lowercase();
            let rank = if low.starts_with(&q) {
                1
            } else if low.contains(&q) {
                2
            } else {
                return None;
            };
            Some((rank, agent(a)))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    ranked.extend(found.into_iter().take(2).map(|(rank, a)| (rank, 0, a)));
    ranked.sort_by_key(|x| (x.0, x.1));
    ranked.into_iter().take(MAX).map(|(_, _, f)| f).collect()
}

/// Files and directories under `cwd`, relative, directories with a trailing slash. Hidden
/// entries are listed but not walked into, as the reference lists `.wizard/`; `.git` and
/// build output are left out.
pub fn list_files(cwd: &Path) -> Vec<String> {
    const LIMIT: usize = 5000;
    let mut out = Vec::new();
    let mut stack = vec![cwd.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == "target" || name == "node_modules" {
                continue;
            }
            let hidden = name.starts_with('.');
            let path = e.path();
            let Ok(rel) = path.strip_prefix(cwd) else {
                continue;
            };
            let rel = rel.to_string_lossy().into_owned();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                out.push(format!("{rel}/"));
                if !hidden {
                    stack.push(path);
                }
            } else {
                out.push(rel);
            }
            if out.len() >= LIMIT {
                return out;
            }
        }
    }
    out
}

/// The editor `v` and ctrl+g open, by its short name.
pub fn editor_name() -> String {
    ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
        .and_then(|v| {
            let cmd = v.split_whitespace().next()?.to_string();
            Some(cmd.rsplit('/').next().unwrap_or(&cmd).to_string())
        })
        .unwrap_or_else(|| "nano".to_string())
}

/// The editor as Claude Code names it in its hints: `Nvim` for nvim, `nano` as it is.
pub fn editor_display() -> String {
    let name = editor_name();
    match name.as_str() {
        "nvim" => "Nvim".into(),
        "vim" => "Vim".into(),
        "emacs" | "emacsclient" => "Emacs".into(),
        "code" => "VS Code".into(),
        "hx" => "Helix".into(),
        _ => name,
    }
}

fn local_hm() -> (u32, u32) {
    // SAFETY: `time` and `localtime_r` only write to the values passed in.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        (tm.tm_hour as u32, tm.tm_min as u32)
    }
}

/// `9:31 PM`; `pad` gives `09:31 PM` as the detailed transcript prints it.
pub fn clock_text((h, m): (u32, u32), pad: bool) -> String {
    let h12 = match h % 12 {
        0 => 12,
        x => x,
    };
    let ap = if h < 12 { "AM" } else { "PM" };
    if pad {
        format!("{h12:02}:{m:02} {ap}")
    } else {
        format!("{h12}:{m:02} {ap}")
    }
}

/// Start the chosen backend and forward its events into `msg_tx`. Returns the request sender
/// and the forwarding task, which ends when the backend does.
pub fn spawn_backend(
    opts: &AppOpts,
    msg_tx: UnboundedSender<Msg>,
) -> Result<(UnboundedSender<Request>, tokio::task::JoinHandle<()>)> {
    let cwd = opts.cwd.clone();
    let resume = opts.resume.clone();
    let handle = match &opts.backend {
        BackendKind::Mock => agent_core::mock::MockBackend::spawn(cwd, resume)?,
        BackendKind::Replay(path) => crate::replay::spawn(path)?,
        BackendKind::Wizard => backend_wizard::WizardBackend::spawn_with(cwd, resume, true)?,
    };
    Ok(handle.forward(msg_tx, Msg::Backend))
}

fn draw_frame(terminal: &mut Terminal, app: &mut App) -> Result<()> {
    let before = app.link_spots.clone();
    let frame = |terminal: &mut Terminal, app: &mut App| -> std::io::Result<()> {
        terminal.draw(|f| {
            let area = f.area();
            app.size = (area.width, area.height);
            crate::ui::draw(f.buffer_mut(), app);
            if app.truecolor {
                crate::truecolor::paint(f.buffer_mut(), app.opts.light);
            }
            app.link_pass.scan(f.buffer_mut());
            // no terminal cursor is set: ui::draw paints the inverse cell Claude Code uses
        })?;
        Ok(())
    };
    frame(terminal, app)?;
    // a link drawn last frame and gone now leaves its attribute on cells the diff does not
    // rewrite: the whole screen goes again
    if before.iter().any(|s| !app.link_spots.contains(s)) {
        terminal.clear()?;
        app.link_pass.forget();
        frame(terminal, app)?;
    }
    if !app.link_spots.is_empty() {
        use crossterm::cursor::{MoveTo, RestorePosition, SavePosition};
        use crossterm::style::{Print, ResetColor, SetForegroundColor};
        let mut out = std::io::stdout();
        let _ = crossterm::queue!(out, SavePosition);
        for (x, y, text, url, color) in &app.link_spots {
            let _ = crossterm::queue!(out, MoveTo(*x, *y), Print(format!("\x1b]8;;{url}\x1b\\")));
            match crate::truecolor::map_if(app.truecolor, *color, app.opts.light) {
                ratatui::style::Color::Indexed(n) => {
                    let _ = crossterm::queue!(
                        out,
                        SetForegroundColor(crossterm::style::Color::AnsiValue(n))
                    );
                }
                ratatui::style::Color::Rgb(r, g, b) => {
                    let _ = crossterm::queue!(
                        out,
                        SetForegroundColor(crossterm::style::Color::Rgb { r, g, b })
                    );
                }
                _ => {}
            }
            let _ = crossterm::queue!(out, Print(text), ResetColor, Print("\x1b]8;;\x1b\\"));
        }
        let _ = crossterm::queue!(out, RestorePosition);
        let _ = std::io::Write::flush(&mut out);
    }
    app.link_pass.write(&mut std::io::stdout())?;
    Ok(())
}

/// Run until the app quits or the terminal closes.
pub async fn run(
    app: &mut App,
    terminal: &mut Terminal,
    guard: &mut TermGuard,
    msg_rx: UnboundedReceiver<Msg>,
) -> Result<()> {
    use futures_util::FutureExt;
    let input = tuikit::input::Input::spawn()?;
    let input_ctl = input.control();
    let mut pump = EventPump::<Msg>::spawn_raw(input, Duration::ZERO, msg_rx);
    loop {
        if app.repaint {
            app.repaint = false;
            terminal.clear()?;
            app.link_pass.forget();
            app.dirty = true;
        }
        if app.dirty {
            app.dirty = false;
            draw_frame(terminal, app)?;
        }
        if app.quit {
            break;
        }
        let first = match app.next_wake(Instant::now()) {
            Some(d) => tokio::select! {
                e = pump.next() => e,
                _ = tokio::time::sleep_until(d.into()) => Some(TermEvent::Tick),
            },
            None => pump.next().await,
        };
        let Some(first) = first else { break };
        handle(app, first);
        while !app.quit {
            match pump.next().now_or_never() {
                Some(Some(e)) => handle(app, e),
                Some(None) => app.quit = true,
                None => break,
            }
        }
        if std::mem::take(&mut app.suspend) {
            guard.suspend();
            // SAFETY: raising a signal on our own process.
            unsafe {
                libc::raise(libc::SIGTSTP);
            }
            let _ = guard.resume();
            app.repaint = true;
        }
        if std::mem::take(&mut app.view_request) {
            let w = app.size.0 as usize;
            let text: Vec<String> = crate::ui::transcript::rows(app, w, true)
                .iter()
                .map(|r| r.text().trim_end().to_string())
                .collect();
            let cwd = app.opts.cwd.clone();
            let _ = tuikit::input::external_editor(
                guard,
                &input_ctl,
                &cwd,
                "claudew-transcript",
                &text.join("\n"),
                Some("nano"),
            );
            app.repaint = true;
        }
        if std::mem::take(&mut app.plan_edit_request) {
            let plan = match &app.dialog {
                Some(Dialog::Permission { req, .. }) => req
                    .input
                    .get("plan")
                    .and_then(|p| p.as_str())
                    .map(str::to_string),
                _ => None,
            };
            let file = match &app.dialog {
                Some(Dialog::Permission { req, .. }) => plan_file_of(req),
                _ => String::new(),
            };
            if let Some(plan) = plan {
                let cwd = app.opts.cwd.clone();
                let out = tuikit::input::external_editor(
                    guard,
                    &input_ctl,
                    &cwd,
                    "claudew-plan",
                    &plan,
                    Some("nano"),
                );
                match out {
                    tuikit::input::EditorOutcome::Edited(t) if t != plan => {
                        let t = t.trim_end_matches('\n').to_string();
                        let _ = std::fs::write(app.opts.cwd.join(&file), format!("{t}\n"));
                        app.set_plan_text(t);
                    }
                    tuikit::input::EditorOutcome::Edited(_) => {}
                    tuikit::input::EditorOutcome::NoEditor => {
                        app.notice = Some("set $EDITOR to edit the plan in it".into())
                    }
                    tuikit::input::EditorOutcome::Failed(e) => app.notice = Some(e),
                }
                app.repaint = true;
            }
        }
        if std::mem::take(&mut app.edit_request) {
            let text = app.editor.text().to_string();
            let cwd = app.opts.cwd.clone();
            let out = tuikit::input::external_editor(
                guard,
                &input_ctl,
                &cwd,
                "claudew",
                &text,
                Some("nano"),
            );
            match out {
                tuikit::input::EditorOutcome::Edited(t) => {
                    app.editor.set_text(t.trim_end_matches('\n'));
                    app.refresh_menu();
                }
                tuikit::input::EditorOutcome::NoEditor => {
                    app.notice = Some("set $EDITOR to edit the prompt in it".into())
                }
                tuikit::input::EditorOutcome::Failed(e) => app.notice = Some(e),
            }
            app.repaint = true;
        }
    }
    Ok(())
}

fn handle(app: &mut App, ev: TermEvent<Msg>) {
    match ev {
        TermEvent::Key(k) => app.on_key(k),
        TermEvent::Mouse(m) => {
            if let Some(text) = app.on_mouse(m) {
                tuikit::selection::copy(&text);
            }
        }
        TermEvent::Paste(s) => app.on_paste(&s),
        TermEvent::Resize(w, h) => app.on_resize(w, h),
        TermEvent::FocusGained => app.repaint = true,
        TermEvent::FocusLost | TermEvent::ColorScheme(_) | TermEvent::Tick => {}
        TermEvent::Msg(m) => app.update(m),
    }
    app.on_tick();
}

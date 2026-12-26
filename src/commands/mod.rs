//! Slash commands: the one built-in table every surface reads, the one
//! dispatcher every surface runs them through, plus custom commands and
//! `@file` references.
//!
//! [`COMMANDS`] is the single source of truth for what a *built-in* command is
//! called, what it does, and (through [`CommandSpec::tui`] / [`CommandSpec::gui`]
//! / [`CommandSpec::gateway`]) how each [`Surface`] executes it. The TUI
//! completes and dispatches from it, the GUI derives `GET /api/commands` from
//! it, and the Telegram gateway answers a chat out of it. A second
//! hand-kept list on any surface is how the surfaces drift, so there is only
//! this one.
//!
//! A *plugin* command is the same thing minus the compile step: a
//! [`PluginCommand`] in the runtime registry ([`plugin`]), carrying its own
//! description, argument hint, per-surface availability and handler. The two
//! are merged by [`listing`], which is what every surface completes, helps and
//! advertises from, and [`SlashCommand::Plugin`] is how one reaches the one
//! dispatcher. The table stays the source of truth for the built-ins and the
//! registry is the source of truth for the rest; nothing consults a third list.
//!
//! What each command *does* lives in [`surface`], not on the surfaces: one
//! [`dispatch`](surface::dispatch) owns every match arm and every line of prose,
//! and a surface supplies the verbs it needs through
//! [`CommandSurface`](surface::CommandSurface). A command that genuinely cannot
//! work somewhere says so in the table ([`Execution::Unavailable`]) and is
//! refused by name; it is never a missing match arm.
//!
//! Custom commands are markdown files in `~/.wizard/commands/` and
//! `<project>/.wizard/commands/` (project files shadow global ones on a name
//! collision). The file stem is the command name; an optional `---`-fenced
//! frontmatter block (the same convention as skills) may carry a
//! `description` shown in the TUI suggestion popup. The body is a prompt
//! template: `$ARGUMENTS` expands to everything typed after the command name
//! and `$1`..`$9` to the whitespace-split positional arguments (missing
//! positions expand to the empty string).
//!
//! `@path` tokens in user input expand to the referenced file's contents in a
//! fenced code block. Both the TUI (`App::submit`) and headless `-p` runs go
//! through the same [`preprocess`] pipeline, so a prompt behaves identically
//! on every surface.

use crate::platform::paths::Resolve as _;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

use crate::agent::RewindWhat;
use crate::claude::import::ImportSelection;
use crate::config::{Config, Mode, ProviderConfig, ProviderKind, ReasoningEffort, UltraConfig};

pub mod claude;
mod cloud;
pub mod doctor;
mod loop_cmd;
mod misc;
pub mod plugin;
mod session_cmds;
pub use session_cmds::stop as stop_background_session;
pub mod surface;
mod views;

pub use plugin::{CommandFuture, CommandHandler, PluginCommand};
pub use surface::Surface;

/* ---------------------------------------------------------------------- */
/* Built-in slash commands                                                */
/* ---------------------------------------------------------------------- */

/// Parsed `/slash` command (see the README table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Clear,
    /// `/model [tag]` — show current model, or switch to `tag`.
    Model(Option<String>),
    /// `/mode [genie|sovereign]`, show or switch mode.
    Mode(Option<Mode>),
    /// `/effort [low|medium|high|xhigh|default]`, set the reasoning effort sent to
    /// models that support it. `None` opens the picker; `Some(None)` clears
    /// back to the provider default; `Some(Some(e))` sets the level.
    Effort(Option<Option<ReasoningEffort>>),
    /// `/evolve [--deep] <description>`.
    Evolve {
        deep: bool,
        description: String,
    },
    /// Reload skills, scripted tools, and MCP servers without restart.
    Reload,
    /// Toggle plan mode (also Shift+Tab): read-only investigation until a
    /// plan is approved via `exit_plan`.
    Plan,
    /// Toggle omakase (chef's-choice) mode: plan mode where the agent decides
    /// the approach itself and auto-approves its own plan, no interview, no
    /// review gate.
    Omakase,
    /// `/rewind [turn [what]]`: go back to before a turn, as far as `what` says
    /// (the files, the conversation, both, or a summary of what follows).
    /// `None` opens the turn picker.
    Rewind(Option<(u64, RewindWhat)>),
    /// `/resume [id]` — reopen a past session and continue it. `None` opens
    /// the session picker; `Some` resumes that session id directly.
    Resume(Option<String>),
    /// `/resume-claude [id]`, take a conversation out of Claude Code's own
    /// history and continue it here. `None` opens the picker; `Some` is a
    /// Claude Code session id, or a unique prefix of one.
    ///
    /// Separate from [`SlashCommand::Resume`] rather than a flag on it,
    /// because opening one of these rows is a different act: a `/resume` row
    /// reopens a file Wizard owns, and this one reads another program's live
    /// state and writes a **new** Wizard session from it. Two gestures, two
    /// commands. `~/.claude` is only ever read — see [`crate::claude::session`].
    ResumeClaude(Option<String>),
    /// `/compact`, summarize older history into a progress note now, instead
    /// of waiting for the automatic threshold.
    Compact,
    /// `/agents`, open the subagent roster picker (browse the available
    /// subagents and what each does; Enter pre-fills a delegation request).
    Agents,
    /// Toggle the git diff sidebar.
    Diff,
    /// Toggle the compact todo band above the composer.
    Todos,
    /// Toggle the machine-wide session manager: every live Wizard session on
    /// the machine, grouped by state.
    Dashboard,
    /// Show session token usage (and cost when rates are configured).
    Cost,
    /// `/usage`: plan limits for each signed-in subscription (xAI, ChatGPT).
    Usage,
    /// `/computer`: whether computer use is set up, what this system is, and
    /// how to set it up.
    Computer,
    /// `/memory [read|forget <name>]`, inspect and manage the saved project
    /// memories the agent writes with the `memory` tool.
    Memory(MemoryAction),
    /// `/turing`, preference log of the user's judgments.
    Turing(TuringAction),
    /// Run the environment diagnostics (same checks as `wizard doctor`).
    Doctor,
    /// Show the session status: model, provider, mode, session id, usage,
    /// todo progress, background tasks, plan mode.
    Status,
    /// `/bashes` — list background tasks (`execute` with
    /// `run_in_background`), running and finished, with id/status/command.
    Bashes,
    /// `/btw <question>`, one-shot side question against the current
    /// conversation context. The exchange is *not* appended to history or
    /// the session file (token-cheap asides mid-task).
    Btw(String),
    /// `/fork <task>`, spawn a background side quest that inherits the full
    /// conversation context (history, tools, system prompt). Runs in parallel
    /// with the main session; its report is injected into history when done.
    Fork(String),
    /// `/goal [text]` — show the standing mission goal, or set it. `None`
    /// shows the current goal; `Some` sets it (drives sovereign/continuous
    /// mode), persisting to `<project_root>/.wizard/mission.toml`.
    Goal(Option<String>),
    /// `/goal clear`, stop any goal loop and drop the standing goal.
    GoalClear,
    /// `/goal resume`, pick the standing goal's loop back up, keeping its
    /// clock and its round count.
    GoalResume,
    /// `/publish [branch]`, fork Wizard and get a one-line installer.
    Publish {
        branch: Option<String>,
    },
    /// `/fusion [config]`: toggle a council of *providers* (a panel debates,
    /// then a synthesizer answers), or open the panel configurator.
    Fusion(FusionAction),
    /// `/ultra [config]`: toggle a council of *lenses* (N read-only subagents
    /// draft the turn, a judge compares the drafts, and the main agent executes
    /// from the verdict), or open the roster editor.
    ///
    /// The two are the same primitive with different candidate sources (see
    /// [`crate::agent::ultra`]), so they stack: with both on, the lenses are
    /// dealt across the fusion panel's providers rather than each candidate
    /// re-running the whole panel.
    Ultra(UltraAction),
    /// `/provider ...`, add, remove, or switch LLM providers.
    Provider(ProviderAction),
    /// `/server ...`, status / start / stop the local llama-server.
    Server(ServerAction),
    /// `/login xai|chatgpt [force]`: OAuth sign-in for providers that
    /// support it. `force` replaces a session already on disk. Every other
    /// `/login` form parses to [`ProviderAction::Connect`].
    Login {
        provider: String,
        force: bool,
    },
    /// `/settings`, open the in-app settings menu (a reusable picker).
    Settings,
    /// `/vim`, toggle modal (vim-style) editing of the input composer.
    Vim,
    /// `/ui [name]`: list the available interfaces (`wizard`, `codex`, `grok`,
    /// `opencode`, `pi`, `claude`), or wear one. `None` lists; `Some` switches. A full
    /// look restarts into `wizard-ui-*` (`wizard-tui` for `wizard`); `codex` stays in this
    /// process when its binary is not installed.
    ///
    /// Separate from `Self::Theme` because they are separate settings: a
    /// skin is the shape of the chrome, a theme is its palette, and wanting
    /// Codex's layout in `ember`'s colors is a reasonable thing to want.
    Ui(Option<String>),
    /// `/view [compact|full]`: how much of the transcript the TUI draws.
    /// `Some(true)` is compact, `Some(false)` full, `None` flips it.
    ///
    /// Not `/compact`, which summarises the model's context and is a different
    /// thing entirely: one changes what the model reads, this one only what
    /// the screen shows.
    View(Option<bool>),
    /// Import the selected artifacts from Claude Code (`~/.claude/`). Not a
    /// typed command; dispatched from the `/settings` import picker, which is
    /// why it carries the [`ImportSelection`].
    ImportClaude(ImportSelection),
    /// `/plugins [terms|list|install <spec>|remove <name>]`, install Pi
    /// packages as Wizard plugins (beta), for Pi, or for both.
    Plugins(PluginsAction),
    Quit,
    /// A Claude Code command with a Rust body in [`claude::run`]: its name and
    /// the rest of the line. See [`claude::COMPAT`].
    Compat {
        name: String,
        args: String,
    },
    /// A command a plugin registered at runtime: the name it registered under
    /// and the rest of the typed line, verbatim.
    ///
    /// The one open variant, and the reason the other thirty-odd could stay
    /// closed. A built-in variant carries *parsed* arguments because the one
    /// dispatcher owns what they mean; a plugin's arguments mean whatever the
    /// plugin says, so the raw tail is the only honest thing to carry. The
    /// [`PluginCommand`] itself is deliberately not in here, it holds an
    /// `Arc<dyn CommandHandler>`, which is neither `PartialEq` nor `Debug`, and
    /// `SlashCommand` being both is what a dozen tests are written against. It
    /// is looked up at dispatch instead, which also means a command whose
    /// plugin unloaded between the keystroke and the dispatch is refused rather
    /// than run.
    Plugin {
        name: String,
        args: String,
    },
}

/// What a `/fusion` subcommand does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FusionAction {
    /// `/fusion` (no args): toggle the provider council on/off.
    Toggle,
    /// `/fusion config`, open the panel/synthesizer configurator.
    Config,
}

/// What an `/ultra` subcommand does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UltraAction {
    /// `/ultra` (no args): toggle the lens council on/off.
    Toggle,
    /// `/ultra config`, open the lens/judge roster editor.
    Config,
    /// Save the roster chosen at that editor. Not a typed command: the picker
    /// emits it on Enter, which is why it carries the whole [`UltraConfig`]
    /// rather than a name. Every field of it is `Eq`, so `SlashCommand` stays
    /// `Eq`.
    Apply(UltraConfig),
}

/// What a `/provider` subcommand does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderAction {
    /// `/provider` (no args), open the interactive two-level picker (switch
    /// providers, or add a new one).
    Menu,
    /// `/provider list`, show configured providers.
    List,
    /// `/provider use <name>`, switch the active provider.
    Use(String),
    /// `/provider add <what> [key] [model]`: a name from the key list,
    /// `ollama`, `claude-code`, `cursor`, or a base URL, resolved by
    /// [`crate::config::providers::plan_add`]. Bare `/provider add` has an
    /// empty `what`.
    Connect { what: String, args: Vec<String> },
    /// `/provider add <name> <kind> <base_url> <model> [API_KEY_ENV]`, every
    /// field spelled out.
    Add {
        name: String,
        kind: ProviderKind,
        base_url: String,
        model: String,
        api_key_env: Option<String>,
    },
    /// `/provider remove <name>`.
    Remove(String),
}

/// What a `/plugins` subcommand does. Each one is the terminal spelling of a
/// `wizard plugins` verb, and runs the same code ([`crate::ext::pi`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginsAction {
    /// `/plugins [terms]`, search the Pi gallery and pick one to install.
    Browse(String),
    /// `/plugins list`, what is installed for Wizard; pick one to remove.
    List,
    /// `/plugins install <spec> [--for wizard|pi|both]`.
    Install {
        spec: String,
        target: crate::ext::pi::Target,
    },
    /// `/plugins remove <name> [--for wizard|pi|both]`.
    Remove {
        name: String,
        target: crate::ext::pi::Target,
    },
}

/// Parse the arguments to `/plugins` (everything after the command word).
fn parse_plugins(args: &[&str]) -> Result<SlashCommand, String> {
    use crate::ext::pi::Target;
    let target = |rest: &[&str]| -> Result<Target, String> {
        let value = match rest {
            [] => return Ok(Target::Wizard),
            ["--for", value] => *value,
            [flag] if flag.starts_with("--for=") => &flag["--for=".len()..],
            _ => return Err("usage: --for wizard|pi|both".to_string()),
        };
        match value {
            "wizard" => Ok(Target::Wizard),
            "pi" => Ok(Target::Pi),
            "both" => Ok(Target::Both),
            other => Err(format!("unknown target '{other}' (wizard|pi|both)")),
        }
    };
    let action = match args {
        [] => PluginsAction::Browse(String::new()),
        ["list"] => PluginsAction::List,
        ["install", spec, rest @ ..] => PluginsAction::Install {
            spec: (*spec).to_string(),
            target: target(rest)?,
        },
        ["install"] => return Err("usage: /plugins install <spec> [--for wizard|pi|both]".into()),
        ["remove", name, rest @ ..] => PluginsAction::Remove {
            name: (*name).to_string(),
            target: target(rest)?,
        },
        ["remove"] => return Err("usage: /plugins remove <name> [--for wizard|pi|both]".into()),
        ["search", terms @ ..] => PluginsAction::Browse(terms.join(" ")),
        terms => PluginsAction::Browse(terms.join(" ")),
    };
    Ok(SlashCommand::Plugins(action))
}

/// Parse the arguments to `/provider` (everything after the command word).
fn parse_provider(args: &[&str]) -> Result<SlashCommand, String> {
    let action = match args.first().copied() {
        None => ProviderAction::Menu,
        Some("list") => ProviderAction::List,
        Some("use") => match args.get(1) {
            Some(name) => ProviderAction::Use((*name).to_string()),
            None => return Err("usage: /provider use <name>".to_string()),
        },
        // Up to three words after `add` is the short form; five or more
        // is the long one, which no short form can be.
        Some("add") if args.len() < 5 => ProviderAction::Connect {
            what: args.get(1).copied().unwrap_or_default().to_string(),
            args: args.iter().skip(2).map(|arg| arg.to_string()).collect(),
        },
        Some("add") => {
            // Validated against what is registered rather than against a
            // second copy of the same list.
            let kind = ProviderKind::new(args[2]);
            if crate::llm::registry::installed(&kind).is_none() {
                return Err(crate::llm::registry::unknown(&kind).to_string());
            }
            ProviderAction::Add {
                name: args[1].to_string(),
                kind,
                base_url: args[3].to_string(),
                model: args[4].to_string(),
                api_key_env: args.get(5).map(|s| s.to_string()),
            }
        }
        Some("remove") => match args.get(1) {
            Some(name) => ProviderAction::Remove((*name).to_string()),
            None => return Err("usage: /provider remove <name>".to_string()),
        },
        Some(other) => {
            return Err(format!(
                "unknown /provider subcommand '{other}' (list|use|add|remove)"
            ));
        }
    };
    Ok(SlashCommand::Provider(action))
}

/// What a `/memory` subcommand does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryAction {
    /// `/memory` (no args), list the saved memories: name, type, description.
    List,
    /// `/memory read <name>`, show one memory's content.
    Read(String),
    /// `/memory forget <name>`, delete one memory.
    Forget(String),
}

/// What a `/turing` subcommand does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuringAction {
    /// `/turing` (no args), counts and open questions.
    Status,
    /// `/turing compile [task]`, short slice ranked for the task.
    Compile(String),
    /// `/turing question`, existing open question, if any.
    Question,
    /// `/turing answer <id> <text>`, record the user's answer.
    Answer { id: String, text: String },
    /// `/turing veto <target> --why <reason>`.
    Veto {
        target: String,
        why: String,
        excerpt: Option<String>,
    },
    /// `/turing endorse <target>`.
    Endorse { target: String },
    /// Tool-only: record an A/B choice. Slash does not parse this.
    Pair {
        a: String,
        b: String,
        winner: String,
        why: String,
    },
    /// Tool-only: record an attractor skeleton. Slash does not parse this.
    Attractor {
        skeleton: String,
        note: Option<String>,
    },
}

/// Parse the arguments to `/turing` (everything after the command word).
fn parse_turing(args: &[&str]) -> Result<SlashCommand, String> {
    let action = match args.first().copied() {
        None | Some("status") => TuringAction::Status,
        Some("compile") => TuringAction::Compile(args[1..].join(" ")),
        Some("question") => TuringAction::Question,
        Some("answer") => {
            if args.len() < 3 {
                return Err("usage: /turing answer <id> <text>".to_string());
            }
            TuringAction::Answer {
                id: args[1].to_string(),
                text: args[2..].join(" "),
            }
        }
        Some("veto") => return parse_turing_veto(&args[1..]),
        Some("endorse") => {
            let target = args[1..].join(" ");
            if target.is_empty() {
                return Err("usage: /turing endorse <target>".to_string());
            }
            TuringAction::Endorse { target }
        }
        Some(other) => {
            return Err(format!(
                "unknown /turing subcommand '{other}' (compile|question|answer|veto|endorse|status)"
            ));
        }
    };
    Ok(SlashCommand::Turing(action))
}

fn parse_turing_veto(rest: &[&str]) -> Result<SlashCommand, String> {
    let usage = "usage: /turing veto <target> --why <reason>";
    let Some(why_at) = rest.iter().position(|token| *token == "--why") else {
        return Err(usage.to_string());
    };
    let target = rest[..why_at].join(" ");
    let why = rest[why_at + 1..].join(" ");
    if target.is_empty() || why.is_empty() {
        return Err(usage.to_string());
    }
    Ok(SlashCommand::Turing(TuringAction::Veto {
        target,
        why,
        excerpt: None,
    }))
}

/// Parse the arguments to `/memory` (everything after the command word).
fn parse_memory(args: &[&str]) -> Result<SlashCommand, String> {
    let action = match args.first().copied() {
        None => MemoryAction::List,
        Some("read") => match args.get(1) {
            Some(name) => MemoryAction::Read((*name).to_string()),
            None => return Err("usage: /memory read <name>".to_string()),
        },
        Some("forget") => match args.get(1) {
            Some(name) => MemoryAction::Forget((*name).to_string()),
            None => return Err("usage: /memory forget <name>".to_string()),
        },
        Some(other) => {
            return Err(format!(
                "unknown /memory subcommand '{other}' — use /memory, /memory read <name>, or /memory forget <name>"
            ));
        }
    };
    Ok(SlashCommand::Memory(action))
}

/// What a `/server` subcommand does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAction {
    /// `/server` / `/server status`, health of the local llama-server.
    Status,
    /// `/server start`, start llama-server for the active provider.
    Start,
    /// `/server stop`, stop the llama-server Wizard started.
    Stop,
}

/// Parse the arguments to `/server` (everything after the command word).
fn parse_server(args: &[&str]) -> Result<SlashCommand, String> {
    let action = match args.first().copied() {
        None | Some("status") => ServerAction::Status,
        Some("start") => ServerAction::Start,
        Some("stop") => ServerAction::Stop,
        Some(other) => {
            return Err(format!(
                "unknown /server subcommand '{other}' (status|start|stop)"
            ));
        }
    };
    Ok(SlashCommand::Server(action))
}

/// `/provider two`, for a configured `two`, is `/provider use two`.
pub fn short_provider<'a>(line: &'a str, providers: &[ProviderConfig]) -> Cow<'a, str> {
    let mut words = line.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("/provider" | "/providers"), Some(name), None)
            if !matches!(name, "list" | "use" | "add" | "remove")
                && providers.iter().any(|p| p.name == name) =>
        {
            format!("/provider use {name}").into()
        }
        _ => line.into(),
    }
}

impl SlashCommand {
    /// Parse a `/...` input line. `None` when `input` is not a slash
    /// command; `Some(Err(msg))` for an unknown command or bad arguments.
    pub fn parse(input: &str) -> Option<Result<Self, String>> {
        // Claude Code's names for commands Wizard has: `/reset` is `/clear`.
        if let Some(rewritten) = claude::rewrite_alias(input) {
            return Self::parse(&rewritten);
        }
        let input = input.trim();
        let rest = input.strip_prefix('/')?;
        let mut parts = rest.split_whitespace();
        let command = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        if let Some(var) = claude::disabled_by(command, &|name| std::env::var(name).ok()) {
            return Some(Err(format!("/{command} is turned off by {var}")));
        }

        let parsed = match command {
            "help" => Ok(Self::Help),
            "clear" => Ok(Self::Clear),
            "model" => Ok(Self::Model(args.first().map(|s| s.to_string()))),
            "mode" => match args.first() {
                None => Ok(Self::Mode(None)),
                Some(name) => Mode::parse(name)
                    .map(|mode| Self::Mode(Some(mode)))
                    .ok_or_else(|| format!("unknown mode '{name}' (genie|sovereign|chat)")),
            },
            "genie" => Ok(Self::Mode(Some(Mode::Genie))),
            "sovereign" => Ok(Self::Mode(Some(Mode::Sovereign))),
            "chat" => Ok(Self::Mode(Some(Mode::Chat))),
            "effort" => match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                None => Ok(Self::Effort(None)),
                Some("low") => Ok(Self::Effort(Some(Some(ReasoningEffort::Low)))),
                Some("medium") | Some("med") => {
                    Ok(Self::Effort(Some(Some(ReasoningEffort::Medium))))
                }
                Some("high") => Ok(Self::Effort(Some(Some(ReasoningEffort::High)))),
                Some("xhigh") => Ok(Self::Effort(Some(Some(ReasoningEffort::Xhigh)))),
                Some("default") | Some("off") | Some("none") => Ok(Self::Effort(Some(None))),
                Some(other) => Err(format!(
                    "unknown effort '{other}' (low|medium|high|xhigh|default)"
                )),
            },
            "evolve" => {
                let deep = args.first() == Some(&"--deep");
                let description = if deep { &args[1..] } else { &args[..] }.join(" ");
                if description.is_empty() {
                    Err("usage: /evolve [--deep] <what to add>".to_string())
                } else {
                    Ok(Self::Evolve { deep, description })
                }
            }
            "reload" => Ok(Self::Reload),
            "plan" => Ok(Self::Plan),
            "omakase" => Ok(Self::Omakase),
            "rewind" => {
                const USAGE: &str = "usage: /rewind [turn [code|conversation|both|summary]]";
                let what = match args.get(1) {
                    None => Some(RewindWhat::Both),
                    Some(word) => RewindWhat::parse(word),
                };
                match (args.first(), what) {
                    (None, _) => Ok(Self::Rewind(None)),
                    (Some(arg), Some(what)) => arg
                        .parse::<u64>()
                        .map(|turn| Self::Rewind(Some((turn, what))))
                        .map_err(|_| USAGE.to_string()),
                    (Some(_), None) => Err(USAGE.to_string()),
                }
            }
            "resume" => Ok(Self::Resume(args.first().map(|s| s.to_string()))),
            "resume-claude" => Ok(Self::ResumeClaude(args.first().map(|s| s.to_string()))),
            "compact" => Ok(Self::Compact),
            "agents" => Ok(Self::Agents),
            "diff" => Ok(Self::Diff),
            "todos" => Ok(Self::Todos),
            "dashboard" => Ok(Self::Dashboard),
            "cost" => Ok(Self::Cost),
            "usage" => Ok(Self::Usage),
            "computer" => Ok(Self::Computer),
            "memory" => parse_memory(&args),
            "turing" => parse_turing(&args),
            "doctor" => Ok(Self::Doctor),
            "status" => Ok(Self::Status),
            "bashes" => Ok(Self::Bashes),
            "btw" => {
                // Keep the question intact (spaces, punctuation) rather than
                // rejoining whitespace-split tokens, the whole rest of the
                // line is the question.
                let rest = input.trim().strip_prefix('/').unwrap_or(input).trim_start();
                let question = rest
                    .strip_prefix("btw")
                    .unwrap_or("")
                    .trim_start()
                    .to_string();
                if question.is_empty() {
                    Err("usage: /btw <question>".to_string())
                } else {
                    Ok(Self::Btw(question))
                }
            }
            "fork" => {
                // Same whole-rest-of-line rule as `/btw`: the side-quest brief
                // keeps its spaces and punctuation.
                let rest = input.trim().strip_prefix('/').unwrap_or(input).trim_start();
                let task = rest
                    .strip_prefix("fork")
                    .unwrap_or("")
                    .trim_start()
                    .to_string();
                if task.is_empty() {
                    // Claude Code's `/fork` is `/branch`: no task, no side
                    // quest, so copy the conversation instead.
                    Ok(Self::compat("branch", ""))
                } else {
                    Ok(Self::Fork(task))
                }
            }
            "goal" => {
                let text = args.join(" ");
                if text.is_empty() {
                    Ok(Self::Goal(None))
                } else if text.eq_ignore_ascii_case("clear") {
                    Ok(Self::GoalClear)
                } else if text.eq_ignore_ascii_case("resume") {
                    Ok(Self::GoalResume)
                } else {
                    Ok(Self::Goal(Some(text)))
                }
            }
            "publish" => Ok(Self::Publish {
                branch: args.first().map(|s| s.to_string()),
            }),
            "provider" | "providers" => parse_provider(&args),
            "fusion" => match args.first().copied() {
                None => Ok(Self::Fusion(FusionAction::Toggle)),
                Some("config") => Ok(Self::Fusion(FusionAction::Config)),
                Some(other) => Err(format!(
                    "unknown /fusion subcommand '{other}' — use /fusion or /fusion config"
                )),
            },
            "ultra" => match args.first().copied() {
                None => Ok(Self::Ultra(UltraAction::Toggle)),
                Some("config") => Ok(Self::Ultra(UltraAction::Config)),
                Some(other) => Err(format!(
                    "unknown /ultra subcommand '{other}' — use /ultra or /ultra config"
                )),
            },
            "server" => parse_server(&args),
            // `/login` is the name people reach for to add a provider: bare it
            // opens the add list, `/login <what> [key] [model]` is
            // `/provider add`. Only `/login xai` and `/login chatgpt` stay
            // the OAuth sign-in.
            "login" => match args.as_slice() {
                [who @ ("xai" | "chatgpt")] => Ok(Self::Login {
                    provider: (*who).to_string(),
                    force: false,
                }),
                [who @ ("xai" | "chatgpt"), "force"] => Ok(Self::Login {
                    provider: (*who).to_string(),
                    force: true,
                }),
                [what, rest @ ..] => Ok(Self::Provider(ProviderAction::Connect {
                    what: (*what).to_string(),
                    args: rest.iter().map(|a| (*a).to_string()).collect(),
                })),
                [] => Ok(Self::Provider(ProviderAction::Connect {
                    what: String::new(),
                    args: Vec::new(),
                })),
            },
            name if claude::is_compat(name) => Ok(Self::compat(
                name,
                rest.strip_prefix(name).unwrap_or_default().trim(),
            )),
            "plugins" => parse_plugins(&args),
            "settings" | "setup" => Ok(Self::Settings),
            "vim" => Ok(Self::Vim),
            // Joined so `/ui grok build` is the same request as `/ui grok`:
            // people type the product name, not the key.
            "ui" => Ok(Self::Ui((!args.is_empty()).then(|| args.join(" ")))),
            "view" => match args.as_slice() {
                [] => Ok(Self::View(None)),
                ["compact"] => Ok(Self::View(Some(true))),
                ["full"] => Ok(Self::View(Some(false))),
                _ => Err("usage: /view [compact|full]".to_string()),
            },
            "quit" | "q" | "exit" => Ok(Self::Quit),
            // Not a built-in word. Ask the runtime registry before giving up,
            // so a plugin command is resolved by the same parser every surface
            // already calls rather than by a second lookup each surface would
            // have to remember to do. The built-in arms are matched first and
            // the registry refuses their names ([`plugin::install`]), so this
            // can never shadow one.
            other => match plugin::get(other) {
                Some(_) => Ok(Self::Plugin {
                    name: other.to_string(),
                    // The whole rest of the line, spaces and punctuation
                    // intact: a plugin's argument grammar is its own.
                    args: rest
                        .strip_prefix(other)
                        .unwrap_or_default()
                        .trim_start()
                        .to_string(),
                }),
                None => Err(format!("unknown command '/{other}' — try /help")),
            },
        };
        Some(parsed)
    }

    /// Whether the agent may invoke this command itself (via the `run_command`
    /// tool), and if not, the reason to report back to the model.
    ///
    /// Allowed: read-only status/info commands and state changes the agent can
    /// sensibly apply to its own session (effort, model, mode, goal, planning
    /// modes, reload, compact, and the UI toggles). Refused: commands that need
    /// a human at an interactive picker (the no-argument forms), that end or
    /// rewind the session, or that reach outside it to set up providers.
    pub fn agent_runnable(&self) -> Result<(), String> {
        use SlashCommand::*;
        match self {
            // State the agent can set on itself, plus read-only info toggles.
            Model(Some(_))
            | Mode(Some(_))
            | Effort(Some(_))
            | Goal(_)
            | Diff
            | Todos
            | Dashboard
            | Cost
            | Usage
            | Computer
            // Every `/memory` action — list, read, forget — is one the `memory`
            // tool already grants the agent, so a gate here would be theater.
            | Memory(_)
            | Turing(_)
            | Doctor
            | Status
            | Bashes
            | Compact
            | Reload
            | Plan
            | Omakase
            | Settings
            | Vim
            | Help
            | Fusion(FusionAction::Toggle)
            | Ultra(UltraAction::Toggle) => Ok(()),

            // The goal is the user's bar. Dropping it would let the builder
            // walk out of the critic it is being held to.
            GoalClear | GoalResume => Err(
                "`/goal clear` and `/goal resume` are the user's; keep working on the goal".into(),
            ),

            // A side question is the user's aside; the agent already has the
            // conversation and should not spend a turn asking itself.
            Btw(_) => Err(
                "`/btw` is a user side-question; answer from context yourself".into(),
            ),

            // A fork is the user's parallel side quest; the agent already has
            // `spawn_subagent` for its own background work.
            Fork(_) => Err(
                "`/fork` is a user side-quest; use `spawn_subagent` for your own \
                 background work"
                    .into(),
            ),

            // Interactive pickers: there is no human at the keyboard mid-turn,
            // so require the argument that names the choice directly.
            Model(None) => Err("name a model, e.g. `/model claude-sonnet-5-6`".into()),
            Mode(None) => Err("name a mode, e.g. `/mode sovereign`".into()),
            Effort(None) => Err("name a level, e.g. `/effort high`".into()),
            Fusion(FusionAction::Config) => {
                Err("`/fusion config` opens an interactive editor; use `/fusion` to toggle".into())
            }
            Ultra(UltraAction::Config | UltraAction::Apply(_)) => {
                Err("`/ultra config` opens an interactive editor; use `/ultra` to toggle".into())
            }
            Agents => Err(
                "`/agents` opens a picker for the user; spawn subagents with the spawn tool".into(),
            ),

            // Session-ending, destructive, or external-setup commands are off
            // limits to the agent.
            Quit => Err("refusing to quit the session on the user's behalf".into()),
            Clear => Err("refusing to clear the conversation on the user's behalf".into()),
            Rewind(_) => Err("`/rewind` restores checkpoints and is the user's call".into()),
            Resume(_) => Err("`/resume` switches sessions and is the user's call".into()),
            ResumeClaude(_) => Err(
                "`/resume-claude` switches sessions and is the user's call".into(),
            ),
            Evolve { .. } => {
                Err("`/evolve` is a heavyweight self-edit; leave it to the user".into())
            }
            Publish { .. } => Err("`/publish` forks the tool; leave it to the user".into()),
            Provider(_) => {
                Err("provider setup is the user's call; use `/model` to switch models".into())
            }
            Server(_) => {
                Err("`/server` manages the local model server; leave it to the user".into())
            }
            Login { .. } => Err("`/login` is an interactive sign-in; leave it to the user".into()),
            Ui(_) => Err("`/ui` restyles the user's terminal; leave it to them".into()),
            View(_) => Err("`/view` changes what the user sees; leave it to them".into()),
            ImportClaude(_) => {
                Err("`/settings` import is driven from a picker; leave it to the user".into())
            }
            // Installing a package puts somebody else's instructions into
            // every future prompt; that is the user's decision to make.
            Plugins(_) => Err(
                "`/plugins` installs third-party skills and prompts; leave it to the user".into(),
            ),

            // Plugin commands are not on the agent's allowlist, and this is a
            // deliberate stop rather than an oversight. Every `Ok` above is an
            // argument about *that command's* semantics, is it read-only, does
            // it need a human at a picker, does it reach outside the session,
            // and a plugin cannot make that argument on its own behalf: an
            // `agent_runnable = true` field would be a plugin grading its own
            // homework, and the tool that dispatches it would be handing the
            // model a name whose blast radius nobody assessed. When a plugin
            // command should be model-callable, the plugin registers a *tool*,
            // which is the API that already has a capability grant attached.
            Plugin { name, .. } => Err(format!(
                "`/{name}` comes from a plugin; ask the plugin's tool instead"
            )),

            // The Claude Code commands that only read state. The rest change
            // files or settings on the user's behalf.
            // `/permissions allow ...` edits the rules the agent itself runs
            // under, so only the bare listing is the agent's.
            Compat { name, args } if name == "permissions" && !args.trim().is_empty() => {
                Err("`/permissions` with arguments edits the rules and is the user's call".into())
            }
            Compat { name, .. } if claude::agent_may_run(name) => Ok(()),
            Compat { name, .. } => Err(format!("`/{name}` is the user's call")),
        }
    }

    /// The table row this command belongs to, by name. Aliases fold into the
    /// command they are aliases *of* (`/genie` into `/mode`, `/q` into
    /// `/quit`), and the two variants the pickers emit rather than the parser
    /// (`ImportClaude`) fold into the command that opened the
    /// picker. So every parsed built-in has exactly one row, and
    /// [`dispatch`](surface::dispatch) can ask the table who runs it. A
    /// [`SlashCommand::Plugin`] names itself instead, which is why this returns
    /// a borrow rather than the `&'static str` it used to: a registered name is
    /// a `String` with a runtime lifetime.
    pub fn name(&self) -> &str {
        use SlashCommand::*;
        match self {
            Help => "help",
            Clear => "clear",
            Model(_) => "model",
            Mode(_) => "mode",
            Effort(_) => "effort",
            Evolve { .. } => "evolve",
            Reload => "reload",
            Plan => "plan",
            Omakase => "omakase",
            Rewind(_) => "rewind",
            Resume(_) => "resume",
            ResumeClaude(_) => "resume-claude",
            Compact => "compact",
            Agents => "agents",
            Diff => "diff",
            Todos => "todos",
            Dashboard => "dashboard",
            Cost => "cost",
            Usage => "usage",
            Computer => "computer",
            Memory(_) => "memory",
            Turing(_) => "turing",
            Doctor => "doctor",
            Status => "status",
            Bashes => "bashes",
            Btw(_) => "btw",
            Fork(_) => "fork",
            Goal(_) | GoalClear | GoalResume => "goal",
            Publish { .. } => "publish",
            Fusion(_) => "fusion",
            Ultra(_) => "ultra",
            Provider(_) => "provider",
            Server(_) => "server",
            Login { .. } => "login",
            Settings | ImportClaude(_) => "settings",
            Plugins(_) => "plugins",
            Vim => "vim",
            Ui(_) => "ui",
            View(_) => "view",
            Quit => "quit",
            Plugin { name, .. } | Compat { name, .. } => name,
        }
    }

    /// The [`CommandSpec`] for this command, or `None` for a
    /// [`SlashCommand::Plugin`], the one variant with no table row, because
    /// its row is a [`PluginCommand`] in the runtime registry instead.
    ///
    /// Still total over the built-ins: every other variant's
    /// [`name`](Self::name) is a row of [`COMMANDS`], which
    /// `every_command_has_a_table_row` holds to. Prefer
    /// [`execution`](Self::execution) where the question is "may this surface
    /// run it", so the answer covers both kinds of command.
    pub fn spec(&self) -> Option<&'static CommandSpec> {
        spec(self.name())
    }

    /// How `surface` runs this command, whoever owns it.
    ///
    /// The one gate [`dispatch`](surface::dispatch) and the window's `route`
    /// ask, so a plugin command's "TUI only" is enforced by the same line of
    /// code that enforces `/vim`'s. A plugin command whose plugin has unloaded
    /// resolves to [`Execution::Unavailable`]: there is nothing left to run,
    /// and refusing by name is what a surface already knows how to say.
    pub fn execution(&self, surface: Surface) -> Execution {
        match self {
            Self::Plugin { name, .. } => plugin::get(name)
                .map(|command| command.execution(surface))
                .unwrap_or(Execution::Unavailable),
            other => other
                .spec()
                .map(|spec| spec.execution(surface))
                // Unreachable while `every_command_has_a_table_row` passes.
                // Refusing beats panicking on a surface a user is typing at.
                .unwrap_or(Execution::Unavailable),
        }
    }
}

/* ---------------------------------------------------------------------- */
/* The built-in command table                                             */
/* ---------------------------------------------------------------------- */

/// How one surface runs a built-in command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Execution {
    /// Applied to the live [`Agent`](crate::agent::Agent), answering as the
    /// same [`AgentEvent`](crate::agent::AgentEvent)s a turn carries, a
    /// notice, a context reading, an error.
    Agent,
    /// The surface's own: a picker, a panel, an overlay, a list. There is
    /// nothing to ask the agent for, and asking would only be a round trip to
    /// a no-op.
    Ui,
    /// Nowhere to land here: a browser has no modal editor to toggle and no
    /// process to exit, and a chat has no panel to draw or picker to choose
    /// from. Offered nowhere on that surface and refused honestly when invoked
    /// anyway. Declared, never a missing match arm.
    Unavailable,
}

impl Execution {
    /// The `where` value on the wire (`GET /api/commands`).
    pub fn wire(self) -> &'static str {
        match self {
            Execution::Agent => "server",
            Execution::Ui => "client",
            Execution::Unavailable => "unavailable",
        }
    }
}

/// One built-in slash command. Drives the TUI's suggestion popup and ghost-text
/// prediction, the GUI's command menu, and the allowlist the agent's
/// `run_command` tool dispatches through, one table, so no two surfaces can
/// drift into offering different commands.
///
/// The per-surface [`Execution`] columns are named fields rather than a list,
/// so a third surface is a field every one of these rows has to answer for
/// before the crate compiles again.
#[derive(Debug)]
pub struct CommandSpec {
    pub name: &'static str,
    /// Argument hint shown after the name (e.g. `[tag]`).
    pub args: &'static str,
    pub description: &'static str,
    /// Completion appends a trailing space and waits for arguments instead
    /// of submitting immediately.
    pub takes_args: bool,
    /// How the terminal UI runs it.
    pub tui: Execution,
    /// How the GUI, the iced window, runs it. Still named `gui` because the
    /// column was the browser GUI's and the window inherited it rather than
    /// growing a duplicate; see [`Surface::Gui`](crate::commands::Surface::Gui).
    pub gui: Execution,
    /// How the Telegram gateway runs it. All agent and no window: a chat can
    /// carry any answer that is text, and nothing that is a picker, a panel or
    /// a keystroke (see [`Surface::Gateway`]).
    pub gateway: Execution,
    /// How `wizard acp` runs it for an ACP client (an editor, Wizard GUI, the
    /// Android app). Text in, text out, like the gateway, but the client draws
    /// its own thread list and model menu (see [`Surface::Acp`]).
    pub acp: Execution,
}

/// One row of a Claude Code command with a body in `claude::run`.
macro_rules! compat_row {
    ($name:literal, $args:literal, $description:literal, $where:ident) => {
        CommandSpec {
            name: $name,
            args: $args,
            description: $description,
            takes_args: false,
            tui: Execution::Agent,
            gui: Execution::Agent,
            gateway: compat_row!(@chat $where),
            acp: compat_row!(@chat $where),
        }
    };
    (@chat everywhere) => {
        Execution::Agent
    };
    (@chat local) => {
        Execution::Unavailable
    };
}

/// What typing a command while a turn runs does, for every surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuringTurn {
    /// Touches neither the conversation nor the running model call: a view, a panel, a setting
    /// of the screen. Runs at once.
    Now,
    /// Changes what the agent is built from (model, effort, mode, provider, plugins). It takes
    /// effect at the next request, and is run when the turn ends, with a notice saying so.
    AtEnd,
    /// Changes the conversation or the turn itself, or is a prompt to the model: waits like a
    /// message, or says why it cannot.
    Wait,
}

impl DuringTurn {
    /// The word a client reads in `_meta.duringTurn` of an advertised command.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::AtEnd => "at_end",
            Self::Wait => "wait",
        }
    }
}

/// [`DuringTurn`] of every command in [`COMMANDS`], and nothing else. One place for every surface.
#[rustfmt::skip]
const DURING_TURN: &[(&str, DuringTurn)] = &{
    use DuringTurn::{AtEnd, Now, Wait};
    [
        ("model", AtEnd),
        ("mode", AtEnd),
        ("genie", AtEnd),
        ("sovereign", AtEnd),
        ("chat", AtEnd),
        ("effort", AtEnd),
        ("plan", AtEnd),
        ("omakase", AtEnd),
        ("rewind", Wait),
        ("resume", Wait),
        ("resume-claude", Wait),
        ("compact", Wait),
        ("btw", Now),
        ("fork", Wait),
        ("agents", Now),
        ("evolve", Wait),
        ("publish", Wait),
        ("provider", AtEnd),
        ("fusion", AtEnd),
        ("ultra", AtEnd),
        ("server", Now),
        ("login", AtEnd),
        ("diff", Now),
        ("todos", Now),
        ("dashboard", Now),
        ("cost", Now),
        ("usage", Now),
        ("computer", Wait),
        ("memory", Now),
        ("turing", Wait),
        ("status", Now),
        ("bashes", Now),
        ("goal", Wait),
        ("plugins", AtEnd),
        ("permissions", AtEnd),
        ("hooks", Now),
        ("context", Now),
        ("mcp", AtEnd),
        ("output-style", AtEnd),
        ("release-notes", Now),
        ("skills", Now),
        ("feedback", Now),
        ("schedule", Now),
        ("terminal-setup", Now),
        ("ide", Now),
        ("loop", Wait),
        ("branch", Wait),
        ("rename", Now),
        ("cd", Wait),
        ("background", Now),
        ("stop", Now),
        ("statusline", Now),
        ("autocompact", AtEnd),
        ("fast", AtEnd),
        ("advisor", AtEnd),
        ("color", Now),
        ("voice", Now),
        ("usage-credits", Now),
        ("passes", Now),
        ("upgrade", Now),
        ("rate-limit-options", Now),
        ("privacy-settings", Now),
        ("heapdump", Now),
        ("insights", Wait),
        ("restart", Wait),
        ("setup-bedrock", AtEnd),
        ("setup-vertex", AtEnd),
        ("autofix-pr", Wait),
        ("chrome", Now),
        ("design", Wait),
        ("design-sync", Wait),
        ("design-login", Now),
        ("design-consent", Now),
        ("design-revoke", Now),
        ("install-github-app", Now),
        ("install-slack-app", Now),
        ("mobile", Now),
        ("powerup", Now),
        ("radio", Now),
        ("remote-env", Now),
        ("sandbox", AtEnd),
        ("stickers", Now),
        ("teleport", Wait),
        ("artifacts", Now),
        ("remote-control", Now),
        ("desktop", Now),
        ("tui", Now),
        ("web-setup", Now),
        ("workflows", Now),
        ("claude-api", Wait),
        ("dataviz", Wait),
        ("plugin-authoring", Wait),
        ("auto-mode-setup", AtEnd),
        ("keybindings", Now),
        ("logout", AtEnd),
        ("import", Wait),
        ("export", Now),
        ("copy", Now),
        ("plugin", AtEnd),
        ("settings", Now),
        ("vim", Now),
        ("ui", Now),
        ("view", Now),
        ("doctor", Now),
        ("reload", Wait),
        ("clear", Wait),
        ("help", Now),
        ("quit", Now),
        ("exit", Now),
    ]
};

/// What `/name` does while a turn runs. A command not in the table (a plugin's, a user's) is a
/// prompt to the model, so it waits.
pub fn during_turn(name: &str) -> DuringTurn {
    DURING_TURN
        .iter()
        .find(|(known, _)| *known == name)
        .map_or(DuringTurn::Wait, |(_, when)| *when)
}

/// All slash commands, in display order.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "model",
        args: "[tag]",
        description: "pick or switch the model",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "mode",
        args: "[genie|sovereign|chat]",
        description: "pick or switch personality mode",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "genie",
        args: "",
        description: "switch to genie mode",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "sovereign",
        args: "",
        description: "switch to sovereign mode",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "chat",
        args: "",
        description: "switch to chat mode (web search, no project tools)",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "effort",
        args: "[low|medium|high|xhigh|default]",
        description: "set reasoning effort (Grok 4.x, OpenAI o-series / gpt-5)",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "plan",
        args: "",
        description: "toggle plan mode: read-only until a plan is approved",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "omakase",
        args: "",
        description: "toggle omakase: chef's-choice plan mode, the agent decides",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "rewind",
        args: "[turn [what]]",
        description: "go back to before a turn: code, conversation, both or summary",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        // Bare `/rewind` degrades to the list of candidate turns as text
        // (`dispatch` falls back to it wherever there is no picker), and
        // `/rewind <turn>` is typeable in a chat.
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "resume",
        args: "",
        description: "reopen and continue a past session",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Ui,
        // The one picker command with no argument to fall back on: the table
        // advertises none, and `Chooser::Resume` deliberately has no usage
        // line because the list of past sessions *is* the command. Nothing to
        // show a chat but a menu it cannot render.
        gateway: Execution::Unavailable,
        // The client's thread history is the session list (`session/list`,
        // `session/load`), so there is nothing for a command to open.
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "resume-claude",
        args: "",
        description: "continue a conversation from Claude Code",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // Unavailable for the same reason `/resume` is, and one more: the
        // import writes a session and then continues the conversation in it,
        // which is not something to do on a chat message with no picker behind
        // it to show what is being taken.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "compact",
        args: "",
        description: "summarize older history into a progress note now",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "btw",
        args: "<question>",
        description: "ask a side question without adding it to the conversation",
        takes_args: true,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "fork",
        args: "<task>",
        description: "spawn a background side quest that inherits full conversation context",
        takes_args: true,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "agents",
        args: "",
        description: "browse subagents and delegate to one",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Agent,
        // No picker, so `dispatch` answers with the roster itself, which is
        // the same text the picker is drawn over.
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "evolve",
        args: "[--deep] <desc>",
        description: "self-extend: add a skill, tool, or MCP server",
        takes_args: true,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "publish",
        args: "[branch]",
        description: "fork & publish your Wizard, get a one-line installer",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        // Long, but its whole result is a one-line installer: text.
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "provider",
        args: "",
        description: "add, switch or remove providers",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // Bare `/provider` is a two-level picker, and the argument forms would
        // have the operator paste an API key into a Telegram chat, where it
        // stays in the message history on someone else's servers.
        gateway: Execution::Unavailable,
        // Bare `/provider` answers with the list. `use` switches the session
        // the way the `model` option does; `add` and `remove` write the
        // config every surface shares.
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "fusion",
        args: "[config]",
        description: "toggle model fusion, or configure the panel",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "ultra",
        args: "[config]",
        description: "toggle mixture of agents, or configure the roster",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "server",
        args: "[status|start|stop]",
        // Names no backend, because this row exists on builds that have
        // none: the body is a plugin's (see `crate::llm::server`) and a build
        // without one answers with a sentence rather than dropping the row.
        description: "manage a model server running on this machine",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        // The model server runs on the operator's machine, which is where the
        // gateway runs too; status/start/stop all report back as text.
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "login",
        args: "[provider] [key]",
        description: "add a provider (/login xai or /login chatgpt signs in with OAuth)",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // OAuth opens a browser and waits for a callback on the machine. The
        // person in the chat is not sitting at it.
        gateway: Execution::Unavailable,
        // Wizard's own terminal is the ACP client that runs the wait; other
        // clients are told the shell command.
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "diff",
        args: "",
        description: "toggle the git diff sidebar",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // A sidebar toggle: its entire effect is on a panel nobody here can see.
        gateway: Execution::Unavailable,
        // No sidebar: the diff comes back as the command's answer.
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "todos",
        args: "",
        description: "toggle the todo list above the input",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // Same, a band above a composer. `/status` carries the counts instead.
        gateway: Execution::Unavailable,
        // No band: the list comes back as the command's answer.
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "dashboard",
        args: "",
        description: "session manager: all live wizard sessions on this machine",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // A live, machine-wide session view. There is no screen to hold it.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "cost",
        args: "",
        description: "show session token usage and cost",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "usage",
        args: "",
        description: "plan limits for each signed-in subscription (xAI, ChatGPT)",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "computer",
        args: "",
        description: "computer use: whether it is set up, and how",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "memory",
        args: "[read|forget <name>]",
        description: "list, show, or forget saved project memories",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "turing",
        args: "[compile|question|answer|veto|endorse]",
        description: "preference log of the user's judgments",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "status",
        args: "",
        description: "show session status: model, usage, todos, tasks",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "bashes",
        args: "",
        description: "list background tasks: id, status, command",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "goal",
        args: "[text|clear|resume]",
        description: "show the goal, or set one and work on it under an independent critic",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "plugins",
        args: "[search|list|install <spec>|remove <name>]",
        description: "install Pi plugins (beta)",
        takes_args: false,
        tui: Execution::Ui,
        // Wizard GUI has a Plugins page of its own.
        gui: Execution::Ui,
        // Installing a package from a chat would put a stranger's
        // instructions into the operator's prompts from their phone; the
        // terminal and the desktop app are where that is decided.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    // Claude Code commands with a body in `claude::run`. A report runs
    // everywhere; one that writes the operator's files or reaches the clipboard
    // is the terminal's and the window's only.
    compat_row!(
        "permissions",
        "",
        "show the permission posture: mode, plan mode, project trust",
        everywhere
    ),
    compat_row!(
        "hooks",
        "",
        "list the configured lifecycle hooks",
        everywhere
    ),
    compat_row!(
        "context",
        "",
        "what the next request carries: model, tokens, instructions, skills",
        everywhere
    ),
    compat_row!(
        "mcp",
        "[reload]",
        "list MCP servers (mcp.toml, .mcp.json, plugins)",
        everywhere
    ),
    compat_row!(
        "output-style",
        "[name]",
        "list or switch the output style",
        everywhere
    ),
    compat_row!(
        "release-notes",
        "",
        "show the newest release notes",
        everywhere
    ),
    compat_row!(
        "skills",
        "",
        "list skills and what each costs in the prompt",
        everywhere
    ),
    compat_row!(
        "feedback",
        "[note]",
        "where to report a bug (also /bug)",
        everywhere
    ),
    compat_row!(
        "schedule",
        "",
        "list scheduled runs (also /routines)",
        everywhere
    ),
    compat_row!(
        "terminal-setup",
        "",
        "terminal and keyboard notes",
        everywhere
    ),
    compat_row!("ide", "", "how to use Wizard from an editor", everywhere),
    compat_row!(
        "loop",
        "[interval] <prompt>",
        "run a prompt again and again on the scheduler (list, stop <id>)",
        local
    ),
    compat_row!(
        "branch",
        "[name]",
        "copy the conversation to a new session and switch to it (also /fork)",
        local
    ),
    compat_row!("rename", "[name]", "name this session", local),
    compat_row!("cd", "<dir>", "move tools into another directory", local),
    compat_row!(
        "background",
        "[task]",
        "continue this conversation in a detached session",
        local
    ),
    compat_row!("stop", "[id]", "list or stop background sessions", local),
    compat_row!(
        "statusline",
        "[command|off]",
        "show or set the statusLine setting",
        local
    ),
    compat_row!(
        "autocompact",
        "[tokens|off]",
        "show or set the context size compaction aims under",
        local
    ),
    compat_row!(
        "fast",
        "[on|off]",
        "the Anthropic provider's fast speed tier",
        everywhere
    ),
    compat_row!(
        "advisor",
        "[model|off]",
        "set the model the agent can ask for a second opinion",
        everywhere
    ),
    compat_row!(
        "color",
        "",
        "prompt bar colour (not available here)",
        everywhere
    ),
    compat_row!(
        "voice",
        "[seconds|stop|status]",
        "dictate into the composer (local recorder and speech-to-text)",
        local
    ),
    compat_row!(
        "usage-credits",
        "",
        "Anthropic credits (not available here)",
        everywhere
    ),
    compat_row!(
        "passes",
        "",
        "guest passes (not available here)",
        everywhere
    ),
    compat_row!(
        "upgrade",
        "",
        "plan upgrade (not available here)",
        everywhere
    ),
    compat_row!(
        "rate-limit-options",
        "",
        "rate-limit tiers (not available here)",
        everywhere
    ),
    compat_row!(
        "privacy-settings",
        "",
        "where data leaves this machine",
        everywhere
    ),
    compat_row!("heapdump", "", "heap dump (not available here)", everywhere),
    compat_row!(
        "insights",
        "",
        "session insights (not available here)",
        everywhere
    ),
    compat_row!("restart", "", "restart (not available here)", everywhere),
    compat_row!(
        "setup-bedrock",
        "[region|off]",
        "route the Claude Code provider through AWS Bedrock",
        everywhere
    ),
    compat_row!(
        "setup-vertex",
        "[project|off]",
        "route the Claude Code provider through Google Vertex",
        everywhere
    ),
    compat_row!(
        "autofix-pr",
        "",
        "PR autofix (not available here)",
        everywhere
    ),
    compat_row!(
        "chrome",
        "",
        "Claude in Chrome (not available here)",
        everywhere
    ),
    compat_row!(
        "design",
        "",
        "Claude Design (not available here)",
        everywhere
    ),
    compat_row!(
        "design-sync",
        "",
        "Claude Design sync (not available here)",
        everywhere
    ),
    compat_row!(
        "design-login",
        "",
        "Claude Design sign-in (not available here)",
        everywhere
    ),
    compat_row!(
        "design-consent",
        "",
        "Claude Design access (not available here)",
        everywhere
    ),
    compat_row!(
        "design-revoke",
        "",
        "Claude Design access (not available here)",
        everywhere
    ),
    compat_row!(
        "install-github-app",
        "",
        "GitHub app (not available here)",
        everywhere
    ),
    compat_row!(
        "install-slack-app",
        "",
        "Slack app (not available here)",
        everywhere
    ),
    compat_row!(
        "mobile",
        "",
        "the Android app and how to connect it",
        everywhere
    ),
    compat_row!("powerup", "", "lessons (not available here)", everywhere),
    compat_row!("radio", "", "radio (not available here)", everywhere),
    compat_row!(
        "remote-env",
        "",
        "where triggers run on this machine",
        everywhere
    ),
    compat_row!(
        "sandbox",
        "",
        "show the sandbox settings and what they deny",
        everywhere
    ),
    compat_row!("stickers", "", "stickers (not available here)", everywhere),
    compat_row!(
        "teleport",
        "[pack|user@host|file]",
        "continue a session from another of your machines",
        everywhere
    ),
    compat_row!(
        "artifacts",
        "[open|delete|pin <slug>|serve]",
        "list the local pages the Artifact tool wrote",
        everywhere
    ),
    compat_row!(
        "remote-control",
        "[on|off]",
        "how to attach to this machine, and an HTTP trigger token",
        local
    ),
    compat_row!(
        "desktop",
        "[open]",
        "open Wizard GUI, the desktop app",
        everywhere
    ),
    compat_row!("tui", "", "renderer (not available here)", everywhere),
    compat_row!(
        "web-setup",
        "",
        "web setup (not available here)",
        everywhere
    ),
    compat_row!(
        "workflows",
        "[stop] [run id]",
        "list workflow runs, show one, stop one",
        everywhere
    ),
    compat_row!(
        "claude-api",
        "",
        "Claude API reference (not available here)",
        everywhere
    ),
    compat_row!(
        "dataviz",
        "",
        "chart guidance (not available here)",
        everywhere
    ),
    compat_row!(
        "plugin-authoring",
        "",
        "plugin authoring (not available here)",
        everywhere
    ),
    compat_row!(
        "auto-mode-setup",
        "",
        "auto mode (not available here)",
        everywhere
    ),
    compat_row!(
        "keybindings",
        "[init]",
        "show or create the keybindings file",
        local
    ),
    compat_row!(
        "logout",
        "<xai|chatgpt>",
        "sign out of a provider account",
        local
    ),
    compat_row!(
        "import",
        "[claude]",
        "import MCP servers, commands and spinner verbs from Claude Code",
        local
    ),
    compat_row!(
        "export",
        "[file]",
        "write the conversation to a file, or the clipboard",
        local
    ),
    compat_row!(
        "copy",
        "[N]",
        "copy the Nth latest reply to the clipboard",
        local
    ),
    compat_row!(
        "plugin",
        "[list|install|uninstall|enable|disable|validate|marketplace ...]",
        "manage plugins",
        local
    ),
    CommandSpec {
        name: "settings",
        args: "",
        description: "open the settings menu (also /setup)",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Ui,
        // An in-app menu; every entry of it is a choice made at a picker.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "vim",
        args: "",
        description: "toggle vim-style modal editing of the input line",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Unavailable,
        // Modal editing of a composer this surface does not have.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "ui",
        args: "[wizard|codex|grok|opencode|pi|claude]",
        description: "list the looks, or switch to one",
        takes_args: false,
        tui: Execution::Ui,
        // The window draws its own widgets; there is no terminal chrome in it
        // for a skin to reshape.
        gui: Execution::Unavailable,
        // Telegram has no chrome of ours at all.
        gateway: Execution::Unavailable,
        // A full look talks to wizard over ACP, and this is its way back.
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "view",
        args: "[compact|full]",
        description: "show tool calls in the transcript, or only the conversation",
        takes_args: false,
        tui: Execution::Ui,
        // The window draws its own transcript.
        gui: Execution::Unavailable,
        // A chat only ever gets the answer.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "doctor",
        args: "",
        description: "diagnose config, providers, MCP, hooks, state dirs",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "reload",
        args: "",
        description: "reload skills, scripted tools, and MCP servers",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Agent,
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "clear",
        args: "",
        description: "clear the conversation",
        takes_args: false,
        tui: Execution::Agent,
        gui: Execution::Ui,
        // A chat can be handed a fresh session as easily as a window can, and
        // it is how a gateway conversation is ended (see `/quit`).
        gateway: Execution::Agent,
        // `Agent::clear` rotates onto a new session file under a new id, and
        // the client owns this thread's id. A fresh conversation is a new
        // thread in the client.
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "help",
        args: "",
        description: "list the commands",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Agent,
        // Derived from this table and sent as a message. The gateway has no
        // client half to run it instead, so it belongs to the process holding
        // the agent, like everything else here.
        gateway: Execution::Agent,
        acp: Execution::Agent,
    },
    CommandSpec {
        name: "quit",
        args: "",
        description: "exit wizard",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Unavailable,
        // The gateway is a long-running service shared by every allow-listed
        // chat: one message must not take it down for the rest. Ending a
        // conversation is `/clear`; stopping the service is done on the
        // machine that runs it.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
    CommandSpec {
        name: "exit",
        args: "",
        description: "exit wizard",
        takes_args: false,
        tui: Execution::Ui,
        gui: Execution::Unavailable,
        // The alias, and the same reasoning.
        gateway: Execution::Unavailable,
        acp: Execution::Unavailable,
    },
];

/// The [`CommandSpec`] for a built-in command word, if there is one.
pub fn spec(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.name == name)
}

/// The built-in commands `surface` runs the given way.
pub fn commands_for(
    surface: Surface,
    execution: Execution,
) -> impl Iterator<Item = &'static CommandSpec> {
    COMMANDS
        .iter()
        .filter(move |spec| spec.execution(surface) == execution)
}

/// One row of the palette on one surface, whoever owns it.
///
/// The merged view of [`COMMANDS`] and the [`plugin`] registry, and the only
/// thing a surface should build its completion, its help or its advertised menu
/// out of. Owned `String`s rather than borrows because half the rows come from
/// behind an `RwLock` and the other half are `&'static`, a type that could
/// express both would be a lifetime puzzle for no gain, and this is built once
/// per keystroke at most.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub name: String,
    /// Argument hint shown after the name.
    pub args: String,
    pub description: String,
    /// Completion appends a trailing space and waits for arguments.
    pub takes_args: bool,
    /// How this surface runs it, [`Execution::Unavailable`] included, because
    /// the window lists those dimmed rather than hiding them.
    pub execution: Execution,
    /// A plugin registered it rather than [`COMMANDS`]. Nothing branches on
    /// this today, the whole point is that a surface does not have to, but it
    /// is what a `/help` that ever groups by origin would read, and it is what
    /// the tests assert a plugin row actually is.
    pub from_plugin: bool,
}

/// Every command `surface` knows about: the built-ins in table order, then the
/// plugin-registered ones in name order.
///
/// Built-ins first and plugins after, rather than interleaved alphabetically,
/// because the table's order is a designed order (`/model`, `/mode`, `/effort`
/// … then the rare ones) and dropping a plugin's `/deploy` into the middle of it
/// would scramble a list people navigate by position.
pub fn listing(surface: Surface) -> Vec<Listing> {
    let builtin = COMMANDS.iter().map(|spec| Listing {
        name: spec.name.to_string(),
        args: spec.args.to_string(),
        description: spec.describe(surface).to_string(),
        takes_args: spec.takes_args,
        execution: spec.execution(surface),
        from_plugin: false,
    });
    let registered = plugin::all().into_iter().map(move |command| Listing {
        execution: command.execution(surface),
        name: command.name,
        args: command.args,
        description: command.description,
        takes_args: command.takes_args,
        from_plugin: true,
    });
    builtin.chain(registered).collect()
}

/// [`listing`] minus what `surface` cannot run, and minus the Claude Code
/// names whose whole answer is "not available here": those still answer when
/// typed, but a menu is for what works. What completion offers and what
/// `/help` lists.
pub fn available(surface: Surface) -> Vec<Listing> {
    listing(surface)
        .into_iter()
        .filter(|row| row.execution != Execution::Unavailable)
        .filter(|row| misc::not_available(&row.name).is_none())
        .collect()
}

/// Whether `name` is a command word this build knows, a built-in, one of the
/// parser's aliases, or a plugin registration.
///
/// The question the TUI asks to decide whether `/word` with bad arguments earns
/// a usage notice or falls through to the model as an ordinary prompt.
pub fn is_known(name: &str) -> bool {
    plugin::is_builtin(name) || plugin::get(name).is_some()
}

/// The name in a `/name ...` prompt that nothing runs: not a command of this build, not one of
/// the user's, and not a path on this machine (`/tmp what is here` is a prompt). Answered as
/// unknown rather than sent to the model as text it was never meant to read, by the terminal
/// and by `wizard acp` alike.
pub fn unknown<'a>(text: &'a str, custom: &[CustomCommand]) -> Option<&'a str> {
    let name = text.trim().strip_prefix('/')?.split_whitespace().next()?;
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'));
    (plain
        && !is_known(name)
        && !custom.iter().any(|c| c.name == name)
        && !crate::agent::load_skills().iter().any(|s| s.name == name)
        && !std::path::Path::new("/").join(name).exists())
    .then_some(name)
}

impl CommandSpec {
    /// How `surface` runs this command.
    pub fn execution(&self, surface: Surface) -> Execution {
        match surface {
            Surface::Tui => self.tui,
            Surface::Gui => self.gui,
            Surface::Gateway => self.gateway,
            Surface::Acp => self.acp,
        }
    }

    /// What this command is called on `surface`. The table's description,
    /// except where a surface answers a panel toggle or a picker with text
    /// instead: saying "toggle the git diff sidebar" to a client with no
    /// sidebar would describe a command it is not getting.
    pub fn describe(&self, surface: Surface) -> &'static str {
        match (surface, self.name) {
            (Surface::Acp, "diff") => "show the working tree's git diff",
            (Surface::Acp, "todos") => "show the todo list",
            (Surface::Acp, "provider") => "list, use, add or remove providers",
            (Surface::Acp, "help") => "show available commands",
            // MCP servers are connected once per `wizard acp` process and
            // shared by its sessions, so one session's reload leaves them.
            (Surface::Acp, "reload") => "reload skills and scripted tools",
            _ => self.description,
        }
    }
}

/* ---------------------------------------------------------------------- */
/* Custom commands and @file references                                   */
/* ---------------------------------------------------------------------- */

/// One loaded custom command.
#[derive(Debug, Clone)]
pub struct CustomCommand {
    /// Command name (the file stem): `/name` invokes it.
    pub name: String,
    /// Frontmatter `description`, shown in the suggestion popup.
    pub description: Option<String>,
    /// Prompt template with `$ARGUMENTS` / `$1`..`$9` placeholders.
    pub template: String,
    /// File it was loaded from.
    pub path: PathBuf,
    /// Frontmatter `syntax: pi`: a prompt template from a Pi package, expanded
    /// with Pi's placeholder grammar ([`expand_pi_template`]).
    pub pi_syntax: bool,
}

impl CustomCommand {
    /// Whether the template references any argument placeholder, drives the
    /// `[args]` hint and Enter-to-complete behavior in the TUI.
    pub fn expects_args(&self) -> bool {
        let bytes = self.template.as_bytes();
        self.template.match_indices('$').any(|(i, _)| {
            let rest = &bytes[i + 1..];
            rest.starts_with(b"ARGUMENTS")
                || rest.first().is_some_and(|b| (b'1'..=b'9').contains(b))
                || (self.pi_syntax
                    && (rest.starts_with(b"@")
                        || rest.starts_with(b"{@")
                        || rest.starts_with(b"{ARGUMENTS")
                        || (rest.starts_with(b"{") && rest.get(1).is_some_and(u8::is_ascii_digit))))
        })
    }

    /// The prompt this command sends for `args`.
    pub fn expand(&self, args: &str) -> String {
        if self.pi_syntax {
            expand_pi_template(&self.template, args)
        } else if !self.expects_args() && !args.trim().is_empty() {
            // a template with no placeholder still gets what was typed after it
            format!("{}\n\nARGUMENTS: {}", self.template.trim_end(), args.trim())
        } else {
            expand_template(&self.template, args)
        }
    }
}

/// Load custom commands, lowest priority first: the bundled prompts
/// ([`claude::bundled`]), commands from active Claude-format plugins
/// (`plugin:name`), then `~/.claude/commands`, `~/.wizard/commands`,
/// `<project>/.claude/commands` and `<project>/.wizard/commands`. A later
/// source shadows an earlier one, so a project file beats a user file and a
/// `.wizard` file beats a `.claude` one at the same level. The exception is
/// the user level, where the more recently edited file wins (see
/// [`user_commands`]).
pub fn load(project_root: &Path) -> Vec<CustomCommand> {
    // `--disable-slash-commands`: no custom commands, bundled ones included.
    if crate::claude::dir::slash_commands_disabled() {
        return Vec::new();
    }
    let mut by_name: std::collections::BTreeMap<String, CustomCommand> = claude::bundled()
        .into_iter()
        .map(|command| (command.name.clone(), command))
        .collect();
    // `--bare` leaves Claude's directories and plugins out; Wizard's own stay.
    let claude = !crate::claude::dir::bare();
    for (name, path) in crate::claude::dir::plugins::commands(project_root) {
        if let Some(command) = read_command(&name, path) {
            by_name.insert(name, command);
        }
    }
    let claude_user = claude.then(crate::claude::dir::user_dir).flatten();
    let wizard_user = match Config::wizard_dir() {
        Ok(dir) => Some(dir.join("commands")),
        Err(err) => {
            tracing::warn!("could not resolve ~/.wizard for commands: {err}");
            None
        }
    };
    let mut project_dirs = Vec::new();
    if claude {
        project_dirs.push(crate::claude::dir::project_dir(project_root).join("commands"));
    }
    project_dirs.push(project_root.join(".wizard").join("commands"));
    let user = user_commands(
        claude_user.map(|dir| dir.join("commands")).as_deref(),
        wizard_user.as_deref(),
    );
    for command in user.into_iter().chain(load_from_dirs(&project_dirs)) {
        by_name.insert(command.name.clone(), command);
    }
    by_name.into_values().collect()
}

/// The user-level commands: `~/.claude/commands` and `~/.wizard/commands`.
/// On a name collision the file edited last wins, and `~/.wizard` wins a tie.
/// Importing from Claude Code copies its commands into `~/.wizard`, and a copy
/// that always won would hide every later edit to the original.
fn user_commands(claude: Option<&Path>, wizard: Option<&Path>) -> Vec<CustomCommand> {
    let modified = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut by_name: std::collections::BTreeMap<String, (CustomCommand, _)> =
        std::collections::BTreeMap::new();
    for dir in [claude, wizard].into_iter().flatten() {
        for (name, path) in crate::claude::dir::namespaced_markdown(dir) {
            let when = modified(&path);
            if let Some((_, earlier)) = by_name.get(&name)
                && when.is_some()
                && when < *earlier
            {
                continue;
            }
            if let Some(command) = read_command(&name, path) {
                by_name.insert(name, (command, when));
            }
        }
    }
    by_name.into_values().map(|(command, _)| command).collect()
}

/// One command file. `None` (logged) when it cannot be read.
fn read_command(name: &str, path: PathBuf) -> Option<CustomCommand> {
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) => {
            tracing::warn!("could not read {}: {err}", path.display());
            return None;
        }
    };
    let (meta, body) = crate::agent::skills::split_frontmatter(&raw);
    Some(CustomCommand {
        name: name.to_string(),
        description: meta.description,
        template: body,
        path,
        pi_syntax: meta.syntax.as_deref() == Some("pi"),
    })
}

/// Load `*.md` commands from `dirs` in order; later directories shadow
/// earlier ones on a name collision. Missing directories are skipped;
/// unreadable files are logged and skipped. The result is sorted by name.
pub fn load_from_dirs(dirs: &[PathBuf]) -> Vec<CustomCommand> {
    let mut by_name: std::collections::BTreeMap<String, CustomCommand> =
        std::collections::BTreeMap::new();
    // Subdirectories namespace a command (`team/deploy.md` is `/team:deploy`),
    // as in Claude Code.
    for dir in dirs {
        for (name, path) in crate::claude::dir::namespaced_markdown(dir) {
            if let Some(command) = read_command(&name, path) {
                by_name.insert(name, command);
            }
        }
    }
    by_name.into_values().collect()
}

/// Expand `$ARGUMENTS` and `$1`..`$9` in `template`. A single pass over the
/// template, so placeholder-like text inside the arguments themselves is
/// never re-expanded.
pub fn expand_template(template: &str, args: &str) -> String {
    let args = args.trim();
    let positional: Vec<&str> = args.split_whitespace().collect();
    let mut out = String::with_capacity(template.len() + args.len());
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix("ARGUMENTS") {
            out.push_str(args);
            rest = tail;
        } else if let Some(digit) = after.chars().next().filter(|c| ('1'..='9').contains(c)) {
            let index = digit as usize - '1' as usize;
            if let Some(arg) = positional.get(index) {
                out.push_str(arg);
            }
            rest = &after[1..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Split arguments the way Pi's `parseCommandArgs` does: whitespace
/// separates, and a single- or double-quoted run is one argument with its
/// quotes dropped.
pub fn split_pi_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in args.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Expand a Pi prompt template: `$1`.., `$@` and `$ARGUMENTS`,
/// `${N:-default}`, `${@:-default}` / `${ARGUMENTS:-default}`, `${@:N}` and
/// `${@:N:L}`. A port of Pi's `substituteArgs`, including that it makes one
/// pass over the template so nothing inside an argument is re-expanded, and
/// that `$10` is the tenth argument rather than `$1` then `0`.
pub fn expand_pi_template(template: &str, args: &str) -> String {
    let args = split_pi_args(args);
    let all = args.join(" ");
    let nth = |n: usize| n.checked_sub(1).and_then(|i| args.get(i)).cloned();
    let mut out = String::with_capacity(template.len() + all.len());
    let mut rest = template;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some((value, used)) = pi_braced(after, &args, &all) {
            out.push_str(&value);
            rest = &after[used..];
        } else if let Some(tail) = after.strip_prefix("ARGUMENTS") {
            out.push_str(&all);
            rest = tail;
        } else if let Some(tail) = after.strip_prefix('@') {
            out.push_str(&all);
            rest = tail;
        } else {
            let digits = after.chars().take_while(char::is_ascii_digit).count();
            if digits == 0 {
                out.push('$');
                rest = after;
            } else {
                let n: usize = after[..digits].parse().unwrap_or(0);
                out.push_str(&nth(n).unwrap_or_default());
                rest = &after[digits..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// One `${...}` placeholder at the start of `after` (just past the `$`):
/// the expansion and how many bytes it consumed. `None` when it is not one
/// of Pi's forms, which then passes through untouched.
fn pi_braced(after: &str, args: &[String], all: &str) -> Option<(String, usize)> {
    let inner = after.strip_prefix('{')?;
    let close = inner.find('}')?;
    let body = &inner[..close];
    let used = close + 2;
    if let Some((target, default)) = body.split_once(":-") {
        let value = match target {
            "@" | "ARGUMENTS" => all.to_string(),
            n if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => n
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| args.get(i))
                .cloned()
                .unwrap_or_default(),
            _ => return None,
        };
        return Some((
            if value.is_empty() {
                default.to_string()
            } else {
                value
            },
            used,
        ));
    }
    let slice = body.strip_prefix("@:")?;
    let (start, length) = match slice.split_once(':') {
        Some((start, length)) => (start, Some(length)),
        None => (slice, None),
    };
    let start: usize = start.parse().ok()?;
    let start = start.saturating_sub(1).min(args.len());
    let end = match length {
        Some(length) => start
            .saturating_add(length.parse::<usize>().ok()?)
            .min(args.len()),
        None => args.len(),
    };
    Some((args[start..end].join(" "), used))
}

/// If `input` is `/name [args...]` for one of `commands`, expand its
/// template. `None` when the input is not a custom-command invocation.
pub fn expand_custom(input: &str, commands: &[CustomCommand]) -> Option<String> {
    let rest = input.trim().strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let command = commands.iter().find(|command| command.name == name)?;
    Some(command.expand(args))
}

/// Byte cap applied to one `@file` expansion.
pub const MAX_FILE_REF_BYTES: usize = 50_000;

/// Extensions treated as images. These expand to a short placeholder in the
/// prompt text and are collected as attachment paths for vision models.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// Result of expanding custom commands and `@file` / image references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preprocessed {
    /// Expanded prompt text (file contents inlined; images as `[image: name]`).
    pub text: String,
    /// Absolute paths of image files referenced via `@path` (and any other
    /// image attachments the caller may merge in before the agent turn).
    pub images: Vec<PathBuf>,
    /// `text` is a shell command typed after `!`, run as the user's own
    /// `execute` call rather than sent to the model.
    pub shell: bool,
}

impl Preprocessed {
    /// Text-only result with no attachments.
    pub fn text_only(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            shell: false,
        }
    }
}

/// Whether `path` looks like a supported image file (by extension).
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.as_str()))
}

/// Expand `@path` tokens in `input` to fenced code blocks with the file's
/// contents (capped at [`MAX_FILE_REF_BYTES`], with a truncation note).
///
/// A token expands only when `@` starts a whitespace-delimited token and the
/// rest resolves to an existing file (relative to `project_root`, absolute,
/// or `~/`-prefixed). Everything else — `@@escaped` tokens, email-like
/// `user@host`, `@missing-paths`, passes through unchanged. Image files
/// expand to a short `[image: name]` placeholder and their absolute paths are
/// collected in [`Preprocessed::images`] for vision-capable providers.
pub fn expand_file_refs(input: &str, project_root: &Path) -> Preprocessed {
    let mut out = String::with_capacity(input.len());
    let mut images = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        // Copy leading whitespace verbatim, then take one token.
        let token_start = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        out.push_str(&rest[..token_start]);
        rest = &rest[token_start..];
        if rest.is_empty() {
            break;
        }
        let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..token_end];
        match expand_token(token, project_root) {
            Some(TokenExpansion::Text(expanded)) => out.push_str(&expanded),
            Some(TokenExpansion::Image { placeholder, path }) => {
                out.push_str(&placeholder);
                images.push(path);
            }
            None => out.push_str(token),
        }
        rest = &rest[token_end..];
    }
    Preprocessed {
        text: out,
        images,
        shell: false,
    }
}

/// Result of expanding one `@` token.
enum TokenExpansion {
    Text(String),
    Image { placeholder: String, path: PathBuf },
}

/// Expand one whitespace-delimited token, or `None` to pass it through.
fn expand_token(token: &str, project_root: &Path) -> Option<TokenExpansion> {
    let path_part = token.strip_prefix('@')?;
    // `@@path` is the escape hatch and a lone `@` is not a reference.
    if path_part.is_empty() || path_part.starts_with('@') {
        return None;
    }
    let path = resolve(path_part, project_root);
    if !path.is_file() {
        return None;
    }
    if is_image_path(&path) {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path_part);
        let absolute = path.resolved().unwrap_or_else(|_| path.clone());
        return Some(TokenExpansion::Image {
            placeholder: format!("[image: {name}]"),
            path: absolute,
        });
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        // Unreadable / non-UTF-8: leave the token for the model to act on.
        Err(_) => return None,
    };
    let (content, truncated) = cap_bytes(&raw, MAX_FILE_REF_BYTES);
    let fence = fence_for(content);
    let mut block = format!("{fence}{path_part}\n{content}");
    if !content.ends_with('\n') {
        block.push('\n');
    }
    if truncated {
        block.push_str("… [truncated at 50KB]\n");
    }
    block.push_str(&fence);
    Some(TokenExpansion::Text(block))
}

/// Resolve a `@`-reference against the project root, expanding a leading `~`.
fn resolve(path: &str, project_root: &Path) -> PathBuf {
    let expanded = shellexpand::tilde(path);
    let candidate = Path::new(expanded.as_ref());
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        project_root.join(candidate)
    }
}

/// Truncate to at most `max` bytes on a char boundary. Returns the slice and
/// whether anything was dropped.
fn cap_bytes(raw: &str, max: usize) -> (&str, bool) {
    if raw.len() <= max {
        return (raw, false);
    }
    let mut cut = max;
    while cut > 0 && !raw.is_char_boundary(cut) {
        cut -= 1;
    }
    (&raw[..cut], true)
}

/// A backtick fence one longer than the longest run inside `content`
/// (minimum three), so embedded fences cannot break the block.
fn fence_for(content: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in content.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// The one shared preprocessing pipeline for user prompts: expand a custom
/// `/command` invocation (when `input` is one), then `@file` references.
/// Used by both the TUI submit path and headless `-p` runs.
pub fn preprocess(input: &str, commands: &[CustomCommand], project_root: &Path) -> Preprocessed {
    let expanded = expand_custom(input, commands).unwrap_or_else(|| input.to_string());
    expand_file_refs(&expanded, project_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command added to [`COMMANDS`] has to be classified: which of the three it is decides
    /// whether typing it mid-turn is refused, run now or run at the end.
    #[test]
    fn every_command_is_classified_once_and_nothing_else_is() {
        for spec in COMMANDS {
            let rows = DURING_TURN.iter().filter(|(n, _)| *n == spec.name).count();
            assert_eq!(
                rows, 1,
                "/{} is in the during-turn table {rows} times",
                spec.name
            );
        }
        for (name, _) in DURING_TURN {
            assert!(
                COMMANDS.iter().any(|c| c.name == *name),
                "/{name} is not a command"
            );
        }
        assert_eq!(during_turn("usage"), DuringTurn::Now);
        assert_eq!(during_turn("model"), DuringTurn::AtEnd);
        assert_eq!(during_turn("clear"), DuringTurn::Wait);
        assert_eq!(during_turn("a-user-command"), DuringTurn::Wait);
    }

    fn write(dir: &Path, name: &str, content: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), content).unwrap();
    }

    #[test]
    fn login_signs_in_to_xai_and_chatgpt_and_adds_anything_else() {
        let login = |provider: &str, force: bool| SlashCommand::Login {
            provider: provider.to_string(),
            force,
        };
        let parse = |input: &str| SlashCommand::parse(input).unwrap().unwrap();
        assert_eq!(parse("/login chatgpt"), login("chatgpt", false));
        assert_eq!(parse("/login chatgpt force"), login("chatgpt", true));
        assert_eq!(parse("/login xai"), login("xai", false));
        assert_eq!(
            parse("/login groq k"),
            SlashCommand::Provider(ProviderAction::Connect {
                what: "groq".to_string(),
                args: vec!["k".to_string()],
            })
        );
    }

    // --- the built-in table ---

    /// Every row is a word the parser knows. A row the parser answers "unknown
    /// command" to is a menu entry that cannot be typed; a command with no row
    /// is one only whoever already knew about it can find.
    #[test]
    fn every_row_is_a_command_the_parser_knows() {
        let mut seen = std::collections::HashSet::new();
        for spec in COMMANDS {
            assert!(
                seen.insert(spec.name),
                "/{} is in the table twice",
                spec.name
            );
            let line = format!("/{}", spec.name);
            match SlashCommand::parse(&line) {
                // `/evolve` and friends parse only with the argument they exist
                // to carry; what matters here is that the word is known.
                Some(Err(message)) => assert!(
                    !message.contains("unknown command"),
                    "/{} is offered but the parser does not know it",
                    spec.name
                ),
                Some(Ok(_)) => {}
                None => panic!("/{} is not a slash command", spec.name),
            }
        }
    }

    #[test]
    fn clearing_or_resuming_the_goal_is_the_users_call() {
        assert!(SlashCommand::GoalClear.agent_runnable().is_err());
        assert!(SlashCommand::GoalResume.agent_runnable().is_err());
    }

    /// Every parsed command folds onto a row of the table, so
    /// [`SlashCommand::spec`] is total and [`dispatch`] can always ask who runs
    /// it. A variant with no row would reach the dispatcher with nothing to
    /// gate it, which is the drift this whole module exists to prevent.
    #[test]
    fn every_command_has_a_table_row() {
        let commands = [
            SlashCommand::Help,
            SlashCommand::Clear,
            SlashCommand::Model(None),
            SlashCommand::Mode(None),
            SlashCommand::Effort(None),
            SlashCommand::Evolve {
                deep: false,
                description: "x".into(),
            },
            SlashCommand::Reload,
            SlashCommand::Plan,
            SlashCommand::Omakase,
            SlashCommand::Rewind(None),
            SlashCommand::Resume(None),
            SlashCommand::ResumeClaude(None),
            SlashCommand::Compact,
            SlashCommand::Agents,
            SlashCommand::Diff,
            SlashCommand::Todos,
            SlashCommand::Dashboard,
            SlashCommand::Cost,
            SlashCommand::Usage,
            SlashCommand::Computer,
            SlashCommand::Memory(MemoryAction::List),
            SlashCommand::Turing(TuringAction::Status),
            SlashCommand::Doctor,
            SlashCommand::Status,
            SlashCommand::Bashes,
            SlashCommand::Btw("x".into()),
            SlashCommand::Fork("x".into()),
            SlashCommand::Goal(None),
            SlashCommand::Publish { branch: None },
            SlashCommand::Fusion(FusionAction::Toggle),
            SlashCommand::Ultra(UltraAction::Toggle),
            SlashCommand::Provider(ProviderAction::Menu),
            SlashCommand::Server(ServerAction::Status),
            SlashCommand::Login {
                provider: "xai".into(),
                force: false,
            },
            SlashCommand::Settings,
            SlashCommand::ImportClaude(ImportSelection::default()),
            SlashCommand::Plugins(PluginsAction::List),
            SlashCommand::Vim,
            SlashCommand::View(None),
            SlashCommand::Quit,
            SlashCommand::Compat {
                name: "hooks".into(),
                args: String::new(),
            },
        ];
        for command in &commands {
            assert!(
                spec(command.name()).is_some(),
                "{command:?} names /{}, which is not in the table",
                command.name()
            );
        }
    }

    /// A picker command's bare form is refused for want of the choice a human
    /// would have made at the picker, which is a *usage* refusal, not a policy
    /// one. The allowlist has to tell them apart, or `/model` looks like `/quit`.
    #[test]
    fn a_picker_command_is_not_mistaken_for_one_the_agent_may_never_run() {
        assert!(
            SlashCommand::parse("/model")
                .unwrap()
                .unwrap()
                .agent_runnable()
                .is_err()
        );
        assert!(
            SlashCommand::parse("/model gpt-5")
                .unwrap()
                .unwrap()
                .agent_runnable()
                .is_ok()
        );
    }

    #[test]
    fn chat_mode_has_a_mode_argument_and_a_shorthand() {
        assert_eq!(
            SlashCommand::parse("/mode chat"),
            Some(Ok(SlashCommand::Mode(Some(Mode::Chat))))
        );
        assert_eq!(
            SlashCommand::parse("/chat"),
            Some(Ok(SlashCommand::Mode(Some(Mode::Chat))))
        );
        assert!(
            matches!(SlashCommand::parse("/mode chatty"), Some(Err(message)) if message.contains("genie|sovereign|chat"))
        );
    }

    #[test]
    fn non_slash_input_is_not_a_command_and_unknown_words_error() {
        assert_eq!(SlashCommand::parse("just a prompt"), None);
        assert_eq!(SlashCommand::parse(""), None);
        assert_eq!(
            SlashCommand::parse("  /help  "),
            Some(Ok(SlashCommand::Help))
        );
        assert!(
            matches!(SlashCommand::parse("/frobnicate"), Some(Err(message)) if message.contains("unknown command"))
        );
    }

    #[test]
    fn effort_parses_levels_aliases_and_any_case() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(parse("/effort"), Ok(SlashCommand::Effort(None)));
        assert_eq!(
            parse("/effort HIGH"),
            Ok(SlashCommand::Effort(Some(Some(ReasoningEffort::High))))
        );
        assert_eq!(
            parse("/effort med"),
            Ok(SlashCommand::Effort(Some(Some(ReasoningEffort::Medium))))
        );
        assert_eq!(
            parse("/effort xhigh"),
            Ok(SlashCommand::Effort(Some(Some(ReasoningEffort::Xhigh))))
        );
        assert_eq!(parse("/effort off"), Ok(SlashCommand::Effort(Some(None))));
        assert_eq!(
            parse("/effort default"),
            Ok(SlashCommand::Effort(Some(None)))
        );
        assert!(
            matches!(parse("/effort extreme"), Err(message) if message.contains("unknown effort"))
        );
    }

    #[test]
    fn evolve_requires_a_description_and_takes_deep() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/evolve add a linter tool"),
            Ok(SlashCommand::Evolve {
                deep: false,
                description: "add a linter tool".to_string(),
            })
        );
        assert_eq!(
            parse("/evolve --deep browser control"),
            Ok(SlashCommand::Evolve {
                deep: true,
                description: "browser control".to_string(),
            })
        );
        assert!(matches!(parse("/evolve"), Err(message) if message.contains("usage")));
        assert!(matches!(parse("/evolve --deep"), Err(message) if message.contains("usage")));
    }

    #[test]
    fn rewind_takes_a_turn_number_or_opens_the_picker() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(parse("/rewind"), Ok(SlashCommand::Rewind(None)));
        let some = |turn, what| Ok(SlashCommand::Rewind(Some((turn, what))));
        assert_eq!(parse("/rewind 3"), some(3, RewindWhat::Both));
        assert_eq!(parse("/rewind 3 code"), some(3, RewindWhat::Code));
        assert_eq!(parse("/rewind 4 summary"), some(4, RewindWhat::Summary));
        assert!(matches!(parse("/rewind 3 never"), Err(message) if message.contains("usage")));
        assert!(matches!(parse("/rewind three"), Err(message) if message.contains("usage")));
        assert!(matches!(parse("/rewind -1"), Err(message) if message.contains("usage")));
    }

    #[test]
    /// The two kinds it names are plugins, so the parse it exercises only
    /// exists on a build that has them. The arity and unknown-kind halves
    /// below hold either way and are covered by
    /// `an_unregistered_kind_parses_and_fails_later`.
    fn provider_add_parses_kind_and_arity() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/provider"),
            Ok(SlashCommand::Provider(ProviderAction::Menu))
        );
        assert_eq!(
            parse("/providers list"),
            Ok(SlashCommand::Provider(ProviderAction::List))
        );
        assert_eq!(
            parse("/provider add local ollama http://localhost:11434 qwen3:8b"),
            Ok(SlashCommand::Provider(ProviderAction::Add {
                name: "local".to_string(),
                kind: ProviderKind::OLLAMA,
                base_url: "http://localhost:11434".to_string(),
                model: "qwen3:8b".to_string(),
                api_key_env: None,
            }))
        );
        assert_eq!(
            parse("/provider add or openrouter https://openrouter.ai/api/v1 auto OPENROUTER_KEY"),
            Ok(SlashCommand::Provider(ProviderAction::Add {
                name: "or".to_string(),
                kind: ProviderKind::OPENROUTER,
                base_url: "https://openrouter.ai/api/v1".to_string(),
                model: "auto".to_string(),
                api_key_env: Some("OPENROUTER_KEY".to_string()),
            }))
        );
        assert_eq!(
            parse("/provider add openai sk-test"),
            Ok(SlashCommand::Provider(ProviderAction::Connect {
                what: "openai".to_string(),
                args: vec!["sk-test".to_string()],
            }))
        );
        assert_eq!(
            parse("/provider add"),
            Ok(SlashCommand::Provider(ProviderAction::Connect {
                what: String::new(),
                args: Vec::new(),
            }))
        );
        assert!(
            matches!(parse("/provider add x bogus url model env"), Err(message) if message.contains("unknown provider kind"))
        );
        assert!(matches!(parse("/provider use"), Err(message) if message.contains("usage")));
        assert!(
            matches!(parse("/provider frob"), Err(message) if message.contains("unknown /provider subcommand"))
        );
    }

    /// `/memory` lists, `/memory read <name>` shows one, `/memory forget
    /// <name>` deletes one. A subcommand without the name it needs is a usage
    /// error, not a memory named nothing.
    #[test]
    fn memory_parses_its_three_forms() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/memory"),
            Ok(SlashCommand::Memory(MemoryAction::List))
        );
        assert_eq!(
            parse("/memory read subagent-panes"),
            Ok(SlashCommand::Memory(MemoryAction::Read(
                "subagent-panes".to_string()
            )))
        );
        assert_eq!(
            parse("/memory forget subagent-panes"),
            Ok(SlashCommand::Memory(MemoryAction::Forget(
                "subagent-panes".to_string()
            )))
        );
        assert_eq!(
            parse("/memory read"),
            Err("usage: /memory read <name>".to_string())
        );
        assert_eq!(
            parse("/memory forget"),
            Err("usage: /memory forget <name>".to_string())
        );
        assert!(
            matches!(parse("/memory purge"), Err(message) if message.contains("unknown /memory subcommand"))
        );
    }

    #[test]
    fn parse_turing_status() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/turing"),
            Ok(SlashCommand::Turing(TuringAction::Status))
        );
        assert_eq!(
            parse("/turing status"),
            Ok(SlashCommand::Turing(TuringAction::Status))
        );
    }

    #[test]
    fn parse_turing_compile() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/turing compile"),
            Ok(SlashCommand::Turing(TuringAction::Compile(String::new())))
        );
        assert_eq!(
            parse("/turing compile write the README"),
            Ok(SlashCommand::Turing(TuringAction::Compile(
                "write the README".to_string()
            )))
        );
    }

    #[test]
    fn parse_turing_question_and_answer() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/turing question"),
            Ok(SlashCommand::Turing(TuringAction::Question))
        );
        assert_eq!(
            parse("/turing answer"),
            Err("usage: /turing answer <id> <text>".to_string())
        );
        assert_eq!(
            parse("/turing answer abc-123 short commits"),
            Ok(SlashCommand::Turing(TuringAction::Answer {
                id: "abc-123".to_string(),
                text: "short commits".to_string(),
            }))
        );
    }

    #[test]
    fn parse_turing_veto_and_endorse() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/turing veto src/jokes.rs --why the pun does not land"),
            Ok(SlashCommand::Turing(TuringAction::Veto {
                target: "src/jokes.rs".to_string(),
                why: "the pun does not land".to_string(),
                excerpt: None,
            }))
        );
        assert!(
            parse("/turing veto src/jokes.rs")
                .unwrap_err()
                .contains("--why")
        );
        assert_eq!(
            parse("/turing endorse src/ok.rs"),
            Ok(SlashCommand::Turing(TuringAction::Endorse {
                target: "src/ok.rs".to_string(),
            }))
        );
    }

    #[test]
    fn parse_turing_unknown_subcommand() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        let err = parse("/turing pair").unwrap_err();
        assert!(err.contains("unknown /turing subcommand"), "{err}");
    }

    /// `/btw` keeps the whole rest of the line (spaces and all) as the
    /// question, and refuses a bare `/btw` with a usage error.
    #[test]
    fn btw_keeps_the_full_question_and_refuses_an_empty_one() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/btw what is the default timeout?"),
            Ok(SlashCommand::Btw("what is the default timeout?".into()))
        );
        assert_eq!(
            parse("/btw   keep  internal   spaces?"),
            Ok(SlashCommand::Btw("keep  internal   spaces?".into()))
        );
        assert_eq!(parse("/btw"), Err("usage: /btw <question>".to_string()));
        assert_eq!(parse("/btw   "), Err("usage: /btw <question>".to_string()));
        // A side question is the user's call, the agent may not queue one.
        assert!(SlashCommand::Btw("hi".into()).agent_runnable().is_err());
    }

    /// `/fork` keeps the whole rest of the line as the side-quest brief, and
    /// refuses a bare `/fork` with a usage error. The agent may not invoke it
    /// (it already has `spawn_subagent`).
    #[test]
    fn view_takes_compact_full_or_nothing_and_is_not_compact() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(parse("/view"), Ok(SlashCommand::View(None)));
        assert_eq!(parse("/view compact"), Ok(SlashCommand::View(Some(true))));
        assert_eq!(parse("/view full"), Ok(SlashCommand::View(Some(false))));
        assert_eq!(
            parse("/view tiny"),
            Err("usage: /view [compact|full]".to_string())
        );
        // `/compact` summarises the model's context; it is not this.
        assert_eq!(parse("/compact"), Ok(SlashCommand::Compact));
        assert!(SlashCommand::View(None).agent_runnable().is_err());
    }

    #[test]
    fn fork_keeps_the_full_task_and_refuses_an_empty_one() {
        let parse = |line: &str| SlashCommand::parse(line).expect("a slash command");
        assert_eq!(
            parse("/fork read the docs and summarize auth"),
            Ok(SlashCommand::Fork(
                "read the docs and summarize auth".into()
            ))
        );
        assert_eq!(
            parse("/fork   keep  internal   spaces"),
            Ok(SlashCommand::Fork("keep  internal   spaces".into()))
        );
        assert_eq!(parse("/fork"), Ok(SlashCommand::compat("branch", "")));
        assert_eq!(parse("/fork   "), Ok(SlashCommand::compat("branch", "")));
        assert!(SlashCommand::Fork("hi".into()).agent_runnable().is_err());
    }

    #[test]
    fn claude_code_names_parse_to_wizards_commands() {
        let parse = |line: &str| {
            SlashCommand::parse(line)
                .expect("a command")
                .expect("parses")
        };
        assert_eq!(parse("/reset"), SlashCommand::Clear);
        assert_eq!(parse("/new"), SlashCommand::Clear);
        assert_eq!(parse("/continue"), SlashCommand::Resume(None));
        assert_eq!(
            parse("/continue abc"),
            SlashCommand::Resume(Some("abc".into()))
        );
        assert_eq!(parse("/undo"), SlashCommand::Rewind(None));
        assert_eq!(parse("/stats"), SlashCommand::Usage);
        assert_eq!(parse("/tasks"), SlashCommand::Bashes);
        assert_eq!(parse("/checkup"), SlashCommand::Doctor);
        assert_eq!(parse("/config"), SlashCommand::Settings);
        assert_eq!(parse("/reload-plugins"), SlashCommand::Reload);
        assert_eq!(parse("/reload-skills"), SlashCommand::Reload);
        assert_eq!(parse("/list-agents"), SlashCommand::Agents);
        assert_eq!(
            parse("/subtask read  the docs"),
            SlashCommand::Fork("read  the docs".into()),
            "the task keeps its spacing"
        );
        assert_eq!(
            parse("/bug it broke"),
            SlashCommand::Compat {
                name: "feedback".into(),
                args: "it broke".into()
            }
        );
        assert_eq!(
            parse("/marketplace add o/r"),
            SlashCommand::Compat {
                name: "plugin".into(),
                args: "marketplace add o/r".into()
            }
        );
    }

    #[test]
    fn an_alias_is_not_a_word_a_plugin_may_take() {
        assert!(plugin::is_builtin("reset"));
        assert!(plugin::is_builtin("context"));
    }

    #[test]
    fn the_wire_value_says_who_executes_a_command() {
        assert_eq!(Execution::Agent.wire(), "server");
        assert_eq!(Execution::Ui.wire(), "client");
        assert_eq!(Execution::Unavailable.wire(), "unavailable");
        assert_eq!(spec("goal").map(|spec| spec.gui), Some(Execution::Agent));
        assert_eq!(spec("diff").map(|spec| spec.gui), Some(Execution::Ui));
        assert_eq!(
            spec("vim").map(|spec| spec.gui),
            Some(Execution::Unavailable)
        );
        assert!(spec("frobnicate").is_none());
    }

    /// The terminal runs every command it offers. Only the *browser* has rows
    /// with nowhere to land, and the columns say which, so a third surface
    /// declares its gaps here rather than discovering them as silence.
    #[test]
    fn each_surface_declares_its_gaps_in_the_table() {
        for spec in COMMANDS {
            assert_ne!(
                spec.tui,
                Execution::Unavailable,
                "/{} is offered in the terminal, so the terminal runs it",
                spec.name
            );
        }
        let missing: Vec<&str> = commands_for(Surface::Gui, Execution::Unavailable)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(missing, ["vim", "ui", "view", "quit", "exit"]);
    }

    // --- loading ---

    #[test]
    fn loads_commands_from_md_files_with_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("commands");
        write(
            &dir,
            "review.md",
            "---\ndescription: review the diff\n---\nReview this: $ARGUMENTS",
        );
        write(&dir, "notes.txt", "not a command");
        let commands = load_from_dirs(&[dir]);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "review");
        assert_eq!(commands[0].description.as_deref(), Some("review the diff"));
        assert_eq!(commands[0].template, "Review this: $ARGUMENTS");
        assert!(commands[0].expects_args());
    }

    #[test]
    fn command_without_frontmatter_has_no_description() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("commands");
        write(&dir, "ship.md", "Commit and push everything.");
        let commands = load_from_dirs(&[dir]);
        assert_eq!(commands[0].name, "ship");
        assert_eq!(commands[0].description, None);
        assert!(!commands[0].expects_args());
    }

    #[test]
    fn an_edited_claude_command_beats_its_older_imported_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("claude");
        let wizard = tmp.path().join("wizard");
        write(&wizard, "ship.md", "old imported copy");
        write(&wizard, "mine.md", "wizard only");
        write(&claude, "ship.md", "edited since the import");
        write(&claude, "tidy.md", "claude only");
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(wizard.join("ship.md"))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        let commands = user_commands(Some(&claude), Some(&wizard));
        let template = |name: &str| {
            commands
                .iter()
                .find(|c| c.name == name)
                .map(|c| c.template.clone())
        };
        assert_eq!(template("ship").as_deref(), Some("edited since the import"));
        assert_eq!(template("mine").as_deref(), Some("wizard only"));
        assert_eq!(template("tidy").as_deref(), Some("claude only"));
        // Nothing was removed or rewritten.
        assert_eq!(
            std::fs::read_to_string(wizard.join("ship.md")).unwrap(),
            "old imported copy"
        );
    }

    #[test]
    fn a_wizard_command_edited_after_the_claude_one_keeps_winning() {
        let tmp = tempfile::tempdir().unwrap();
        let claude = tmp.path().join("claude");
        let wizard = tmp.path().join("wizard");
        write(&claude, "ship.md", "claude version");
        write(&wizard, "ship.md", "my own edit");
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(claude.join("ship.md"))
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        let commands = user_commands(Some(&claude), Some(&wizard));
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].template, "my own edit");
    }

    #[test]
    fn project_commands_shadow_global_on_name_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let global = tmp.path().join("global");
        let project = tmp.path().join("project");
        write(&global, "deploy.md", "global deploy");
        write(&global, "lint.md", "global lint");
        write(&project, "deploy.md", "project deploy");
        let commands = load_from_dirs(&[global, project]);
        assert_eq!(commands.len(), 2);
        let deploy = commands.iter().find(|c| c.name == "deploy").unwrap();
        assert_eq!(deploy.template, "project deploy");
        assert!(commands.iter().any(|c| c.name == "lint"));
    }

    #[test]
    fn missing_directories_load_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let commands = load_from_dirs(&[tmp.path().join("absent")]);
        assert!(commands.is_empty());
    }

    // --- template expansion ---

    #[test]
    fn arguments_placeholder_takes_everything_after_the_name() {
        assert_eq!(
            expand_template("Fix: $ARGUMENTS", "the login bug now"),
            "Fix: the login bug now"
        );
    }

    #[test]
    fn positional_placeholders_split_on_whitespace() {
        assert_eq!(
            expand_template("from $1 to $2 ($ARGUMENTS)", "main release"),
            "from main to release (main release)"
        );
    }

    #[test]
    fn missing_positionals_expand_to_empty() {
        assert_eq!(expand_template("a=$1 b=$2 c=$3", "only"), "a=only b= c=");
    }

    #[test]
    fn dollar_in_arguments_is_not_reexpanded() {
        assert_eq!(expand_template("run $1", "$2"), "run $2");
        assert_eq!(
            expand_template("say $ARGUMENTS", "$1 literal"),
            "say $1 literal"
        );
    }

    #[test]
    fn bare_dollar_and_unknown_placeholders_pass_through() {
        assert_eq!(
            expand_template("price $0 and $x end$", "y"),
            "price $0 and $x end$"
        );
    }

    #[test]
    fn pi_templates_expand_every_pi_placeholder() {
        let pi = |t: &str, a: &str| expand_pi_template(t, a);
        assert_eq!(pi("$1|$2|$3", "a 'b c' \"d\""), "a|b c|d");
        assert_eq!(pi("$@ / $ARGUMENTS", "x  y"), "x y / x y");
        assert_eq!(pi("${1:-none} ${2:-none}", "one"), "one none");
        assert_eq!(pi("${@:-nothing}", ""), "nothing");
        assert_eq!(pi("${ARGUMENTS:-nothing}", "a"), "a");
        assert_eq!(pi("${@:2}", "a b c d"), "b c d");
        assert_eq!(pi("${@:2:2}", "a b c d"), "b c");
        assert_eq!(pi("${@:0}", "a b"), "a b");
        assert_eq!(pi("${@:9}", "a b"), "");
        assert_eq!(pi("$10", "1 2 3 4 5 6 7 8 9 ten"), "ten");
        // Not Pi placeholders: left exactly as written.
        assert_eq!(pi("${HOME} ${1} $x $", "a"), "${HOME} ${1} $x $");
        // One pass: an argument that looks like a placeholder stays literal.
        assert_eq!(pi("say $1", "$@"), "say $@");
        // The plain Wizard expander still leaves Pi syntax alone.
        assert_eq!(expand_template("$@ ${1:-x}", "a"), "$@ ${1:-x}");
    }

    #[test]
    fn only_pi_syntax_commands_use_the_pi_expander() {
        let dir = std::env::temp_dir().join(format!("wizard-pi-cmd-{}", uuid::Uuid::new_v4()));
        write(&dir, "pi.md", "---\nsyntax: pi\n---\nGo ${1:-home} $@");
        write(&dir, "plain.md", "Go ${1:-home} $@");
        let commands = load_from_dirs(std::slice::from_ref(&dir));
        assert_eq!(expand_custom("/pi", &commands).as_deref(), Some("Go home "));
        assert_eq!(
            expand_custom("/plain now", &commands).as_deref(),
            Some("Go ${1:-home} $@\n\nARGUMENTS: now")
        );
        let pi = commands.iter().find(|c| c.name == "pi").unwrap();
        assert!(pi.pi_syntax && pi.expects_args());
        let plain = commands.iter().find(|c| c.name == "plain").unwrap();
        assert!(!plain.pi_syntax && !plain.expects_args());
        std::fs::remove_dir_all(dir).ok();
    }

    /// Arguments typed after a command whose template has no placeholder are appended, so
    /// they are not lost.
    #[test]
    fn arguments_without_a_placeholder_are_appended() {
        let command = CustomCommand {
            name: "review".into(),
            description: None,
            template: "Review the staged diff.\n".into(),
            path: PathBuf::from("review.md"),
            pi_syntax: false,
        };
        assert_eq!(command.expand(""), "Review the staged diff.\n");
        assert_eq!(
            command.expand("focus on errors"),
            "Review the staged diff.\n\nARGUMENTS: focus on errors"
        );
    }

    #[test]
    fn expand_custom_matches_by_name() {
        let commands = vec![CustomCommand {
            pi_syntax: false,
            name: "review".into(),
            description: None,
            template: "Review $ARGUMENTS carefully.".into(),
            path: PathBuf::new(),
        }];
        assert_eq!(
            expand_custom("/review src/app.rs", &commands).as_deref(),
            Some("Review src/app.rs carefully.")
        );
        assert_eq!(expand_custom("/other x", &commands), None);
        assert_eq!(expand_custom("not a command", &commands), None);
    }

    // --- @file references ---

    #[test]
    fn existing_file_expands_to_a_fenced_block() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("notes.md"), "hello world\n").unwrap();
        let out = expand_file_refs("see @notes.md please", tmp.path());
        assert_eq!(out.text, "see ```notes.md\nhello world\n``` please");
        assert!(out.images.is_empty());
    }

    #[test]
    fn missing_file_token_passes_through() {
        let tmp = tempfile::tempdir().unwrap();
        let out = expand_file_refs("see @missing.md please", tmp.path());
        assert_eq!(out.text, "see @missing.md please");
        assert!(out.images.is_empty());
    }

    #[test]
    fn double_at_escapes_and_emails_pass_through() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("real.md"), "x").unwrap();
        let out = expand_file_refs("@@real.md and user@host.com and a lone @", tmp.path());
        assert_eq!(out.text, "@@real.md and user@host.com and a lone @");
    }

    #[test]
    fn oversized_file_is_capped_with_a_truncation_note() {
        let tmp = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_FILE_REF_BYTES + 1000);
        std::fs::write(tmp.path().join("big.txt"), &big).unwrap();
        let out = expand_file_refs("@big.txt", tmp.path());
        assert!(out.text.contains("… [truncated at 50KB]"));
        assert!(out.text.len() < big.len() + 200);
    }

    #[test]
    fn resolve_handles_tilde_absolute_and_relative_paths() {
        let root = Path::new("/project");
        if let Some(home) = crate::platform::paths::home_dir() {
            assert_eq!(resolve("~/notes.md", root), home.join("notes.md"));
        }
        assert_eq!(resolve("/etc/hosts", root), PathBuf::from("/etc/hosts"));
        assert_eq!(resolve("src/lib.rs", root), root.join("src/lib.rs"));
    }

    #[test]
    fn absolute_paths_resolve_as_is() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("abs.txt");
        std::fs::write(&file, "absolute").unwrap();
        let input = format!("@{}", file.display());
        let out = expand_file_refs(&input, Path::new("/elsewhere"));
        assert!(out.text.contains("absolute"));
    }

    #[test]
    fn image_extensions_attach_path_and_placeholder() {
        let tmp = tempfile::tempdir().unwrap();
        let shot = tmp.path().join("shot.png");
        std::fs::write(&shot, [0x89u8, b'P', b'N', b'G']).unwrap();
        let out = expand_file_refs("look at @shot.png", tmp.path());
        assert_eq!(out.text, "look at [image: shot.png]");
        assert_eq!(out.images.len(), 1);
        assert_eq!(
            out.images[0],
            shot.resolved().unwrap_or(shot),
            "image path is absolute"
        );
    }

    #[test]
    fn cap_lands_on_a_char_boundary() {
        // '€' is 3 bytes; a cap that falls mid-char must back off, not panic.
        let raw = "€€€";
        let (cut, truncated) = cap_bytes(raw, 4);
        assert_eq!(cut, "€");
        assert!(truncated);
        let (whole, truncated) = cap_bytes(raw, 9);
        assert_eq!(whole, raw);
        assert!(!truncated);
    }

    #[test]
    fn directories_pass_through() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("subdir")).unwrap();
        let out = expand_file_refs("@subdir", tmp.path());
        assert_eq!(out.text, "@subdir");
        assert!(out.images.is_empty());
    }

    #[test]
    fn embedded_fences_get_a_longer_fence() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("doc.md"), "```rust\ncode\n```\n").unwrap();
        let out = expand_file_refs("@doc.md", tmp.path());
        assert!(out.text.starts_with("````doc.md\n"), "got: {}", out.text);
        assert!(out.text.ends_with("````"), "got: {}", out.text);
    }

    #[test]
    fn multiline_input_preserves_whitespace() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("f.txt"), "F").unwrap();
        let out = expand_file_refs("line one\n  @f.txt\nline three", tmp.path());
        assert_eq!(out.text, "line one\n  ```f.txt\nF\n```\nline three");
    }

    // --- the shared pipeline ---

    #[test]
    fn preprocess_expands_commands_then_file_refs() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("ctx.txt"), "context").unwrap();
        let commands = vec![CustomCommand {
            pi_syntax: false,
            name: "with-ctx".into(),
            description: None,
            template: "Use @ctx.txt for $ARGUMENTS".into(),
            path: PathBuf::new(),
        }];
        let out = preprocess("/with-ctx the task", &commands, tmp.path());
        assert!(out.text.contains("context"), "got: {}", out.text);
        assert!(out.text.ends_with("for the task"), "got: {}", out.text);
        assert!(out.images.is_empty());
    }

    #[test]
    fn preprocess_passes_plain_prompts_through() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            preprocess("just a prompt", &[], tmp.path()),
            Preprocessed::text_only("just a prompt")
        );
        assert_eq!(
            preprocess("/unknown cmd", &[], tmp.path()),
            Preprocessed::text_only("/unknown cmd")
        );
    }

    #[test]
    fn preprocess_collects_image_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.png"), b"png").unwrap();
        std::fs::write(tmp.path().join("b.webp"), b"webp").unwrap();
        let out = preprocess("compare @a.png and @b.webp", &[], tmp.path());
        assert!(out.text.contains("[image: a.png]"));
        assert!(out.text.contains("[image: b.webp]"));
        assert_eq!(out.images.len(), 2);
    }

    /// A `/name` no command, custom command or path answers to is unknown; the rest are not.
    #[cfg(unix)]
    #[test]
    fn unknown_commands_are_the_ones_nothing_runs() {
        let custom = vec![CustomCommand {
            name: "deploy".into(),
            description: None,
            template: "deploy $ARGUMENTS".into(),
            path: std::path::PathBuf::from("deploy.md"),
            pi_syntax: false,
        }];
        assert_eq!(unknown("/zzzfoo", &custom), Some("zzzfoo"));
        assert_eq!(unknown("/zzcontext please", &custom), Some("zzcontext"));
        assert_eq!(
            unknown("/context please", &custom),
            None,
            "a Claude Code command is known"
        );
        assert_eq!(unknown("/reset", &custom), None, "and so are its aliases");
        assert_eq!(unknown("/deploy prod", &custom), None);
        assert_eq!(
            unknown("/login xai", &custom),
            None,
            "known, refused by name later"
        );
        assert_eq!(unknown("/tmp what is here", &custom), None, "a path");
        assert_eq!(unknown("/etc/hosts is wrong", &custom), None);
        assert_eq!(unknown("what does /zzz do", &custom), None);
    }
}

/// The full looks under `looks/` print hints like "Run /diff": every `/name` one of them shows
/// has to be a command someone answers there, or the hint is a dead end.
#[cfg(test)]
mod look_hints {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::{Surface, available};

    const LOOKS: &[&str] = &["openw", "codexw", "grokw", "piw", "claudew", "wizard-tui"];
    /// Path segments that read like a command inside a string.
    const PATHS: &[&str] = &["proc", "tmp"];

    fn crates() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("looks/crates")
    }

    /// The first string of every tuple in the `[...]` after `marker`.
    fn tuple_names(src: &str, marker: &str) -> Vec<String> {
        let Some(at) = src.find(marker) else {
            return Vec::new();
        };
        let body = &src[at + marker.len()..];
        let body = &body[..body
            .find("\n];")
            .or_else(|| body.find("])"))
            .unwrap_or(body.len())];
        let mut names = Vec::new();
        let mut rest = body;
        while let Some(open) = rest.find('(') {
            let after = rest[open + 1..].trim_start();
            if let Some((name, _)) = after.strip_prefix('"').and_then(|s| s.split_once('"')) {
                names.push(name.to_string());
            }
            rest = &rest[open + 1..];
        }
        names
    }

    fn extras(look: &str) -> Vec<String> {
        let src = std::fs::read_to_string(crates().join(look).join("src/commands.rs"))
            .unwrap_or_default();
        ["EXTRAS: &[(&str, &str, &str)] = &[", "extras(&["]
            .iter()
            .flat_map(|m| tuple_names(&src, m))
            .collect()
    }

    /// The string literals of `src`, minus comments and a trailing `#[cfg(test)] mod`.
    fn literals(src: &str) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        let mut lines = src.lines().enumerate().peekable();
        while let Some((i, line)) = lines.next() {
            let t = line.trim_start();
            if t.starts_with("#[cfg(test)]")
                && lines
                    .peek()
                    .is_some_and(|(_, l)| l.trim_start().starts_with("mod "))
            {
                break;
            }
            if t.starts_with("//") {
                continue;
            }
            let mut chars = line.chars().peekable();
            let mut cur: Option<String> = None;
            while let Some(c) = chars.next() {
                match (&mut cur, c) {
                    (None, '"') => cur = Some(String::new()),
                    (None, '/') if chars.peek() == Some(&'/') => break,
                    (Some(s), '\\') => {
                        s.push(c);
                        if let Some(n) = chars.next() {
                            s.push(n);
                        }
                    }
                    (Some(s), '"') => {
                        out.push((i + 1, std::mem::take(s)));
                        cur = None;
                    }
                    (Some(s), _) => s.push(c),
                    (None, _) => {}
                }
            }
        }
        out
    }

    /// Each `/name` in `text` that stands alone, not inside a path or a URL.
    fn slash_words(text: &str) -> Vec<String> {
        let b = text.as_bytes();
        let mut out = Vec::new();
        for (i, _) in text.match_indices('/') {
            let before = i.checked_sub(1).map(|j| b[j]);
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || b"./~@:-_{}<\\".contains(&c)) {
                continue;
            }
            let name: String = text[i + 1..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-')
                .collect();
            if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
                continue;
            }
            let after = &text[i + 1 + name.len()..];
            let mut next = after.chars();
            let path = match next.next() {
                Some('/' | '_') => true,
                Some(c) if c.is_ascii_alphanumeric() => true,
                Some('.') => next.next().is_some_and(|c| c.is_ascii_alphanumeric()),
                _ => false,
            };
            if !path {
                out.push(name);
            }
        }
        out
    }

    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs")
                && p.file_name().is_some_and(|n| n != "tests.rs")
            {
                out.push(p);
            }
        }
    }

    #[test]
    fn every_command_a_look_names_exists() {
        let root = crates();
        if !root.is_dir() {
            // a packaged crate has no looks/
            return;
        }
        let shared_src =
            std::fs::read_to_string(root.join("agent-core/src/commands.rs")).expect("agent-core");
        let shared = tuple_names(&shared_src, "pub const SHARED: &[(&str, &str, &str)] = &[");
        assert!(shared.contains(&"model".to_string()), "{shared:?}");
        let wizard: BTreeSet<String> = available(Surface::Acp)
            .into_iter()
            .map(|c| c.name)
            .collect();
        let mut dead = Vec::new();
        for look in LOOKS {
            let ok: BTreeSet<String> = wizard
                .iter()
                .cloned()
                .chain(shared.iter().cloned())
                .chain(extras(look))
                .chain(PATHS.iter().map(|p| p.to_string()))
                .collect();
            let mut files = Vec::new();
            sources(&root.join(look).join("src"), &mut files);
            assert!(!files.is_empty(), "{look} has no sources");
            for f in files {
                let src = std::fs::read_to_string(&f).unwrap();
                for (line, lit) in literals(&src) {
                    for name in slash_words(&lit) {
                        if !ok.contains(&name) {
                            let at = f.strip_prefix(&root).unwrap_or(&f).display();
                            dead.push(format!("{at}:{line}: /{name} in {lit:?}"));
                        }
                    }
                }
            }
        }
        assert!(
            dead.is_empty(),
            "looks name commands nobody answers:\n{}",
            dead.join("\n")
        );
    }

    #[test]
    fn the_scanner_finds_commands_and_skips_paths() {
        assert_eq!(
            slash_words("Run /diff, or /fusion config."),
            ["diff", "fusion"]
        );
        assert!(slash_words("src/main.rs ~/.wizard/x /tmp/a {d}/themes http://x.io/y").is_empty());
        assert_eq!(slash_words("`/feedback`!"), ["feedback"]);
        assert_eq!(
            literals("let a = \"/one\"; // \"/two\"\n#[cfg(test)]\nmod tests { \"/three\" }"),
            [(1, "/one".to_string())]
        );
        assert_eq!(
            tuple_names(
                "extras(&[\n    (\"cls\", \"\", \"x\"),\n    (\n        \"b\",\n    ),\n])",
                "extras(&["
            ),
            ["cls", "b"]
        );
    }
}

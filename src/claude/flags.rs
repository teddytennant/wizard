//! Claude Code's command-line flags, accepted by Wizard.
//!
//! Each flag does one of two things, and `docs/claude-code-parity.md` lists
//! which: it maps onto something Wizard has (`--model`, `--effort`,
//! `--max-turns`, `--add-dir`, `--system-prompt`,
//! `--dangerously-skip-permissions`, ...), or it is accepted and reported on
//! stderr as not supported. Nothing is silently dropped.
//!
//! Settings that other subsystems read are published as environment variables
//! before the runtime starts ([`ClaudeFlags::publish`]), the way `--harness-dir`
//! and `--token-profile` already are. That way a subagent or a fleet worker,
//! which are Wizard processes, inherits them.

use crate::platform::paths::Resolve as _;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::Args;

use crate::config::{Config, ReasoningEffort, StepBudget};

/// `--input-format` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum InputFormat {
    #[default]
    Text,
    /// One JSON object per line; `{"type":"user","message":{"content":...}}`
    /// lines are the prompt.
    StreamJson,
}

#[derive(Debug, Clone, Default, Args)]
pub struct ClaudeFlags {
    /// The task, as plain words: `wizard fix the failing test`. It opens the
    /// terminal UI on the task, and without a terminal is the same as `-p`.
    #[arg(value_name = "PROMPT")]
    pub task: Vec<String>,

    /// Print the answer and exit. The prompt comes from `-p`, the words after
    /// the flags, or stdin. Runs headless whatever the saved mode is.
    #[arg(long)]
    pub print: bool,

    /// Continue the most recent conversation in this directory.
    #[arg(short = 'c', long = "continue")]
    pub continue_session: bool,

    /// Resume the session with this id. Written as `--resume <id>` and
    /// rewritten to this by the argument pre-pass.
    #[arg(long, hide = true, value_name = "ID")]
    pub resume_id: Option<String>,

    /// How `-p` reads its prompt on stdin.
    #[arg(long, value_enum, value_name = "FORMAT")]
    pub input_format: Option<InputFormat>,

    /// Replace the system prompt with this text.
    #[arg(long, value_name = "PROMPT")]
    pub system_prompt: Option<String>,

    /// Replace the system prompt with the contents of this file.
    #[arg(long, value_name = "FILE")]
    pub system_prompt_file: Option<PathBuf>,

    /// Add this text to the system prompt.
    #[arg(long, value_name = "PROMPT")]
    pub append_system_prompt: Option<String>,

    /// Add the contents of this file to the system prompt.
    #[arg(long, value_name = "FILE")]
    pub append_system_prompt_file: Option<PathBuf>,

    /// More directories the agent should work in.
    #[arg(long, num_args = 1.., value_name = "DIR")]
    pub add_dir: Vec<PathBuf>,

    /// Model for this run, instead of the active provider's.
    #[arg(long, value_name = "MODEL")]
    pub model: Option<String>,

    /// Reasoning effort for this run: low, medium, high, xhigh or max.
    #[arg(long, value_name = "LEVEL", value_parser = effort_flag)]
    pub effort: Option<String>,

    /// Most agent steps (model calls with tool use) a turn may take.
    #[arg(long, value_name = "N", value_parser = turns_flag)]
    pub max_turns: Option<u32>,

    /// Context size compaction counts for this run: `auto`, or a token count
    /// such as `200k` or `1m`.
    #[arg(long, value_name = "auto|TOKENS")]
    pub autocompact: Option<String>,

    /// MCP servers for this run, from JSON files or JSON strings.
    #[arg(long, num_args = 1.., value_name = "FILE_OR_JSON")]
    pub mcp_config: Vec<String>,

    /// Use only the `--mcp-config` servers.
    #[arg(long)]
    pub strict_mcp_config: bool,

    /// Define subagents for this run as JSON: `{"name": {"description": ..., "prompt": ...}}`.
    #[arg(long, value_name = "JSON")]
    pub agents: Option<String>,

    /// Load a Claude-format plugin directory for this run (repeatable).
    #[arg(long, value_name = "DIR")]
    pub plugin_dir: Vec<PathBuf>,

    /// Ask for the final answer as JSON matching this schema.
    #[arg(long, value_name = "SCHEMA")]
    pub json_schema: Option<String>,

    /// Work in a new git worktree under `.claude/worktrees/<name>`.
    #[arg(short = 'w', long, num_args = 0..=1, value_name = "NAME")]
    pub worktree: Option<Option<String>>,

    /// No automatic discovery of instruction files, `.claude` commands,
    /// agents, plugins or `.mcp.json`.
    #[arg(long)]
    pub bare: bool,

    /// `--bare`, and also none of Wizard's own project customizations.
    #[arg(long)]
    pub safe_mode: bool,

    /// Turn off custom slash commands and skills.
    #[arg(long)]
    pub disable_slash_commands: bool,

    /// More logging, to the log file.
    #[arg(long)]
    pub verbose: bool,

    /// Debug logging, optionally a filter: `--debug=agent`.
    #[arg(short = 'd', long, num_args = 0..=1, require_equals = true, value_name = "FILTER")]
    pub debug: Option<Option<String>>,

    /// Same as `--permission-mode bypassPermissions`.
    #[arg(long)]
    pub dangerously_skip_permissions: bool,

    /// Accepted for the stream-json formats, which already carry everything.
    #[arg(long, hide = true)]
    pub include_partial_messages: bool,
    #[arg(long, hide = true)]
    pub include_hook_events: bool,

    /// The built-in tools to leave available: `""` for none, `default` for all,
    /// or names such as `Bash,Edit,Read`. MCP tools are not affected.
    #[arg(long, num_args = 0.., value_name = "TOOLS")]
    pub tools: Option<Vec<String>>,

    /// MCP tool (`mcp__server__tool`) that answers permission requests no
    /// one is available to answer.
    #[arg(long, value_name = "TOOL")]
    pub permission_prompt_tool: Option<String>,

    /// Which settings layers to read: any of `user`, `project`, `local`,
    /// comma separated. `--settings` and managed settings are always read.
    #[arg(long, value_name = "SOURCES")]
    pub setting_sources: Option<String>,

    /// Beta features to send in the `anthropic-beta` header, with the
    /// `anthropic` provider.
    #[arg(long, num_args = 1.., value_name = "BETAS")]
    pub betas: Vec<String>,

    /// Accepted: `bypassPermissions` is always a mode you may choose.
    #[arg(long, hide = true)]
    pub allow_dangerously_skip_permissions: bool,
    #[arg(long, hide = true)]
    pub replay_user_messages: bool,

    /// The model the agent may ask for a second opinion through the
    /// `advisor` tool: a provider name, `provider/model`, or a model tag. Same
    /// as `advisorModel` in settings, for this run.
    #[arg(long, value_name = "MODEL")]
    pub advisor: Option<String>,

    /// Use this session id (letters, digits, `-`, `_`, `.`) for a new session.
    /// With `--resume` or `--continue` it needs `--fork-session`.
    #[arg(long, value_name = "ID")]
    pub session_id: Option<String>,

    /// A display name for the session, shown by `/resume` and accepted by
    /// `--resume <name>`.
    #[arg(short = 'n', long, value_name = "NAME")]
    pub name: Option<String>,

    /// With `--resume` or `--continue`: start a new session that holds a copy
    /// of that conversation instead of continuing the original.
    #[arg(long)]
    pub fork_session: bool,

    /// Do not keep the session: the file is removed when a `--print` run ends.
    #[arg(long)]
    pub no_session_persistence: bool,

    /// With `--print`: models to switch to, in order, when the first one keeps
    /// failing. Comma separated.
    #[arg(long, value_name = "MODELS")]
    pub fallback_model: Option<String>,

    /// With `--print`: stop the run once its estimated cost passes this many
    /// dollars.
    #[arg(long, value_name = "USD", value_parser = budget_flag)]
    pub max_budget_usd: Option<f64>,

    /// Extra settings for this run: a Claude Code `settings.json` path or a
    /// JSON string. Read after the project's files.
    #[arg(long, value_name = "FILE_OR_JSON")]
    pub settings: Option<String>,

    /// Run the session as this agent: its system prompt is added to the
    /// session's. Names a built-in, `.claude/agents` or `--agents` agent.
    #[arg(long, value_name = "NAME")]
    pub agent: Option<String>,
}

pub use crate::config::flag_env as env;
pub use crate::config::flag_env::SEP;

impl ClaudeFlags {
    /// The words after the flags, as one prompt.
    pub fn task_text(&self) -> Option<String> {
        let text = self.task.join(" ");
        (!text.trim().is_empty()).then_some(text)
    }

    /// The models `--fallback-model` names, in the order to try them.
    pub fn fallback_models(&self) -> Vec<String> {
        use std::io::IsTerminal;
        let from_settings = std::env::current_dir()
            .ok()
            .and_then(|root| {
                crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused)
                    .fallback_model
            })
            .filter(|_| self.print || !std::io::stdout().is_terminal());
        self.fallback_model
            .clone()
            .or(from_settings)
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Every agent `--agent` can name: the built-ins, `.claude/agents`
    /// (user, project and plugins) and `--agents`.
    pub fn known_agents(&self) -> Vec<crate::agent::subagent::SubagentConfig> {
        let root = std::env::current_dir().unwrap_or_default();
        let mut agents = crate::agent::subagent::builtin_configs();
        agents.extend(crate::claude::dir::agents::available(&root));
        if let Some(json) = &self.agents {
            agents.extend(crate::claude::dir::agents::from_json(json));
        }
        agents
    }

    /// The system-prompt text `--agent` adds: the agent's own prompt, framed
    /// as the role this session plays. `None` when no agent was named or none
    /// matches (the caller reports that, see [`prepare`]).
    pub fn agent_prompt(&self) -> Option<String> {
        let from_settings = self.agent.is_none().then(settings_agent).flatten();
        let name = self.agent.as_deref().or(from_settings.as_deref())?;
        // The last definition wins, the way a project shadows the user's.
        // Claude Code's three built-ins all run the one built-in worker here.
        let name = match name {
            "general-purpose" | "Explore" | "Plan" => "worker",
            other => other,
        };
        let agent = self
            .known_agents()
            .into_iter()
            .rev()
            .find(|agent| agent.name == name)?;
        Some(format!(
            "You are running as the '{}' agent: {}\n\n{}",
            agent.name,
            agent.description.trim(),
            agent.system_prompt.trim()
        ))
    }

    /// Text added to the system prompt for this run: the `--agent` role,
    /// `--append-system-prompt` (file text first), the schema request, and
    /// `--add-dir`.
    pub fn appended_prompt(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(prompt) = self.agent_prompt() {
            parts.push(prompt);
        }
        if let Some(path) = &self.append_system_prompt_file {
            match std::fs::read_to_string(path) {
                Ok(text) => parts.push(text.trim().to_string()),
                Err(err) => {
                    crate::platform::stdio::eprint_line(&format!(
                        "wizard: --append-system-prompt-file {}: {err}",
                        path.display()
                    ));
                    std::process::exit(2);
                }
            }
        }
        if let Some(text) = &self.append_system_prompt {
            parts.push(text.trim().to_string());
        }
        if !self.add_dir.is_empty() {
            let dirs: Vec<String> = self
                .add_dir
                .iter()
                .map(|dir| {
                    dir.resolved()
                        .unwrap_or_else(|_| dir.clone())
                        .display()
                        .to_string()
                })
                .collect();
            parts.push(format!(
                "Additional working directories for this session: {}. Use absolute paths for them.",
                dirs.join(", ")
            ));
        }
        if let Some(schema) = &self.json_schema {
            parts.push(format!(
                "Your final message must be a single JSON value that validates against this JSON \
                 Schema, with no text around it:\n{schema}"
            ));
        }
        parts.retain(|part| !part.is_empty());
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// The names `--tools` leaves available, split on commas and spaces.
    /// `None` is every tool: the flag is absent, or says `default`.
    pub fn tool_filter(&self) -> Option<Vec<String>> {
        let values = self.tools.as_ref()?;
        let names: Vec<String> = values
            .iter()
            .flat_map(|value| value.split([',', ' ']))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        if names.iter().any(|name| name == "default") {
            return None;
        }
        Some(names)
    }

    /// Publish what other subsystems read as environment variables.
    ///
    /// # Safety
    ///
    /// Writes the process environment, so it must run before any other thread
    /// exists: first thing in `main`, before the tokio runtime is built.
    pub unsafe fn publish(&self) {
        let set = |key: &str, value: OsString| unsafe { std::env::set_var(key, value) };
        // What the flags set configures this process only, so the commands it
        // runs don't inherit it: a `cargo test` or a nested `wizard` started
        // from a `--safe-mode` session would otherwise come out bare too.
        let mut published = Vec::new();
        let mut flag = |key: &str, value: OsString| {
            set(key, value);
            published.push(key.to_string());
        };
        if let Some(text) = self.appended_prompt() {
            flag(env::APPEND_SYSTEM_PROMPT, text.into());
        }
        if let Some(path) = &self.system_prompt_file {
            flag(env::SYSTEM_PROMPT_FILE, path.clone().into_os_string());
        } else if let Some(text) = &self.system_prompt
            && let Some(path) = write_private_temp("system-prompt", "md", text)
        {
            flag(env::SYSTEM_PROMPT_FILE, path.into_os_string());
        }
        if self.bare || self.safe_mode {
            flag(env::BARE, "1".into());
        }
        if self.safe_mode {
            flag(env::SAFE_MODE, "1".into());
        }
        if self.disable_slash_commands {
            flag(env::NO_SLASH_COMMANDS, "1".into());
        }
        if !self.plugin_dir.is_empty()
            && let Ok(joined) = std::env::join_paths(&self.plugin_dir)
        {
            flag(env::PLUGIN_DIRS, joined);
        }
        if !self.mcp_config.is_empty() {
            flag(
                env::MCP_CONFIG,
                self.mcp_config.join(&SEP.to_string()).into(),
            );
        }
        if self.strict_mcp_config {
            flag(env::STRICT_MCP, "1".into());
        }
        if let Some(json) = &self.agents {
            flag(env::EXTRA_AGENTS, json.into());
        }
        if let Some(settings) = &self.settings
            && let Some(path) = settings_file(settings)
        {
            flag(env::SETTINGS_FILE, path.into_os_string());
        }
        if self.no_session_persistence {
            flag(env::EPHEMERAL_SESSION, "1".into());
        }
        if let Some(sources) = &self.setting_sources {
            flag(env::SETTING_SOURCES, sources.into());
        }
        if !self.betas.is_empty() {
            flag(env::BETAS, self.betas.join(",").into());
        }
        if let Some(model) = &self.advisor {
            flag(crate::agent::advisor::ENV, model.into());
        }
        if let Some(tool) = &self.permission_prompt_tool {
            flag(env::PERMISSION_PROMPT_TOOL, tool.into());
        }
        if let Some(list) = self.tool_filter() {
            flag(env::TOOLS, list.join(&SEP.to_string()).into());
        }
        published.extend(unsafe { crate::claude::key_helper::export() });
        // What the `wizard` above a look set for itself, so its `wizard acp`
        // keeps the same from commands.
        published.extend(crate::cli::run_flags::hidden());
        crate::platform::shell::hide_env(published);
        for (name, value) in
            crate::config::claude_env::publish(&|name: &str| std::env::var(name).ok())
        {
            if std::env::var_os(name).is_none() {
                set(name, value.into());
            }
        }
        let from_settings = std::env::current_dir()
            .map(|root| {
                crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused)
            })
            .unwrap_or_default();
        if from_settings.reduced_motion == Some(true)
            && std::env::var_os("WIZARD_REDUCED_MOTION").is_none()
        {
            set("WIZARD_REDUCED_MOTION", "1".into());
        }
        if let Some(chars) = from_settings.bash_output_max_chars
            && std::env::var_os("WIZARD_BASH_OUTPUT_CHARS").is_none()
        {
            set("WIZARD_BASH_OUTPUT_CHARS", chars.to_string().into());
        }
        if self.verbose || from_settings.verbose == Some(true) || self.debug.is_some() {
            let filter = match &self.debug {
                Some(Some(filter)) => format!("wizard={filter}"),
                Some(None) => "debug".to_string(),
                None => "info".to_string(),
            };
            if std::env::var_os(crate::platform::logging::FILTER_ENV).is_none() {
                set(crate::platform::logging::FILTER_ENV, filter.into());
            }
        }
    }

    /// Apply the run-scoped overrides to the loaded config.
    pub fn apply_to(&self, config: &mut Config) {
        let get = |name: &str| std::env::var(name).ok();
        crate::config::claude_env::apply(config, &get);
        let mut settings = std::env::current_dir()
            .map(|root| {
                crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused)
            })
            .unwrap_or_default();
        for (alias, model) in crate::config::claude_env::model_aliases(&get) {
            settings.model_overrides.entry(alias).or_insert(model);
        }
        if let Some(model) = &self.model {
            let model = settings.resolve_model(model);
            match settings.refuse_model(&model) {
                Some(why) => {
                    crate::platform::stdio::eprint_line(&format!("wizard: --model ignored: {why}"))
                }
                None => set_model(config, &model),
            }
        }
        crate::config::fast::set(crate::config::fast::starts_on(
            settings.fast_mode,
            settings.fast_mode_per_session_opt_in,
            crate::config::claude_env::truthy(&get, "CLAUDE_CODE_DISABLE_FAST_MODE"),
        ));
        if let Some(pricing) = &settings.model_pricing {
            crate::llm::usage::set_contract(crate::llm::usage::Contract::parse(pricing));
        }
        if settings.auto_compact_enabled == Some(false) {
            config.auto_compact = false;
        }
        let from_env = crate::config::claude_env::effort(&get);
        let effort = self
            .effort
            .as_deref()
            .or(from_env.as_deref())
            .or(settings.effort_level.as_deref())
            .or(settings.thinking_effort());
        if let Some(effort) = effort.and_then(parse_effort) {
            config.reasoning_effort = Some(effort);
        }
        match settings.view_mode.as_deref() {
            Some("verbose") => config.ui.compact = false,
            Some("focus") => config.ui.compact = true,
            _ => {}
        }
        if let Some(verbs) = settings.spinner_verb_list(&config.ui.spinner_verbs) {
            config.ui.spinner_verbs = verbs;
        }
        if let Some(window) = self.autocompact.as_deref().and_then(parse_window) {
            config.max_context_tokens = window;
        }
        if let Some(turns) = self
            .max_turns
            .or_else(|| crate::config::claude_env::max_turns(&get))
        {
            config.max_steps = StepBudget::new(turns);
        }
    }

    /// Whether this invocation asks for a headless run.
    pub fn wants_print(&self) -> bool {
        self.print
    }
}

/// `agent` from the Claude-format settings, for the runs that gave no `--agent`.
fn settings_agent() -> Option<String> {
    let root = std::env::current_dir().ok()?;
    crate::claude::settings::load(&root, crate::claude::settings::Trust::Refused).agent
}

/// Point the active provider at `model` for this run.
pub fn set_model(config: &mut Config, model: &str) {
    let at = config
        .active_provider
        .as_ref()
        .and_then(|name| config.providers.iter().position(|p| &p.name == name))
        .unwrap_or(0);
    if let Some(provider) = config.providers.get_mut(at) {
        provider.model = model.to_string();
        provider.model_pinned = Some(true);
    }
}

/// `--autocompact` as a token count: `200k`, `1m`, or plain digits. `auto`
/// and anything unreadable leave the configured window alone.
fn parse_window(raw: &str) -> Option<u32> {
    let text = raw.trim().to_ascii_lowercase();
    let (digits, scale) = match text.strip_suffix('k') {
        Some(rest) => (rest, 1_000),
        None => match text.strip_suffix('m') {
            Some(rest) => (rest, 1_000_000),
            None => (text.as_str(), 1),
        },
    };
    digits.parse::<u32>().ok()?.checked_mul(scale)
}

/// `--max-turns`. Nought is how the config says "no limit", which is not what a
/// limit of nought asks for.
fn turns_flag(raw: &str) -> Result<u32, String> {
    match raw.parse() {
        Ok(turns) if turns > 0 => Ok(turns),
        _ => Err("expected a whole number from 1 up; leave the flag off for no limit".into()),
    }
}

/// `--max-budget-usd`: a cost can never pass `nan` or `inf`.
fn budget_flag(raw: &str) -> Result<f64, String> {
    match raw.parse::<f64>() {
        Ok(usd) if usd.is_finite() && usd > 0.0 => Ok(usd),
        _ => Err("expected a number of dollars above 0".into()),
    }
}

/// `--effort`, refused when it names no level. `auto` and `default` leave the
/// configured one, as they always have.
fn effort_flag(raw: &str) -> Result<String, String> {
    let known = parse_effort(raw).is_some()
        || ["auto", "default"]
            .iter()
            .any(|word| word.eq_ignore_ascii_case(raw));
    match known {
        true => Ok(raw.to_string()),
        false => Err("expected low, medium, high, xhigh or max".to_string()),
    }
}

fn parse_effort(raw: &str) -> Option<ReasoningEffort> {
    match raw.to_ascii_lowercase().as_str() {
        "low" => Some(ReasoningEffort::Low),
        "medium" | "med" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" | "max" => Some(ReasoningEffort::Xhigh),
        _ => None,
    }
}

/// The file `--settings` points at: the path itself, or a private temp file
/// holding the text when the value is a JSON object.
fn settings_file(value: &str) -> Option<PathBuf> {
    if value.trim_start().starts_with('{') {
        return write_private_temp("settings", "json", value);
    }
    let path = PathBuf::from(value);
    Some(path.resolved().unwrap_or(path))
}

fn write_private_temp(tag: &str, extension: &str, text: &str) -> Option<PathBuf> {
    use std::io::Write;
    let path =
        std::env::temp_dir().join(format!("wizard-{tag}-{}.{extension}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).ok()?;
    file.write_all(text.as_bytes()).ok()?;
    Some(path)
}

/* ---------------------------------------------------------------------- */
/* Argument pre-pass                                                      */
/* ---------------------------------------------------------------------- */

/// Rewrite the two spellings Claude Code accepts that Wizard's derive cannot
/// express:
///
/// - `-p` is `--print`, on a terminal too. With a value, the value is still
///   the task (`--print -p "q"`), so a task that starts with `-` keeps
///   working. With none (end of line, or another flag next) it is just
///   `--print`; `-p --output-format json "q"` does not read `--output-format`
///   as the task. A subcommand's own `-p` (`fleet run -p`) is left alone, and
///   so is the long `--prompt`, which on a terminal fills in the first message.
/// - `--resume <id>` / `-r <id>` becomes `--resume --resume-id <id>`.
///
/// `known_flag` says whether a `-x`/`--long[=v]` token is a flag Wizard has.
pub fn normalize_args(
    argv: Vec<OsString>,
    known_flag: impl Fn(&str) -> bool,
    subcommands: &[String],
) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::with_capacity(argv.len() + 2);
    let mut i = 0;
    let mut after_dashes = false;
    let mut in_subcommand = false;
    let mut printing = argv.iter().any(|arg| arg == "--print");
    while i < argv.len() {
        let token = argv[i].clone();
        let text = token.to_str().unwrap_or("");
        if after_dashes || i == 0 {
            out.push(token);
            i += 1;
            continue;
        }
        if text == "--" {
            after_dashes = true;
            out.push(token);
            i += 1;
            continue;
        }
        let next = argv.get(i + 1).and_then(|n| n.to_str());
        match text {
            // Claude Code's short form of `--version`.
            "-v" => out.push("--version".into()),
            "-p" | "--prompt" if !in_subcommand => {
                let valueless = match next {
                    None => true,
                    Some(next) => next.starts_with('-') && next != "-" && known_flag(next),
                };
                if (valueless || text == "-p") && !printing {
                    out.push("--print".into());
                    printing = true;
                }
                if !valueless {
                    out.push(token);
                }
            }
            "-r" | "--resume" => match next {
                Some(id) if !id.starts_with('-') && !subcommands.iter().any(|s| s == id) => {
                    out.push("--resume".into());
                    out.push("--resume-id".into());
                    out.push(id.into());
                    i += 1;
                }
                _ => out.push(token),
            },
            _ => {
                in_subcommand |= subcommands.iter().any(|sub| sub == text);
                out.push(token);
            }
        }
        i += 1;
    }
    out
}

/// How many values a flag takes.
#[derive(Clone, Copy)]
enum Takes {
    Nothing,
    One,
    /// A value only when the next word is not another flag.
    Optional,
    /// Every following word that is not a flag.
    Many,
}

/// Claude Code flags for features Wizard does not have (cloud and remote
/// sessions, Chrome and IDE links, teammates, ...). They are removed from the
/// command line with a warning rather than failing the whole run, so a script
/// written for `claude` still starts. The permission flags are not here: the
/// permissions subsystem owns those.
const UNSUPPORTED: &[(&str, Takes, &str)] = &[
    ("--brief", Takes::Nothing, "no SendUserMessage tool"),
    (
        "--chrome",
        Takes::Nothing,
        "no Chrome integration; see the computer tool",
    ),
    ("--no-chrome", Takes::Nothing, "no Chrome integration"),
    (
        "--ide",
        Takes::Nothing,
        "editors connect over ACP: wizard acp",
    ),
    ("--cloud", Takes::Optional, "no cloud sessions"),
    ("--remote", Takes::Nothing, "no cloud sessions"),
    ("--environment", Takes::One, "no cloud sessions"),
    ("--ref", Takes::One, "no cloud sessions"),
    (
        "--remote-control",
        Takes::Optional,
        "no Anthropic relay; /remote-control says how to attach directly",
    ),
    (
        "--rc",
        Takes::Optional,
        "no Anthropic relay; /remote-control says how to attach directly",
    ),
    (
        "--remote-control-session-name-prefix",
        Takes::One,
        "no remote control",
    ),
    (
        "--teleport",
        Takes::Optional,
        "no cloud sessions; wizard teleport pull moves a session between your machines",
    ),
    (
        "--background",
        Takes::Nothing,
        "start background sessions from wizard agents",
    ),
    (
        "--desktop",
        Takes::Nothing,
        "no session handoff; wizard gui opens the desktop app",
    ),
    (
        "--tmux",
        Takes::Optional,
        "worktrees do not open tmux sessions",
    ),
    (
        "--from-pr",
        Takes::Optional,
        "sessions are not linked to pull requests",
    ),
    ("--file", Takes::Many, "no file resources"),
    ("--init", Takes::Nothing, "no setup hooks"),
    ("--init-only", Takes::Nothing, "no setup hooks"),
    ("--maintenance", Takes::Nothing, "no setup hooks"),
    (
        "--ax-screen-reader",
        Takes::Nothing,
        "no screen-reader mode",
    ),
    (
        "--permission-prompts",
        Takes::One,
        "headless runs never wait for a prompt",
    ),
    (
        "--prompt-suggestions",
        Takes::Optional,
        "no prompt suggestions",
    ),
    ("--teammate-mode", Takes::One, "no teammates"),
    ("--channels", Takes::Many, "no channels"),
    (
        "--dangerously-load-development-channels",
        Takes::Many,
        "no channels",
    ),
    (
        "--forward-subagent-text",
        Takes::Nothing,
        "stream-json already labels subagent events",
    ),
    (
        "--exclude-dynamic-system-prompt-sections",
        Takes::Nothing,
        "the prompt layout is fixed",
    ),
    (
        "--system-prompt-snapshot",
        Takes::One,
        "the prompt is built per session",
    ),
    (
        "--append-subagent-system-prompt",
        Takes::One,
        "subagent prompts come from their definitions",
    ),
    (
        "--append-subagent-system-prompt-file",
        Takes::One,
        "subagent prompts come from their definitions",
    ),
    ("--plugin-url", Takes::One, "use /plugin install <url>"),
    ("--debug-file", Takes::One, "logs go to ~/.wizard/logs"),
    ("--restricted", Takes::Nothing, "no restricted mode"),
];

/// Drop the [`UNSUPPORTED`] flags `known_flag` does not recognise, returning
/// the remaining arguments and one warning per flag dropped.
pub fn strip_unsupported(
    argv: Vec<OsString>,
    known_flag: impl Fn(&str) -> bool,
) -> (Vec<OsString>, Vec<String>) {
    let mut out = Vec::with_capacity(argv.len());
    let mut warnings = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let token = argv[i].to_string_lossy().into_owned();
        if i == 0 {
            out.push(argv[0].clone());
            i = 1;
            continue;
        }
        if token == "--" {
            out.extend(argv[i..].iter().cloned());
            break;
        }
        let name = token.split('=').next().unwrap_or(&token);
        let entry = UNSUPPORTED.iter().find(|(flag, _, _)| *flag == name);
        let Some((flag, takes, why)) = entry.filter(|_| !known_flag(&token)) else {
            out.push(argv[i].clone());
            i += 1;
            continue;
        };
        warnings.push(format!("wizard: {flag} is not supported ({why}); ignored"));
        let inline_value = token.contains('=');
        i += 1;
        let is_value = |j: usize| {
            argv.get(j)
                .and_then(|a| a.to_str())
                .is_some_and(|a| !a.starts_with('-'))
        };
        match takes {
            _ if inline_value => {}
            Takes::Nothing => {}
            Takes::One => i += usize::from(i < argv.len()),
            Takes::Optional => i += usize::from(is_value(i)),
            Takes::Many => {
                while is_value(i) {
                    i += 1;
                }
            }
        }
    }
    (out, warnings)
}

/// The closest subcommand to a lone word that is not one, so
/// `wizard doctr` suggests `doctor` instead of starting an agent on "doctr".
pub fn did_you_mean(word: &str, subcommands: &[String]) -> Option<String> {
    if word.contains(char::is_whitespace) || word.len() < 3 {
        return None;
    }
    subcommands
        .iter()
        .map(|name| (crate::config::edit_distance(word, name), name))
        .filter(|(distance, name)| *distance > 0 && *distance <= 2 && name.len() > 3)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name.clone())
}

/// `wizard login`, `signin` and `logout [provider]` are what other programs call
/// signing in and out. As a task they would open a session and send the words
/// to the model.
fn refuse_sign_in_words(task: &[String]) -> anyhow::Result<()> {
    if let [word @ ("login" | "signin" | "logout"), rest @ ..] = task
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
        && rest.len() <= 1
    {
        let provider = rest.first().map(|p| format!(" {p}")).unwrap_or_default();
        let verb = if *word == "logout" { "logout" } else { "login" };
        return Err(crate::platform::usage_error::UsageError::of(format!(
            "`wizard {word}` is not a command. Use `wizard auth {verb}{provider}` \
             (to run it as a task, use -p \"{}\")",
            task.join(" ")
        )));
    }
    Ok(())
}

/// `wizard resume <id>` is `--resume <id>`. Beside a flag the subcommand would
/// ignore, it stays a subcommand and is refused like one.
fn resume_by_id(cli: &mut crate::cli::Cli) {
    if let Some(crate::cli::Command::Resume { id: Some(id), .. }) = &cli.command
        && cli.ignored_top_level_flags().is_empty()
    {
        cli.claude.resume_id = Some(id.clone());
        cli.command = None;
    }
}

/// Settle what the flags mean for the rest of the run: warn about the ones
/// that cannot be honored, fold `-c` and `--resume-id` into `--resume`, turn
/// the words after the flags into the prompt, and for `--print` read the
/// prompt (or extra context) from stdin.
pub fn prepare(cli: &mut crate::cli::Cli) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let usage = |why: String| {
        crate::platform::stdio::eprint_line(&format!("wizard: {why}"));
        std::process::exit(2);
    };
    if let Some(value) = &cli.claude.settings
        && let Err(why) = crate::claude::settings_problems::check_flag(value)
    {
        usage(why);
    }
    // A rule that does not parse would deny nothing.
    for raw in cli
        .disallowed_tools
        .iter()
        .flat_map(|value| crate::config::split_rules(value))
    {
        if let Err(why) = crate::agent::permissions::Rule::parse(&raw, "".as_ref()) {
            usage(format!("--disallowedTools {why}"));
        }
    }
    check_paths(&cli.claude, cli.cwd.as_deref()).unwrap_or_else(usage);
    for name in unknown_tools(&cli.claude) {
        // not refused: a plugin's tool is only known once the plugin has loaded
        crate::platform::stdio::eprint_line(&format!(
            "wizard: --tools: {name} is not a built-in tool"
        ));
    }
    // before anything is sent: an answer to a schema nobody can check is money lost
    if let Some(text) = &cli.claude.json_schema
        && let Err(why) = crate::claude::stream::schema::parse(text)
    {
        usage(format!("--json-schema {why}"));
    }
    resume_by_id(cli);
    if cli.claude.continue_session || cli.claude.resume_id.is_some() {
        cli.resume = true;
    }
    if let Some(name) = &cli.claude.agent
        && cli.claude.agent_prompt().is_none()
    {
        let mut known: Vec<String> = cli
            .claude
            .known_agents()
            .into_iter()
            .map(|agent| agent.name)
            .collect();
        known.sort();
        known.dedup();
        usage(format!(
            "--agent '{name}' is not a known agent (known: {})",
            known.join(", ")
        ));
    }
    if cli.prompt.is_none()
        && let Some(task) = cli.claude.task_text()
    {
        // Before the typo check, which would offer `plugin` for `login`.
        if cli.command.is_none() {
            refuse_sign_in_words(&cli.claude.task)?;
        }
        if cli.command.is_none() && cli.claude.task.len() == 1 {
            use clap::CommandFactory;
            let names: Vec<String> = crate::cli::Cli::command()
                .get_subcommands()
                .map(|sub| sub.get_name().to_string())
                .collect();
            if let Some(name) = did_you_mean(&task, &names) {
                return Err(crate::platform::usage_error::UsageError::of(format!(
                    "unrecognized subcommand '{task}'. Did you mean `wizard {name}`? (to run it as a task, use -p \"{task}\")"
                )));
            }
        }
        cli.prompt = Some(task);
        // with no terminal there is nothing to open, so the words are a `-p`
        if cli.command.is_none()
            && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
        {
            cli.claude.print = true;
        }
    }
    // `-p "$TASK"` with the variable unset: not a task, unless stdin has one.
    let blank = cli
        .prompt
        .take_if(|prompt| prompt.trim().is_empty())
        .is_some();
    let refuse_blank = || {
        crate::platform::stdio::eprint_line(
            "wizard: the prompt is empty. Pass the task: wizard -p \"<task>\"",
        );
        std::process::exit(2);
    };
    if cli.claude.input_format == Some(InputFormat::StreamJson)
        && cli.output_format != crate::cli::OutputFormat::StreamJson
    {
        usage("--input-format=stream-json requires output-format=stream-json.".to_string());
    }
    if cli.claude.print {
        // `--input-format stream-json` is a conversation: the headless runner
        // reads stdin itself, one turn per user message.
        if cli.claude.input_format != Some(InputFormat::StreamJson) {
            if !std::io::stdin().is_terminal() {
                // with no other prompt stdin is the task, so there is nothing to go on with
                let piped = read_piped_stdin(cli.prompt.is_some())?;
                let piped = Some(piped).filter(|text| !text.trim().is_empty());
                cli.prompt = match (piped, cli.prompt.take()) {
                    (Some(piped), Some(prompt)) => Some(format!("{piped}\n\n{prompt}")),
                    (Some(piped), None) => Some(piped),
                    (None, prompt) => prompt,
                };
            }
            if cli.prompt.is_none() {
                if blank {
                    refuse_blank();
                }
                return Err(crate::platform::usage_error::UsageError::of(
                    "--print needs a prompt: pass it as an argument, with -p, or on stdin",
                ));
            }
        }
    }
    if blank && !cli.claude.print && cli.prompt.is_none() {
        refuse_blank();
    }
    if let Some(name) = &cli.claude.worktree {
        let root = match &cli.cwd {
            Some(dir) => dir.clone(),
            None => std::env::current_dir()?,
        };
        let path = create_worktree(&root, name.as_deref()).map_err(anyhow::Error::msg)?;
        cli.cwd = Some(path);
    }
    choose_session(cli)?;
    Ok(())
}

/// The files and folders the flags name have to be there. Said now, or the run
/// goes on without them.
fn check_paths(flags: &ClaudeFlags, cwd: Option<&std::path::Path>) -> Result<(), String> {
    // where each is read from: most after `--cwd` has been entered
    let at = |path: &std::path::Path| match cwd {
        Some(cwd) => cwd.join(path),
        None => path.to_path_buf(),
    };
    if let Some(dir) = cwd {
        match std::fs::metadata(dir) {
            Ok(found) if found.is_dir() => {}
            Ok(_) => return Err(format!("--cwd {}: is not a folder", dir.display())),
            Err(err) => return Err(format!("--cwd {}: {err}", dir.display())),
        }
    }
    if let Some(Some(name)) = &flags.worktree {
        plain_worktree_name(name.trim())?;
    }
    // not opened: it may be a pipe, which can be read once
    let file = |flag: &str, path: &std::path::Path, full: PathBuf| match std::fs::metadata(full) {
        Ok(found) if found.is_dir() => Err(format!("{flag} {}: is a folder", path.display())),
        Ok(found) => Ok(found.is_file()),
        Err(err) => Err(format!("{flag} {}: {err}", path.display())),
    };
    if let Some(path) = &flags.system_prompt_file {
        file("--system-prompt-file", path, at(path))?;
    }
    if let Some(path) = &flags.append_system_prompt_file {
        file("--append-system-prompt-file", path, path.clone())?;
    }
    for value in &flags.mcp_config {
        let (parsed, name) = if value.trim_start().starts_with('{') {
            (serde_json::from_str::<serde_json::Value>(value), "JSON")
        } else {
            let path = std::path::Path::new(value);
            if !file("--mcp-config", path, at(path))? {
                continue;
            }
            let text = std::fs::read_to_string(at(path))
                .map_err(|err| format!("--mcp-config {value}: {err}"))?;
            (serde_json::from_str(&text), value.as_str())
        };
        if let Err(err) = parsed {
            return Err(format!("--mcp-config {name}: {err}"));
        }
    }
    for dir in &flags.add_dir {
        if !dir.is_dir() && !at(dir).is_dir() {
            return Err(format!("--add-dir {}: no such folder", dir.display()));
        }
    }
    Ok(())
}

/// Every name a built-in tool goes by, Wizard's and Claude Code's, besides the
/// ones MCP may not take.
const MORE_TOOLS: &[&str] = &[
    "advisor",
    "exit_plan",
    "interview",
    "tool_search",
    "git_status",
    "git_diff",
    "evolve",
    "StructuredOutput",
    "Artifact",
    "CronCreate",
    "CronDelete",
    "CronList",
    "Edit",
    "EndConversation",
    "EnterPlanMode",
    "EnterWorktree",
    "ExitWorktree",
    "Glob",
    "Grep",
    "ListAgents",
    "LSP",
    "Monitor",
    "NotebookEdit",
    "PowerShell",
    "PushNotification",
    "Read",
    "RemoteTrigger",
    "ReportFindings",
    "ScheduleWakeup",
    "SendFeedback",
    "SendMessage",
    "SendUserFile",
    "Skill",
    "SubagentHandback",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskStop",
    "TaskUpdate",
    "WaitForMcpServers",
    "Workflow",
];

/// What `--tools` lists that is no built-in tool.
fn unknown_tools(flags: &ClaudeFlags) -> Vec<String> {
    let mut names = flags.tool_filter().unwrap_or_default();
    names.retain(|name| {
        !name.contains("__")
            && crate::ext::hooks::toolmap::wizard_name(name).is_none()
            && !MORE_TOOLS.contains(&name.as_str())
            && !crate::ext::mcp::protocol::RESERVED_TOOL_NAMES.contains(&name.as_str())
    });
    names
}

/// Settle `--resume <id or name>`, `--session-id`, `--name` and
/// `--fork-session` into one concrete session, named by `resume_id` from here
/// on, so the terminal and the headless runner open it the same way.
fn choose_session(cli: &mut crate::cli::Cli) -> anyhow::Result<()> {
    use crate::claude::session_flags::{Request, select};
    let flags = &cli.claude;
    if flags.fork_session && flags.resume_id.is_none() && !flags.continue_session && !cli.resume {
        crate::platform::stdio::eprint_line(
            "wizard: --fork-session needs --resume or --continue; ignored",
        );
    }
    let request = Request {
        resume: flags.resume_id.as_deref(),
        latest: flags.continue_session || (cli.resume && flags.resume_id.is_none()),
        session_id: flags.session_id.as_deref(),
        name: flags.name.as_deref(),
        fork: flags.fork_session,
    };
    if request.latest && request.resume.is_none() {
        let root = match &cli.cwd {
            Some(dir) => dir.clone(),
            None => std::env::current_dir()?,
        };
        let told = tell_about_claude_sessions(&root);
        // A script that meant to go on with a conversation has to hear that
        // there was none.
        if !told && (cli.claude.print || cli.prompt.is_some()) && nothing_to_continue(&root)? {
            crate::platform::stdio::eprint_line(
                "wizard: no conversation here to continue; starting a new one",
            );
        }
    }
    if request.is_empty() {
        return Ok(());
    }
    // Sessions are per project, and the runner has not changed directory yet.
    let here = std::env::current_dir()?;
    if let Some(dir) = &cli.cwd {
        std::env::set_current_dir(dir)?;
    }
    let chosen = crate::config::Config::sessions_dir().and_then(|dir| select(&dir, request));
    std::env::set_current_dir(here)?;
    if let Some(session) = chosen? {
        cli.claude.resume_id = Some(session.id);
        cli.resume = true;
    }
    Ok(())
}

/// Whether `--continue` from `root` would find no conversation.
fn nothing_to_continue(root: &std::path::Path) -> anyhow::Result<bool> {
    // sessions are per project, and are matched against the current directory
    let here = std::env::current_dir()?;
    std::env::set_current_dir(root)?;
    let latest = crate::config::Config::sessions_dir()
        .and_then(|dir| crate::agent::session::Session::open_latest(&dir));
    std::env::set_current_dir(here)?;
    Ok(latest.is_ok_and(|latest| latest.is_none()))
}

/// `--resume` with nothing of Wizard's to reopen here: say what Claude Code
/// recorded for this directory, since that is the history a switcher means.
/// Whether it said anything.
fn tell_about_claude_sessions(root: &std::path::Path) -> bool {
    let here = root.resolved().unwrap_or_else(|_| root.to_path_buf());
    let has_wizard_session = crate::config::Config::sessions_dir().is_ok_and(|dir| {
        crate::agent::session::files_newest_first(&dir)
            .iter()
            .filter_map(|(id, path)| crate::agent::session::summarize(id, path))
            .any(|session| {
                session.cwd.as_deref().is_some_and(|cwd| {
                    std::path::Path::new(cwd)
                        .resolved()
                        .is_ok_and(|cwd| cwd == here)
                })
            })
    });
    if has_wizard_session {
        return false;
    }
    let Some(projects) = crate::claude::import::claude_projects_dir() else {
        return false;
    };
    // The newest few only: this runs before the session opens, and a project
    // can have thousands.
    let cwd = root.display().to_string();
    let (paths, verify_cwd) = crate::claude::session::session_paths(&projects, &cwd);
    let rows: Vec<_> = paths
        .iter()
        .filter_map(|path| crate::claude::session::preview_file(path))
        .filter(|row| crate::claude::session::belongs(row, &cwd, verify_cwd))
        .take(5)
        .collect();
    if rows.is_empty() {
        return false;
    }
    crate::platform::stdio::eprint_line(
        "wizard: no Wizard session here to resume; Claude Code's newest for this directory:",
    );
    for row in &rows {
        crate::platform::stdio::eprint_line(&format!("  {}  {}", row.session_id, row.title));
    }
    crate::platform::stdio::eprint_line(
        "`wizard resume --claude` continues one (`--list` shows them all).",
    );
    true
}

/// How long `-p` waits for the first byte of a pipe, and then for a pipe that
/// is writing to close before it says it is waiting.
const STDIN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// More than any model's context holds, and where `yes | wizard -p` stops.
const STDIN_LIMIT: usize = 10 * 1024 * 1024;

/// Stdin without the lock of [`std::io::stdin`]. The thread reading a pipe
/// that stays open never returns, and would hold that lock for the whole run.
fn unlocked_stdin() -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    let owned = {
        use std::os::fd::AsFd;
        std::io::stdin().as_fd().try_clone_to_owned()?
    };
    #[cfg(windows)]
    let owned = {
        use std::os::windows::io::AsHandle;
        std::io::stdin().as_handle().try_clone_to_owned()?
    };
    Ok(owned.into())
}

/// Everything piped to `-p`. Once a byte has arrived this reads until the pipe
/// closes, however long that takes. With a prompt to go on with, a pipe that
/// stays open and silent for [`STDIN_WAIT`] (inherited from a parent that never
/// writes) is left alone.
fn read_piped_stdin(has_prompt: bool) -> anyhow::Result<String> {
    use crate::platform::stdio::eprint_line;
    use std::io::Read;
    use std::sync::mpsc::{RecvTimeoutError, sync_channel};

    // none to read when fd 0 is closed
    let Ok(mut stdin) = unlocked_stdin() else {
        return Ok(String::new());
    };
    let (tx, rx) = sync_channel(1);
    std::thread::spawn(move || {
        let mut buffer = [0u8; 64 * 1024];
        loop {
            crate::platform::stdio::wait_readable(&stdin);
            let chunk = match stdin.read(&mut buffer) {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                read => read.map(|n| buffer[..n].to_vec()),
            };
            let last = !matches!(&chunk, Ok(bytes) if !bytes.is_empty());
            if tx.send(chunk).is_err() || last {
                break;
            }
        }
    });
    let began = std::time::Instant::now();
    let mut told = false;
    let mut next = match rx.recv_timeout(STDIN_WAIT) {
        Ok(chunk) => chunk,
        Err(RecvTimeoutError::Timeout) if !has_prompt => {
            eprint_line("wizard: waiting for stdin to close");
            told = true;
            match rx.recv() {
                Ok(chunk) => chunk,
                Err(_) => return Ok(String::new()),
            }
        }
        Err(RecvTimeoutError::Timeout) => {
            eprint_line(
                "wizard: nothing on stdin after 3s; going on without it \
                 (for a slow command, save its output to a file first)",
            );
            return Ok(String::new());
        }
        Err(RecvTimeoutError::Disconnected) => return Ok(String::new()),
    };
    let mut bytes = Vec::new();
    loop {
        match next {
            Ok(chunk) if chunk.is_empty() => break,
            Ok(chunk) => bytes.extend(chunk),
            Err(err) => {
                eprint_line(&format!("wizard: stopped reading stdin: {err}"));
                break;
            }
        }
        if bytes.len() > STDIN_LIMIT {
            anyhow::bail!(
                "stdin is over 10 MB. Save it to a file and name the file in the prompt, \
                 or pipe less of it (`tail -n 2000`)"
            );
        }
        if !told && began.elapsed() >= STDIN_WAIT {
            eprint_line("wizard: waiting for stdin to close");
            told = true;
        }
        next = loop {
            let received = if told {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(STDIN_WAIT.saturating_sub(began.elapsed()))
            };
            match received {
                Ok(chunk) => break chunk,
                Err(RecvTimeoutError::Timeout) => {
                    eprint_line("wizard: waiting for stdin to close");
                    told = true;
                }
                Err(RecvTimeoutError::Disconnected) => break Ok(Vec::new()),
            }
        };
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `--worktree` names a folder and a branch, so it cannot be a path.
fn plain_worktree_name(name: &str) -> Result<(), String> {
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(format!("worktree name '{name}' must be a plain word"));
    }
    Ok(())
}

/// Create the git worktree `--worktree` asks for and return its path.
pub fn create_worktree(root: &std::path::Path, name: Option<&str>) -> Result<PathBuf, String> {
    let name = match name {
        Some(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => format!(
            "wt-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
    };
    plain_worktree_name(&name)?;
    let path = root.join(".claude").join("worktrees").join(&name);
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["worktree", "add", "-b", &name])
        .arg(&path)
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if out.status.success() {
        return Ok(path);
    }
    // The branch may already exist from an earlier run: reuse it.
    let retry = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["worktree", "add"])
        .arg(&path)
        .arg(&name)
        .output()
        .map_err(|err| format!("could not run git: {err}"))?;
    if retry.status.success() {
        Ok(path)
    } else {
        Err(format!(
            "git worktree add failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn known(flag: &str) -> bool {
        let long = flag.split('=').next().unwrap_or(flag);
        ["--output-format", "--print", "--model", "-c", "--plan"].contains(&long)
    }

    fn norm(list: &[&str]) -> Vec<String> {
        let subs = vec!["doctor".to_string(), "resume".to_string()];
        normalize_args(args(list), known, &subs)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn bare_dash_p_is_print() {
        assert_eq!(
            norm(&["wizard", "-p", "--output-format", "json", "q"]),
            ["wizard", "--print", "--output-format", "json", "q"]
        );
        assert_eq!(norm(&["wizard", "q", "-p"]), ["wizard", "q", "--print"]);
    }

    #[test]
    fn dash_p_with_a_task_prints_and_keeps_the_task_even_when_it_starts_with_a_dash() {
        assert_eq!(
            norm(&["wizard", "-p", "do it"]),
            ["wizard", "--print", "-p", "do it"]
        );
        assert_eq!(
            norm(&["wizard", "-p", "- a list item"]),
            ["wizard", "--print", "-p", "- a list item"]
        );
        assert_eq!(
            norm(&["wizard", "-p", "--not-a-flag"]),
            ["wizard", "--print", "-p", "--not-a-flag"]
        );
        assert_eq!(
            norm(&["wizard", "-p", "do it", "--print"]),
            ["wizard", "-p", "do it", "--print"],
            "--print once, or clap refuses it"
        );
    }

    #[test]
    fn long_prompt_and_a_subcommands_dash_p_are_left_alone() {
        assert_eq!(
            norm(&["wizard", "--prompt", "do it"]),
            ["wizard", "--prompt", "do it"]
        );
        assert_eq!(
            norm(&["wizard", "doctor", "-p", "x"]),
            ["wizard", "doctor", "-p", "x"]
        );
    }

    #[test]
    fn resume_with_an_id_splits_and_without_one_stays() {
        assert_eq!(
            norm(&["wizard", "--resume", "abc-123"]),
            ["wizard", "--resume", "--resume-id", "abc-123"]
        );
        assert_eq!(
            norm(&["wizard", "-r", "x", "q"]),
            ["wizard", "--resume", "--resume-id", "x", "q"]
        );
        assert_eq!(norm(&["wizard", "--resume"]), ["wizard", "--resume"]);
        assert_eq!(
            norm(&["wizard", "--resume", "--plan"]),
            ["wizard", "--resume", "--plan"]
        );
        assert_eq!(
            norm(&["wizard", "--resume", "doctor"]),
            ["wizard", "--resume", "doctor"]
        );
    }

    #[test]
    fn dash_v_is_version_and_the_last_permission_flags_are_stripped() {
        assert_eq!(norm(&["wizard", "-v"]), ["wizard", "--version"]);
        assert_eq!(
            strip(&["wizard", "--permission-prompts", "none", "q"]),
            (vec!["wizard".into(), "q".into()], 1)
        );
    }

    #[test]
    fn tools_flag_lists_names_and_default_means_all() {
        let names = |args: &[&str]| parse(args).claude.tool_filter();
        assert_eq!(names(&["wizard", "-p", "x"]), None);
        assert_eq!(names(&["wizard", "--tools", "default", "-p", "x"]), None);
        assert_eq!(
            names(&["wizard", "--tools", "Bash,Edit", "Read", "-p", "x"]),
            Some(vec!["Bash".into(), "Edit".into(), "Read".into()])
        );
        assert_eq!(names(&["wizard", "--tools", "", "-p", "x"]), Some(vec![]));
        assert!(
            parse(&["wizard", "--allow-dangerously-skip-permissions", "-p", "x"])
                .claude
                .allow_dangerously_skip_permissions
        );
    }

    #[test]
    fn autocompact_takes_a_token_count_and_auto_leaves_the_window_alone() {
        assert_eq!(parse_window("200k"), Some(200_000));
        assert_eq!(parse_window("1M"), Some(1_000_000));
        assert_eq!(parse_window("150000"), Some(150_000));
        assert_eq!(parse_window("auto"), None);
        let cli = parse(&["wizard", "--autocompact", "300k", "-p", "x"]);
        let mut config = Config::default();
        cli.claude.apply_to(&mut config);
        assert_eq!(config.max_context_tokens, 300_000);
    }

    #[test]
    fn nothing_after_double_dash_is_rewritten() {
        assert_eq!(norm(&["wizard", "--", "-p"]), ["wizard", "--", "-p"]);
    }

    fn strip(list: &[&str]) -> (Vec<String>, usize) {
        let (out, warnings) = strip_unsupported(args(list), known);
        (
            out.into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect(),
            warnings.len(),
        )
    }

    #[test]
    fn flags_for_features_wizard_lacks_are_removed_with_their_values() {
        assert_eq!(
            strip(&["wizard", "--channels", "a", "b", "--model", "m", "q"]),
            (
                vec!["wizard".into(), "--model".into(), "m".into(), "q".into()],
                1
            )
        );
        assert_eq!(
            strip(&["wizard", "--brief", "q"]),
            (vec!["wizard".into(), "q".into()], 1)
        );
        assert_eq!(
            strip(&["wizard", "--from-pr=12", "q"]),
            (vec!["wizard".into(), "q".into()], 1)
        );
        assert_eq!(
            strip(&["wizard", "--cloud", "--model", "m"]),
            (vec!["wizard".into(), "--model".into(), "m".into()], 1),
            "an optional value is not taken from a following flag"
        );
        assert_eq!(
            strip(&["wizard", "--", "--brief"]).1,
            0,
            "after -- nothing is a flag"
        );
        assert_eq!(strip(&["wizard", "--plan"]).1, 0);
    }

    #[test]
    fn a_flag_wizard_knows_is_never_stripped() {
        let (out, warnings) = strip_unsupported(args(&["wizard", "--model", "m"]), |_| true);
        assert!(warnings.is_empty());
        assert_eq!(out.len(), 3);
        let (_, warnings) = strip_unsupported(args(&["wizard", "--brief"]), |_| true);
        assert!(
            warnings.is_empty(),
            "a flag the derive knows wins over the table"
        );
    }

    fn parse(list: &[&str]) -> crate::cli::Cli {
        use clap::Parser;
        let argv = crate::cli::normalize(args(list));
        crate::cli::Cli::try_parse_from(argv).expect("parses")
    }

    #[test]
    fn the_resume_subcommand_takes_an_id() {
        let mut cli = parse(&["wizard", "resume", "abc-123"]);
        resume_by_id(&mut cli);
        assert!(cli.command.is_none());
        assert_eq!(cli.claude.resume_id.as_deref(), Some("abc-123"));
    }

    #[test]
    fn claude_style_invocations_parse() {
        let cli = parse(&["wizard", "-p", "--output-format", "json", "what is 2+2"]);
        assert!(cli.claude.print);
        assert_eq!(cli.claude.task_text().as_deref(), Some("what is 2+2"));
        assert_eq!(
            cli.output_format,
            crate::headless::output::OutputFormat::Json
        );

        let cli = parse(&["wizard", "-c", "--model", "m", "--max-turns", "3", "go"]);
        assert!(cli.claude.continue_session);
        assert_eq!(cli.claude.model.as_deref(), Some("m"));
        assert_eq!(cli.claude.max_turns, Some(3));

        let cli = parse(&["wizard", "--resume", "abc", "--bare"]);
        assert!(cli.resume && cli.claude.bare);
        assert_eq!(cli.claude.resume_id.as_deref(), Some("abc"));

        let cli = parse(&["wizard", "-w", "--append-system-prompt", "be brief", "x"]);
        assert_eq!(cli.claude.worktree, Some(None));
        assert_eq!(cli.claude.append_system_prompt.as_deref(), Some("be brief"));

        let cli = parse(&["wizard", "--add-dir", "../a", "../b", "--print", "q"]);
        assert_eq!(cli.claude.add_dir.len(), 2);
    }

    #[test]
    fn existing_invocations_keep_their_meaning() {
        let cli = parse(&["wizard", "-p", "do it"]);
        assert_eq!(cli.prompt.as_deref(), Some("do it"));
        assert!(cli.claude.print, "-p prints, as `claude -p` does");
        let cli = parse(&["wizard", "--prompt", "do it"]);
        assert_eq!(cli.prompt.as_deref(), Some("do it"));
        assert!(!cli.claude.print);
        let cli = parse(&["wizard", "doctor"]);
        assert!(matches!(
            cli.command,
            Some(crate::cli::Command::Doctor { .. })
        ));
        assert!(cli.claude.task.is_empty());
        let cli = parse(&["wizard", "fix", "the", "bug"]);
        assert_eq!(cli.claude.task_text().as_deref(), Some("fix the bug"));
        assert!(cli.command.is_none());
        let cli = parse(&["wizard", "--resume"]);
        assert!(cli.resume && cli.claude.resume_id.is_none());
    }

    #[test]
    fn a_typo_of_a_subcommand_gets_a_suggestion() {
        let subs = vec!["doctor".to_string(), "gateway".to_string()];
        assert_eq!(did_you_mean("doctr", &subs).as_deref(), Some("doctor"));

        let words = |line: &str| -> Vec<String> { line.split(' ').map(String::from).collect() };
        let said = refuse_sign_in_words(&words("login xai"))
            .unwrap_err()
            .to_string();
        assert!(said.contains("`wizard auth login xai`"), "{said}");
        assert!(refuse_sign_in_words(&words("logout")).is_err());
        assert!(refuse_sign_in_words(&words("login page is broken")).is_ok());
        assert_eq!(did_you_mean("fix the bug", &subs), None);
        assert_eq!(did_you_mean("refactor", &subs), None);
        assert_eq!(
            did_you_mean("doctor", &subs),
            None,
            "an exact name is a subcommand"
        );
    }

    #[test]
    fn run_overrides_land_on_the_active_provider() {
        use crate::config::{ProviderConfig, ProviderKind};
        let provider = |name: &str| ProviderConfig {
            name: name.to_string(),
            kind: ProviderKind::OLLAMA,
            base_url: "http://x".into(),
            model: "old".into(),
            ..ProviderConfig::default()
        };
        let mut config = Config {
            providers: vec![provider("a"), provider("b")],
            active_provider: Some("b".into()),
            ..Config::default()
        };
        let flags = ClaudeFlags {
            model: Some("new".into()),
            effort: Some("max".into()),
            max_turns: Some(7),
            ..ClaudeFlags::default()
        };
        flags.apply_to(&mut config);
        assert_eq!(config.providers[0].model, "old");
        assert_eq!(config.providers[1].model, "new");
        assert_eq!(config.reasoning_effort, Some(ReasoningEffort::Xhigh));
        assert_eq!(config.max_steps, StepBudget::new(7));
    }

    #[test]
    fn the_appended_prompt_joins_file_text_schema_and_dirs() {
        let flags = ClaudeFlags {
            append_system_prompt: Some("be brief".into()),
            json_schema: Some("{\"type\":\"object\"}".into()),
            add_dir: vec![PathBuf::from("/nonexistent-dir-for-test")],
            ..ClaudeFlags::default()
        };
        let text = flags.appended_prompt().expect("something to add");
        assert!(text.starts_with("be brief"));
        assert!(text.contains("/nonexistent-dir-for-test"));
        assert!(text.contains("\"type\":\"object\""));
        assert!(ClaudeFlags::default().appended_prompt().is_none());
    }

    #[test]
    fn fallback_models_are_split_in_order() {
        let models = ClaudeFlags {
            fallback_model: Some("a, b,,c".into()),
            ..ClaudeFlags::default()
        };
        assert_eq!(models.fallback_models(), ["a", "b", "c"]);
    }
}

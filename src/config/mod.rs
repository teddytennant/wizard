//! User configuration: `~/.wizard/config.toml` plus env overrides and
//! well-known paths under `~/.wizard/` (see "Data on disk" in
//! `docs/architecture.md`).

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub mod claude_env;
pub mod defaults;
mod edit;
pub mod fast;
pub mod flag_env;
mod permission_mode;
pub mod providers;
mod unknown;
pub(crate) use unknown::edit_distance;
pub mod usersettings;

use crate::llm::provider::LlmProvider;
use crate::llm::registry;

/// Short prompts and deferred tools, independent of Anthropic's paid `/fast` tier.
pub(crate) fn fast_harness() -> bool {
    #[cfg(test)]
    if FULL_PROMPT.get() {
        return false;
    }
    matches!(
        std::env::var("WIZARD_FAST").as_deref(),
        Ok("1") | Err(std::env::VarError::NotPresent)
    )
}

// Tests of the full prompt run alongside tests of the default. Keep their
// override on the test thread rather than changing the process environment.
#[cfg(test)]
thread_local! {
    static FULL_PROMPT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn use_full_prompt() {
    FULL_PROMPT.set(true);
}

/// Personality mode. Genie and sovereign share tools and model and differ in
/// prompting, temperature, step budget, and confirmation behavior; chat keeps
/// only the web tools (`docs/modes.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[clap(rename_all = "lowercase")]
pub enum Mode {
    /// Interactive TUI. Runs tools without asking first.
    #[default]
    Genie,
    /// Autonomous agent. Works continuously without human intervention;
    /// self-directing and self-improving.
    Sovereign,
    /// Plain conversation. No project tools: only web search and fetch, plus
    /// X search when the active provider is xAI.
    Chat,
}

impl Mode {
    /// Sampling temperature for this mode (genie 0.8, sovereign 0.6, chat 0.7).
    pub fn temperature(self) -> f32 {
        match self {
            Mode::Genie => 0.8,
            Mode::Sovereign => 0.6,
            Mode::Chat => 0.7,
        }
    }

    /// The name `--mode`, `/mode` and the ACP `wizard_mode` option use.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Genie => "genie",
            Mode::Sovereign => "sovereign",
            Mode::Chat => "chat",
        }
    }

    /// Parse a mode name, as typed after `/mode` or sent as an ACP option.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "genie" => Some(Mode::Genie),
            "sovereign" => Some(Mode::Sovereign),
            "chat" => Some(Mode::Chat),
            _ => None,
        }
    }
}

/// How many model → tool → model round trips one turn may take.
///
/// Zero, the default, means *unlimited*: the turn ends when the model stops
/// calling tools, or when something else stops it (interrupt, time limit,
/// circuit breaker, sovereign loop-control file). A positive value re-imposes a
/// ceiling; the turn then ends in [`DoneReason::MaxSteps`] when it is reached.
///
/// [`DoneReason::MaxSteps`]: crate::agent::DoneReason::MaxSteps
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StepBudget(u32);

impl StepBudget {
    /// No ceiling: the turn runs until the work is done.
    pub const UNLIMITED: Self = Self(0);

    /// Floor on a *finite* budget in sovereign mode. Nobody is waiting at a
    /// prompt to say "continue", so a hand-set budget below this is raised to
    /// it. An unlimited budget is already more permissive and is left alone.
    const SOVEREIGN_FLOOR: u32 = 100;

    /// A budget of `steps` steps. Zero is [`Self::UNLIMITED`].
    pub const fn new(steps: u32) -> Self {
        Self(steps)
    }

    /// The ceiling, or `None` when unlimited.
    pub const fn cap(self) -> Option<u32> {
        if self.0 == 0 { None } else { Some(self.0) }
    }

    /// The highest step number the loop may run, saturating at [`u32::MAX`] when
    /// unlimited, four billion round trips is a limit no turn ever reaches, so
    /// the loop can stay a plain bounded range.
    pub const fn last_step(self) -> u32 {
        match self.cap() {
            Some(cap) => cap,
            None => u32::MAX,
        }
    }

    /// This budget as `mode` needs it: sovereign lifts a finite budget to
    /// [`Self::SOVEREIGN_FLOOR`]; everything else is returned unchanged.
    pub fn for_mode(self, mode: Mode) -> Self {
        match (mode, self.cap()) {
            (Mode::Sovereign, Some(cap)) if cap < Self::SOVEREIGN_FLOOR => {
                Self(Self::SOVEREIGN_FLOOR)
            }
            _ => self,
        }
    }
}

impl Default for StepBudget {
    fn default() -> Self {
        Self::UNLIMITED
    }
}

impl From<u32> for StepBudget {
    fn from(steps: u32) -> Self {
        Self::new(steps)
    }
}

impl fmt::Display for StepBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.cap() {
            Some(cap) => write!(f, "{cap} steps"),
            None => write!(f, "no step limit"),
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reasoning effort forwarded as the `reasoning_effort` request field to models
/// that expose the knob (xAI Grok 4.x, OpenAI's o-series and gpt-5). Providers
/// without one ignore it. `None` in [`Config`] leaves the provider default
/// (Grok 4.x defaults to high).
///
/// `Xhigh` is xAI's fourth step, above its default: "maximum reasoning depth,
/// with correspondingly higher latency", documented for grok-4.6 and later.
/// It is the one level that is not universal, so
/// [`crate::llm::wire`] clamps it to `high` for the model families that would
/// reject it; see `reasoning_effort_for`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[clap(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
}

impl ReasoningEffort {
    /// Wire value sent as the `reasoning_effort` request field.
    pub fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Xhigh => "xhigh",
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

pub use crate::llm::registry::{Credentials, ProviderDescriptor, ProviderKind};

/// Which messaging gateway, if any, Wizard exposes (`wizard --gateway`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[clap(rename_all = "lowercase")]
pub enum GatewayKind {
    /// No gateway, terminal only.
    #[default]
    None,
    /// Telegram bot (long-poll `getUpdates` / `sendMessage`).
    Telegram,
}

impl fmt::Display for GatewayKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GatewayKind::None => write!(f, "none"),
            GatewayKind::Telegram => write!(f, "telegram"),
        }
    }
}

/// Configuration for the optional messaging gateway. Bot tokens are never
/// stored here, only the name of the environment variable that holds the
/// token (`token_env`). The token itself lives in
/// `~/.wizard/credentials.toml` under `[keys] telegram` (preferred) or in the
/// named env var.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GatewayConfig {
    /// Which gateway to run (default [`GatewayKind::None`]).
    #[serde(default)]
    pub kind: GatewayKind,
    /// Name of the env var holding the bot token (default
    /// `WIZARD_TELEGRAM_TOKEN`); the token itself is never persisted to
    /// config. Consulted only when no `telegram` entry exists in
    /// credentials.toml.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// Chat IDs allowed to drive the agent. The list is a closed allow-list:
    /// empty means *nobody* is allowed, so an unconfigured gateway refuses
    /// every message instead of handing a stranger an autonomous agent with
    /// the unrestricted tool set. The gateway plugin's `is_authorized` is what
    /// enforces it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_chat_ids: Vec<i64>,
}

impl GatewayConfig {
    /// Default name of the env var holding a Telegram bot token.
    pub const DEFAULT_TOKEN_ENV: &'static str = "WIZARD_TELEGRAM_TOKEN";

    /// The env var name to read the bot token from, falling back to
    /// [`Self::DEFAULT_TOKEN_ENV`] when unset.
    pub fn token_env(&self) -> &str {
        self.token_env.as_deref().unwrap_or(Self::DEFAULT_TOKEN_ENV)
    }
}

/// The warning a gateway allow-list earns when it names a group chat, or
/// [`None`] when every id in it is a one-to-one chat.
///
/// A negative id is a group on every platform wired up so far, and the
/// allow-list authorises a *chat* rather than a person, so a group in it hands
/// full tool access to everyone in that group, including whoever joins it
/// later.
///
/// It lives in core rather than in the gateway plugin for the same reason
/// [`GatewayConfig`] itself does: it is a fact about a value core parses and
/// keeps parsing on a build with no gateway in it, and its callers sit on both
/// sides of the plugin boundary, `wizard doctor` is core, `wizard gateway
/// setup` is the plugin. They have to say the same sentence, or an operator
/// hears the warning once and is reassured by its absence the second time.
///
/// It takes a slice rather than a [`GatewayConfig`] because one of those
/// callers is asking about an id that is not in the config yet: `gateway
/// setup` has just discovered a chat id and is about to offer to write it, and
/// the moment to say "that is a group" is before it lands in the file rather
/// than the next time doctor runs.
pub fn group_chat_warning(allowed: &[i64]) -> Option<String> {
    let groups: Vec<i64> = allowed.iter().copied().filter(|id| *id < 0).collect();
    (!groups.is_empty()).then(|| {
        format!(
            "{groups:?} look like group chats. The allow-list authorises a chat, not a \
             person, so every member of those groups — including anyone added later — can \
             run agent turns on this machine with full tool access. Prefer a one-to-one \
             chat id."
        )
    })
}

/// How Wizard treats a multiplexer prefix (`[ui] mux`).
///
/// `auto` detects tmux, screen, and zellij and doubles a binding that is the
/// prefix. `off` leaves every binding as a single key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MuxMode {
    #[default]
    Auto,
    Off,
}

/// Cosmetic TUI settings (`[ui]` in `config.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiConfig {
    /// Gerund verbs shown next to the busy spinner ("Conjuring…"). A
    /// non-empty list replaces [`UiConfig::DEFAULT_SPINNER_VERBS`]; missing
    /// or empty keeps the defaults.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spinner_verbs: Vec<String>,
    /// Modal (vim-style) editing for the input composer: NORMAL/INSERT modes,
    /// `hjkl`/word motions, `d`/`c`/`y` operators, `x`/`r`/`p`. Off by
    /// default; toggle live with `/vim`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub vim: bool,
    /// Compact transcript: the conversation, with each turn's commands, edits
    /// and other tool work collapsed to one line. On by default; switch live
    /// with `/view` or Ctrl-O. A missing key means on, so an old config that
    /// never set it picks up the default.
    #[serde(default = "default_compact", skip_serializing_if = "is_true")]
    pub compact: bool,
    /// The wizard's hat that `wizard-tui` draws in the empty start of a session. On by default;
    /// `false` leaves the space empty. Other looks ignore it.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub splash: bool,
    /// Which coding agent's terminal chrome the TUI wears: `wizard` (default),
    /// `codex`, `grok`, `opencode`, `pi`, or `claude` (`jcode` opens the Wizard TUI, and `rune` is the old name of `wizard`). See [`crate::tui::skin`], which owns the
    /// glyphs, and `/ui` to change it live.
    ///
    /// A skin brings its own palette ([`crate::tui::skin::PALETTE`]),
    /// which is the only thing that decides the colors. A separate `theme` key
    /// would let the two be set independently, and choosing a skin would then
    /// leave the previous skin's colors in place. Chrome and palette travel
    /// together.
    ///
    /// `Option` because an absent key has to mean "let `WIZARD_SKIN` decide"
    /// rather than "the default, definitively".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<String>,
    /// `auto` (the default) doubles a key the multiplexer already owns.
    /// `off` leaves the hints as single chords.
    #[serde(default, skip_serializing_if = "mux_is_auto")]
    pub mux: MuxMode,
    /// A prefix to use instead of the one detection found, such as `ctrl-a`.
    /// Empty means detect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mux_prefix: Option<String>,
}

fn mux_is_auto(mode: &MuxMode) -> bool {
    *mode == MuxMode::Auto
}

/// serde `skip_serializing_if` helper: keep `false` flags out of the written
/// config so the file stays minimal.
fn is_false(b: &bool) -> bool {
    !*b
}

/// Compact view is the default, so the key is written only when it is off.
fn default_true() -> bool {
    true
}

fn default_compact() -> bool {
    true
}

/// `subagent_max_depth = "unlimited"`: subagents may nest without a cap.
pub const UNLIMITED_SUBAGENT_DEPTH: u32 = u32::MAX;

/// `subagent_max_depth` is a whole number or `"unlimited"`.
mod subagent_depth {
    use super::UNLIMITED_SUBAGENT_DEPTH;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Levels(u32),
        Word(String),
    }

    pub fn serialize<S: Serializer>(depth: &u32, s: S) -> Result<S::Ok, S::Error> {
        if *depth == UNLIMITED_SUBAGENT_DEPTH {
            s.serialize_str("unlimited")
        } else {
            s.serialize_u32(*depth)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
        match Raw::deserialize(d)? {
            Raw::Levels(n) => Ok(n),
            Raw::Word(w) => match w.trim().to_ascii_lowercase().as_str() {
                "unlimited" | "infinite" | "infinity" | "inf" => Ok(UNLIMITED_SUBAGENT_DEPTH),
                other => Err(D::Error::custom(format!(
                    "subagent_max_depth must be a whole number or \"unlimited\", not {other:?}"
                ))),
            },
        }
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_true(b: &bool) -> bool {
    *b
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            spinner_verbs: Vec::new(),
            vim: false,
            compact: true,
            splash: true,
            skin: None,
            mux: MuxMode::Auto,
            mux_prefix: None,
        }
    }
}

impl UiConfig {
    /// Baked-in wizard-flavored spinner verbs, used when `spinner_verbs`
    /// is unset or empty.
    pub const DEFAULT_SPINNER_VERBS: [&'static str; 20] = [
        "Conjuring",
        "Scrying",
        "Brewing",
        "Transmuting",
        "Enchanting",
        "Divining",
        "Summoning",
        "Incanting",
        "Channeling",
        "Bewitching",
        "Alchemizing",
        "Spellweaving",
        "Polymorphing",
        "Wandwaving",
        "Hexing",
        "Levitating",
        "Crystal-gazing",
        "Runereading",
        "Familiar-consulting",
        "Grimoire-flipping",
    ];

    /// Pick a spinner verb for the given seed: deterministic per seed, spread
    /// across the active list (custom when non-empty, defaults otherwise).
    pub fn spinner_verb(&self, seed: u64) -> &str {
        let roll = splitmix64(seed);
        if self.spinner_verbs.is_empty() {
            Self::DEFAULT_SPINNER_VERBS[(roll % Self::DEFAULT_SPINNER_VERBS.len() as u64) as usize]
        } else {
            &self.spinner_verbs[(roll % self.spinner_verbs.len() as u64) as usize]
        }
    }
}

/// SplitMix64: a tiny, well-mixed hash so consecutive seeds do not walk the
/// verb list in order. Not cryptographic, purely cosmetic.
fn splitmix64(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Settings for the native web tools (`[web]` in `config.toml`): `web_fetch`
/// response caps, the SSRF guard escape hatch, and `web_search` backend
/// selection. Search API keys are never stored here, only the name of the
/// environment variable holding the key (`search_api_key_env`), read at call
/// time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    /// Byte cap on a `web_fetch` response body (default 100_000).
    pub fetch_max_bytes: usize,
    /// Allow fetches that resolve to localhost / private address ranges
    /// (default false). The SSRF guard is on unless this is set.
    pub allow_local: bool,
    /// `web_search` backend: `"auto"` (default: `grok` when xAI credentials
    /// exist, else `duckduckgo`), `"duckduckgo"` (no key), `"brave"`,
    /// `"tavily"`, `"exa"`, `"serper"` (all key-based), or `"grok"`/`"xai"`
    /// (xAI Grok web search via the Responses API, using the `wizard --login
    /// xai` OAuth session, else a stored key / `XAI_API_KEY`). Configure it
    /// interactively with `/settings` or during onboarding. Read it through
    /// [`WebConfig::effective_search_backend`], which settles `auto`.
    pub search_backend: String,
    /// Optional fallback env var name holding the search API key, used when no
    /// key has been pasted via `/settings` (which stores keys in
    /// `~/.wizard/credentials.toml` under the backend name). Read at call time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_api_key_env: Option<String>,
    /// Model the `xai` search backend runs its server-side search loop on.
    /// Defaults to a fast non-reasoning Grok, which answers a search in a few
    /// seconds where the flagship model spends most of that time thinking.
    /// Ignored by every other backend.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_model: Option<String>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            fetch_max_bytes: 100_000,
            allow_local: false,
            search_backend: AUTO_SEARCH_BACKEND.to_string(),
            search_api_key_env: None,
            search_model: None,
        }
    }
}

/// The `search_backend` value that picks for itself: Grok's own search when
/// there are xAI credentials to run it with, DuckDuckGo otherwise.
pub const AUTO_SEARCH_BACKEND: &str = "auto";

impl WebConfig {
    /// The backend `web_search` will actually call, with `auto` settled
    /// against the credentials on this machine and `xai` spelled `grok`.
    pub fn effective_search_backend(&self) -> String {
        resolve_search_backend(&self.search_backend, xai_search_credentials())
    }
}

/// [`WebConfig::effective_search_backend`] with the credential check passed
/// in, so the choice is testable without a home directory. Blank counts as
/// `auto`; anything else is returned lowercased, known or not, so an unknown
/// name still reaches `web_search`'s error that lists the real ones.
pub fn resolve_search_backend(configured: &str, xai_credentials: bool) -> String {
    let name = configured.trim().to_ascii_lowercase();
    match name.as_str() {
        "" | AUTO_SEARCH_BACKEND if xai_credentials => "grok".to_string(),
        "" | AUTO_SEARCH_BACKEND => "duckduckgo".to_string(),
        "xai" => "grok".to_string(),
        _ => name,
    }
}

/// Whether xAI search could authenticate right now: an account sign-in
/// (`wizard --login xai`), a stored `xai` key, or `$XAI_API_KEY`. The same
/// three places, in the same order, the search tools look.
pub fn xai_search_credentials() -> bool {
    let signed_in = crate::llm::xai_oauth::token_path().is_ok_and(|path| path.exists());
    let stored = crate::platform::credentials::get("xai").is_some_and(|key| !key.trim().is_empty());
    let env = std::env::var(crate::llm::xai_oauth::DEFAULT_KEY_ENV)
        .is_ok_and(|key| !key.trim().is_empty());
    signed_in || stored || env
}

/// Default `execute` foreground budget, in seconds, the value
/// [`ShellConfig`] defaults to; the tool's own description reads it from here.
///
/// Short because reaching it is a handover, not a kill: see [`crate::tools::shell::OnTimeout`].
pub const DEFAULT_FOREGROUND_SECS: u64 = 120;

/// Lenses a fresh `[ultra]` runs. Deliberately three, not five: the pre-phase
/// is `lenses × candidate_max_steps` model calls before the main agent emits
/// its first token, and `edge-cases`/`architect` earn their keep only on gnarly
/// work, add them with `/ultra config`.
pub const DEFAULT_LENSES: &[&str] = &["implementer", "skeptic", "minimalist"];

/// Shell tool settings (`[shell]` in `config.toml`).
///
/// The budget governs `execute` only. The git tools, `search_files` and scripted
/// tools run short commands whose *result* is the whole point of the call, so
/// they keep their own fixed budgets and are not configurable here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShellConfig {
    /// How long an `execute` call that does not name its own `timeout_secs`
    /// waits in the foreground before the command becomes a background task
    /// (default 120 seconds, Claude Code's own default).
    ///
    /// The command is not killed when it runs out, so this is only "how long
    /// is it worth blocking the turn for an answer". Half a minute was too
    /// short an answer: builds and test runs crossed it, and each one became
    /// a handover plus a `task_output` wait, two model requests where one
    /// would do, each re-reading the whole context. The command itself runs
    /// on either way.
    pub timeout_secs: u64,
    /// The shell every command line runs through (`execute`, background
    /// tasks, hooks, MCP stdio servers). Unset means `sh` from `PATH`, or on
    /// Android `$SHELL` and then `/system/bin/sh`; see
    /// [`crate::platform::shell`]. Unlike the budget above this is not
    /// `execute`'s alone, because two shells in one process is the bug that
    /// module exists to rule out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            timeout_secs: DEFAULT_FOREGROUND_SECS,
            program: None,
        }
    }
}

/// Computer use settings (`[computer]` in `config.toml`).
///
/// Off by default. The `computer` tool is not registered at all until
/// `enabled` is true, so a model on an unprovisioned machine never sees a tool
/// that can only fail. `wizard computer setup` detects the system, picks a
/// backend with the user, verifies it, and only then writes `enabled = true`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerConfig {
    /// Register the `computer` tool.
    pub enabled: bool,
    /// Which screen the tool drives.
    pub backend: ComputerBackend,
    /// How the host backend reaches the screen. Ignored for `vm`.
    pub driver: HostDriver,
    /// The VM the `vm` backend drives.
    pub vm: ComputerVmConfig,
}

/// The screen `computer` drives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComputerBackend {
    /// This machine's own desktop.
    #[default]
    Host,
    /// A desktop in a local container, reached over VNC.
    Vm,
}

/// How the host backend sends input and captures the screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostDriver {
    /// Built in: ydotool plus grim/maim on Linux, CoreGraphics on macOS.
    #[default]
    Native,
    /// The generated LuaJIT driver at `~/.wizard/tools/computer_driver.lua`,
    /// for systems the built-in driver does not cover.
    Scripted,
}

/// The `vm` backend's desktop (`[computer.vm]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerVmConfig {
    /// Container engine binary: `docker` or `podman`.
    pub engine: String,
    /// Image tag `wizard computer vm up` builds and runs.
    pub image: String,
    /// Container name.
    pub container: String,
    /// Host port the VNC server is published on, bound to 127.0.0.1.
    pub port: u16,
    /// Desktop size in pixels.
    pub width: u32,
    pub height: u32,
    /// `host:port` of a VNC server Wizard does not manage (a QEMU `-vnc`
    /// display, say). When set, `vm up`/`down` leave it alone and the tool
    /// connects here instead of to the container.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
}

impl Default for ComputerVmConfig {
    fn default() -> Self {
        Self {
            engine: "docker".to_string(),
            image: "wizard-computer-vm".to_string(),
            container: "wizard-computer-vm".to_string(),
            port: 5905,
            width: 1280,
            height: 800,
            address: None,
        }
    }
}

impl ComputerVmConfig {
    /// Where the VNC server listens.
    pub fn vnc_address(&self) -> String {
        self.address
            .clone()
            .unwrap_or_else(|| format!("127.0.0.1:{}", self.port))
    }
}

/// Per-file checkpoint settings (`[checkpoints]` in `config.toml`).
/// Snapshots of files edited by Wizard land under
/// `<project>/.wizard/checkpoints/` and power `/rewind` and the perpetual
/// `rollback_failed_cycles` option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckpointConfig {
    /// Number of most recent turns whose snapshots are kept; older turns are
    /// garbage-collected at session start (default 50).
    ///
    /// `0` means **keep none**, every snapshot is dropped at session start and
    /// `/rewind` has nothing to restore from. It does not mean "unlimited",
    /// which is the way a reader is most likely to take a zero here, and
    /// getting it wrong is silent: the setting takes effect at session start,
    /// long before anybody wants to rewind. There is no unlimited; a large
    /// number is how you say "effectively never collect".
    pub keep_turns: usize,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self { keep_turns: 50 }
    }
}

/// Fleet-mode settings (`[fleet]` in `config.toml`); see `wizard fleet`
/// and docs/fleet.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetConfig {
    /// Per-worker wall-clock cap in minutes; the coordinator kills a child
    /// past this (default 30).
    pub max_minutes: u64,
    /// Run the synthesis turn (an in-process agent merges the fleet
    /// branches) once all workers finish. `false` skips the merge and just
    /// prints the branch list and results table (default true).
    pub synthesize: bool,
}

impl Default for FleetConfig {
    fn default() -> Self {
        Self {
            max_minutes: 30,
            synthesize: true,
        }
    }
}

/// Fraction of the budget spent before the note starts asking for the
/// deliverable on disk.
///
/// Four tenths of a run is what is left here, and on the runs this was built
/// from that is several model calls: long enough to write a draft and then
/// keep improving it, short enough that a fresh direction will not land.
pub const DEFAULT_WRAP_UP_AT: f64 = 0.6;

/// Fraction of the budget spent before the note says to stop changing things.
///
/// The last seventh of a run is one or two model calls at the latencies a
/// sovereign run actually sees, which is room to save and say where it is and
/// not much else.
pub const DEFAULT_FINISH_AT: f64 = 0.85;

fn default_wrap_up_at() -> f64 {
    DEFAULT_WRAP_UP_AT
}

fn default_finish_at() -> f64 {
    DEFAULT_FINISH_AT
}

/// Cross-machine sync settings (`[sync]` in `config.toml`); see `wizard sync`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    /// Default source for `wizard sync pull`: a bundle file path or http(s)
    /// URL, used when no positional source is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Model-fusion settings (`[fusion]` in `config.toml`); see `/fusion` and
/// [`crate::agent::fusion`]. Panel and synthesizer reference existing
/// [`ProviderConfig`] entries by name, each provider already binds a model, so
/// a panel member is just a registered provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FusionConfig {
    /// Provider names forming the debate panel (advisors).
    pub panel: Vec<String>,
    /// Provider name that synthesizes the final answer (the sole tool-caller).
    pub synthesizer: String,
    /// Number of critique rounds (default 1).
    #[serde(default = "default_fusion_rounds")]
    pub rounds: u32,
}

fn default_fusion_rounds() -> u32 {
    1
}

/// Decision-model settings (`[decisions]` in `config.toml`); see
/// [`crate::agent::decisions`] and docs/decisions.md. Absent, or present with no key
/// for its provider, nothing is asked and every request is what it was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecisionsConfig {
    /// `openai`, `subq` or `jev`.
    pub provider: String,
    /// Overrides the provider's model (`gpt-6-luna`, `subq-snap-preview`,
    /// `jev-1.13.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Overrides the provider's base URL. OpenAI's includes `/v1`; SubQ's and
    /// Jev's do not (`https://openrouter.ai/api` reaches Jev through
    /// OpenRouter).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Environment variable holding the key. Defaults to `OPENAI_API_KEY`,
    /// `SUBQ_API_KEY` or `JEV_API_KEY`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// The call sits in front of the turn's first model step, so it gets this
    /// long and no longer. Past it the turn goes ahead unrouted.
    pub timeout_ms: u64,
    /// A skill scored at or above this has its body loaded into the prompt.
    pub skill_min: f64,
    /// A conditional prompt section scored at or above this is kept. Lower
    /// than `skill_min` because a missing rule costs more than a spare one.
    pub section_min: f64,
}

impl Default for DecisionsConfig {
    fn default() -> Self {
        Self {
            provider: "openai".to_string(),
            model: None,
            base_url: None,
            api_key_env: None,
            timeout_ms: 2000,
            skill_min: 0.6,
            section_min: 0.4,
        }
    }
}

impl DecisionsConfig {
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.timeout_ms)
    }
}

/// Mixture-of-agents settings (`[ultra]` in `config.toml`); see `/ultra` and
/// [`crate::agent::ultra`]. Unlike [`FusionConfig`], nothing here names a
/// provider: ultra fans its candidates out over whatever model is *already*
/// active, a provider binds exactly one model, so there is nothing else for
/// them to be on. A lens is therefore just a subagent definition, and the
/// number of lenses *is* the candidate count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UltraConfig {
    /// Candidate lenses, in order, one read-only subagent each. Names resolve
    /// against [`crate::agent::ultra::lens_catalog`]: ultra's built-in lenses,
    /// shadowed by anything of the same name in `~/.wizard/subagents/`, so a
    /// lens can be retuned or replaced with a TOML file and any subagent the
    /// user already wrote can serve as one. Duplicates are rejected, the same
    /// prompt twice buys two near-identical drafts and two panes labeled the
    /// same thing.
    pub lenses: Vec<String>,
    /// Judges that compare the drafts head-to-head. `0` skips the compare
    /// phase and hands the raw drafts to the main agent; one is almost always
    /// enough, since verdicts do not vote, the main agent decides.
    pub judges: u8,
    /// Step budget for one candidate's sub-loop. Ultra owns this: a lens
    /// contributes a prompt, never its own budget or tool scope.
    pub candidate_max_steps: u32,
    /// Step budget for one judge's sub-loop.
    pub judge_max_steps: u32,
    /// Wall-clock cap on one candidate or judge. Not optional, and not
    /// allowed to be zero: without it a throttled provider parks a candidate
    /// inside [`crate::agent::subagent::spawn`]'s retry ladder (`retry_base_secs`
    /// doubling to `retry_max_secs`, six attempts, 315s of sleeping at the shipped
    /// 5s/300s defaults) and the turn hangs for five minutes on a spinner.
    pub timeout_secs: u64,
    /// Ceiling on one draft's characters inside the injected guidance, applied
    /// on top of the context-window budget. The middle of an oversized draft is
    /// elided.
    pub max_draft_chars: usize,
}

impl Default for UltraConfig {
    fn default() -> Self {
        Self {
            lenses: DEFAULT_LENSES
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            judges: 1,
            candidate_max_steps: 10,
            judge_max_steps: 6,
            timeout_secs: 300,
            max_draft_chars: 6_000,
        }
    }
}

/// A named LLM provider. Cloud keys are never stored here: the key itself
/// lives in `~/.wizard/credentials.toml` (0600) under the provider's name, and
/// this struct only records the name of the environment variable that
/// overrides it (`api_key_env`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Unique id, e.g. `"local"`, `"openai"`, `"claude"`.
    pub name: String,
    /// Backend kind.
    pub kind: ProviderKind,
    /// Base URL: llamacpp `http://127.0.0.1:11435`; ollama
    /// `http://127.0.0.1:11434`; openai `https://api.openai.com/v1`;
    /// anthropic `https://api.anthropic.com`; openrouter
    /// `https://openrouter.ai/api/v1`; xai / xaioauth
    /// `https://api.x.ai/v1`; cloudflare
    /// `https://api.cloudflare.com/client/v4/accounts/<id>/ai/v1`. Left out
    /// for the backends that are a program on this machine.
    #[serde(default)]
    pub base_url: String,
    /// Model tag.
    pub model: String,
    /// Name of the env var that overrides the stored key (cloud only); the key
    /// itself is never persisted here; see [`Self::resolved_key`]. An empty
    /// name turns the variable off, the backend's default included: the first
    /// run writes that when a key is pasted while the variable is exported, so
    /// the stale export cannot shadow the key just typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Path to the GGUF model file (llamacpp only), used when Wizard spawns
    /// `llama-server` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gguf_path: Option<String>,
    /// Optional input-token price in USD per million tokens, for `/cost`
    /// estimates. Unset = no cost computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_per_mtok_in: Option<f64>,
    /// Optional output-token price in USD per million tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_per_mtok_out: Option<f64>,
    /// Set `vision = false` when the model behind this provider is text-only.
    /// Wizard then stops sending it images: `read_file` on a screenshot
    /// reports the file's size and format instead of its bytes, which is the
    /// difference between a useless answer and a clear one. Unset means yes,
    /// because every endpoint Wizard speaks to carries images and most models
    /// on them see. It is a per-provider entry rather than a probe because no
    /// API here answers "can this model see" without being sent an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    /// `Some(true)`: chosen in chat (or an explicit non-default pick) and kept
    /// until the next explicit choice. `Some(false)`: this xAI provider follows
    /// the newest flagship Grok. Absent: a pre-pin config. `grok-4.6` (the
    /// legacy stamp) still follows the newest; any other model is treated as a hand
    /// edit and left alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_pinned: Option<bool>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: ProviderKind::OLLAMA,
            base_url: String::new(),
            model: String::new(),
            api_key_env: None,
            gguf_path: None,
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        }
    }
}

impl ProviderConfig {
    /// `base_url` as the tail of a line that names a model: ` @ <url>`, or
    /// nothing for a subscription, which has no address of its own.
    pub(crate) fn at_url(base_url: &str) -> String {
        match base_url {
            "" => String::new(),
            url => format!(" @ {url}"),
        }
    }

    /// The configured rates, without the zeros that tell `/cost` a
    /// subscription pays: a budget and a reported cost go by list price.
    pub fn list_rates(&self) -> (Option<f64>, Option<f64>) {
        let rates = (self.usd_per_mtok_in, self.usd_per_mtok_out);
        if rates == (Some(0.0), Some(0.0)) && !crate::llm::usage::self_hosted(&self.kind) {
            return (None, None);
        }
        rates
    }

    /// Most models a picker offers from this provider, so an aggregator's
    /// catalog of hundreds does not bury the configured ones. Cursor is not
    /// capped: it lists every model in each effort and `-fast` variant, oldest
    /// families first, so 60 rows stopped short of the newest GPT and Gemini.
    pub fn model_list_cap(&self) -> usize {
        match self.kind == ProviderKind::CURSOR {
            true => usize::MAX,
            false => 60,
        }
    }

    /// Follow the newest flagship Grok instead of the stored tag.
    ///
    /// An explicit pin wins. A missing pin follows only when the stored model
    /// is empty or the legacy hardcoded stamp (`grok-4.6`): anything else is a
    /// hand edit and must not be overwritten.
    pub fn follows_newest_grok(&self) -> bool {
        if self.kind != ProviderKind::XAI && self.kind != ProviderKind::XAI_OAUTH {
            return false;
        }
        match self.model_pinned {
            Some(true) => false,
            Some(false) => true,
            None => self.model.is_empty() || self.model == crate::llm::xai_oauth::LEGACY_STAMP,
        }
    }

    /// Resolve the API key: the configured (or default) env var first, then
    /// the key stored under this provider's name in
    /// `~/.wizard/credentials.toml` (0600). Empty string when neither is set.
    ///
    /// The env var deliberately wins. Onboarding pastes the key straight into
    /// the credential store, so the variable is the documented override for a
    /// one-off run, a CI job, or a second key: exporting it must not be
    /// silently ignored because something was stored months ago. Values are
    /// trimmed so a key pasted with a trailing newline still works.
    fn resolved_key(&self, default_env: Option<&str>) -> String {
        self.resolved_key_from(
            default_env,
            |name| std::env::var(name).ok(),
            crate::platform::credentials::get,
        )
    }

    /// Testable core of [`resolved_key`](Self::resolved_key): `lookup` supplies
    /// the value of an environment variable and `stored` the key held under a
    /// provider name in `credentials.toml`, both `None` when unset. Mirrors
    /// [`Config::apply_env_from`], so the precedence can be asserted without
    /// mutating the process environment from a test thread and without writing
    /// the one `credentials.toml` this test binary shares.
    fn resolved_key_from(
        &self,
        default_env: Option<&str>,
        lookup: impl Fn(&str) -> Option<String>,
        stored: impl Fn(&str) -> Option<String>,
    ) -> String {
        let env = match self.api_key_env.as_deref() {
            Some("") => None,
            Some(name) => Some(name),
            None => default_env,
        };
        if let Some(key) = env.and_then(lookup)
            && !key.trim().is_empty()
        {
            return key.trim().to_string();
        }
        stored(&self.name)
            .map(|key| key.trim().to_string())
            .unwrap_or_default()
    }

    /// The registered descriptor for this provider's kind.
    ///
    /// `None` when nothing has registered that kind: a typo in `config.toml`,
    /// or, once providers are plugins, a provider left out of this profile.
    /// Callers that only need one field off it (a display name, whether a key
    /// is needed) treat the absence as "unknown backend" and carry on; only
    /// [`build`](Self::build) turns it into an error, because that is the one
    /// call that cannot degrade.
    pub fn descriptor(&self) -> Option<ProviderDescriptor> {
        registry::installed(&self.kind)
    }

    /// How this provider proves who is asking, per its descriptor.
    ///
    /// An unregistered kind is reported as a keyed cloud backend with no
    /// default variable, which is the safe reading: it keeps a `/settings`
    /// sheet showing "key missing" rather than claiming a backend nothing can
    /// build is free and local.
    pub fn credentials(&self) -> Credentials {
        self.descriptor()
            .map(|descriptor| descriptor.credentials().clone())
            .unwrap_or(Credentials::ApiKey { default_env: None })
    }

    /// The API key this provider would use right now: its configured env var,
    /// then its kind's default env var, then `credentials.toml`.
    ///
    /// The per-kind default comes from the one descriptor.
    pub fn api_key(&self) -> String {
        self.resolved_key(self.credentials().default_env())
    }

    /// The variable a key for this provider can be exported in: the
    /// configured one, else the backend's default. `None` when the config
    /// turned the variable off or the backend has none to suggest.
    pub fn key_env_name(&self) -> Option<String> {
        match self.api_key_env.as_deref() {
            Some("") => None,
            Some(name) => Some(name.to_string()),
            None => self.credentials().default_env().map(str::to_string),
        }
    }

    /// Warn that this provider has no credential, in the one wording every
    /// backend that warns has always used.
    ///
    /// `label` is what the backend calls the secret ("API key", "API token")
    /// and `fallback` names the variable to export when the config names
    /// none. Only the backends that warned before call this: OpenRouter and
    /// xAI deliberately do not, and preserving that asymmetry exactly is
    /// worth more here than tidying it, because tidying it is a separate
    /// change with its own argument.
    pub fn warn_missing_key(&self, label: &str, fallback: &str) {
        tracing::warn!(
            "provider '{}' has no {label} (store one via /provider or set {}); requests will likely 401",
            self.name,
            self.api_key_env
                .as_deref()
                .filter(|name| !name.is_empty())
                .unwrap_or(fallback)
        );
    }

    /// Construct the client for this provider.
    ///
    /// One registry lookup; each constructor lives in the module that owns
    /// it, so a new provider is a `register` call from anywhere, not an edit
    /// here.
    ///
    /// A missing key stays a soft warning inside the backend's own
    /// constructor rather than an error, so `health()` can report the real
    /// failure against the real endpoint.
    pub fn build(&self) -> Result<Arc<dyn LlmProvider>> {
        let descriptor = self
            .descriptor()
            .ok_or_else(|| registry::unknown(&self.kind))?;
        descriptor.build(self)
    }

    /// Get the backend ready to answer: spawn `llama-server`, pull an Ollama
    /// tag, or, for every hosted backend, nothing at all.
    ///
    /// `model` is the tag the caller will actually ask for, which is not
    /// always [`Self::model`]: an agent built with a `/model` override has to
    /// pull the model it is about to use, not the one in the file.
    ///
    /// An unregistered kind is *not* an error here. Preparation is best
    /// effort by construction, every cloud backend has none, and the
    /// caller's next step is `build`, which is where an unknown kind is
    /// supposed to be reported.
    pub async fn prepare(&self, model: &str) -> Result<()> {
        match self.descriptor() {
            Some(descriptor) => descriptor.prepare(self, model).await,
            None => Ok(()),
        }
    }
}

/// Contents of `~/.wizard/config.toml`. Unknown keys are ignored; missing
/// keys take the documented defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `(as the file said, with the environment applied)`, for `save`.
    #[serde(skip)]
    #[doc(hidden)]
    pub env_overrides: Option<Box<(Config, Config)>>,
    /// Model tag for the synthesized local provider (default `qwen3.6:27b`).
    pub model: String,
    /// Base URL of the Ollama server, only used by explicitly configured
    /// Ollama providers; the synthesized local default is always llama.cpp.
    pub ollama_host: String,
    /// Base URL of the local llama.cpp `llama-server`, feeds the synthesized
    /// default provider when `providers` is empty.
    pub llamacpp_host: String,
    /// Path to the GGUF model file for the synthesized llama.cpp provider,
    /// used when Wizard spawns `llama-server` itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gguf_path: Option<String>,
    /// Default personality mode.
    pub mode: Mode,
    /// Reasoning effort forwarded to models that support a `reasoning_effort`
    /// request field (xAI Grok 4.x, OpenAI o-series / gpt-5); set with
    /// `/effort`. `None` leaves the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Agent loop limit per turn, on every surface, TUI, headless, gateway,
    /// GUI. `0` (the default) is unlimited: a turn runs until the model stops
    /// calling tools. A positive value caps the turn; sovereign raises a cap
    /// below its floor, since no one is at the prompt.
    pub max_steps: StepBudget,
    /// Perpetual sovereign operation: keep working/self-directing/self-improving
    /// until stopped.
    pub continuous: bool,
    /// Start every session in plan mode (the `--plan` flag sets this for one
    /// run): the agent investigates with read-only tools and presents a plan
    /// via `exit_plan` before executing. Headless runs auto-approve the plan.
    pub plan_first: bool,
    /// Start every session in omakase (chef's-choice) mode (the `--omakase`
    /// flag sets this for one run): plan mode where the agent decides the
    /// approach itself and auto-approves its own plan. Implies `plan_first`.
    pub omakase: bool,
    /// Continuous mode: re-enter plan mode at the top of every cycle, so each
    /// cycle plans read-only before acting.
    pub plan_each_cycle: bool,
    /// Continuous mode: when a cycle ends in a circuit breaker or a hard
    /// error, restore that cycle's file checkpoints before moving on (the
    /// rollback is noted in `mission.toml`). Default false.
    pub rollback_failed_cycles: bool,
    /// Continuous mode: how many cycles in a row may end badly, a hard error
    /// or a tripped circuit breaker, before the perpetual run gives up.
    ///
    /// A perpetual run is supposed to outlive its own mistakes. One malformed
    /// tool call, one unreadable file, one provider that blinked is not a
    /// reason to end a mission that was asked to run forever; the loop rolls
    /// the cycle back, tells the next cycle what went wrong, backs off, and
    /// tries again. What that alone cannot survive is a setup that is broken
    /// rather than unlucky, no disk space, a model that cannot emit a tool
    /// call this schema will accept, where retrying is an infinite loop that
    /// burns tokens and never lands. This is the line between the two: the
    /// streak is *consecutive*, so any cycle that finishes resets it to zero
    /// and only a genuinely stuck agent ever reaches the limit.
    ///
    /// `0` disables the bound entirely, the run then only ever ends on
    /// `.wizard/loop-control`, `--max-hours`, or a signal. It does not mean
    /// "give up immediately".
    pub max_consecutive_failures: u32,
    /// How many levels of subagents may exist below a session. `1` keeps the
    /// old behaviour (only the session delegates); the default `3` matches
    /// Claude Code. `"unlimited"` in the file removes the cap, stored as
    /// [`UNLIMITED_SUBAGENT_DEPTH`].
    #[serde(with = "subagent_depth")]
    pub subagent_max_depth: u32,
    /// Base seconds for exponential backoff when the LLM server is unreachable
    /// or rate-limited.
    pub retry_base_secs: u64,
    /// Cap on backoff sleep in seconds.
    pub retry_max_secs: u64,
    /// Pause between continuous cycles (0 = none). Combined with idle backoff
    /// via `max`: a cycle that moved git still waits this long; a cycle that
    /// did not waits the idle ladder instead when that is longer.
    pub cycle_pause_secs: u64,
    /// After a `--continuous` cycle that did not change git HEAD or
    /// `status --porcelain`, wait this many seconds before the next cycle
    /// (then double each consecutive idle cycle, capped at
    /// `idle_backoff_max_secs`). `0` disables. Default 60. A cycle that
    /// commits or dirties the tree resets the streak so real work is not
    /// delayed.
    pub idle_backoff_secs: u64,
    /// Cap on the idle backoff ladder, in seconds. Default 900 (15 minutes).
    pub idle_backoff_max_secs: u64,
    /// Quality gates: commands that must exit zero before a sovereign or
    /// continuous run is allowed to finish (see [`crate::agent::gates`] and
    /// `docs/modes.md`). Merged with `--gate` flags and the project's own
    /// `.wizard/gates.toml`; never applied in genie mode.
    ///
    /// Here as well as on the command line because a gate is a standing rule,
    /// not a per-invocation one. A user who has to remember `--gate 'cargo
    /// test'` on every run is a user whose unattended runs are ungated on the
    /// day it matters.
    #[serde(default)]
    pub gates: Vec<String>,
    /// How many consecutive gate checks may fail before the run gives up and
    /// reports the gates as failing. `0` is unlimited, leaving only
    /// `--max-hours` and `.wizard/loop-control` to end it.
    ///
    /// The bound exists because a model that cannot fix the problem does not
    /// stop trying: it says "fixed it" again, the workspace has not changed,
    /// and the loop would hand it the same failure forever. Consecutive, so a
    /// run that gets the gates green and later breaks them starts over.
    pub gate_max_attempts: u32,
    /// Wall clock for a single gate command, also clamped to the run's own
    /// `--max-hours`. A gate that hangs must not be the thing that outlives
    /// the deadline the whole run is being judged against.
    pub gate_timeout_secs: u64,
    /// Review a run's claim of done before acting on it: one fresh reviewer
    /// checks the request was actually satisfied, and a failed review buys one
    /// round of rework (see [`crate::agent::critic`] and `docs/modes.md`).
    ///
    /// Unset, which is the default, means "on where nobody is watching": every
    /// headless run, `--continuous` cycle and scheduled job reviews, the TUI
    /// does not. The user at a prompt is already reading what the agent claims
    /// and can say so; an extra model call per turn is their time and their
    /// money. Set it to `true` or `false` and that answer holds everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_review: Option<bool>,
    /// In the TUI, start a turn on its own when a background task or
    /// background subagent finishes while the agent is idle, so it reads the
    /// result without waiting for the next prompt. Unset means on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_wake: Option<bool>,
    /// The model the completion review runs on. Unset, the provider's small
    /// model when it names one (Haiku on `claudecode` and `anthropic`), else
    /// the run's own: the reviewer reads files and reruns checks, which does
    /// not need the model that did the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_model: Option<String>,
    /// Send a turn that ran long and changed something back to the agent once,
    /// in the same conversation, to check its work against the request (see
    /// [`crate::agent::critic::SELF_CHECK_PROMPT`]). Off by default. Where the
    /// completion review is on, that reviews the turn and this does not.
    #[serde(default)]
    pub self_check: bool,
    /// Token profile when neither `--token-profile` nor
    /// `$WIZARD_TOKEN_PROFILE` names one: `safe` (default), `stock`, `lean`
    /// or `min`. See docs/token-profiles.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_profile: Option<String>,
    /// When the provider's context window is unknown and the serialized chat
    /// history (not counting the system prompt, which no pass can cut) exceeds
    /// this many bytes, compact older messages into a summary. With a known
    /// window, the reported prompt size governs instead.
    pub compact_threshold_bytes: usize,
    /// Compact a full context before the next request. `false` is Claude
    /// Code's `autoCompactEnabled: false` and `DISABLE_AUTO_COMPACT`: the
    /// history grows until the provider refuses it, and `/compact` still works.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_compact: bool,
    /// Treat the provider's context window as no larger than this many
    /// tokens. Compaction triggers at 80% of it. `0`, the default, uses the
    /// model's own window as the provider reports it, so the pressure notes
    /// and compaction move with the model instead of stopping at a number
    /// picked for a 200k model.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_context_tokens: u32,
    /// Fraction of a timed run's wall clock (`--max-hours`, a schedule
    /// entry's `max_hours`) spent before each step's note starts asking for
    /// the deliverable on disk. `1.0` turns the stage off.
    ///
    /// Only runs that were given a deadline have a clock to be a fraction of.
    /// Without one nothing is added to any request.
    #[serde(default = "default_wrap_up_at")]
    pub time_wrap_up_at: f64,
    /// Fraction spent before the note says to stop starting anything that
    /// changes state and land what is there. `1.0` turns the stage off.
    #[serde(default = "default_finish_at")]
    pub time_finish_at: f64,
    /// Prompt size, in tokens, past which old tool results are shrunk between
    /// compactions (`0` turns it off).
    ///
    /// Tool output is most of a long session's prompt and almost none of what
    /// the model still needs: the last few results carry the work in hand, and
    /// everything behind them is being re-sent whole on every step. Below this
    /// nothing is touched, because rewriting history costs the provider's
    /// cached prefix and a small prompt has nothing to gain.
    pub prune_after_tokens: u64,
    /// Configured LLM providers. Empty means "use the legacy `model` /
    /// `ollama_host` fields as a single local Ollama provider".
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    /// Name of the active provider in [`providers`](Self::providers). `None`
    /// (or an unknown name) selects the first configured provider.
    #[serde(default)]
    pub active_provider: Option<String>,
    /// Optional messaging gateway (`wizard --gateway`). Defaults to
    /// [`GatewayKind::None`], terminal only.
    #[serde(default)]
    pub gateway: GatewayConfig,
    /// Cosmetic TUI settings (spinner verbs).
    #[serde(default)]
    pub ui: UiConfig,
    /// Native web tool settings (`web_fetch` / `web_search`).
    #[serde(default)]
    pub web: WebConfig,
    /// `execute` budgets: how long a command runs in the foreground before it
    /// is handed to the background task registry.
    #[serde(default)]
    pub shell: ShellConfig,
    /// Per-file checkpoint settings (snapshots powering `/rewind`).
    #[serde(default)]
    pub checkpoints: CheckpointConfig,
    /// Fleet-mode settings (`wizard fleet`).
    #[serde(default)]
    pub fleet: FleetConfig,
    /// Self-update settings (`wizard update` + the passive startup check).
    #[serde(default)]
    pub update: UpdateConfig,
    /// Cross-machine sync settings (`wizard sync`).
    #[serde(default)]
    pub sync: SyncConfig,
    /// Model-fusion settings (`/fusion`). Absent until configured; the toggle
    /// falls back to a default panel derived from `providers` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fusion: Option<FusionConfig>,
    /// Mixture-of-agents settings (`/ultra`). Absent until configured; the
    /// toggle falls back to [`UltraConfig::default`], which needs nothing from
    /// disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ultra: Option<UltraConfig>,
    /// Decision-model routing (`[decisions]`). Absent until configured; see
    /// [`DecisionsConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<DecisionsConfig>,
    /// Whether the model may run Lua programs that call Wizard's own tools
    /// (`run_code`).
    ///
    /// Off by default. A program is model-authored code running in-process with
    /// the user's privileges and the full standard library, and a model that
    /// cannot write Lua spends a turn debugging a language nobody asked about.
    /// One flag and no knobs: the compute, memory and call budgets are
    /// constants until there is evidence a user needs to move one. Never
    /// registered on the JSON tool protocol whatever this says, because a
    /// multi-line program inside a JSON string is a stalled turn rather than a
    /// loud failure. See docs/code-mode.md.
    #[serde(default)]
    pub code_mode: bool,
    /// Record where each run's time goes (`--timing` for one run). Read it
    /// with `wizard doctor --timing`. See docs/logging.md.
    #[serde(default, skip_serializing_if = "is_false")]
    pub timing: bool,
    /// Computer use (`[computer]`): off until `wizard computer setup` turns it
    /// on. See [`ComputerConfig`].
    #[serde(default)]
    pub computer: ComputerConfig,
    /// Permission rules and mode (`[permissions]`).
    #[serde(default)]
    pub permissions: PermissionsConfig,
    /// Permission flags for this run only (`--permission-mode`,
    /// `--allowedTools`, `--disallowedTools`). Never written to disk.
    #[serde(skip)]
    pub run_permissions: PermissionsConfig,
    /// `--add-dir` for this run: part of the permission scope as well as the
    /// prompt. Never written to disk.
    #[serde(skip)]
    pub run_add_dirs: Vec<std::path::PathBuf>,
}

/// Permission rules in `config.toml` (`[permissions]`). The same lists a
/// Claude Code `settings.json` has under `permissions`, in the same rule
/// syntax; see `docs/permissions.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PermissionsConfig {
    /// `default`, `acceptEdits`, `plan`, `dontAsk`, `bypassPermissions` or
    /// `auto`. Unset is `default`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<PermissionMode>,
    /// Rules that let a call run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Rules that need approval.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ask: Vec<String>,
    /// Rules that refuse a call. They win over the other two lists.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

/// Default port for the local llama.cpp `llama-server`. Deliberately not 8080:
/// that is a very common dev-server/proxy port (Jupyter and friends on hosted
/// notebooks, local proxies, other web apps), and a collision there makes
/// `llama-server` fail to bind and exit during startup.
pub const DEFAULT_LLAMACPP_PORT: u16 = 11435;

/// Default base URL for the local llama.cpp `llama-server` ([`DEFAULT_LLAMACPP_PORT`]).
pub const DEFAULT_LLAMACPP_HOST: &str = "http://127.0.0.1:11435";

impl Default for Config {
    fn default() -> Self {
        Self {
            model: "qwen3.6:27b".to_string(),
            ollama_host: "http://127.0.0.1:11434".to_string(),
            llamacpp_host: DEFAULT_LLAMACPP_HOST.to_string(),
            gguf_path: None,
            mode: Mode::Genie,
            reasoning_effort: None,
            max_steps: StepBudget::UNLIMITED,
            continuous: false,
            plan_first: false,
            omakase: false,
            plan_each_cycle: false,
            rollback_failed_cycles: false,
            max_consecutive_failures: 5,
            subagent_max_depth: 3,
            retry_base_secs: 5,
            retry_max_secs: 300,
            cycle_pause_secs: 0,
            idle_backoff_secs: 60,
            idle_backoff_max_secs: 900,
            gates: Vec::new(),
            gate_max_attempts: 3,
            gate_timeout_secs: 1_800,
            completion_review: None,
            background_wake: None,
            review_model: None,
            self_check: false,
            token_profile: None,
            env_overrides: None,
            compact_threshold_bytes: 48_000,
            auto_compact: true,
            time_wrap_up_at: default_wrap_up_at(),
            time_finish_at: default_finish_at(),
            max_context_tokens: 0,
            prune_after_tokens: 0,
            providers: Vec::new(),
            active_provider: None,
            gateway: GatewayConfig::default(),
            ui: UiConfig::default(),
            web: WebConfig::default(),
            shell: ShellConfig::default(),
            checkpoints: CheckpointConfig::default(),
            fleet: FleetConfig::default(),
            update: UpdateConfig::default(),
            sync: SyncConfig::default(),
            fusion: None,
            ultra: None,
            decisions: None,
            code_mode: false,
            timing: false,
            computer: ComputerConfig::default(),
            permissions: PermissionsConfig::default(),
            run_permissions: PermissionsConfig::default(),
            run_add_dirs: Vec::new(),
        }
    }
}

pub use crate::platform::paths::use_wizard_dir;
pub use crate::platform::update::UpdateConfig;
pub use permission_mode::PermissionMode;

impl Config {
    /// `~/.wizard` — root of all Wizard state on disk. `WIZARD_HOME` (or a
    /// [`use_wizard_dir`] override) relocates it wholesale (sandboxes, CI, a
    /// second install).
    pub fn wizard_dir() -> Result<PathBuf> {
        crate::platform::paths::state_dir()
    }

    /// `~/.wizard/config.toml`
    pub fn path() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("config.toml"))
    }

    /// Whether there is a config file. Not being able to tell is an error that
    /// says why, so a state directory that is a file or locked away is not
    /// taken for a first run.
    pub fn exists() -> Result<bool> {
        let dir = Self::wizard_dir()?;
        if dir.exists() && !dir.is_dir() {
            anyhow::bail!(
                "{} is a file, and Wizard keeps its state in a directory there: \
                 move the file, or point WIZARD_HOME at a directory",
                dir.display()
            );
        }
        let path = Self::path()?;
        path.try_exists().with_context(|| {
            format!(
                "cannot read {}: check the permissions of {}, or point WIZARD_HOME \
                 at another directory",
                path.display(),
                dir.display()
            )
        })
    }

    /// `~/.wizard/mcp.toml`, MCP server declarations.
    pub fn mcp_config_path() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("mcp.toml"))
    }

    /// `~/.wizard/sessions/`, JSONL chat history.
    pub fn sessions_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("sessions"))
    }

    /// `~/.wizard/images/`, images produced during a session, one directory
    /// per session id (`crate::agent::images::ImageStore`).
    pub fn images_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("images"))
    }

    /// `~/.wizard/attachments/`, non-image files a user attached, one
    /// directory per session id. Images do not land here: they belong to the
    /// content-addressed [`images_dir`](Self::images_dir), which is the only
    /// directory the GUI will serve an image back out of.
    pub fn attachments_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("attachments"))
    }

    /// `~/.wizard/drafts/`, long code blocks the model wrote in its
    /// reasoning, one directory per session
    /// (`crate::agent::drafts::DraftStore`).
    pub fn drafts_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("drafts"))
    }

    /// `~/.wizard/tools/`, agent-authored scripted tools.
    pub fn scripted_tools_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("tools"))
    }

    /// `~/.wizard/skills/`, user/evolved skills (in addition to bundled ones).
    pub fn skills_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("skills"))
    }

    /// `~/.wizard/subagents/`, user-defined subagent definitions (TOML).
    pub fn subagents_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("subagents"))
    }

    /// `~/.wizard/src/`, source checkout for deep evolve.
    pub fn source_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("src"))
    }

    /// `~/.wizard/memory/`, persistent per-project memory
    /// (`crate::agent::memory::MemoryStore`).
    pub fn memory_dir() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("memory"))
    }

    /// `~/.wizard/evolution.jsonl`, self-extension log.
    pub fn evolution_log_path() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("evolution.jsonl"))
    }

    /// `~/.wizard/logs/`, debug traces.
    pub fn logs_dir() -> Result<PathBuf> {
        crate::platform::paths::logs_dir()
    }

    /// `~/.wizard/schedule.toml`, cron schedule entries
    /// (`crate::services::schedule`).
    pub fn schedule_path() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("schedule.toml"))
    }

    /// `~/.wizard/system_prompt.md`, optional override for the baked base
    /// personality prompt. When this file (or the path in `$WIZARD_SYSTEM_PROMPT`)
    /// exists and is non-empty, its contents replace the compiled prompt; this
    /// is the surface external harness-evolution tools mutate. Absent → baked
    /// default, so behavior is unchanged on a normal install.
    pub fn system_prompt_path() -> Result<PathBuf> {
        Ok(Self::wizard_dir()?.join("system_prompt.md"))
    }

    /// The active harness bundle directory, if any: `$WIZARD_HARNESS_DIR`
    /// (set directly or via `--harness-dir`). A bundle shadows the compiled
    /// harness defaults per component, `system_prompt.md`,
    /// `tool_descriptions/<tool>.md`, `skills/<name>/SKILL.md`,
    /// `subagents/<name>.toml`, and any missing file falls back to the
    /// default, so a partial or broken bundle degrades gracefully. This is
    /// the surface external harness-evolution tools (e.g. AHE) mutate;
    /// `wizard harness export` produces a bundle of the current defaults.
    pub fn harness_dir() -> Option<PathBuf> {
        let raw = std::env::var_os("WIZARD_HARNESS_DIR")?;
        if raw.is_empty() {
            return None;
        }
        Some(PathBuf::from(raw))
    }

    /// Create the `~/.wizard` directory tree (sessions, tools, skills, logs)
    /// if it does not exist yet. Idempotent; called on every load so a fresh
    /// install is usable without running the installer.
    pub fn ensure_dirs() -> Result<()> {
        crate::platform::paths::ensure_state_tree()
    }

    /// Load config from disk, falling back to defaults when the file is
    /// missing, then apply env overrides (`WIZARD_MODEL`,
    /// `WIZARD_OLLAMA_HOST`, `WIZARD_LLAMACPP_HOST`, `WIZARD_GGUF_PATH`).
    /// Creates the `~/.wizard` directory tree on first run.
    pub fn load() -> Result<Self> {
        Self::ensure_dirs()?;

        let path = Self::path()?;
        let mut config = if path.exists() {
            let raw = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            Self::from_toml(&raw).with_context(|| format!("parsing {}", path.display()))?
        } else {
            Self::default()
        };
        config.apply_wizard_settings_model();
        config.apply_env_remembered(|name| std::env::var(name).ok());
        if let Some(program) = config.shell.program.as_deref().filter(|p| !p.is_empty()) {
            crate::platform::shell::set_program(program);
        }

        if let Some(warning) = config.active_provider_warning() {
            tracing::warn!("{warning}");
        }

        Ok(config)
    }

    /// What to say about keys in the config file that nothing reads; see
    /// [`unknown`].
    pub fn unknown_keys() -> Vec<String> {
        Self::path()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|raw| unknown::keys::<Self>(&raw))
            .unwrap_or_default()
    }

    /// Parse a config file. Unknown keys are ignored; missing keys take the
    /// documented defaults. Ollama-era files (`model` / `ollama_host` only)
    /// parse fine but synthesize a llama.cpp provider like everything else,
    /// Ollama is opt-in via an explicit `[[providers]]` entry.
    fn from_toml(raw: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(raw)
    }

    /// Add `provider` (replacing a namesake) and make it active; returns the
    /// name now active. An account sign-in has one token store, so an entry of
    /// that kind already here is the same account under another name: it is
    /// activated as is instead of gaining a duplicate.
    pub fn adopt(&mut self, provider: ProviderConfig) -> String {
        let account = provider.kind == ProviderKind::XAI_OAUTH
            || provider.kind == ProviderKind::CHATGPT_OAUTH;
        let existing = self
            .providers
            .iter()
            .find(|p| account && p.kind == provider.kind)
            .map(|p| p.name.clone());
        let name = match existing {
            Some(name) => name,
            None => {
                let name = provider.name.clone();
                self.providers.retain(|p| p.name != name);
                self.providers.push(provider);
                name
            }
        };
        self.active_provider = Some(name.clone());
        name
    }

    /// The effective active provider. When [`providers`](Self::providers) is
    /// non-empty, returns the one named by
    /// [`active_provider`](Self::active_provider) (or the first if unset or
    /// unknown). Otherwise synthesizes a local llama.cpp provider from
    /// `model` / `llamacpp_host` / `gguf_path`.
    pub fn active(&self) -> ProviderConfig {
        if !self.providers.is_empty() {
            let chosen = self
                .active_provider
                .as_ref()
                .and_then(|name| self.providers.iter().find(|p| &p.name == name))
                .or_else(|| self.providers.first());
            if let Some(provider) = chosen {
                return provider.clone();
            }
        }
        ProviderConfig {
            name: "local".to_string(),
            kind: ProviderKind::LLAMACPP,
            base_url: self.llamacpp_host.clone(),
            model: self.model.clone(),
            api_key_env: None,
            gguf_path: self.gguf_path.clone(),
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        }
    }

    /// Index of the provider [`active`](Self::active) would return, if it is a
    /// configured row rather than the synthesized local fallback.
    pub(crate) fn active_index(&self) -> Option<usize> {
        if self.providers.is_empty() {
            return None;
        }
        self.active_provider
            .as_ref()
            .and_then(|name| self.providers.iter().position(|p| &p.name == name))
            .or(Some(0))
    }

    /// Write `model` onto the active provider, pin it, and mirror the legacy
    /// top-level field. The caller saves.
    pub fn pin_active_model(&mut self, model: &str) {
        if let Some(idx) = self.active_index() {
            self.providers[idx].model = model.to_string();
            self.providers[idx].model_pinned = Some(true);
        }
        self.model = model.to_string();
    }

    /// Point an unpinned xAI provider at a resolved flagship. Returns whether
    /// the stored model or pin changed.
    pub fn adopt_unpinned_flagship(&mut self, model: &str) -> bool {
        let Some(idx) = self.active_index() else {
            return false;
        };
        let provider = &mut self.providers[idx];
        if !provider.follows_newest_grok() {
            return false;
        }
        let changed = provider.model != model || provider.model_pinned != Some(false);
        provider.model = model.to_string();
        provider.model_pinned = Some(false);
        if self.model != model {
            self.model = model.to_string();
        }
        changed
    }

    /// `Some(name)` when [`active_provider`](Self::active_provider) names no
    /// configured provider (typo, or the provider was removed), in that case
    /// [`active`](Self::active) silently falls back to the first provider (or
    /// the synthesized local one). `None` when the selection resolves or no
    /// provider is named. Surfaced as a warning on load and by `wizard doctor`.
    pub fn active_provider_mismatch(&self) -> Option<String> {
        let name = self.active_provider.as_ref()?;
        if self.providers.iter().any(|p| &p.name == name) {
            None
        } else {
            Some(name.clone())
        }
    }

    /// What to tell the user about an [`active_provider`](Self::active_provider)
    /// that names nobody, `None` when it resolves.
    pub fn active_provider_warning(&self) -> Option<String> {
        let name = self.active_provider_mismatch()?;
        let known: Vec<&str> = self.providers.iter().map(|p| p.name.as_str()).collect();
        let known = match known.is_empty() {
            true => "none are configured".to_string(),
            false => format!("there are: {}", known.join(", ")),
        };
        Some(format!(
            "active_provider \"{name}\" is not a provider in config.toml, using \"{}\" ({known})",
            self.active().name
        ))
    }

    /// The effective fusion config: the explicit `[fusion]` block if set,
    /// otherwise a default derived from `providers` (panel = first two, the
    /// first as synthesizer). `None` when no providers are configured.
    pub fn effective_fusion(&self) -> Option<FusionConfig> {
        if let Some(fusion) = &self.fusion {
            return Some(fusion.clone());
        }
        if self.providers.is_empty() {
            return None;
        }
        let panel: Vec<String> = self
            .providers
            .iter()
            .take(2)
            .map(|p| p.name.clone())
            .collect();
        let synthesizer = panel[0].clone();
        Some(FusionConfig {
            panel,
            synthesizer,
            rounds: default_fusion_rounds(),
        })
    }

    /// The effective ultra config: the explicit `[ultra]` block if set,
    /// otherwise the defaults. Never `None`, unlike
    /// [`effective_fusion`](Self::effective_fusion), ultra resolves no provider
    /// names, it just reuses the active one, so there is nothing to derive and
    /// nothing to fail on.
    pub fn effective_ultra(&self) -> UltraConfig {
        self.ultra.clone().unwrap_or_default()
    }

    /// Apply environment-variable overrides on top of file/default config.
    /// Empty values are ignored.
    /// [`apply_env_from`](Self::apply_env_from), keeping what it replaced so
    /// that [`save`](Self::save) does not write the environment into the file.
    fn apply_env_remembered(&mut self, lookup: impl Fn(&str) -> Option<String>) {
        let file = self.clone();
        self.apply_env_from(lookup);
        self.env_overrides = Some(Box::new((file, self.clone())));
    }

    /// The config to write: a value the environment supplied goes back to what
    /// the file said, unless it has been changed since.
    fn without_env(&self) -> Self {
        let mut out = self.clone();
        let Some((file, env)) = out.env_overrides.take().map(|pair| *pair) else {
            return out;
        };
        macro_rules! restore {
            ($($field:ident),*) => {$(
                if out.$field == env.$field {
                    out.$field = file.$field.clone();
                }
            )*};
        }
        restore!(model, ollama_host, llamacpp_host, gguf_path, code_mode);
        for provider in &mut out.providers {
            let named = |list: &[ProviderConfig]| {
                list.iter()
                    .find(|p| p.name == provider.name)
                    .map(|p| (p.model.clone(), p.gguf_path.clone()))
            };
            if let (Some(before), Some(after)) = (named(&file.providers), named(&env.providers)) {
                if provider.model == after.0 {
                    provider.model = before.0;
                }
                if provider.gguf_path == after.1 {
                    provider.gguf_path = before.1;
                }
            }
        }
        out
    }

    /// Testable core of `apply_env`: `lookup` supplies the value of an
    /// environment variable, or `None` when unset.
    ///
    /// `WIZARD_MODEL` overrides the legacy `model` field and, when providers
    /// are explicitly configured, the active provider's model too;
    /// `WIZARD_OLLAMA_HOST` overrides `ollama_host` (used by explicitly
    /// configured Ollama providers); `WIZARD_LLAMACPP_HOST` overrides
    /// `llamacpp_host`; `WIZARD_GGUF_PATH` overrides `gguf_path` and, when
    /// the active provider is llamacpp, its `gguf_path` too;
    /// `WIZARD_CODE_MODE` turns `run_code` on or off for one process.
    fn apply_env_from(&mut self, lookup: impl Fn(&str) -> Option<String>) {
        if let Some(model) = lookup("WIZARD_MODEL")
            && !model.trim().is_empty()
        {
            let model = model.trim().to_string();
            self.model = model.clone();
            if let Some(index) = self.active_index() {
                self.providers[index].model = model;
            }
        }
        if let Some(host) = lookup("WIZARD_OLLAMA_HOST") {
            let host = host.trim().trim_end_matches('/');
            if !host.is_empty() {
                self.ollama_host = host.to_string();
            }
        }
        if let Some(host) = lookup("WIZARD_LLAMACPP_HOST") {
            let host = host.trim().trim_end_matches('/');
            if !host.is_empty() {
                self.llamacpp_host = host.to_string();
            }
        }
        if let Some(raw) = lookup("WIZARD_CODE_MODE") {
            // Both directions, and an unrecognised value changes nothing: an
            // exported `WIZARD_CODE_MODE=maybe` must not silently arm a
            // model-authored interpreter, and must not silently disarm one the
            // user configured on either.
            match raw.trim() {
                "1" | "true" | "yes" => self.code_mode = true,
                "0" | "false" | "no" => self.code_mode = false,
                _ => {}
            }
        }
        if let Some(path) = lookup("WIZARD_GGUF_PATH") {
            let path = path.trim();
            if !path.is_empty() {
                self.gguf_path = Some(path.to_string());
                if let Some(index) = self.active_index()
                    && self.providers[index].kind == ProviderKind::LLAMACPP
                {
                    self.providers[index].gguf_path = Some(path.to_string());
                }
            }
        }
    }

    /// Persist config to `~/.wizard/config.toml`, creating the directory if
    /// needed. A file already there is edited, not rewritten: see [`edit`].
    ///
    /// Through the scratch-file-and-rename primitive, not `fs::write`, which
    /// truncates the target and then fills it. That window is short but this
    /// runs constantly, `/settings`, `/mode`, `/vim`, every provider change,
    /// every onboarding step, and what it truncates is the file wizard needs
    /// to start. A crash, a full disk or a `kill -9` inside it left a
    /// config.toml that does not parse, and the next launch refused to run
    /// until the user found and deleted it by hand. A rename is atomic, so a
    /// reader sees the whole old file or the whole new one.
    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        // the file itself when it is a link, so the link stays one
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let new = self.without_env();
        let raw = match std::fs::read_to_string(&path) {
            Ok(old) => {
                let raw = edit::merged(&old, &new)?;
                if raw == old {
                    return Ok(());
                }
                raw
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                toml::to_string_pretty(&new).context("serializing config")?
            }
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        crate::platform::secrets::write_atomic(&path, raw.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
        crate::ext::hooks::broadcast_detached(
            crate::ext::hooks::event::HookEvent::ConfigChange,
            Some("user_settings".to_string()),
            serde_json::json!({ "source": "user_settings", "file_path": path }),
        );
        Ok(())
    }

    /// The `[plugins]` table as it is on disk now, as JSON: a map from plugin
    /// name to that plugin's slice, which `ctx:config()` hands back. Empty when
    /// there is no config file, it does not parse, or it has no `[plugins]`.
    pub fn plugins_on_disk() -> serde_json::Value {
        let raw = Self::path()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        Self::plugins_table(&raw)
    }

    fn plugins_table(raw: &str) -> serde_json::Value {
        #[derive(Deserialize)]
        struct OnlyPlugins {
            #[serde(default)]
            plugins: toml::Table,
        }
        toml::from_str::<OnlyPlugins>(raw)
            .ok()
            .and_then(|only| serde_json::to_value(only.plugins).ok())
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()))
    }

    /// The `[computer]` table as it is on disk now, or `None` when there is no
    /// config file or it does not parse.
    ///
    /// `wizard computer setup` runs in its own process and writes the file,
    /// so a session that loaded its config before that asks here on `/reload`
    /// (and the ACP server on every new session) instead of needing a restart
    /// to see the tool it was just told to set up.
    pub fn computer_on_disk() -> Option<ComputerConfig> {
        #[derive(Deserialize)]
        struct OnlyComputer {
            #[serde(default)]
            computer: ComputerConfig,
        }
        let raw = std::fs::read_to_string(Self::path().ok()?).ok()?;
        toml::from_str::<OnlyComputer>(&raw)
            .ok()
            .map(|only| only.computer)
    }

    /// The `kind` of every `[[providers]]` row on disk now, empty when there
    /// is no config file or it does not parse.
    ///
    /// `/usage` asks it which subscriptions to report, and `wizard usage
    /// --subscriptions` runs in its own process beside a live session, so
    /// neither can go through [`load`](Self::load): that applies env
    /// overrides and makes directories for a session this is not.
    pub fn provider_kinds_on_disk() -> Vec<ProviderKind> {
        #[derive(Deserialize)]
        struct OnlyProviders {
            #[serde(default)]
            providers: Vec<OnlyKind>,
        }
        #[derive(Deserialize)]
        struct OnlyKind {
            kind: ProviderKind,
        }
        let Some(raw) = Self::path()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
        else {
            return Vec::new();
        };
        toml::from_str::<OnlyProviders>(&raw)
            .map(|only| only.providers.into_iter().map(|row| row.kind).collect())
            .unwrap_or_default()
    }
}

/// Split a `--allowedTools` value on commas and spaces that sit outside
/// parentheses, so `"Bash(git diff:*),Read"` and `Bash(git diff:*) Read`
/// both give two rules.
pub fn split_rules(text: &str) -> Vec<String> {
    let mut rules = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' | ' ' if depth == 0 => {
                if !current.is_empty() {
                    rules.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        rules.push(current);
    }
    rules
}

#[cfg(test)]
mod tests;

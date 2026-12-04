//! Environment variables the claude flags publish, and the separator the
//! list-valued ones use. Lives here so the settings and env loaders below the
//! flags can name them.

pub const APPEND_SYSTEM_PROMPT: &str = "WIZARD_APPEND_SYSTEM_PROMPT";
pub const SYSTEM_PROMPT_FILE: &str = "WIZARD_SYSTEM_PROMPT";
pub const BARE: &str = "WIZARD_BARE";
pub const SAFE_MODE: &str = "WIZARD_SAFE_MODE";
pub const NO_SLASH_COMMANDS: &str = "WIZARD_NO_SLASH_COMMANDS";
pub const PLUGIN_DIRS: &str = "WIZARD_PLUGIN_DIRS";
pub const MCP_CONFIG: &str = "WIZARD_MCP_CONFIG";
pub const STRICT_MCP: &str = "WIZARD_STRICT_MCP_CONFIG";
pub const EXTRA_AGENTS: &str = "WIZARD_EXTRA_AGENTS";
/// The file `--settings` names, or a private copy of its JSON text.
pub const SETTINGS_FILE: &str = "WIZARD_SETTINGS_FILE";
/// Set by `--no-session-persistence`.
pub const EPHEMERAL_SESSION: &str = "WIZARD_EPHEMERAL_SESSION";
/// The setting sources `--setting-sources` keeps, comma separated.
pub const SETTING_SOURCES: &str = "WIZARD_SETTING_SOURCES";
/// The beta names `--betas` lists, for the `anthropic-beta` header.
pub const BETAS: &str = "WIZARD_BETAS";
/// The MCP tool `--permission-prompt-tool` names.
pub const PERMISSION_PROMPT_TOOL: &str = "WIZARD_PERMISSION_PROMPT_TOOL";
/// The built-in tools `--tools` leaves available, one per [`SEP`]. Set but
/// empty means none.
pub const TOOLS: &str = "WIZARD_TOOLS";

/// Separator between values in the list-valued variables. A control
/// character, because JSON strings and paths can hold anything else.
pub const SEP: char = '\u{1f}';

//! Claude Code compatibility: its command-line [`flags`] and [`subcommands`],
//! the `.claude/` [`dir`], settings, keybindings and statusline, its session
//! transcripts ([`session`], [`resume`], [`import`]), the stream-json shapes
//! its headless mode prints ([`stream`]), and local [`artifact`]s.

pub mod artifact;
pub mod dir;
pub mod flags;
pub mod import;
pub mod key_helper;
pub mod keybindings;
pub mod policy;
pub mod resume;
pub mod session;
pub mod session_flags;
pub mod settings;
pub mod settings_problems;
pub mod statusline;
pub mod stream;
pub mod subcommands;
pub mod trust;

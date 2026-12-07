//! Every model backend Wizard ships, one module each. A config file names one
//! by its `kind`; [`crate::llm::registry`] resolves the name.

pub mod anthropic;
pub mod chatgpt;
pub mod claude_code;
pub mod cloudflare;
pub mod cursor;
pub mod llamacpp;
pub mod ollama;
pub mod openai;
pub mod tool_bridge;
pub mod xai;

/// Kill the model processes kept idle between the steps of a conversation
/// (`claude`, `cursor-agent`). Called when a conversation or the whole run
/// ends: otherwise only their idle limit would.
pub fn close_idle_children() {
    claude_code::close_idle();
    cursor::close_idle();
}

/// A run with no person between its turns: subprocess providers may cache
/// for minutes instead of hours (see `claude_code::prefer_short_cache`).
pub fn unattended() {
    claude_code::prefer_short_cache();
}

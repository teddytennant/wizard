//! Every model backend Wizard ships, one module each. A config file names one
//! by its `kind`; [`crate::llm::registry`] resolves the name.

#[cfg(feature = "provider-anthropic")]
pub mod anthropic;
#[cfg(feature = "provider-chatgpt")]
pub mod chatgpt;
#[cfg(feature = "provider-claude-code")]
pub mod claude_code;
#[cfg(feature = "provider-cloudflare")]
pub mod cloudflare;
#[cfg(feature = "provider-cursor")]
pub mod cursor;
#[cfg(feature = "provider-llamacpp")]
pub mod llamacpp;
#[cfg(feature = "provider-ollama")]
pub mod ollama;
#[cfg(feature = "provider-openai")]
pub mod openai;
#[cfg(any(feature = "provider-claude-code", feature = "provider-cursor"))]
pub mod tool_bridge;
#[cfg(feature = "provider-xai")]
pub mod xai;

/// Kill the model processes kept idle between the steps of a conversation
/// (`claude`, `cursor-agent`). Called when a conversation or the whole run
/// ends: otherwise only their idle limit would.
pub fn close_idle_children() {
    #[cfg(feature = "provider-claude-code")]
    claude_code::close_idle();
    #[cfg(feature = "provider-cursor")]
    cursor::close_idle();
}

/// A run with no person between its turns: subprocess providers may cache
/// for minutes instead of hours (see `claude_code::prefer_short_cache`).
pub fn unattended() {
    #[cfg(feature = "provider-claude-code")]
    claude_code::prefer_short_cache();
}

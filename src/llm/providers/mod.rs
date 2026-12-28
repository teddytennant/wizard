//! Every model backend Wizard ships, one module each. A config file names one
//! by its `kind`; [`crate::llm::registry`] resolves the name.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::platform::process::DieWithParentExt;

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

/// Whether the model processes started here must die with this one.
static TIED: AtomicBool = AtomicBool::new(false);

/// A run that keeps up to `count` conversations going side by side and may be
/// killed by its parent: keep a process for each, and let none outlive it,
/// `kill -9` included (Linux). Only for a process whose model calls all start
/// on threads that live as long as it does.
pub fn side_by_side(count: usize) {
    claude_code::keep_up_to(count);
    cursor::keep_up_to(count);
    TIED.store(true, Ordering::Relaxed);
}

/// Apply [`side_by_side`]'s promise to a model process about to start.
pub(crate) fn tie(command: &mut tokio::process::Command) {
    if TIED.load(Ordering::Relaxed) {
        command.die_with_parent(9);
    }
}

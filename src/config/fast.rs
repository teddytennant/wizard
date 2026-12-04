//! Fast mode: the Anthropic provider's higher-speed tier, switched with
//! `/fast`, `fastMode` in settings or `CLAUDE_CODE_DISABLE_FAST_MODE`.
//!
//! The switch is process-wide because `/fast` flips it mid-session and the
//! provider reads it on every request. No other provider has a speed tier, so
//! on those the switch is stored and does nothing.

use std::sync::atomic::{AtomicBool, Ordering};

static FAST: AtomicBool = AtomicBool::new(false);

/// The beta header value that turns the tier on.
pub const BETA: &str = "fast-mode-2026-02-01";

pub fn enabled() -> bool {
    FAST.load(Ordering::Relaxed)
}

pub fn set(on: bool) {
    FAST.store(on, Ordering::Relaxed);
}

/// Whether a session starts with the tier on: `fastMode` turns it on unless
/// `fastModePerSessionOptIn` says each session starts off, or
/// `CLAUDE_CODE_DISABLE_FAST_MODE` forbids it.
pub fn starts_on(fast_mode: Option<bool>, per_session_opt_in: bool, disabled: bool) -> bool {
    fast_mode == Some(true) && !per_session_opt_in && !disabled
}

/// Whether a model has the tier. Only Opus does.
pub fn applies_to(model: &str) -> bool {
    model.to_ascii_lowercase().contains("opus")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_opus_has_the_tier() {
        assert!(applies_to("claude-opus-4-6"));
        assert!(!applies_to("claude-sonnet-4-5"));
    }

    #[test]
    fn settings_and_the_environment_decide_the_starting_state() {
        assert!(starts_on(Some(true), false, false));
        assert!(
            !starts_on(Some(true), true, false),
            "per-session opt-in starts off"
        );
        assert!(!starts_on(Some(true), false, true));
        assert!(!starts_on(None, false, false));
    }
}

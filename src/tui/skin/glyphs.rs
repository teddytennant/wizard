//! The glyph a spinner rests on when nothing may move.
//!
//! The core set is what a stock terminal draws. A few emulators get a richer
//! one without anyone setting a variable, and `WIZARD_GLYPHS=ascii` drops to
//! ASCII when even the core set is more than the terminal will show. Codex
//! and Grok keep their other glyphs in their own chrome tables.

/// Which glyph table is in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Set {
    /// `◆`, the default.
    Core,
    /// `✦`, kitty, Ghostty, WezTerm, iTerm2.
    Rich,
    /// `*`, `WIZARD_GLYPHS=ascii`.
    Ascii,
}

/// The set to draw with right now.
pub fn set() -> Set {
    if let Ok(value) = std::env::var("WIZARD_GLYPHS") {
        return match value.trim().to_ascii_lowercase().as_str() {
            "ascii" => Set::Ascii,
            "rich" => Set::Rich,
            "core" | "default" => Set::Core,
            _ => Set::Core,
        };
    }
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    let term = std::env::var("TERM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let rich = matches!(
        program.as_str(),
        "kitty" | "WezTerm" | "iTerm.app" | "ghostty"
    ) || term.contains("ghostty");
    if rich { Set::Rich } else { Set::Core }
}

/// A spinner that does not move (`WIZARD_REDUCED_MOTION`).
pub fn still() -> char {
    match set() {
        Set::Ascii => '*',
        Set::Rich => '✦',
        Set::Core => '◆',
    }
}

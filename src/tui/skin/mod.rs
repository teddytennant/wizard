//! Which look Wizard starts in.
//!
//! `wizard` is the default and starts its own TUI; `codex`, `grok`, `opencode`, `pi` and
//! `claude` are the other looks. Each is a `wizard-ui-*` binary next to this one, which
//! `wizard` starts and `/ui` switches to. This process draws only codex's frame itself,
//! when its binary is missing or cannot start, so that frame is a set of constants below
//! rather than a table to look up.
//!
//! A look changes how Wizard looks, never what it is: the agent, the session store and
//! `wizard acp` are the same under every one. Colors come from [`crate::tui::theme`];
//! [`PALETTE`] is the theme the codex frame falls back to when the user chose none.
//!
//! Resolution order, highest first: `[ui] skin` in `config.toml`
//! ([`crate::config::UiConfig::skin`]), then `WIZARD_SKIN`, then [`DEFAULT_SKIN`].
//! See [`resolve_name`].

use anyhow::{Result, bail};

use crate::tui::theme::Token;

pub mod blend;
pub mod glyphs;
pub mod handoff;
pub mod launch;
pub mod layout;
pub mod motion;

pub use blend::Tint;
pub use layout::{BlockKind, BlockStyle, Marker};

/// Columns a skin that hangs its prompt in the margin reserves for it, and the
/// indent everything aligned to that prompt uses, Codex's `LIVE_PREFIX_COLS`.
pub const LIVE_PREFIX_COLS: usize = 2;

/// Skin used when nothing else is chosen.
pub const DEFAULT_SKIN: &str = "wizard";

/// Environment variable naming the skin, below `[ui] skin` in `config.toml`
/// ([`crate::config::UiConfig::skin`]) and above [`DEFAULT_SKIN`].
pub const ENV_SKIN: &str = "WIZARD_SKIN";

// ---------------------------------------------------------------------------
// The skins
// ---------------------------------------------------------------------------

/// Which agent's terminal chrome the TUI wears.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Skin {
    /// Wizard's own look (default).
    #[default]
    Wizard,
    /// Codex's layout, as a full UI.
    Codex,
    /// Grok Build's layout, as a full UI.
    Grok,
    /// OpenCode's layout, as a full UI.
    Opencode,
    /// Pi's layout, as a full UI.
    Pi,
    /// Claude Code's layout, as a full UI.
    Claude,
}

impl Skin {
    /// Every skin, in the order pickers and listings show them.
    pub const ALL: [Skin; 6] = [
        Skin::Wizard,
        Skin::Codex,
        Skin::Grok,
        Skin::Opencode,
        Skin::Pi,
        Skin::Claude,
    ];

    /// The key written to `[ui] skin` and accepted by `/ui <name>`.
    pub fn key(self) -> &'static str {
        match self {
            Skin::Wizard => "wizard",
            Skin::Codex => "codex",
            Skin::Grok => "grok",
            Skin::Opencode => "opencode",
            Skin::Pi => "pi",
            Skin::Claude => "claude",
        }
    }

    /// One line for `/ui` and the onboarding picker.
    pub fn description(self) -> &'static str {
        match self {
            Skin::Wizard => "wizard's own TUI (default)",
            Skin::Codex => "the codex layout: >_ banner, › prompts, a bare composer",
            Skin::Grok => "the grok layout, as its own UI (restarts into it)",
            Skin::Opencode => "the opencode layout, as its own UI (restarts into it)",
            Skin::Pi => "the pi layout, as its own UI (restarts into it)",
            Skin::Claude => "the claude code layout, as its own UI (restarts into it)",
        }
    }

    /// Binary that replaces this process for the look. Codex is also drawn here, so `/ui`
    /// and startup only exec it when it is installed.
    pub fn companion_bin(self) -> &'static str {
        match self {
            Skin::Wizard => "wizard-tui",
            Skin::Codex => "wizard-ui-codex",
            Skin::Grok => "wizard-ui-grok",
            Skin::Opencode => "wizard-ui-opencode",
            Skin::Pi => "wizard-ui-pi",
            Skin::Claude => "wizard-ui-claude",
        }
    }

    /// True when this process can draw the look without starting its binary.
    pub fn in_process(self) -> bool {
        self == Skin::Codex
    }

    /// Parse a skin name. Generous about spelling because the names people
    /// reach for are the product names, not the keys: "grok" and "grok build"
    /// are the same request, and so are "codex" and "openai codex".
    pub fn from_key(key: &str) -> Option<Skin> {
        let key = key.trim().to_ascii_lowercase();
        match key.replace([' ', '_'], "-").as_str() {
            // `rune` and `runew` are what the look was called before it was just Wizard's TUI
            "wizard" | "wizard-tui" | "tui" | "rune" | "runew" | "inline" | "default" | "house" => {
                Some(Skin::Wizard)
            }
            "codex" | "openai" | "openai-codex" => Some(Skin::Codex),
            "grok" | "grok-build" | "grokbuild" | "xai" => Some(Skin::Grok),
            "opencode" | "open-code" | "openw" => Some(Skin::Opencode),
            // a look that was removed: the config still loads and opens the Wizard TUI
            "jcode" | "j-code" | "jcodew" => Some(Skin::Wizard),
            "pi" | "piw" => Some(Skin::Pi),
            "claude" | "claude-code" | "claudecode" | "claudew" => Some(Skin::Claude),
            _ => None,
        }
    }
}

/// The look a saved name asked for, if it is one that was removed (`jcode`).
/// [`Skin::from_key`] opens the Wizard TUI for it, and this is what says so.
pub fn retired(name: &str) -> Option<&'static str> {
    match name
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '_'], "-")
        .as_str()
    {
        "jcode" | "j-code" | "jcodew" => Some("jcode"),
        _ => None,
    }
}

/// What a `/ui <skin>` that leaves this process asks first when a reply is being written
/// (`replying`) or work is running in the background, which the switch ends. `None` when
/// nothing is.
pub fn switch_warning(
    skin: Skin,
    replying: bool,
    commands: usize,
    subagents: usize,
) -> Option<String> {
    let key = skin.key();
    let stops = "stops the reply in progress";
    let named = |count: usize, noun: &str| match count {
        1 => format!("the background {noun}"),
        n => format!("the {n} background {noun}s"),
    };
    let what = match (commands, subagents) {
        (0, 0) if replying => {
            return Some(format!(
                "switching to {key} {stops}. /ui {key} again to switch."
            ));
        }
        (0, 0) => return None,
        (c, 0) => named(c, "command"),
        (0, s) => named(s, "subagent"),
        (c, s) => format!("{} and {}", named(c, "command"), named(s, "subagent")),
    };
    let running = if commands + subagents == 1 {
        "is"
    } else {
        "are"
    };
    let stops = match replying {
        true => format!("{stops} and "),
        false => String::new(),
    };
    Some(format!(
        "switching to {key} {stops}kills {what} that {running} still running. /ui {key} again to switch."
    ))
}

/// What bare `/ui` answers: every look, with `active` marked.
pub fn listing(active: Skin) -> String {
    let mut text = format!("ui: {} — {}\n", active.key(), active.description());
    for candidate in Skin::ALL {
        let marker = if candidate == active { "●" } else { "·" };
        text.push_str(&format!(
            "  {marker} {}  {}\n",
            candidate.key(),
            candidate.description()
        ));
    }
    text.push_str("switch with /ui <name>. a full look restarts into that UI");
    text
}

// ---------------------------------------------------------------------------
// Codex's frame
// ---------------------------------------------------------------------------

/// The theme the frame falls back to when the user chose none.
pub const PALETTE: &str = "codex";

/// Spinner frames for a running tool and a busy status line.
pub const SPINNER: &[char] = &['·', '✢', '✳', '∗', '✳', '✢'];

/// What a tool card shows once it has finished, cleanly or not.
pub const TOOL_MARK: &str = "•";

/// The arm a tool's output hangs off: the first row's prefix, then every row below
/// it. Both must be the same display width, or the body goes ragged.
pub const TOOL_OUTPUT: (&str, &str) = ("  └ ", "    ");

/// `›` for the user, `•` for everything the agent says, no marker on tool cards. The
/// user's message is the one block with a slab and a margin; `pad_y: 1` is the blank
/// styled row above and below that turns the tint into a panel. `"› ".bold().dim()`
/// upstream puts both modifiers on one span, hence the faint token and bold.
const USER: BlockStyle = BlockStyle {
    pad_y: 1,
    pad_right: 1,
    tint: Some(Tint::Raised),
    ..BlockStyle::plain(Marker::hanging("› ", Token::Faint, true))
};
const BULLET: BlockStyle = BlockStyle::plain(Marker::hanging("• ", Token::Faint, false));
const BARE: BlockStyle = BlockStyle::plain(Marker::none());

/// How one kind of transcript block occupies the screen.
pub fn block(kind: BlockKind) -> &'static BlockStyle {
    match kind {
        BlockKind::User => &USER,
        BlockKind::Assistant | BlockKind::Thinking | BlockKind::Notice => &BULLET,
        BlockKind::Tool => &BARE,
    }
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// Every skin key, for listings and error messages.
pub fn available() -> Vec<&'static str> {
    Skin::ALL.iter().map(|skin| skin.key()).collect()
}

/// Resolution order: `[ui] skin` from `config.toml`
/// ([`crate::config::UiConfig::skin`]), then `WIZARD_SKIN`, then
/// [`DEFAULT_SKIN`]. Blank values at either level are treated as absent, so
/// neither `WIZARD_SKIN=` nor a `skin = ""` someone cleared selects a skin
/// called "": both fall through, which is what blanking a setting means.
///
/// An *unknown* name is not the same as a blank one and does not fall through
/// here, `init` loads it, fails, and reports the typo, because silently
/// running the default is how a misspelled setting goes unnoticed for weeks.
pub fn resolve_name(config: Option<&str>, env: Option<&str>) -> String {
    let pick = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    pick(config)
        .or_else(|| pick(env))
        .unwrap_or_else(|| DEFAULT_SKIN.to_string())
}

/// Load a skin by name.
fn load(name: &str) -> Result<Skin> {
    match Skin::from_key(name) {
        Some(skin) => Ok(skin),
        None => bail!(
            "unknown ui '{name}' (available: {})",
            available().join(", ")
        ),
    }
}

/// A warning for the user when the configured skin name does not exist. The default
/// runs in that case, because a typo in a config file must not cost anyone their TUI.
pub fn warning(config_choice: Option<&str>) -> Option<String> {
    let env = std::env::var(ENV_SKIN).ok();
    unknown(&resolve_name(config_choice, env.as_deref()))
}

fn unknown(name: &str) -> Option<String> {
    load(name)
        .err()
        .map(|err| format!("ui: {err:#}; using {DEFAULT_SKIN}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_skin_round_trips_through_its_key() {
        for skin in Skin::ALL {
            assert_eq!(Skin::from_key(skin.key()), Some(skin), "{}", skin.key());
        }
    }

    #[test]
    fn product_names_and_spellings_resolve() {
        for (spelling, expected) in [
            ("OpenAI Codex", Skin::Codex),
            ("grok build", Skin::Grok),
            ("grok_build", Skin::Grok),
            ("OpenCode", Skin::Opencode),
            ("open-code", Skin::Opencode),
            ("Claude Code", Skin::Claude),
            ("default", Skin::Wizard),
            ("wizard", Skin::Wizard),
            ("rune", Skin::Wizard),
            ("runew", Skin::Wizard),
        ] {
            assert_eq!(Skin::from_key(spelling), Some(expected), "{spelling}");
        }
        assert_eq!(Skin::from_key("gemini"), None);
    }

    #[test]
    fn a_config_saying_rune_still_opens_the_wizard_tui() {
        let cfg: crate::config::UiConfig = toml::from_str("skin = \"rune\"").expect("parses");
        let name = resolve_name(cfg.skin.as_deref(), None);
        assert_eq!(Skin::from_key(&name), Some(Skin::Wizard));
        assert_eq!(retired(&name), None);
        assert_eq!(unknown(&name), None);
        assert_eq!(Skin::Wizard.key(), "wizard");
    }

    #[test]
    fn a_config_naming_a_removed_look_still_loads_and_opens_the_wizard_tui() {
        for gone in ["jcode", "JCode", "j-code"] {
            let cfg: crate::config::UiConfig =
                toml::from_str(&format!("skin = \"{gone}\"")).expect("old config parses");
            let name = resolve_name(cfg.skin.as_deref(), None);
            assert_eq!(Skin::from_key(&name), Some(Skin::Wizard), "{gone}");
            assert!(retired(&name).is_some(), "{gone} is announced");
        }
        for kept in ["grok", "opencode", "OpenCode", "codex"] {
            assert_eq!(retired(kept), None, "{kept}");
        }
    }

    #[test]
    fn resolution_order_is_config_then_env_then_default() {
        assert_eq!(resolve_name(Some("codex"), Some("grok")), "codex");
        assert_eq!(resolve_name(None, Some("grok")), "grok");
        assert_eq!(resolve_name(None, None), DEFAULT_SKIN);
        // Blank at either level means "unset", not a skin named "".
        assert_eq!(resolve_name(Some("  "), Some("grok")), "grok");
        assert_eq!(resolve_name(Some(""), None), DEFAULT_SKIN);
        assert_eq!(resolve_name(None, Some("")), DEFAULT_SKIN);
    }

    #[test]
    fn an_unknown_name_warns_and_falls_back_rather_than_failing() {
        let warning = unknown("emacs").expect("a typo must be reported");
        assert!(warning.contains("emacs"), "{warning}");
        assert!(warning.contains(DEFAULT_SKIN), "{warning}");
    }

    #[test]
    fn every_markers_two_rows_are_the_same_width() {
        // A marker whose head and continuation disagree makes the block go
        // ragged at every wrap, which is the failure the whole wrap-then-
        // decorate order exists to avoid.
        use unicode_width::UnicodeWidthStr;
        for kind in [
            BlockKind::User,
            BlockKind::Assistant,
            BlockKind::Thinking,
            BlockKind::Tool,
            BlockKind::Notice,
        ] {
            let marker = block(kind).marker;
            assert_eq!(marker.head.width(), marker.rest.width(), "{kind:?}");
        }
        assert_eq!(TOOL_OUTPUT.0.width(), TOOL_OUTPUT.1.width());
    }

    #[test]
    fn only_codex_is_drawn_in_process() {
        for skin in Skin::ALL {
            assert_eq!(skin.in_process(), skin == Skin::Codex, "{}", skin.key());
        }
    }

    #[test]
    fn the_palette_loads() {
        assert!(crate::tui::theme::load(PALETTE).is_ok());
    }
}

//! How strictly tool calls are checked; the agent's permission rules are in
//! `agent::permissions`.

use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// How strictly tool calls are checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PermissionMode {
    /// Wizard's usual behavior: calls no rule objects to run.
    #[default]
    #[serde(rename = "default")]
    Default,
    /// File edits run; other side effects need an allow rule.
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    /// Read-only tools only.
    #[serde(rename = "plan")]
    Plan,
    /// Only read-only tools and calls an allow rule names; nothing is asked.
    #[serde(rename = "dontAsk")]
    DontAsk,
    /// Nothing is checked except deny and ask rules.
    #[serde(rename = "bypassPermissions")]
    BypassPermissions,
    /// Every call `default` would ask about is judged by a short model call
    /// instead (see `agent::permissions::judge`); a judge that cannot answer asks.
    #[serde(rename = "auto")]
    Auto,
}

impl PermissionMode {
    /// The spelling Claude Code uses in `settings.json` and hook payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionMode::Default => "default",
            PermissionMode::AcceptEdits => "acceptEdits",
            PermissionMode::Plan => "plan",
            PermissionMode::DontAsk => "dontAsk",
            PermissionMode::BypassPermissions => "bypassPermissions",
            PermissionMode::Auto => "auto",
        }
    }
}

impl FromStr for PermissionMode {
    type Err = String;

    /// Accepts `acceptEdits`, `accept-edits` and `accept_edits` alike.
    fn from_str(text: &str) -> Result<Self, String> {
        let key: String = text
            .chars()
            .filter(|c| !matches!(c, '-' | '_'))
            .collect::<String>()
            .to_ascii_lowercase();
        Ok(match key.as_str() {
            "default" | "manual" => PermissionMode::Default,
            "acceptedits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            "dontask" => PermissionMode::DontAsk,
            "bypasspermissions" | "bypass" => PermissionMode::BypassPermissions,
            "auto" => PermissionMode::Auto,
            _ => {
                return Err(format!(
                    "unknown permission mode `{text}` (default, acceptEdits, plan, dontAsk, bypassPermissions, auto)"
                ));
            }
        })
    }
}

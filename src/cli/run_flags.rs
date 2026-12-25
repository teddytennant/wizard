//! The command line of the `wizard` that started a look. A look is another
//! process and so is its `wizard acp`, which would otherwise learn nothing of
//! the flags. The launcher hands the whole line down in [`ENV`]; `wizard acp`
//! parses it with the same [`Cli`] and applies it as an in-process run does.

use std::ffi::OsString;
use std::sync::OnceLock;

use clap::Parser;
use serde::{Deserialize, Serialize};

use super::Cli;
use crate::agent::permissions::PermissionMode;

pub const ENV: &str = "WIZARD_RUN_FLAGS";

/// A look started by hand puts its own `--permission-mode` here.
pub const PERMISSION_MODE_ENV: &str = "WIZARD_RUN_PERMISSION_MODE";

/// An argument longer than this is prompt or config text, not a setting, and
/// the whole line has to fit in one environment variable.
const LONGEST: usize = 4096;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Line {
    args: Vec<String>,
    /// Variables the commands the agent runs do not inherit.
    hidden: Vec<String>,
}

#[derive(Default)]
struct Taken {
    line: Line,
    permission_mode: Option<PermissionMode>,
}

static TAKEN: OnceLock<Taken> = OnceLock::new();

/// The value of [`ENV`] for this command line.
pub fn to_env(argv: impl IntoIterator<Item = OsString>) -> String {
    let line = Line {
        args: argv
            .into_iter()
            .map(|arg| without_text(&arg.to_string_lossy()))
            .collect(),
        hidden: crate::platform::shell::hidden_env()
            .map(str::to_string)
            .collect(),
    };
    serde_json::to_string(&line).unwrap_or_default()
}

/// `arg` with inline JSON and long text taken out. Both reach the child through
/// the variables `ClaudeFlags::publish` set, and JSON can carry keys.
fn without_text(arg: &str) -> String {
    let (flag, value) = match arg.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (Some(flag), value),
        _ => (None, arg),
    };
    if value.len() <= LONGEST && !value.trim_start().starts_with(['{', '[']) {
        return arg.to_string();
    }
    match flag {
        Some(flag) => format!("{flag}=omitted"),
        None => "omitted".to_string(),
    }
}

/// Take what the launcher left out of the environment, so that nothing this
/// process starts (a command, a nested `wizard`) runs on these flags.
///
/// # Safety
///
/// Writes the process environment, so it must run before any other thread
/// exists: first thing in `main`.
pub unsafe fn take_env() {
    let take = |name: &str| {
        let value = std::env::var(name).ok();
        unsafe { std::env::remove_var(name) };
        value
    };
    let taken = Taken {
        line: take(ENV)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default(),
        permission_mode: take(PERMISSION_MODE_ENV).and_then(|mode| mode.parse().ok()),
    };
    let _ = TAKEN.set(taken);
}

/// The command line that started the look this process serves. `None` for an
/// editor, which starts `wizard acp` itself.
pub fn cli() -> Option<&'static Cli> {
    static CLI: OnceLock<Option<Cli>> = OnceLock::new();
    CLI.get_or_init(|| {
        let args = args()?;
        Cli::try_parse_from(super::rewrite(args).0).ok()
    })
    .as_ref()
}

/// [`cli`] as it was typed.
pub fn args() -> Option<Vec<OsString>> {
    let args = &TAKEN.get()?.line.args;
    (!args.is_empty()).then(|| args.iter().map(OsString::from).collect())
}

/// The variables the launcher kept from commands, for this process to keep too.
pub(crate) fn hidden() -> Vec<String> {
    TAKEN
        .get()
        .map(|taken| taken.line.hidden.clone())
        .unwrap_or_default()
}

pub fn permission_mode() -> Option<PermissionMode> {
    TAKEN.get()?.permission_mode
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_json_and_long_text_do_not_go_to_the_look() {
        let long = "x".repeat(LONGEST + 1);
        let argv = [
            "wizard",
            "--settings",
            r#"{"env":{"KEY":"secret"}}"#,
            "--agents={\"a\":{}}",
            &long,
            "--disallowedTools",
            "Bash(rm:*)",
        ];
        let env = to_env(argv.map(OsString::from));
        assert!(!env.contains("secret") && !env.contains(&long), "{env}");
        let line: Line = serde_json::from_str(&env).expect("json");
        assert_eq!(
            line.args,
            [
                "wizard",
                "--settings",
                "omitted",
                "--agents=omitted",
                "omitted",
                "--disallowedTools",
                "Bash(rm:*)"
            ]
        );
    }
}

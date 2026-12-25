//! The command line of the `wizard` that started a look. A look is another
//! process and so is its `wizard acp`, which would otherwise learn nothing of
//! the flags. The launcher hands the whole line down in [`ENV`], or in a file
//! [`ENV`] names when the line is too long for one variable; `wizard acp`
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

/// Text longer than this stays out of the line. Only text the child does not
/// need from it: see [`carried_elsewhere`].
const LONGEST: usize = 4096;

/// Linux refuses to start a program with one variable over 128 KiB, so a line
/// past this goes through a file.
const LARGEST_VARIABLE: usize = 64 * 1024;

/// In [`ENV`], what stands before the path of that file.
const IN_FILE: char = '@';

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
    let argv: Vec<OsString> = argv.into_iter().collect();
    let elsewhere = carried_elsewhere(&argv);
    let line = Line {
        args: argv
            .iter()
            .map(|arg| without_text(&arg.to_string_lossy(), &elsewhere))
            .collect(),
        hidden: crate::platform::shell::hidden_env()
            .map(str::to_string)
            .collect(),
    };
    serde_json::to_string(&line).unwrap_or_default()
}

/// What the launcher holds while a look runs.
pub struct HandDown {
    /// What [`ENV`] is set to.
    pub value: String,
    /// The private file `value` names, removed when this is dropped.
    _file: Option<tempfile::TempPath>,
}

/// [`to_env`] for a child process, through a private file when the line does
/// not fit in one variable. No flag is left behind for being long.
pub fn hand_down(argv: impl IntoIterator<Item = OsString>) -> std::io::Result<HandDown> {
    use std::io::Write;

    let line = to_env(argv);
    if line.len() <= LARGEST_VARIABLE {
        return Ok(HandDown {
            value: line,
            _file: None,
        });
    }
    // Created 0600.
    let mut file = tempfile::Builder::new()
        .prefix("wizard-flags-")
        .suffix(".json")
        .tempfile()?;
    file.write_all(line.as_bytes())?;
    let path = file.into_temp_path();
    Ok(HandDown {
        value: format!("{IN_FILE}{}", path.display()),
        _file: Some(path),
    })
}

/// The values that reach the child through the variables `ClaudeFlags::publish`
/// set, and the task, which the launcher hands to the look itself.
fn carried_elsewhere(argv: &[OsString]) -> Vec<String> {
    let Ok(cli) = Cli::try_parse_from(super::rewrite(argv.to_vec()).0) else {
        return Vec::new();
    };
    let claude = cli.claude;
    let mut values: Vec<String> = [
        cli.prompt,
        claude.system_prompt,
        claude.append_system_prompt,
        claude.settings,
        claude.agents,
        claude.json_schema,
    ]
    .into_iter()
    .flatten()
    .collect();
    values.extend(claude.mcp_config);
    values.extend(claude.task);
    values
}

/// `arg` with inline JSON and long text taken out, when it is one of
/// `elsewhere`. JSON can carry keys.
fn without_text(arg: &str, elsewhere: &[String]) -> String {
    let (flag, value) = match arg.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (Some(flag), value),
        _ => (None, arg),
    };
    let text = value.len() > LONGEST || value.trim_start().starts_with(['{', '[']);
    if !text || !elsewhere.iter().any(|other| other == value) {
        return arg.to_string();
    }
    match flag {
        Some(flag) => format!("{flag}=omitted"),
        None => "omitted".to_string(),
    }
}

/// The line [`ENV`] holds, read from its file if it names one.
fn read_line(value: &str) -> Result<Line, String> {
    let json = match value.strip_prefix(IN_FILE) {
        Some(path) => {
            std::fs::read_to_string(path).map_err(|err| format!("cannot read {path}: {err}"))?
        }
        None => value.to_string(),
    };
    serde_json::from_str(&json).map_err(|err| err.to_string())
}

/// Take what the launcher left out of the environment, so that nothing this
/// process starts (a command, a nested `wizard`) runs on these flags. Exits
/// if they were handed down and cannot be read: running without them could
/// run what `--disallowedTools` refuses.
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
    let line = match take(ENV).map(|value| read_line(&value)) {
        Some(Ok(line)) => line,
        Some(Err(why)) => {
            crate::platform::stdio::eprint_line(&format!(
                "wizard: the flags of the run that started this are lost ({why}); start it again"
            ));
            std::process::exit(2);
        }
        None => Line::default(),
    };
    let taken = Taken {
        line,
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

    /// A rule list was left behind for being long, and what it refused ran.
    #[test]
    fn a_long_setting_reaches_the_look() {
        let rules = format!("Bash(touch:*),Bash({}:*)", "y".repeat(LONGEST));
        for flag in ["--disallowedTools", "--allowedTools", "--tools", "--name"] {
            let env = to_env(["wizard", flag, &rules].map(OsString::from));
            assert_eq!(
                read_line(&env).expect("line").args,
                ["wizard", flag, &rules]
            );
            let joined = format!("{flag}={rules}");
            let env = to_env(["wizard", &joined].map(OsString::from));
            assert_eq!(read_line(&env).expect("line").args, ["wizard", &joined]);
        }
        let env = to_env(["wizard", "--name", "[draft] fix"].map(OsString::from));
        assert_eq!(read_line(&env).expect("line").args[2], "[draft] fix");
    }

    #[test]
    fn a_line_too_long_for_a_variable_goes_through_a_private_file() {
        let rule = format!("Bash({}:*)", "y".repeat(100 * 1024));
        let argv = ["wizard", "--disallowedTools", &rule, "Bash(rm:*)"];
        let handed = hand_down(argv.map(OsString::from)).expect("handed down");
        assert!(handed.value.len() < 1024, "{}", handed.value.len());
        assert_eq!(read_line(&handed.value).expect("line").args, argv);
        let path = std::path::PathBuf::from(handed.value.strip_prefix(IN_FILE).expect("a file"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).expect("file").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let value = handed.value.clone();
        drop(handed);
        assert!(!path.exists());
        assert!(read_line(&value).is_err(), "a missing file is not no flags");
    }
}

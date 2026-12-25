//! What Wizard could not read or understand in a settings file. A rule lost
//! that way is one a person believes is in force, so none of it goes unsaid,
//! and the user's own and the managed files stop a headless run.

use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Who wrote the file, which decides what a problem in it costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Managed,
    User,
    /// `--settings`.
    Flag,
    /// A repository's files. Somebody else may have written them, and a broken
    /// one must not make Wizard unusable there.
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub path: PathBuf,
    pub scope: Scope,
    /// Line and column, for a file that does not parse.
    pub at: Option<(usize, usize)>,
    pub what: String,
    /// A `deny` or `ask` rule may be gone, or everything in the file.
    pub loses_rules: bool,
}

impl Problem {
    /// Whether a run with nobody watching must not start.
    pub fn stops_a_headless_run(&self) -> bool {
        self.loses_rules && self.scope != Scope::Project
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.path.display())?;
        if let Some((line, column)) = self.at {
            write!(f, ":{line}:{column}")?;
        }
        write!(f, ": {}", self.what)
    }
}

/// Why a settings file did not parse: the line and column when the parser gave
/// them, and the reason.
pub type Unparsed = (Option<(usize, usize)>, String);

/// `bytes` as a settings object, `None` for an empty file.
pub fn parse(bytes: &[u8]) -> Result<Option<Value>, Unparsed> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if bytes.trim_ascii().is_empty() {
        return Ok(None);
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(value @ Value::Object(_)) => Ok(Some(value)),
        Ok(_) => Err((None, "not a JSON object".to_string())),
        Err(err) => {
            let text = err.to_string();
            let why = text.rsplit_once(" at line ").map_or(&*text, |(why, _)| why);
            Err((Some((err.line(), err.column())), why.to_string()))
        }
    }
}

/// `--settings` has to be readable and valid: what it says was asked for on
/// this command line.
pub fn check_flag(value: &str) -> Result<(), String> {
    let inline = value.trim_start().starts_with('{');
    let name = if inline { "(the JSON given)" } else { value };
    let bytes = if inline {
        value.as_bytes().to_vec()
    } else {
        std::fs::read(Path::new(value)).map_err(|err| format!("--settings {name}: {err}"))?
    };
    match parse(&bytes) {
        Ok(_) => Ok(()),
        Err((at, why)) => {
            let at = at.map_or(String::new(), |(line, column)| format!(":{line}:{column}"));
            Err(format!("--settings {name}{at}: {why}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parse_error_has_its_line_and_column() {
        let (at, why) =
            parse(b"{\"permissions\":{\"deny\":[\"Bash(rm:*)\"],}}").expect_err("trailing comma");
        assert_eq!(at, Some((1, 39)));
        assert_eq!(why, "trailing comma");
        assert_eq!(parse(b" \n"), Ok(None));
        assert!(parse(b"\xef\xbb\xbf{}").is_ok());
        assert!(parse(b"[]").is_err());
    }
}

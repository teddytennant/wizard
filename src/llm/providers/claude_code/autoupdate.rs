//! Keeping Claude Code current: `claude update`, in the background.
//!
//! The `claude-code` provider lists whatever models the installed `claude`
//! offers, so a new Claude model reaches `/model` only through a newer
//! `claude`. Claude Code updates itself in its own interactive sessions, but
//! the `claude -p` children Wizard starts never do, so someone who only talks
//! to Claude through Wizard can sit on an old release for weeks.
//!
//! [`spawn`] fixes that: while a `claude-code` provider is configured and
//! `[update] claude_code` is on (it is by default, and `DISABLE_AUTOUPDATER`
//! turns it off), it runs Claude Code's own updater every
//! `claude_code_interval_hours`, throttled across launches by
//! `~/.wizard/claude-update-check.json`, and again for as long as the session
//! stays open. When the version changes, the cached model list for each
//! `claude-code` provider is dropped so the next `/model` asks again.
//!
//! It is silent on screen (the TUI owns it) and logs what happened. A failed
//! update, a Homebrew install that `claude update` declines to touch, or no
//! network are all a log line and another try next interval.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{Cli, parse_version};
use crate::config::Config;
use crate::llm::registry::ProviderKind;

/// Ceiling on one `claude update`. A download is tens of megabytes.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);

/// Floor on the interval, so `claude_code_interval_hours = 0` cannot spin.
const MIN_INTERVAL_SECS: u64 = 3600;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct State {
    /// When `claude update` last ran, whatever came of it.
    last_run_unix: u64,
    /// `claude --version` after that run.
    #[serde(default)]
    version: String,
}

/// What one run did.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The version went from the first to the second.
    Updated(String, String),
    /// Already the newest release.
    Current(String),
    /// `claude update` failed or timed out; the text says why.
    Failed(String),
}

fn state_path() -> Option<PathBuf> {
    crate::platform::paths::state_dir()
        .ok()
        .map(|dir| dir.join("claude-update-check.json"))
}

fn read_state(path: &Path) -> State {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_state(path: &Path, state: &State) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string(state) {
        let _ = std::fs::write(path, text);
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

fn interval_secs(hours: u64) -> u64 {
    hours.saturating_mul(3600).max(MIN_INTERVAL_SECS)
}

/// Seconds until the next run is due: zero when it is due now.
fn wait_secs(state: &State, now: u64, interval: u64) -> u64 {
    let next = state.last_run_unix.saturating_add(interval);
    next.saturating_sub(now).min(interval)
}

/// Whether `config` drives Claude Code at all.
fn uses_claude_code(config: &Config) -> bool {
    config
        .providers
        .iter()
        .any(|provider| provider.kind == ProviderKind::CLAUDE_CODE)
}

/// Start the background updater for this process, when `config` asks for it.
/// Returns at once; the task ends with the process.
pub fn spawn(config: &Config, on_update: fn(&[String])) {
    if !config.update.claude_code || !uses_claude_code(config) {
        return;
    }
    let Some(cli) = Cli::find() else {
        return;
    };
    let Some(path) = state_path() else {
        return;
    };
    let interval = interval_secs(config.update.claude_code_interval_hours);
    let names: Vec<String> = config
        .providers
        .iter()
        .filter(|provider| provider.kind == ProviderKind::CLAUDE_CODE)
        .map(|provider| provider.name.clone())
        .collect();
    tokio::spawn(async move {
        loop {
            // Read every pass: another Wizard may have run it meanwhile.
            let wait = wait_secs(&read_state(&path), now_unix(), interval);
            if wait > 0 {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            let outcome = run_once(&cli.program, &path).await;
            match &outcome {
                Outcome::Updated(from, to) => {
                    tracing::info!("updated Claude Code from {from} to {to}");
                    on_update(&names);
                }
                Outcome::Current(version) => {
                    tracing::debug!("Claude Code {version} is current");
                }
                Outcome::Failed(why) => {
                    tracing::warn!("`claude update` did not finish: {why}");
                }
            }
        }
    });
}

async fn version_of(program: &Path) -> Option<String> {
    let output = tokio::process::Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Run `program update` once and record it in `state`, whatever came of it,
/// so a failure waits out the interval like a success does.
pub async fn run_once(program: &Path, state: &Path) -> Outcome {
    let before = version_of(program).await.unwrap_or_default();
    let mut command = tokio::process::Command::new(program);
    command
        .arg("update")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    super::cloudroute::apply(&mut command);
    let ran = match command.spawn() {
        Ok(child) => tokio::time::timeout(UPDATE_TIMEOUT, child.wait_with_output()).await,
        Err(err) => Ok(Err(err)),
    };
    let failure = match ran {
        Err(_) => Some(format!(
            "gave up after {} seconds",
            UPDATE_TIMEOUT.as_secs()
        )),
        Ok(Err(err)) => Some(err.to_string()),
        Ok(Ok(output)) if !output.status.success() => {
            let said = String::from_utf8_lossy(&output.stderr);
            let said = said.trim();
            let said = if said.is_empty() {
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            } else {
                said.to_string()
            };
            Some(format!("{}: {said}", output.status))
        }
        Ok(Ok(_)) => None,
    };
    let after = version_of(program).await.unwrap_or_default();
    write_state(
        state,
        &State {
            last_run_unix: now_unix(),
            version: after.clone(),
        },
    );
    if let Some(why) = failure {
        return Outcome::Failed(why);
    }
    if parse_version(&after).is_some() && parse_version(&after) != parse_version(&before) {
        Outcome::Updated(before, after)
    } else {
        Outcome::Current(after)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A `claude` whose `update` moves `version` from 1.0.0 to 2.0.0, or
    /// fails when `fail` is set.
    fn fake(dir: &Path, fail: bool) -> PathBuf {
        let program = dir.join("claude");
        let version = dir.join("version");
        std::fs::write(&version, "1.0.0 (Claude Code)\n").expect("version");
        let update = if fail {
            "echo 'no network' >&2; exit 4".to_string()
        } else {
            format!("echo '2.0.0 (Claude Code)' > '{}'", version.display())
        };
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n--version) cat '{}' ;;\nupdate) {update} ;;\n*) exit 9 ;;\nesac\n",
            version.display()
        );
        std::fs::write(&program, script).expect("script");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        // A child another test forked meanwhile holds the file open for writing until it execs.
        let run = || std::process::Command::new(&program).output();
        while run().is_err_and(|err| err.kind() == std::io::ErrorKind::ExecutableFileBusy) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        program
    }

    #[tokio::test]
    async fn an_update_reports_both_versions_and_records_the_run() {
        let dir = tempfile::tempdir().expect("dir");
        let program = fake(dir.path(), false);
        let state = dir.path().join("state.json");

        let outcome = run_once(&program, &state).await;

        assert_eq!(
            outcome,
            Outcome::Updated(
                "1.0.0 (Claude Code)".to_string(),
                "2.0.0 (Claude Code)".to_string()
            )
        );
        let saved = read_state(&state);
        assert!(saved.last_run_unix > 0);
        assert_eq!(saved.version, "2.0.0 (Claude Code)");

        assert_eq!(
            run_once(&program, &state).await,
            Outcome::Current("2.0.0 (Claude Code)".to_string())
        );
    }

    #[tokio::test]
    async fn a_failed_update_says_why_and_still_waits_out_the_interval() {
        let dir = tempfile::tempdir().expect("dir");
        let program = fake(dir.path(), true);
        let state = dir.path().join("state.json");

        let Outcome::Failed(why) = run_once(&program, &state).await else {
            panic!("should fail");
        };
        assert!(why.contains("no network"), "{why}");
        assert!(read_state(&state).last_run_unix > 0);
    }

    #[test]
    fn the_wait_counts_down_from_the_last_run() {
        let interval = interval_secs(6);
        assert_eq!(interval, 6 * 3600);
        assert_eq!(wait_secs(&State::default(), 1_000_000, interval), 0);
        let ran = State {
            last_run_unix: 1_000_000,
            version: String::new(),
        };
        assert_eq!(wait_secs(&ran, 1_000_000 + 60, interval), interval - 60);
        assert_eq!(wait_secs(&ran, 1_000_000 + interval, interval), 0);
        // A clock that went backwards waits one interval, not forever.
        assert_eq!(wait_secs(&ran, 0, interval), interval);
        assert_eq!(interval_secs(0), MIN_INTERVAL_SECS);
    }

    #[test]
    fn only_a_config_with_claude_code_starts_it() {
        let mut config = Config::default();
        config.providers.clear();
        assert!(!uses_claude_code(&config));
        config.providers.push(super::super::provider_config());
        assert!(uses_claude_code(&config));
    }
}

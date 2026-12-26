//! `apiKeyHelper`: a command, set in a Claude Code `settings.json`, that
//! prints the API key. Wizard runs it once at startup and hands the answer to
//! the active provider through the variable that provider already reads its
//! key from, unless that variable is already set. The commands the agent runs
//! do not inherit it.

use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::platform::process::{ProcessGroupExt, kill_group};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Run `command` through the shell and return its trimmed stdout, or `None`
/// when it fails, times out, or prints nothing.
pub fn run_helper(command: &str, timeout: Duration) -> Option<String> {
    let mut child = crate::platform::shell::command(command)
        .own_process_group()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        stdout.read_to_string(&mut out).ok().map(|_| out)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait().ok()? {
            Some(status) => break status,
            None if started.elapsed() > timeout => {
                kill_group(child.id());
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    if !status.success() {
        return None;
    }
    let out = reader.join().ok()??;
    let key = out.trim();
    (!key.is_empty()).then(|| key.to_string())
}

/// Export the helper's key for the active provider, and return the name of
/// the variable it went into.
///
/// # Safety
///
/// Writes the process environment, so it must run before any other thread
/// exists, as [`crate::claude::flags::ClaudeFlags::publish`] does.
pub unsafe fn export() -> Option<String> {
    let root = std::env::current_dir().ok()?;
    let helper = super::settings::load(&root, super::settings::Trust::Refused).api_key_helper?;
    let var = crate::config::Config::load()
        .ok()?
        .active()
        .key_env_name()?;
    if std::env::var_os(&var).is_some_and(|value| !value.is_empty()) {
        return None;
    }
    let key = run_helper(&helper, TIMEOUT)?;
    unsafe { std::env::set_var(&var, key) };
    Some(var)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_prints_the_key() {
        assert_eq!(
            run_helper("echo sk-test", Duration::from_secs(5)).as_deref(),
            Some("sk-test")
        );
    }

    #[test]
    fn a_failing_or_silent_helper_gives_no_key() {
        assert_eq!(run_helper("exit 3", Duration::from_secs(5)), None);
        assert_eq!(run_helper("true", Duration::from_secs(5)), None);
    }

    #[test]
    fn a_helper_printing_more_than_a_pipe_buffer_still_answers() {
        let key = run_helper(
            "head -c 200000 /dev/zero | tr '\\0' a",
            Duration::from_secs(5),
        );
        assert_eq!(key.map(|k| k.len()), Some(200_000));
    }

    #[test]
    fn a_slow_helper_is_killed() {
        let started = Instant::now();
        assert_eq!(
            run_helper("sleep 5; echo late", Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

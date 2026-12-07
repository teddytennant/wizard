//! Dying with the parent.
//!
//! `wizard` starts `wizard-tui`, and `wizard-tui` starts `wizard acp`. A `kill -9` of the
//! parent runs nothing in it, so without help the child is reparented and keeps running.
//!
//! Two halves. The parent names itself in [`ENV`] and, on Linux, asks the kernel to send
//! SIGTERM when it dies (`PR_SET_PDEATHSIG`, see [`die_with_parent`]). The child calls
//! [`exit_with_parent`] first thing, which also covers macOS, where there is no pdeathsig,
//! and a parent whose spawning thread ended before the process did.

use std::time::Duration;

extern "C" {
    fn getppid() -> i32;
    fn raise(sig: i32) -> i32;
    fn _exit(code: i32) -> !;
}

const SIGTERM: i32 = 15;

/// The parent's pid, set in the environment of a child that should die with it.
pub const ENV: &str = "WIZARD_PARENT_PID";

/// How often the child looks at who its parent is.
const POLL: Duration = Duration::from_millis(500);
/// How long the child gets to leave once it has been told, before it is ended.
const GRACE: Duration = Duration::from_secs(5);

/// Child side: when the parent named in [`ENV`] is gone, SIGTERM this process so it leaves the
/// way it does for any termination (the terminal is restored first), and `_exit` if it has not
/// left a few seconds later. A parent that is already gone is caught at once.
///
/// Does nothing without [`ENV`]. The variable is removed, so what this process starts does not
/// inherit a pid that is not its parent's. Call it before any thread starts.
pub fn exit_with_parent() {
    let Some(raw) = std::env::var_os(ENV) else {
        return;
    };
    std::env::remove_var(ENV);
    let Some(parent) = raw.to_str().and_then(|raw| raw.parse::<i32>().ok()) else {
        return;
    };
    // SAFETY: a plain getter.
    let orphaned = move || unsafe { getppid() } != parent;
    let leave = || {
        // SAFETY: neither takes a pointer.
        unsafe { raise(SIGTERM) };
        std::thread::sleep(GRACE);
        unsafe { _exit(128 + SIGTERM) }
    };
    if orphaned() {
        leave();
    }
    let _ = std::thread::Builder::new()
        .name("parent-watch".into())
        .spawn(move || loop {
            std::thread::sleep(POLL);
            if orphaned() {
                leave();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(pid: i32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit(") ")
                .next()
                .is_some_and(|rest| rest.starts_with('Z')),
            // No /proc (macOS): a signal to a pid that is gone fails.
            Err(_) => {
                extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                unsafe { kill(pid, 0) != 0 }
            }
        }
    }

    /// The child half of [`a_child_ends_when_its_parent_is_killed`]. Inert unless that test
    /// starts it.
    #[test]
    fn exit_with_parent_probe() {
        if std::env::var_os("AGENT_CORE_EXIT_PROBE").is_none() {
            return;
        }
        exit_with_parent();
        std::thread::sleep(Duration::from_secs(120));
    }

    #[test]
    fn a_child_ends_when_its_parent_is_killed() {
        use std::io::{BufRead, BufReader};

        // `sh` is the parent: it names its own pid and reports the probe's.
        let mut parent = std::process::Command::new("sh")
            .args([
                "-c",
                r#"WIZARD_PARENT_PID=$$ AGENT_CORE_EXIT_PROBE=1 "$0" exit_with_parent_probe --nocapture >/dev/null 2>&1 & echo $!; wait"#,
            ])
            .arg(std::env::current_exe().unwrap())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(parent.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let probe: i32 = line
            .trim()
            .parse()
            .expect("the shell prints the probe's pid");
        std::thread::sleep(Duration::from_millis(800));
        assert!(!ended(probe), "the probe left while its parent was alive");
        // No destructor, no handler: what `kill -9` does.
        parent.kill().unwrap();
        let _ = parent.wait();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ended(probe) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let gone = ended(probe);
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe { kill(probe, 9) };
        assert!(gone, "the probe outlived its parent");
    }
}

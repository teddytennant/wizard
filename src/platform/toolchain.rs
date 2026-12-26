//! Finding the tools Wizard rebuilds itself with: `git`, a `cargo` that
//! actually runs, `rustup`, and the `PATH` a build should see. Shared by deep
//! evolve and `wizard update`'s build-from-source fallback.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How many times a `--version` probe is retried when the *spawn* failed for a
/// reason that says nothing about the program.
const PROBE_ATTEMPTS: u32 = 4;

/// Pause between those attempts. Short: the window being waited out is a
/// `fork` that has not reached its `exec` yet, which is microseconds.
const PROBE_BACKOFF: std::time::Duration = std::time::Duration::from_millis(20);

/// `true` when `program --version` exits successfully.
///
/// Retries when the spawn itself failed transiently, which is a different fact
/// from the program running and reporting failure and must not be collapsed
/// into it. The one that bites is `ETXTBSY`: a file written and made
/// executable a moment ago cannot be `exec`ed while any process still holds a
/// write descriptor to it, and a *concurrent* `fork` elsewhere in the process
/// briefly inherits one, the child holds the copy until its own `exec`
/// completes. Rust opens with `O_CLOEXEC`, so the window is short, but it is
/// not zero and it is entered whenever something else spawns at the wrong
/// microsecond.
///
/// The cost of not retrying is not a flaky test, it is `wizard evolve`
/// deciding "cargo is broken" (or `wizard update` deciding a binary it just
/// extracted does not run) and refusing to build over a race that had
/// nothing to do with cargo. A real "cargo does not work" answer survives four
/// attempts unchanged, because a program that runs and exits non-zero is
/// `Ok(status)` and returns immediately.
fn probe_runs(mut command: impl FnMut() -> Command) -> bool {
    for attempt in 0..PROBE_ATTEMPTS {
        match command()
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) => return status.success(),
            Err(error) if !worth_retrying(error.kind()) => return false,
            Err(_) if attempt + 1 == PROBE_ATTEMPTS => return false,
            Err(_) => std::thread::sleep(PROBE_BACKOFF),
        }
    }
    false
}

/// Whether a failure to *start* a program might answer differently in a
/// moment.
///
/// Only these three. Not found, permission denied and the rest are answers:
/// the program really cannot be run, waiting will not change that, and
/// retrying would turn a fast "no" into four sleeps and the same "no".
fn worth_retrying(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::ExecutableFileBusy
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
    )
}

/// `true` when `cmd --version` runs successfully.
pub fn command_exists(cmd: &str) -> bool {
    probe_runs(|| Command::new(cmd))
}

/// `true` when the file at `path` answers `--version` successfully. Catches a
/// binary that exists and cannot run: a libc or loader mismatch in a prebuilt
/// release, or a rustup *proxy* on `PATH` with no default toolchain configured
/// (`which cargo`
/// succeeds, `cargo --version` does not; Termux plus a leftover `~/.cargo/bin`).
pub fn runs(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    probe_runs(|| Command::new(path))
}

/// Locate `rustup` on `PATH` or under `~/.cargo/bin`.
pub fn find_rustup() -> Option<PathBuf> {
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(program("rustup"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let candidate = crate::platform::paths::home_dir()?
        .join(".cargo")
        .join("bin")
        .join(program("rustup"));
    candidate.is_file().then_some(candidate)
}

/// The file name of the program `name` on this host.
pub fn program(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Locate a working `cargo`: each `PATH` entry first (so a Termux/distro
/// cargo wins over a broken rustup shim in `~/.cargo/bin`), then
/// `~/.cargo/bin` as a last resort for a just-in-time rustup install that
/// is not yet on `PATH` in this process.
pub fn find_cargo() -> Option<PathBuf> {
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let candidate = dir.join(program("cargo"));
            if runs(&candidate) {
                return Some(candidate);
            }
        }
    }
    let candidate = crate::platform::paths::home_dir()?
        .join(".cargo")
        .join("bin")
        .join(program("cargo"));
    runs(&candidate).then_some(candidate)
}

/// `PATH` with the directory of the chosen `cargo` prepended, and
/// `~/.cargo/bin` available when that is the working toolchain. When a
/// non-rustup cargo wins (Termux `pkg install rust`), `~/.cargo/bin` is
/// *not* prepended, a broken rustup shim there must not shadow `rustc`.
pub fn augmented_path() -> std::ffi::OsString {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut paths: Vec<PathBuf> = std::env::split_paths(&current).collect();
    if let Some(cargo) = find_cargo()
        && let Some(dir) = cargo.parent()
    {
        let dir = dir.to_path_buf();
        paths.retain(|p| p != &dir);
        paths.insert(0, dir.clone());
        // Drop ~/.cargo/bin when it is not the chosen toolchain's dir,
        // so a leftover rustup proxy cannot win for rustc/clippy/etc.
        if let Some(home) = crate::platform::paths::home_dir() {
            let cargo_bin = home.join(".cargo").join("bin");
            if cargo_bin != dir {
                paths.retain(|p| p != &cargo_bin);
            }
        }
        return std::env::join_paths(paths).unwrap_or(current);
    }
    if let Some(home) = crate::platform::paths::home_dir() {
        let cargo_bin = home.join(".cargo").join("bin");
        if !paths.contains(&cargo_bin) {
            paths.push(cargo_bin);
        }
    }
    std::env::join_paths(paths).unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::platform::exe_swap;
    use crate::platform::shell;

    /// A busy executable is retried; a failing one is not.
    ///
    /// The distinction is the whole point of [`probe_runs`]: "could not start
    /// it" and "started it and it said no" are different answers, and only the
    /// first is worth waiting on. Driven through a counting closure rather
    /// than by racing a real `fork`, because the race this defends against is
    /// exactly the kind that does not reproduce on demand.
    #[test]
    fn a_probe_retries_a_busy_binary_and_gives_up_on_a_failing_one() {
        // The classification, which is the part that decides whether anything
        // is waited on at all. ETXTBSY is the one this exists for.
        assert!(worth_retrying(std::io::ErrorKind::ExecutableFileBusy));
        assert!(worth_retrying(std::io::ErrorKind::WouldBlock));
        assert!(worth_retrying(std::io::ErrorKind::Interrupted));
        for answered in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::InvalidInput,
        ] {
            assert!(
                !worth_retrying(answered),
                "{answered:?} is an answer, not a race"
            );
        }

        // A program that runs and exits non-zero is answered on the first
        // attempt: no sleeping, no retrying, because it was not busy.
        let mut tries = 0;
        let failing = || {
            tries += 1;
            shell::command("exit 1")
        };
        assert!(!probe_runs(failing));
        assert_eq!(
            tries, 1,
            "a program that ran and failed must not be retried"
        );

        // And a binary that is simply absent is also one attempt, not four:
        // `NotFound` is an answer.
        let mut missing_tries = 0;
        let missing = || {
            missing_tries += 1;
            Command::new("/nonexistent/wizard-probe-target")
        };
        assert!(!probe_runs(missing));
        assert_eq!(missing_tries, 1, "an absent binary must not be retried");
    }

    #[cfg(unix)]
    #[test]
    fn runs_rejects_failing_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = tmp.path().join(program("cargo"));
        // Resolved rather than `#!/bin/sh`, for the reason `write_cargo_shim`
        // gives: a shim that cannot exec would read as "cargo is broken" here
        // whatever the code under test did.
        let shebang = shell::shebang();
        std::fs::write(&bad, format!("{shebang}\necho broken >&2\nexit 1\n")).unwrap();
        exe_swap::set_executable(&bad).unwrap();
        assert!(!runs(&bad));
        assert!(!runs(&tmp.path().join("missing")));

        let good = tmp.path().join("good-cargo");
        std::fs::write(&good, format!("{shebang}\necho 'cargo 1.0'\n")).unwrap();
        exe_swap::set_executable(&good).unwrap();
        assert!(runs(&good));
    }
}

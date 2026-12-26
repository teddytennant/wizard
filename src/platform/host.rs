//! Host-environment detection shared by install-adjacent code paths.
//!
//! Mirrors the early probes in `install.sh` (`is_nixos`, `is_termux`) so the
//! Rust side, self-update, on-demand llama.cpp install, doctor, makes the
//! same choices the installer already made. Pure filesystem/env checks; no I/O
//! beyond reading a few well-known paths and env vars.
//!
//! [`on_path`] and [`local_port`] live here too. Neither is about
//! llama-server: what they answer is "does this host have that program" and "is
//! that address this host", which is what every other function in this file
//! answers too. Keeping them out of the llama.cpp plugin means a build without
//! the local backend still has onboarding's "is Ollama installed" check and the
//! Ollama plugin's "is this my machine to pull a model onto" check, neither of
//! which has anything to do with which local runtime is compiled in.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// True when running under [Termux](https://termux.dev) on Android.
///
/// Termux is a Linux userspace rooted at `$PREFIX` (typically
/// `/data/data/com.termux/files/usr`). Stock glibc/musl release binaries do not
/// run there (Bionic libc, no FHS dynamic loader), there is no `sudo`, and the
/// only writable install location on `PATH` is `$PREFIX/bin`. Detected the same
/// way `install.sh` does so installer and runtime stay in lockstep.
pub fn is_termux() -> bool {
    if std::env::var_os("TERMUX_VERSION").is_some() || std::env::var_os("TERMUX_APP_PID").is_some()
    {
        return true;
    }
    // `PREFIX` is always set inside a Termux session; require the Termux app
    // data path so a coincidental `PREFIX` on a desktop host does not trip this.
    if let Ok(prefix) = std::env::var("PREFIX")
        && prefix.contains("com.termux")
    {
        return true;
    }
    Path::new("/data/data/com.termux/files/usr").is_dir()
}

/// True on NixOS. Detected the same way `install.sh` / [`crate::platform::update`] do so
/// the musl-vs-gnu asset preference stays consistent.
pub fn is_nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
        || Path::new("/run/current-system").exists()
        || std::fs::read_to_string("/etc/os-release")
            .map(|text| {
                text.lines().any(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower == "id=nixos" || lower.starts_with("id=nixos")
                })
            })
            .unwrap_or(false)
}

/// Short, user-facing note for surfaces that need to explain why a prebuilt
/// Linux asset is unavailable on Termux. Empty when not on Termux so callers
/// can append unconditionally.
pub fn termux_prebuilt_hint() -> Option<&'static str> {
    if is_termux() {
        Some(
            "Termux has no matching prebuilt release asset (Android/Bionic). \
             Install with a source build: \
             curl -fsSL https://raw.githubusercontent.com/teddytennant/wizard/main/install.sh \
             | WIZARD_BUILD_FROM_SOURCE=1 bash \
             (lands in $PREFIX/bin). Update the same way, or rebuild from ~/.wizard/src.",
        )
    } else {
        None
    }
}

/// True when `name` resolves to an executable on `PATH`.
///
/// Asked about `ollama` by onboarding, about `vulkaninfo` by llama.cpp's
/// installer when it is deciding whether a Vulkan build would run here, about
/// `llama-server` itself by the spawner, and about a language server by the
/// LSP tools. A host question, so it is here rather than with any one of them.
/// A path is accepted too; see [`on_path_in`].
pub fn on_path(name: &str) -> bool {
    on_path_in(name, std::env::var_os("PATH").as_deref())
}

/// Whether `program` can be spawned: a path (with `~` expanded) to an
/// executable file, or a bare name that is one in a directory of `path`. On
/// Windows a bare name also matches with each `PATHEXT` suffix, as the shell
/// would find it. `None` is no `PATH` at all, so only a path can match.
pub fn on_path_in(program: &str, path: Option<&OsStr>) -> bool {
    let program = shellexpand::tilde(program);
    if program.contains('/') || program.contains(std::path::MAIN_SEPARATOR) {
        return is_executable(Path::new(program.as_ref()));
    }
    let Some(path) = path else {
        return false;
    };
    let suffixes: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_default()
            .split(';')
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    std::env::split_paths(path).any(|dir| {
        std::iter::once(String::new())
            .chain(suffixes.iter().cloned())
            .any(|suffix| is_executable(&dir.join(format!("{program}{suffix}"))))
    })
}

/// `program` as something that can be spawned.
///
/// Windows starts a bare name only when it is an `.exe`, and `npx`, `npm`
/// and most of what npm installs is a `.cmd`, so there it is looked up the way
/// a shell would. Unchanged everywhere else, and when nothing is found.
pub fn spawnable(program: &str) -> PathBuf {
    #[cfg(windows)]
    if Path::new(program).components().count() == 1
        && let Some(path) = std::env::var_os("PATH")
    {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        for dir in std::env::split_paths(&path) {
            let found = std::iter::once("")
                .chain(pathext.split(';'))
                .map(|suffix| dir.join(format!("{program}{suffix}")))
                .find(|candidate| is_executable(candidate));
            if let Some(found) = found {
                return found;
            }
        }
    }
    PathBuf::from(program)
}

/// The first executable file called `name` in a directory of `PATH`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    find_in(name, &std::env::var_os("PATH")?)
}

/// The first executable file called `name` in a directory of `path`.
pub fn find_in(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

/// True when `path` is a file this user can execute.
#[cfg(unix)]
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// True when `path` is a file Windows would run: it has no execute bit, so an
/// executable extension stands in. `PATHEXT` is the real answer; this is the
/// subset every install has.
#[cfg(not(unix))]
pub fn is_executable(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["exe", "bat", "cmd", "com"]
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
}

/// The port of `base_url` when that URL names *this* machine, [`None`] when it
/// names somebody else's.
///
/// Two callers ask the same question for two reasons and both of them are "is
/// this mine to touch". llama.cpp passes the answer to `llama-server --port`,
/// because Wizard never spawns a process on behalf of a remote host; Ollama
/// only wants the [`Option`] itself, because Wizard never downloads a
/// multi-gigabyte model onto somebody else's disk. One list of loopback
/// spellings rather than two, since the day the two disagree is the day one of
/// those promises quietly stops being kept.
pub fn local_port(base_url: &str) -> Option<u16> {
    let url = reqwest::Url::parse(base_url).ok()?;
    let local = matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]" | "::1" | "0.0.0.0")
    );
    local.then(|| url.port_or_known_default())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn termux_prebuilt_hint_is_none_off_termux() {
        // This host is a normal Linux/macOS CI or dev box, not Termux.
        // is_termux() may still be true if someone runs the suite inside
        // Termux; the hint must track the detector either way.
        if is_termux() {
            assert!(termux_prebuilt_hint().is_some());
            assert!(
                termux_prebuilt_hint()
                    .unwrap()
                    .contains("WIZARD_BUILD_FROM_SOURCE")
            );
        } else {
            assert!(termux_prebuilt_hint().is_none());
        }
    }

    #[test]
    fn is_termux_false_without_termux_markers() {
        // Guard the negative path: without TERMUX_* and without a Termux
        // PREFIX, a desktop/CI host must not be classified as Termux. If the
        // suite itself is running inside Termux this assertion is skipped,
        // the detector is doing the right thing there.
        if std::env::var_os("TERMUX_VERSION").is_some()
            || std::env::var_os("TERMUX_APP_PID").is_some()
            || std::env::var("PREFIX")
                .map(|p| p.contains("com.termux"))
                .unwrap_or(false)
            || Path::new("/data/data/com.termux/files/usr").is_dir()
        {
            assert!(is_termux());
            return;
        }
        assert!(!is_termux());
    }

    /// The loopback list is what keeps two promises: no process spawned on
    /// somebody else's machine, and no multi-gigabyte download onto somebody
    /// else's disk. It travelled here from `src/llm/server.rs` with the function.
    #[test]
    fn local_port_accepts_loopback_hosts_only() {
        assert_eq!(local_port("http://127.0.0.1:8080"), Some(8080));
        assert_eq!(local_port("http://localhost:9000/"), Some(9000));
        assert_eq!(local_port("http://[::1]:8081"), Some(8081));
        assert_eq!(local_port("http://localhost"), Some(80), "known default");
        assert_eq!(local_port("http://10.0.0.5:8080"), None, "remote host");
        assert_eq!(local_port("http://example.com:8080"), None);
        assert_eq!(local_port("not a url"), None);
    }

    /// `on_path` finds something every host running this suite has, and does
    /// not find a name nothing could plausibly be called.
    #[test]
    fn on_path_answers_for_a_program_every_host_has_and_for_one_no_host_does() {
        assert!(on_path("sh") || on_path("cmd.exe"), "no shell on PATH?");
        assert!(!on_path("wizard-no-such-program-9f3c1a"));
    }

    /// A file that exists but cannot be executed is not a program, whether it
    /// is found through `PATH` or named by path.
    #[cfg(unix)]
    #[test]
    fn on_path_in_wants_the_execute_bit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let tool = dir.path().join("tool");
        std::fs::write(&tool, b"#!/bin/sh\n").expect("write");
        let path = std::env::join_paths([dir.path()]).expect("join");

        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(!on_path_in("tool", Some(&path)));
        assert!(!on_path_in(tool.to_str().unwrap(), None));

        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(on_path_in("tool", Some(&path)));
        assert!(on_path_in(tool.to_str().unwrap(), None));
        assert!(
            !on_path_in("tool", None),
            "no PATH at all finds no bare name"
        );
    }
}

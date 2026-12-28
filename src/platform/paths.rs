//! Where things live on this OS.
//!
//! Unix keeps all of Wizard's state in one directory, `~/.wizard`: config,
//! sessions, logs, models, the deep-evolve checkout, the update staging area.
//! The XDG split (`~/.config`, `~/.local/state`, `~/.cache`) is not used,
//! because adopting it would move every existing install's state out from
//! under it. So on Unix [`state_dir`], `config_dir` and
//! `cache_dir` all answer with the same path.
//!
//! They are still three functions, because Windows is where they diverge:
//! roaming config belongs in `%APPDATA%`, machine-local state and re-fetchable
//! downloads in `%LOCALAPPDATA%`, and a single directory for both is wrong on
//! a roaming profile. A caller that asks for the *purpose* it needs stays
//! correct under that split; a caller that writes `wizard_dir().join(..)` for
//! everything does not.
//!
//! The root, `WIZARD_HOME`, the first-call-wins pin and the redirect that keeps
//! `cargo test` off the developer's real state all live here, so that
//! [`state_dir`] has exactly one owner.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};

/// Relocates `~/.wizard` for this process: set from `WIZARD_HOME`, or by
/// [`use_wizard_dir`], which the test suite calls, so that a test exercising
/// something that persists config writes to a temp directory instead of the
/// developer's real config file. A process-wide pin, because every path into
/// the state tree has to agree on it and tests share one process.
static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Point this process at `dir` instead of `~/.wizard`. First call wins, so
/// parallel tests all land in the same temp dir.
pub fn use_wizard_dir(dir: PathBuf) {
    let _ = STATE_DIR.set(dir);
}

/// Send this test binary's `~/.wizard` to a temp directory of its own.
#[cfg(test)]
fn use_temp_wizard_dir() {
    if STATE_DIR.get().is_some() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("wizard-test-home-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    use_wizard_dir(dir);
}

/// Root of Wizard's own state: `~/.wizard`, or wherever `WIZARD_HOME` or
/// [`use_wizard_dir`] points.
pub fn state_dir() -> Result<PathBuf> {
    // Under `cfg(test)` every path into `~/.wizard` lands in a temp dir, which
    // keeps the suite off the developer's real config.
    #[cfg(test)]
    use_temp_wizard_dir();
    if let Some(dir) = STATE_DIR.get() {
        return Ok(dir.clone());
    }
    if let Some(dir) = std::env::var_os("WIZARD_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = home_dir().context("could not determine home directory")?;
    Ok(home.join(".wizard"))
}

/// The state file `name` as a message should name it: `~/.wizard/config.toml`,
/// or wherever `WIZARD_HOME` put it, with the home directory written as `~`.
pub fn shown(name: &str) -> String {
    let Ok(dir) = state_dir() else {
        return format!("~/.wizard/{name}");
    };
    let path = match name {
        "" => dir,
        name => dir.join(name),
    };
    shown_under(&path, home_dir().as_deref())
}

fn shown_under(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `~/.wizard/logs`: debug traces and session JSONLs.
pub fn logs_dir() -> Result<PathBuf> {
    Ok(state_dir()?.join("logs"))
}

/// Create the state tree (sessions, tools, skills, logs) if it does not exist
/// yet, each directory private. Idempotent.
pub fn ensure_state_tree() -> Result<()> {
    let root = state_dir()?;
    for dir in [
        root.clone(),
        root.join("sessions"),
        root.join("tools"),
        root.join("skills"),
        root.join("subagents"),
        root.join("memory"),
        root.join("logs"),
        root.join("running"),
    ] {
        crate::platform::secrets::create_private_dir(&dir)?;
    }
    Ok(())
}

/// The shared system temp directory (`/tmp`, `%TEMP%`).
///
/// World-writable with predictable names, so: **nothing secret, and nothing
/// another local user winning a race could turn into a privilege escalation.**
/// A staged binary handed to `sudo install` from here is exactly that bug.
/// Use [`staging_dir`] instead for anything Wizard will later read back, run,
/// or hand to another program.
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir()
}

/// A private scratch directory named `purpose`, under the state dir and
/// created 0700 (and re-restricted on every call, since a directory that
/// already exists, or that someone loosened, must not stay loose).
///
/// This is the answer to every `std::env::temp_dir().join(...)` that holds
/// something Wizard cares about: update downloads, unpacked archives,
/// clipboard images, the editor scratch file for a composed prompt.
pub fn staging_dir(purpose: &str) -> Result<PathBuf> {
    // `purpose` is a literal at every call site; requiring exactly one ordinary
    // component keeps it that way rather than letting the first dynamic caller
    // escape the tree. `..` and `.` are components too, which is why this
    // matches on the kind rather than counting separators.
    let mut components = Path::new(purpose).components();
    let single_name = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none();
    if !single_name {
        bail!("staging directory name {purpose:?} must be a single path component");
    }
    let dir = state_dir()?.join(purpose);
    super::secrets::create_private_dir_strict(&dir)?;
    Ok(dir)
}

/// `std::fs::canonicalize`, in the spelling other programs accept.
///
/// Windows answers with a verbatim path (`\\\\?\\C:\\x`), which `cmd`, node and
/// git refuse as a working directory. The prefix comes off when the path means
/// the same without it: not past the length limit it lifts.
pub fn canonicalize(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    let real = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(verbatim) = real.to_str().and_then(|text| text.strip_prefix(r"\\?\"))
        && verbatim.len() < 248
    {
        if let Some(share) = verbatim.strip_prefix(r"UNC\") {
            return Ok(PathBuf::from(format!(r"\\{share}")));
        }
        if verbatim.as_bytes().get(1) == Some(&b':') {
            return Ok(PathBuf::from(verbatim));
        }
    }
    Ok(real)
}

/// `path` with `/` between its parts, the way git, globs and models write one.
pub fn slashed(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// [`canonicalize`] as a method.
pub trait Resolve {
    fn resolved(&self) -> std::io::Result<PathBuf>;
}

impl Resolve for Path {
    fn resolved(&self) -> std::io::Result<PathBuf> {
        canonicalize(self)
    }
}

/// Create a symbolic link at `link` that resolves to `target`.
///
/// A path that says where something else lives is still a path, which is why
/// this sits here rather than in a module of its own. Wizard makes them for
/// real (`local_setup` links the llama.cpp binaries it built into
/// `~/.wizard/bin`) and, far more often, in tests: nearly every guard against
/// a planted name (the trust store's canonicalisation, the workspace escape
/// checks, the bundle writer, the hooks surface) is tested by pointing a link
/// somewhere it must not be followed to.
///
/// One function rather than the two Windows has, because every caller knows a
/// path and not a kind. The port chooses `symlink_file` or `symlink_dir` by
/// stat'ing `target`, and has to cope with the call failing outright:
/// creating a symlink on Windows needs Developer Mode or
/// `SeCreateSymbolicLinkPrivilege`, so "the API worked and the link is there"
/// is not a thing that platform guarantees the way this one does.
pub fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(not(unix))]
    {
        let at = link.parent().unwrap_or(link).join(target);
        if at.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

// There is deliberately no `user_bin_dir` here. Where a Wizard binary gets
// installed is `install.sh`'s decision (`~/.local/bin`, `$PREFIX/bin` on
// Termux) and the Rust side never makes it: `wizard update` and deep evolve
// both install over `current_exe()`, wherever that happens to be, and
// `local_setup` puts `llama-server` under `~/.wizard/bin`. A function here
// would be a platform decision extracted from no call site.

/// Every `.rs` file under `dir`, recursively. For the tests that scan the
/// source tree for something that must not be there.
#[cfg(test)]
pub(crate) fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
    found
}

/// Copy the directory `from` to `to`, recursively, leaving out any entry
/// named in `skip`. Regular files and directories only: a symlink is not
/// followed and not copied.
pub fn copy_tree(from: &Path, to: &Path, skip: &[&str]) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip.iter().any(|skipped| name == *skipped) {
            continue;
        }
        let kind = entry.file_type()?;
        let target = to.join(&name);
        if kind.is_dir() {
            copy_tree(&entry.path(), &target, skip)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Copy a file so that the copy counts as written now. `std::fs::copy` does
/// that on Linux; on macOS and Windows it carries the source's modification time over,
/// which makes a copy look as old as what it was made from.
pub fn copy_as_new(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::copy(from, to)?;
    // Opened for reading, which is enough to set a time on a file of one's own
    // and works for a read-only one. Somebody else's keeps the old time.
    // Windows wants it open for writing.
    #[cfg(any(target_os = "macos", windows))]
    if let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .append(cfg!(windows))
        .open(to)
    {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    Ok(())
}

/// The user's home directory. `dirs` asks Windows for the account's profile and
/// does not look at `USERPROFILE`, which is what other tools go by and what a
/// test can point elsewhere.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|home| !home.is_empty()) {
        return Some(home.into());
    }
    dirs::home_dir()
}

/// `path` with a leading `~` replaced by the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    PathBuf::from(shellexpand::tilde(path).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_file_is_named_where_it_is() {
        let home = Some(Path::new("/home/a"));
        let shown = |path: &str| shown_under(Path::new(path), home);
        assert_eq!(
            shown("/home/a/.wizard/config.toml"),
            "~/.wizard/config.toml"
        );
        assert_eq!(shown("/srv/w/config.toml"), "/srv/w/config.toml");
        // another user's home only starts the same way
        assert_eq!(shown("/home/ab/.wizard"), "/home/ab/.wizard");
    }

    #[test]
    fn every_purpose_resolves_under_one_state_root() {
        let state = state_dir().expect("state dir");
        assert_eq!(logs_dir().expect("logs dir"), state.join("logs"));
        assert!(state.is_absolute(), "{} must be absolute", state.display());
    }

    #[test]
    fn staging_is_private_and_never_the_shared_temp_dir() {
        let dir = staging_dir("platform-test-staging").expect("staging dir");
        assert!(dir.is_dir());
        // Under the state dir, not the shared temp dir: on the update path the
        // staged file is the argument to `sudo install`.
        assert_eq!(
            dir.parent(),
            Some(state_dir().expect("state dir").as_path())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).expect("stat").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{} must be private", dir.display());
        }
        // Idempotent, and it re-tightens a directory someone loosened.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
            let again = staging_dir("platform-test-staging").expect("staging dir again");
            let mode = std::fs::metadata(&again)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode, 0o700,
                "an existing loose staging dir must be tightened"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_resolves_to_its_target_and_is_not_its_target() {
        // Both halves matter to the callers: the link has to *work* (the
        // llama.cpp binaries are run through one) and it has to remain
        // distinguishable from a real file (every guard that refuses to follow
        // one is tested by planting one).
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("real");
        let link = tmp.path().join("link");
        std::fs::write(&target, b"contents").expect("write");

        symlink(&target, &link).expect("symlink");
        assert_eq!(std::fs::read(&link).expect("read through"), b"contents");
        assert!(
            link.symlink_metadata()
                .expect("lstat")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::canonicalize(&link).ok(),
            target.canonicalize().ok()
        );

        // A name that is already taken fails rather than silently repointing.
        assert!(symlink(&target, &link).is_err());

        // A dangling link is a link: this is the shape the "the file it named
        // is gone" tests plant.
        let dangling = tmp.path().join("dangling");
        symlink(&tmp.path().join("absent"), &dangling).expect("symlink");
        assert!(dangling.symlink_metadata().is_ok());
        assert!(std::fs::read(&dangling).is_err());
    }

    #[test]
    fn a_staging_name_cannot_escape_the_state_dir() {
        // The guard exists so the first dynamic caller fails loudly instead of
        // writing outside the tree.
        for bad in ["..", "../evil", "a/b", "/etc", ""] {
            assert!(
                staging_dir(bad).is_err(),
                "{bad:?} must be rejected as a staging name"
            );
        }
    }
}

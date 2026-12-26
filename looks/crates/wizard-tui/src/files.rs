//! Where the TUI puts what only its user may read.

use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// A directory of the TUI's for this login, or under /tmp.
pub fn runtime_dir(name: &str) -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(name)
}

#[cfg(unix)]
/// `runtime_dir` for sockets, whose whole path can only be about a hundred bytes long.
pub fn socket_dir(name: &str) -> PathBuf {
    short_enough(runtime_dir(name), name)
}

#[cfg(unix)]
fn short_enough(dir: PathBuf, name: &str) -> PathBuf {
    if dir.as_os_str().len() <= 70 {
        return dir;
    }
    // SAFETY: geteuid has no preconditions.
    let us = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/{name}-{us}"))
}

/// Make `dir`, for the user alone. In a shared /tmp it can be one that somebody else made
/// first, or a link to anywhere, and then it is an error. On Windows all of these are under the
/// user's profile, which other accounts cannot read.
#[cfg(windows)]
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

/// Make `dir`, for the user alone. In a shared /tmp it can be one that somebody else made
/// first, or a link to anywhere, and then it is an error.
#[cfg(unix)]
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let made = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions.
    let ours = made.uid() == unsafe { libc::geteuid() };
    if !made.is_dir() || !ours || made.mode() & 0o077 != 0 {
        let text = format!("{} is open to other users", dir.display());
        return Err(io::Error::other(text));
    }
    Ok(())
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_socket_has_a_short_path() {
        let fine = PathBuf::from("/run/user/1000/wizard-tui-view");
        assert_eq!(short_enough(fine.clone(), "wizard-tui-view"), fine);
        let long = PathBuf::from("/run").join("x".repeat(90));
        let short = short_enough(long, "wizard-tui-view");
        assert!(
            short.starts_with("/tmp") && short.as_os_str().len() < 40,
            "{short:?}"
        );
    }
}

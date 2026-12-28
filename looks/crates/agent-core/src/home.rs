//! Wizard's own files: in `~/.wizard`, or wherever `WIZARD_HOME` put them.

use std::path::{Path, PathBuf};

fn moved() -> Option<PathBuf> {
    std::env::var_os("WIZARD_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// Windows names the home directory `USERPROFILE`, which is where wizard itself looks. The looks
/// read `HOME`, so make it say the same. Call it before any thread starts.
pub fn settle() {
    #[cfg(windows)]
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()) {
        std::env::set_var("HOME", home);
    }
}

/// Wizard's folder, for a user whose home is `home`.
pub fn dir_in(home: &Path) -> PathBuf {
    moved().unwrap_or_else(|| home.join(".wizard"))
}

/// Wizard's folder.
pub fn dir() -> Option<PathBuf> {
    moved().or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".wizard")))
}

/// The file of the session `id`, for a user whose home is `home`.
pub fn session_in(home: &Path, id: &str) -> PathBuf {
    dir_in(home).join("sessions").join(format!("{id}.jsonl"))
}

/// The state file `name` as a message should name it.
pub fn shown(name: &str) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    shown_in(moved().as_deref(), home.as_deref(), name)
}

fn shown_in(moved: Option<&Path>, home: Option<&Path>, name: &str) -> String {
    let Some(dir) = moved else {
        return format!("~/.wizard/{name}");
    };
    let path = dir.join(name);
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if cfg!(windows) => format!("~/{}", rest.display()).replace('\\', "/"),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_home_is_named_where_it_is() {
        let home = Some(Path::new("/home/a"));
        let at = |moved: Option<&str>| shown_in(moved.map(Path::new), home, "config.toml");
        assert_eq!(at(None), "~/.wizard/config.toml");
        assert_eq!(at(Some("/home/a/w")), "~/w/config.toml");
        let elsewhere = Path::new("/srv/w").join("config.toml");
        assert_eq!(at(Some("/srv/w")), elsewhere.display().to_string());
    }
}

//! Wizard's own files, named in a message: `~/.wizard/config.toml`, or wherever
//! `WIZARD_HOME` put it.

use std::path::{Path, PathBuf};

/// The state file `name` as a message should name it.
pub fn shown(name: &str) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let moved = std::env::var_os("WIZARD_HOME").filter(|d| !d.is_empty());
    shown_in(moved.as_deref().map(Path::new), home.as_deref(), name)
}

fn shown_in(moved: Option<&Path>, home: Option<&Path>, name: &str) -> String {
    let Some(dir) = moved else {
        return format!("~/.wizard/{name}");
    };
    let path = dir.join(name);
    match home.and_then(|home| path.strip_prefix(home).ok()) {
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
        assert_eq!(at(Some("/srv/w")), "/srv/w/config.toml");
    }
}

//! The provider picked in `/provider`, kept as wizard's default. Over ACP wizard switches only
//! the session it is asked in and leaves its config alone, so rune writes the pick there:
//! `active_provider` in config.toml, and nothing else in the file.

use std::fs::{self, Permissions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use toml_edit::{value, DocumentMut, Item};

/// The config the `wizard` rune starts reads.
pub fn config_file() -> Option<PathBuf> {
    let set = |key: &str| std::env::var_os(key).filter(|v| !v.is_empty());
    let dir = match set("WIZARD_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(set("HOME")?).join(".wizard"),
    };
    Some(dir.join("config.toml"))
}

/// The provider a `/provider use` names.
pub fn used(command: &str) -> Option<&str> {
    let mut words = command.strip_prefix('/')?.split_whitespace();
    let (Some("provider" | "providers"), Some("use"), Some(name), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return None;
    };
    Some(name)
}

/// The provider in a `<provider>/<model>` id.
pub fn of(model: &str) -> &str {
    model.split_once('/').map_or("", |(provider, _)| provider)
}

/// Make `name` the default in the config at `path`.
pub fn save_default(path: &Path, name: &str) -> Result<()> {
    // the file itself when it is a link, so the link stays one
    let path = fs::canonicalize(path).with_context(|| format!("no {}", path.display()))?;
    let raw = fs::read_to_string(&path)?;
    let Some(new) = with_default(&raw, name)? else {
        return Ok(());
    };
    replace(&path, new.as_bytes(), fs::metadata(&path)?.permissions())
        .with_context(|| format!("could not write {}", path.display()))
}

/// `raw` with `name` as its default, or `None` when it already is.
fn with_default(raw: &str, name: &str) -> Result<Option<String>> {
    // the error would quote the line it stopped at, and that can be a key
    let Ok(mut doc) = raw.parse::<DocumentMut>() else {
        bail!("config.toml does not parse");
    };
    let named = |item: &Item| {
        item.as_array_of_tables().is_some_and(|rows| {
            rows.iter()
                .any(|row| row.get("name").and_then(Item::as_str) == Some(name))
        })
    };
    if !doc.get("providers").is_some_and(named) {
        bail!("config.toml has no provider named {name}");
    }
    match doc.get_mut("active_provider").and_then(Item::as_value_mut) {
        Some(v) if v.as_str() == Some(name) => return Ok(None),
        Some(v) => {
            let around = v.decor().clone();
            *v = name.into();
            *v.decor_mut() = around;
        }
        None => doc["active_provider"] = value(name),
    }
    Ok(Some(doc.to_string()))
}

/// The whole old file or the whole new one, and never open to more people than it was.
fn replace(path: &Path, bytes: &[u8], mode: Permissions) -> Result<()> {
    // named the way wizard names its own, so it sweeps up one that a crash leaves
    let tmp = path.with_file_name(format!(".config.toml.{}.0.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let write = || -> Result<()> {
        let mut f = tuikit::private::create_new(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(mode)?;
        f.sync_all()?;
        Ok(fs::rename(&tmp, path)?)
    };
    let done = write();
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const CONFIG: &str = "# mine\nmodel = \"m\"\nactive_provider = \"cursor\" # for now\n\n\
        [[providers]]\nname = \"xai\"\nkind  =  \"xaioauth\"\n\n\
        [[providers]]\nname = \"cursor\"\n\n[ui]\nactive_provider = \"not this one\"\n";

    #[test]
    fn only_the_default_changes() {
        assert_eq!(
            with_default(CONFIG, "xai").unwrap().unwrap(),
            CONFIG.replace("\"cursor\" # for now", "\"xai\" # for now")
        );
        assert_eq!(with_default(CONFIG, "cursor").unwrap(), None);
    }

    #[test]
    fn a_config_without_a_default_gets_one_above_its_tables() {
        let raw = CONFIG.replace("active_provider = \"cursor\" # for now\n", "");
        let new = with_default(&raw, "xai").unwrap().unwrap();
        let doc: DocumentMut = new.parse().unwrap();
        assert_eq!(doc["active_provider"].as_str(), Some("xai"));
        assert_eq!(doc["ui"]["active_provider"].as_str(), Some("not this one"));
        assert_eq!(new.replace("active_provider = \"xai\"\n", ""), raw);
    }

    #[test]
    fn what_cannot_be_the_default_is_refused_without_quoting_the_file() {
        assert!(with_default(CONFIG, "gone").is_err());
        let broken = format!("{CONFIG}api_key = sk-secret\n");
        let err = format!("{:#}", with_default(&broken, "xai").unwrap_err());
        assert!(!err.contains("secret"), "{err}");
    }

    #[test]
    fn the_file_keeps_its_mode_and_a_link_stays_a_link() {
        let dir = std::env::temp_dir().join(format!("rune-provider-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let (real, link) = (dir.join("dotfiles/wizard.toml"), dir.join("config.toml"));
        fs::write(&real, CONFIG).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save_default(&link, "xai").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains("\"xai\" # for"));
        let mode = fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(fs::read_dir(dir.join("dotfiles")).unwrap().count(), 1);
        assert!(save_default(&dir.join("none.toml"), "xai").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_use_names_its_provider() {
        assert_eq!(used("/provider use xai"), Some("xai"));
        assert_eq!(used("/providers  use xai "), Some("xai"));
        for other in [
            "/provider",
            "/provider use",
            "/provider use a b",
            "/provider remove xai",
            "use xai",
        ] {
            assert_eq!(used(other), None, "{other}");
        }
        assert_eq!(of("openrouter/anthropic/claude"), "openrouter");
    }
}

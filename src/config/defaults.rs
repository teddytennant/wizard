//! A provider, model or effort picked in a session, kept as the default for
//! later ones. Only the keys the pick is about change in `config.toml`:
//! loading and saving the whole config would also write this process's
//! environment overrides into it.

use std::path::Path;

use anyhow::{Context, Result, bail};
use toml_edit::{DocumentMut, Item, TableLike, Value};

use super::{Config, ReasoningEffort};

/// One pick, as the default it becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultPick {
    /// `/provider use`: the provider, on whatever model it is set to.
    Provider(String),
    /// A model, and the provider it is on.
    Model { provider: String, model: String },
    /// `None` is the provider's own default.
    Effort(Option<ReasoningEffort>),
}

impl DefaultPick {
    /// Make this the default in a config that is already loaded.
    pub fn apply(&self, config: &mut Config) {
        match self {
            Self::Provider(name) => config.active_provider = Some(name.clone()),
            Self::Model { provider, model } => {
                if !config.providers.is_empty() {
                    config.active_provider = Some(provider.clone());
                }
                config.pin_active_model(model);
            }
            Self::Effort(effort) => config.reasoning_effort = *effort,
        }
    }

    /// Make this the default in `~/.wizard/config.toml`.
    pub fn save(&self) -> Result<()> {
        let path = Config::path()?;
        if self.save_to(&path)? {
            crate::ext::hooks::broadcast_detached(
                crate::ext::hooks::event::HookEvent::ConfigChange,
                Some("user_settings".to_string()),
                serde_json::json!({ "source": "user_settings", "file_path": path }),
            );
        }
        Ok(())
    }

    /// Whether the file had to change.
    fn save_to(&self, path: &Path) -> Result<bool> {
        // The file itself when it is a link, so the link stays one.
        let path = crate::platform::paths::canonicalize(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let new = self.edit(&raw)?;
        if new == raw {
            return Ok(false);
        }
        let mode = std::fs::metadata(&path)
            .with_context(|| format!("reading {}", path.display()))?
            .permissions();
        crate::platform::secrets::write_atomic_as(&path, new.as_bytes(), mode)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(true)
    }

    /// `raw` with this as its default.
    fn edit(&self, raw: &str) -> Result<String> {
        // The parse error would quote the line it stopped at, and that can be
        // a key.
        let Ok(mut doc) = raw.parse::<DocumentMut>() else {
            bail!("config.toml does not parse");
        };
        match self {
            Self::Provider(name) => {
                provider_row(&mut doc, name)?;
                set(doc.as_table_mut(), "active_provider", name.as_str());
            }
            Self::Model { provider, model } => {
                // With no providers there is only the local one Wizard makes
                // up from the top-level model.
                if doc.contains_key("providers") {
                    let row = provider_row(&mut doc, provider)?;
                    set(row, "model", model.as_str());
                    set(row, "model_pinned", true);
                    set(doc.as_table_mut(), "active_provider", provider.as_str());
                }
                set(doc.as_table_mut(), "model", model.as_str());
            }
            Self::Effort(Some(effort)) => {
                set(doc.as_table_mut(), "reasoning_effort", effort.as_str());
            }
            Self::Effort(None) => {
                doc.remove("reasoning_effort");
            }
        }
        Ok(super::edit::same_newlines(raw, doc.to_string()))
    }
}

/// The `[[providers]]` row called `name`, or the one of an inline `providers = [..]`.
fn provider_row<'a>(doc: &'a mut DocumentMut, name: &str) -> Result<&'a mut dyn TableLike> {
    let named = |row: &&mut dyn TableLike| row.get("name").and_then(Item::as_str) == Some(name);
    match doc.get_mut("providers") {
        Some(Item::ArrayOfTables(rows)) => rows
            .iter_mut()
            .map(|row| row as &mut dyn TableLike)
            .find(named),
        Some(Item::Value(Value::Array(rows))) => rows
            .iter_mut()
            .filter_map(Value::as_inline_table_mut)
            .map(|row| row as &mut dyn TableLike)
            .find(named),
        _ => None,
    }
    .with_context(|| format!("config.toml has no provider named '{name}'"))
}

/// Set `key`, keeping the spacing and the comment around a value it replaces.
fn set(table: &mut dyn TableLike, key: &str, value: impl Into<Value>) {
    let mut value = value.into();
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
        }
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "# mine\nmodel = \"m\"\nactive_provider = \"cursor\" # for now\n\n\
        [[providers]]\nbase_url = \"\"\nname = \"xai\"\nkind  =  \"xaioauth\"\nmodel = \"grok-4.6\" # old\n\n\
        [[providers]]\nbase_url = \"\"\nname = \"cursor\"\nkind = \"cursor\"\nmodel = \"auto\"\n\n\
        [ui]\nactive_provider = \"not this one\"\n";

    fn model(provider: &str, model: &str) -> DefaultPick {
        DefaultPick::Model {
            provider: provider.into(),
            model: model.into(),
        }
    }

    #[test]
    fn a_provider_changes_the_default_and_nothing_else() {
        let pick = DefaultPick::Provider("xai".into());
        assert_eq!(
            pick.edit(CONFIG).unwrap(),
            CONFIG.replace("\"cursor\" # for now", "\"xai\" # for now")
        );
        let pick = DefaultPick::Provider("cursor".into());
        assert_eq!(pick.edit(CONFIG).unwrap(), CONFIG);
    }

    #[test]
    fn a_model_is_pinned_on_its_provider_which_becomes_the_default() {
        let new = model("xai", "grok-4.7").edit(CONFIG).unwrap();
        assert!(new.contains("model = \"grok-4.7\" # old\nmodel_pinned = true\n"));
        assert!(new.contains("active_provider = \"xai\" # for now"));
        assert!(new.contains("name = \"cursor\"\nkind = \"cursor\"\nmodel = \"auto\"\n"));
        assert!(new.contains("[ui]\nactive_provider = \"not this one\""));
    }

    #[test]
    fn without_providers_the_model_is_the_local_one() {
        let new = model("local", "qwen").edit("model = \"m\"\n").unwrap();
        assert_eq!(new, "model = \"qwen\"\n");
    }

    #[test]
    fn an_effort_is_set_above_the_tables_and_default_removes_it() {
        let high = DefaultPick::Effort(Some(ReasoningEffort::High));
        let new = high.edit(CONFIG).unwrap();
        let doc: DocumentMut = new.parse().unwrap();
        assert_eq!(doc["reasoning_effort"].as_str(), Some("high"));
        assert_eq!(DefaultPick::Effort(None).edit(&new).unwrap(), CONFIG);
    }

    /// What is written is what the running config was changed to.
    #[test]
    fn the_file_and_the_loaded_config_agree() {
        for pick in [
            DefaultPick::Provider("xai".into()),
            model("xai", "grok-4.7"),
            DefaultPick::Effort(Some(ReasoningEffort::Xhigh)),
            DefaultPick::Effort(None),
        ] {
            let mut config = Config::from_toml(CONFIG).unwrap();
            pick.apply(&mut config);
            let saved = Config::from_toml(&pick.edit(CONFIG).unwrap()).unwrap();
            assert_eq!(
                toml::to_string(&saved).unwrap(),
                toml::to_string(&config).unwrap(),
                "{pick:?}"
            );
        }
    }

    #[test]
    fn a_provider_written_inline_takes_a_model() {
        let raw =
            "providers = [{ name = \"a\", kind = \"cursor\", base_url = \"\", model = \"old\" }]\n";
        let new = model("a", "new").edit(raw).unwrap();
        let config = Config::from_toml(&new).unwrap();
        assert_eq!(config.active().model, "new");
        assert!(new.starts_with("providers = [{"), "{new}");
    }

    #[test]
    fn what_cannot_be_the_default_is_refused_without_quoting_the_file() {
        assert!(DefaultPick::Provider("gone".into()).edit(CONFIG).is_err());
        assert!(model("gone", "m").edit(CONFIG).is_err());
        let broken = format!("{CONFIG}api_key = sk-secret\n");
        let err = DefaultPick::Effort(None).edit(&broken).unwrap_err();
        assert!(!format!("{err:#}").contains("secret"), "{err:#}");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_keeps_its_mode_and_a_link_stays_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("dotfiles")).unwrap();
        let real = dir.path().join("dotfiles/wizard.toml");
        let link = dir.path().join("config.toml");
        std::fs::write(&real, CONFIG).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let pick = DefaultPick::Provider("xai".into());
        assert!(pick.save_to(&link).unwrap());
        assert!(!pick.save_to(&link).unwrap(), "already the default");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        let files = std::fs::read_dir(dir.path().join("dotfiles")).unwrap();
        assert_eq!(files.count(), 1);
        assert!(pick.save_to(&dir.path().join("none.toml")).is_err());
    }
}

//! [`Config::save`] over a file somebody keeps: only what changed is written,
//! so comments, order, unknown keys and unset defaults stay as they were.

use anyhow::{Context, Result, bail};
use toml::{Table, Value};
use toml_edit::{DocumentMut, Item, TableLike};

use super::Config;

/// `raw` changed to mean `new`. What `raw` already means stays as written.
pub(super) fn merged(raw: &str, new: &Config) -> Result<String> {
    // Neither parse error is passed on: it quotes its line, which can hold a key.
    let (Ok(mut doc), Ok(old)) = (raw.parse::<DocumentMut>(), Config::from_toml(raw)) else {
        bail!("config.toml does not parse; fix it or move it aside, then try again");
    };
    let (old, want) = (table_of(&old)?, table_of(new)?);
    apply(doc.as_table_mut(), &old, &want);
    let out = same_newlines(raw, doc.to_string());
    // A key the file spells another way, or a table it could not take in part.
    let got = Config::from_toml(&out).ok().and_then(|c| table_of(&c).ok());
    if got.as_ref() != Some(&want) {
        bail!("could not change config.toml without rewriting it; make the change by hand");
    }
    Ok(out)
}

/// `out` with the line endings of `raw`, the text it was edited from.
pub(super) fn same_newlines(raw: &str, out: String) -> String {
    match raw.contains("\r\n") {
        true => out.replace("\r\n", "\n").replace('\n', "\r\n"),
        false => out,
    }
}

fn table_of(config: &Config) -> Result<Table> {
    Table::try_from(config).context("serializing config")
}

/// Make the changes that turn `old` into `new` in `doc`, the text `old` was read from.
fn apply(doc: &mut dyn TableLike, old: &Table, new: &Table) {
    for key in old.keys() {
        if !new.contains_key(key) {
            doc.remove(key);
        }
    }
    for (key, value) in new {
        let was = old.get(key);
        if was == Some(value) {
            continue;
        }
        match value {
            Value::Table(value) => {
                let empty = Table::new();
                let was = was.and_then(Value::as_table).unwrap_or(&empty);
                let item = doc
                    .entry(key)
                    .or_insert_with(|| Item::Table(toml_edit::Table::new()));
                if let Some(table) = item.as_table_like_mut() {
                    apply(table, was, value);
                }
            }
            Value::Array(rows) if !rows.is_empty() && rows.iter().all(Value::is_table) => {
                let was = was.and_then(Value::as_array);
                match doc.get_mut(key).and_then(Item::as_array_of_tables_mut) {
                    Some(doc) => apply_rows(doc, was.map_or(&[], Vec::as_slice), rows),
                    None => {
                        let mut all = toml_edit::ArrayOfTables::new();
                        apply_rows(&mut all, &[], rows);
                        doc.insert(key, Item::ArrayOfTables(all));
                    }
                }
            }
            value => set(doc, key, value),
        }
    }
}

/// [`apply`] for `[[rows]]`, matched by their `name`, or by position without one.
fn apply_rows(doc: &mut toml_edit::ArrayOfTables, old: &[Value], new: &[Value]) {
    let key = |name: Option<&str>, at: usize| name.map_or_else(|| at.to_string(), str::to_owned);
    let rows = |rows: &[Value]| -> Vec<(String, Table)> {
        rows.iter()
            .enumerate()
            .filter_map(|(at, row)| {
                let name = row.get("name").and_then(Value::as_str);
                Some((key(name, at), row.as_table()?.clone()))
            })
            .collect()
    };
    let (old, new) = (rows(old), rows(new));
    let named = |row: &toml_edit::Table, at| key(row.get("name").and_then(Item::as_str), at);
    let mut at = 0;
    doc.retain(|row| {
        let kept = new.iter().any(|(k, _)| *k == named(row, at));
        at += 1;
        kept
    });
    for (k, want) in &new {
        let found = (0..doc.len()).find(|&i| doc.get(i).is_some_and(|row| named(row, i) == *k));
        match found.and_then(|i| doc.get_mut(i)) {
            Some(row) => {
                let empty = Table::new();
                let was = old
                    .iter()
                    .find(|(o, _)| o == k)
                    .map_or(&empty, |(_, row)| row);
                apply(row, was, want);
            }
            None => {
                let mut row = toml_edit::Table::new();
                apply(&mut row, &Table::new(), want);
                doc.push(row);
            }
        }
    }
}

/// Set `key`, keeping the spacing and the comment around a value it replaces.
fn set(table: &mut dyn TableLike, key: &str, value: &Value) {
    let mut value = edit_value(value);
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

fn edit_value(value: &Value) -> toml_edit::Value {
    match value {
        Value::String(s) => s.as_str().into(),
        Value::Integer(i) => (*i).into(),
        Value::Float(f) => (*f).into(),
        Value::Boolean(b) => (*b).into(),
        Value::Datetime(d) => (*d).into(),
        Value::Array(a) => a
            .iter()
            .map(edit_value)
            .collect::<toml_edit::Array>()
            .into(),
        Value::Table(t) => t
            .iter()
            .map(|(k, v)| (k.as_str(), edit_value(v)))
            .collect::<toml_edit::InlineTable>()
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# my settings\nactive_provider = \"b\" # for now\nsomething_new = 1\n\n\
        [[providers]]\nname = \"a\" # first\nkind = \"openai\"\nbase_url = \"http://a\"\n\
        model = \"m\"\nmystery = true\n\n\
        [[providers]]\nname = \"b\"\nkind = \"openai\"\nbase_url = \"http://b\"\nmodel = \"n\"\n\n\
        # the look\n[ui]\nshow_thinking = false\n";

    #[test]
    fn nothing_changed_nothing_is_rewritten() {
        let config = Config::from_toml(FILE).unwrap();
        assert_eq!(merged(FILE, &config).unwrap(), FILE);
    }

    #[test]
    fn a_change_touches_only_its_own_key() {
        let mut config = Config::from_toml(FILE).unwrap();
        config.ui.skin = Some("codex".into());
        let new = merged(FILE, &config).unwrap();
        assert_eq!(
            new,
            FILE.replace(
                "[ui]\nshow_thinking = false\n",
                "[ui]\nshow_thinking = false\nskin = \"codex\"\n"
            )
        );

        config.providers[0].model = "m2".into();
        config.active_provider = Some("a".into());
        let new = merged(&new, &config).unwrap();
        assert!(new.contains("active_provider = \"a\" # for now"), "{new}");
        assert!(new.contains("model = \"m2\"\nmystery = true"), "{new}");
        assert!(new.contains("name = \"a\" # first"), "{new}");
    }

    #[test]
    fn providers_are_added_and_removed_by_name() {
        let mut config = Config::from_toml(FILE).unwrap();
        let mut third = config.providers[1].clone();
        third.name = "c".into();
        config.providers.remove(0);
        config.providers.push(third);
        let new = merged(FILE, &config).unwrap();
        assert!(!new.contains("name = \"a\""), "{new}");
        assert!(new.contains("name = \"c\""), "{new}");
        assert!(new.contains("# the look\n[ui]"), "{new}");
        assert!(new.contains("something_new = 1"), "{new}");
    }

    #[test]
    fn a_file_without_tables_gets_only_what_was_set() {
        let raw = "# mine\nmodel = \"m\"\n";
        let mut config = Config::from_toml(raw).unwrap();
        config.ui.skin = Some("codex".into());
        let new = merged(raw, &config).unwrap();
        assert!(new.starts_with(raw), "{new}");
        assert!(new.ends_with("[ui]\nskin = \"codex\"\n"), "{new}");
    }

    #[test]
    fn a_file_that_does_not_parse_is_left_alone() {
        let err = merged("api_key = \"sk-secret", &Config::default()).unwrap_err();
        assert!(!err.to_string().contains("secret"), "{err}");
    }

    #[test]
    fn crlf_line_endings_are_kept() {
        let raw = "# mine\r\nmodel = \"a\"\r\n";
        let mut new = Config::from_toml(raw).unwrap();
        new.model = "b".into();
        new.ui.skin = Some("pi".into());
        let out = merged(raw, &new).unwrap();
        assert!(out.starts_with("# mine\r\nmodel = \"b\"\r\n"), "{out:?}");
        assert_eq!(
            out.matches('\n').count(),
            out.matches("\r\n").count(),
            "{out:?}"
        );
    }
}

//! Keys in `config.toml` that no setting reads.
//!
//! They stay ignored, so a config written by an older or a newer Wizard keeps
//! loading. They are only named: a mistyped `modle` or an `api_key` on a
//! provider otherwise does nothing and says nothing. Free-form tables
//! (`[plugins]`, environment maps) deserialize into maps, so their keys are
//! never counted.

use serde::de::{self, DeserializeOwned, DeserializeSeed, Deserializer, Visitor};
use serde_ignored::Path;

/// Tables of `config.toml` that are not `Config`'s to read.
const READ_ELSEWHERE: [&str; 2] = ["plugins", "voice"];

/// One step from the top of the file to a value.
enum Step {
    Key(String),
    Item(usize),
}

fn steps(path: &Path<'_>, into: &mut Vec<Step>) {
    match path {
        Path::Root => {}
        Path::Seq { parent, index } => {
            steps(parent, into);
            into.push(Step::Item(*index));
        }
        Path::Map { parent, key } => {
            steps(parent, into);
            into.push(Step::Key(key.clone()));
        }
        Path::Some { parent }
        | Path::NewtypeStruct { parent }
        | Path::NewtypeVariant { parent } => steps(parent, into),
    }
}

/// What to say about each key of `raw` that `T` does not read. Empty for a
/// file that does not parse, which is reported as that.
pub(super) fn keys<T: DeserializeOwned>(raw: &str) -> Vec<String> {
    let mut ignored = Vec::new();
    let parsed: Result<T, _> = serde_ignored::deserialize(toml::Deserializer::new(raw), |path| {
        let mut at = Vec::new();
        steps(&path, &mut at);
        ignored.push(at);
    });
    if parsed.is_err() {
        return Vec::new();
    }
    ignored.retain(
        |at| !matches!(at.as_slice(), [Step::Key(key)] if READ_ELSEWHERE.contains(&key.as_str())),
    );
    ignored.iter().map(|at| describe::<T>(at)).collect()
}

fn describe<T: DeserializeOwned>(at: &[Step]) -> String {
    let mut name = String::new();
    for step in at {
        match step {
            Step::Key(key) if name.is_empty() => name.push_str(key),
            Step::Key(key) => name = format!("{name}.{key}"),
            Step::Item(index) => name = format!("{name}[{index}]"),
        }
    }
    let near = match at.split_last() {
        Some((Step::Key(key), parent)) => nearest(key, fields_at::<T>(parent)),
        _ => None,
    };
    match near {
        Some(near) => format!("unknown key `{name}` (did you mean `{near}`?)"),
        None => format!("unknown key `{name}`"),
    }
}

/// The known key `key` was most likely meant to be: the one it starts
/// (`api_key` for `api_key_env`), else the one a typo or two away.
fn nearest(key: &str, known: &[&'static str]) -> Option<&'static str> {
    let longer = format!("{key}_");
    known
        .iter()
        .find(|name| name.starts_with(&longer))
        .or_else(|| {
            known
                .iter()
                .map(|name| (edit_distance(key, name), name))
                .filter(|(distance, name)| *distance <= 2 && name.len() > *distance + 1)
                // `modle` is one swap from `model` and one dropped letter from `mode`
                .min_by_key(|(distance, name)| (*distance, name.len().abs_diff(key.len())))
                .map(|(_, name)| name)
        })
        .copied()
}

/// How many single-character edits, or swaps of neighbours, turn `a` into `b`.
pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    // one row of the table per character of `a`, and the one before for swaps
    let mut before = vec![0; b.len() + 1];
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut next = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            next[j] = (next[j - 1] + 1).min(row[j] + 1).min(row[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                next[j] = next[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut row, next);
    }
    row[b.len()]
}

/// The field names of the struct found at `at` inside `T`, as its derived
/// `Deserialize` declares them.
fn fields_at<T: DeserializeOwned>(at: &[Step]) -> &'static [&'static str] {
    let mut found: &'static [&'static str] = &[];
    // It always fails: the walk stops as soon as it has the names.
    let _ = T::deserialize(Probe {
        at,
        found: &mut found,
    });
    found
}

/// A deserializer that holds nothing but the way down to one struct.
struct Probe<'a> {
    at: &'a [Step],
    found: &'a mut &'static [&'static str],
}

impl<'de> Deserializer<'de> for Probe<'_> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom("not on the way"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        if self.at.is_empty() {
            *self.found = fields;
        }
        self.deserialize_map(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.at.split_first() {
            Some((Step::Key(key), rest)) => visitor.visit_map(One {
                key: Some(key),
                value: Some(Probe {
                    at: rest,
                    found: self.found,
                }),
            }),
            _ => Err(de::Error::custom("not on the way")),
        }
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.at.split_first() {
            Some((Step::Item(_), rest)) => visitor.visit_seq(One {
                key: None,
                value: Some(Probe {
                    at: rest,
                    found: self.found,
                }),
            }),
            _ => Err(de::Error::custom("not on the way")),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf unit unit_struct tuple tuple_struct enum identifier ignored_any
    }
}

/// A table with one key, or a list with one item.
struct One<'a> {
    key: Option<&'a str>,
    value: Option<Probe<'a>>,
}

impl<'de> de::MapAccess<'de> for One<'_> {
    type Error = de::value::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        self.key
            .take()
            .map(|key| seed.deserialize(de::value::StrDeserializer::new(key)))
            .transpose()
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        match self.value.take() {
            Some(value) => seed.deserialize(value),
            None => Err(de::Error::custom("no value")),
        }
    }
}

impl<'de> de::SeqAccess<'de> for One<'_> {
    type Error = de::value::Error;

    fn next_element_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<Option<V::Value>, Self::Error> {
        self.value
            .take()
            .map(|value| seed.deserialize(value))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::keys;
    use crate::config::Config;

    #[test]
    fn a_mistyped_key_is_named_with_the_one_it_was_near() {
        let raw = "modle = \"x\"\n\n[[providers]]\nname = \"p\"\nkind = \"openai\"\n\
                   base_url = \"http://127.0.0.1:1\"\nmodel = \"m\"\napi_key = \"k\"\n\n[ui]\nsplsh = false\n\
                   \n[shell]\nzzzzzz = 1\n";
        assert_eq!(
            keys::<Config>(raw),
            [
                "unknown key `modle` (did you mean `model`?)",
                "unknown key `providers[0].api_key` (did you mean `api_key_env`?)",
                "unknown key `ui.splsh` (did you mean `splash`?)",
                "unknown key `shell.zzzzzz`",
            ]
        );
    }

    #[test]
    fn free_form_tables_and_known_keys_are_not_named() {
        let raw = "model = \"x\"\n[ui]\nvim = true\nsplash = false\n\
                   [voice]\nrecorder = \"arecord\"\n\
                   [plugins.anything]\nwhatever = { deep = 1 }\n";
        assert_eq!(keys::<Config>(raw), Vec::<String>::new());
    }
}

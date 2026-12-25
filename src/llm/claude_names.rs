//! Claude's model ids as people say them: `claude-opus-5-5` is Opus 5.5.

/// The family and version in a Claude model id, however it is qualified
/// (`us.anthropic.claude-haiku-4-5-20251001-v1:0`). A date is not a version.
fn parts(id: &str) -> Option<(&str, String)> {
    let mut words = id.split_once("claude-")?.1.split(['-', '[', '@', ':']);
    let family = words.next()?;
    if family.is_empty() || !family.bytes().all(|b| b.is_ascii_lowercase()) {
        return None;
    }
    let version: Vec<&str> = words
        .take_while(|w| matches!(w.len(), 1 | 2) && w.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    (!version.is_empty()).then(|| (family, version.join(".")))
}

/// The model a bare alias stands for in the Claude Code release Wizard follows.
/// A reply that names its model wins over this.
pub fn full_id(alias: &str) -> Option<&'static str> {
    match alias {
        "sonnet" => Some("claude-sonnet-5-6"),
        "opus" => Some("claude-opus-5-6"),
        "haiku" => Some("claude-haiku-5-5"),
        "fable" => Some("claude-fable-5-2"),
        _ => None,
    }
}

/// `Opus 5.5` for `claude-opus-5-5`, and `Opus 5.5 (opus)` for the alias
/// `opus` when `listed` has a model it can mean. `None` for anything else.
pub fn title(model: &str, listed: &[String]) -> Option<String> {
    let name = |(family, version): (&str, String)| {
        let (first, rest) = family.split_at(1);
        format!("{}{rest} {version}", first.to_ascii_uppercase())
    };
    if let Some(found) = parts(model) {
        let long = if model.ends_with("[1m]") { " (1M)" } else { "" };
        return Some(name(found) + long);
    }
    let meant = listed
        .iter()
        .filter_map(|id| parts(id))
        .find(|(family, _)| *family == model)?;
    Some(format!("{} ({model})", name(meant)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_aliases_have_a_name_and_a_version() {
        let listed = [
            "claude-opus-5-5".to_string(),
            "claude-fable-5-2".to_string(),
        ];
        let title = |model| title(model, &listed);
        for (model, want) in [
            ("claude-opus-5-5", Some("Opus 5.5")),
            ("claude-sonnet-5", Some("Sonnet 5")),
            ("claude-haiku-4-5-20251001", Some("Haiku 4.5")),
            ("us.anthropic.claude-haiku-4-5-v1:0", Some("Haiku 4.5")),
            ("claude-sonnet-5-5[1m]", Some("Sonnet 5.5 (1M)")),
            ("fable", Some("Fable 5.2 (fable)")),
            // nothing listed says which one it is
            ("haiku", None),
            ("gpt-5", None),
            ("claude-", None),
        ] {
            assert_eq!(title(model).as_deref(), want, "{model}");
        }
    }
}

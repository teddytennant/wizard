//! Wizard's answers to `/provider` and to a bare `/provider add`, read into rows a look can
//! draw, and the line that adds one. Wizard writes both in `src/config/providers.rs`, and it
//! is wizard that checks a key and stores it: a look only asks for what the row needs.

/// One configured provider: a `- name (kind) model[ @ url] · state[: what to do][ (current)]` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configured {
    pub name: String,
    pub kind: String,
    pub model: String,
    /// `ready`, `needs key`, `signed out`, `not installed` or `not running`.
    pub state: String,
    pub current: bool,
}

/// What has to be typed before a provider can be added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    Key,
    /// The account id, then the key.
    AccountAndKey,
    /// The server's base URL, then a key it may not want.
    Url,
}

/// One provider that can be added: a `- id · label · needs[ · found]` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addable {
    pub id: String,
    pub label: String,
    pub needs: Needs,
    /// What is already on the machine for it (an exported key, a running Ollama), or empty.
    pub found: String,
}

/// The id of the row for a server given by its base URL.
pub const SERVER: &str = "url";

/// The configured providers out of wizard's answer to `/provider`. `None` when the text is
/// not that answer.
pub fn configured(text: &str) -> Option<Vec<Configured>> {
    let text = text.trim_start();
    if !text.starts_with("configured providers:") && !text.starts_with("no provider is set up.") {
        return None;
    }
    let rows = text.lines().filter_map(|line| {
        let line = line.strip_prefix("- ")?;
        let (line, current) = match line.strip_suffix("(current)") {
            Some(rest) => (rest.trim_end(), true),
            None => (line, false),
        };
        let (name, rest) = line.split_once(" (")?;
        let (kind, rest) = rest.split_once(") ")?;
        // `ready`, or `needs key: what to do`
        let (model, state) = rest.split_once(" · ").unwrap_or((rest, ""));
        // no URL for a subscription, and a bare `@` from an older wizard
        let model = model.split_once(" @").map_or(model, |(model, _)| model);
        Some(Configured {
            name: name.to_string(),
            kind: kind.to_string(),
            model: model.trim().to_string(),
            state: state.split(':').next().unwrap_or("").trim().to_string(),
            current,
        })
    });
    Some(rows.collect())
}

/// The add menu out of wizard's answer to a bare `/provider add`. `None` when the text is not
/// that answer.
pub fn add_menu(text: &str) -> Option<Vec<Addable>> {
    let text = text.trim_start();
    if !text.starts_with("providers to add:") {
        return None;
    }
    let rows = text.lines().filter_map(|line| {
        let mut parts = line.strip_prefix("- ")?.split(" · ");
        let (id, label) = (parts.next()?, parts.next()?);
        let needs = match parts.next()? {
            // "nothing" is what an older wizard says
            "no key needed" | "nothing" => Needs::Nothing,
            "key" => Needs::Key,
            "account and key" => Needs::AccountAndKey,
            "url" => Needs::Url,
            _ => return None,
        };
        Some(Addable {
            id: id.to_string(),
            label: label.to_string(),
            needs,
            found: parts.next().unwrap_or("").to_string(),
        })
    });
    Some(rows.collect())
}

/// The `/provider add` line for `item` with what was typed for it. It holds the key, so it
/// is sent to wizard and nowhere else: not echoed, not kept in history.
pub fn add_command(item: &Addable, url: &str, account: &str, key: &str) -> String {
    let what = match item.needs {
        Needs::Url => url,
        _ => &item.id,
    };
    [what, key, account]
        .iter()
        .filter(|part| !part.is_empty())
        .fold("/provider add".to_string(), |line, part| {
            format!("{line} {part}")
        })
}

/// Whether wizard's answer to a `/provider add` says the provider went in.
pub fn added(answer: &str) -> bool {
    answer.trim_start().starts_with("added ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_answer_is_read_into_rows() {
        let text = "configured providers:\n- xai (xaioauth) grok-4.7 @ https://api.x.ai/v1 · signed out: wizard --login xai\n- claude-code (claudecode) opus @  · ready\n- cursor (cursor) auto · ready\n- claude (anthropic) claude-sonnet-5-5 @ https://api.anthropic.com · ready (current)\n\nfound here, not added yet:\n- /provider add openai · $OPENAI_API_KEY is set\n\n/provider add <name> [key] adds one.";
        let rows = configured(text).expect("parsed");
        let seen: Vec<(&str, &str, &str, &str, bool)> = rows
            .iter()
            .map(|r| {
                (
                    r.name.as_str(),
                    r.kind.as_str(),
                    r.model.as_str(),
                    r.state.as_str(),
                    r.current,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("xai", "xaioauth", "grok-4.7", "signed out", false),
                ("claude-code", "claudecode", "opus", "ready", false),
                ("cursor", "cursor", "auto", "ready", false),
                ("claude", "anthropic", "claude-sonnet-5-5", "ready", true),
            ]
        );
        assert_eq!(
            configured("no provider is set up.\n\n/provider add"),
            Some(Vec::new())
        );
        assert_eq!(configured("something else"), None);
    }

    #[test]
    fn the_add_menu_is_read_into_rows_and_back_into_a_command() {
        let text = "providers to add:\n- groq · Groq · nothing · $GROQ_API_KEY is set\n- openai · OpenAI · key\n- cloudflare · Cloudflare Workers AI · account and key\n- url · OpenAI-compatible server · url\n\nusage: /provider add <name> [key] [model]\nnames: xai, claude";
        let rows = add_menu(text).expect("parsed");
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].found, "$GROQ_API_KEY is set");
        assert_eq!(rows[0].needs, Needs::Nothing);
        assert_eq!(add_command(&rows[0], "", "", ""), "/provider add groq");
        assert_eq!(
            add_command(&rows[1], "", "", "sk-test"),
            "/provider add openai sk-test"
        );
        assert_eq!(
            add_command(&rows[2], "", "acct", "token"),
            "/provider add cloudflare token acct"
        );
        assert_eq!(rows[3].id, SERVER);
        assert_eq!(
            add_command(&rows[3], "http://127.0.0.1:8080/v1", "", ""),
            "/provider add http://127.0.0.1:8080/v1"
        );
        let claude = "providers to add:\n- claude-code · Claude subscription · no key needed\n";
        assert_eq!(add_menu(claude).expect("parsed")[0].needs, Needs::Nothing);
        assert_eq!(add_menu("configured providers:"), None);
    }

    #[test]
    fn an_answer_that_starts_with_added_is_a_success() {
        assert!(added("added openai\n\nswitched to model openai/gpt-x"));
        assert!(!added(
            "api.openai.com rejected that key (401). Nothing was added."
        ));
    }
}

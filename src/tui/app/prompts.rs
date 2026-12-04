//! Inline composer prompts and paused-turn modals: provider setup, the
//! plan-review modal, the interview modal, and a running command's console.

use crate::agent::{ConsoleGate, ConsoleWriter, InterviewQuestion, PlanVerdict, ultra};
use crate::config::ProviderKind;
use crate::config::providers;

/// One question of the inline add-provider prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptField {
    /// The base URL of an OpenAI-compatible server.
    BaseUrl,
    /// The Cloudflare account id.
    AccountId,
    /// A key, typed hidden.
    ApiKey,
}

/// An add-provider prompt in progress. Each queued [`PromptField`] is asked
/// in turn, and the last answer becomes a `/provider add`, so a provider
/// added from the menu and one added by typing the command go the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPrompt {
    /// What `/provider add` will be given: a name from the key list, or
    /// empty for a server, whose URL is asked for.
    pub(super) what: String,
    /// What the questions call it.
    pub(super) label: String,
    /// The variable its key is already exported in, if it is: enter on an
    /// empty key then uses it.
    pub(super) exported: Option<&'static str>,
    /// A server, which may take no key at all.
    pub(super) server: bool,
    pub(super) account: String,
    pub(super) key: String,
    /// Remaining fields to ask, in order.
    pub(super) queue: std::collections::VecDeque<PromptField>,
}

impl ProviderPrompt {
    /// Whether enter on an empty key goes on without one.
    pub(super) fn key_is_optional(&self) -> bool {
        self.server || self.exported.is_some()
    }

    /// The `/provider add` this prompt's answers make.
    pub(super) fn command(self) -> crate::commands::ProviderAction {
        let args = match self.what.as_str() {
            "cloudflare" => vec![self.key, self.account],
            _ => vec![self.key],
        };
        crate::commands::ProviderAction::Connect {
            what: self.what,
            args: args.into_iter().filter(|arg| !arg.is_empty()).collect(),
        }
    }
}

/// The last row of the provider picker, which opens the add menu. It starts
/// with [`PROVIDER_FOUND_MARK`], so del leaves it alone too.
pub(super) const PROVIDER_ADD_ROW: &str = "＋ Add provider…";

/// What a provider-picker row starts with when it is not a configured
/// provider but something found on this machine that enter adds.
pub(super) const PROVIDER_FOUND_MARK: &str = "＋ ";

/// Value of the final row in the `/ultra config` picker: the judge, which is
/// not a lens and must not land in the roster. It is deliberately the same
/// string as [`crate::agent::ultra::JUDGE_NAME`] — `lens_catalog` excludes that
/// name from the lens rows, so this row cannot collide with one of them.
pub(super) const ULTRA_JUDGE_ROW: &str = ultra::JUDGE_NAME;

/// What a row of the add-provider menu does when it is chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AddRow {
    /// The xAI browser sign-in, which adds the provider itself on success.
    XaiSignIn,
    /// Claude Code's own sign-in, on the plain terminal; see
    /// [`SetupSection::ClaudeCode`](super::SetupSection::ClaudeCode).
    ClaudeCode,
    /// `cursor-agent`'s own sign-in, on the plain terminal; see
    /// [`SetupSection::Cursor`](super::SetupSection::Cursor).
    Cursor,
    /// Ask what this prompt asks, then `/provider add`.
    Ask(ProviderPrompt),
    /// `/provider add ollama`: nothing to ask.
    Ollama,
}

/// One row of the add-provider menu.
pub(super) struct ProviderType {
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) row: AddRow,
}

/// The add-provider menu this build can carry out: the sign-ins, every
/// provider on [`providers::key_providers`], Ollama, and any
/// OpenAI-compatible server. A row whose backend is not compiled in is not
/// offered. The detail says what is already here: an exported key, a running
/// Ollama.
pub(super) fn provider_types(env: &dyn Fn(&str) -> Option<String>) -> Vec<ProviderType> {
    use std::collections::VecDeque;
    let installed = crate::llm::registry::kinds();
    let has = |kind: &ProviderKind| installed.contains(kind);
    let row = |label: &str, detail: &str, row| ProviderType {
        label: label.to_string(),
        detail: detail.to_string(),
        row,
    };
    let mut rows = Vec::new();
    if has(&ProviderKind::XAI_OAUTH) {
        rows.push(row(
            "xAI (Grok) sign-in",
            "in the browser",
            AddRow::XaiSignIn,
        ));
    }
    if has(&ProviderKind::CLAUDE_CODE) {
        rows.push(row(
            "Claude subscription",
            "through Claude Code",
            AddRow::ClaudeCode,
        ));
    }
    if has(&ProviderKind::CURSOR) {
        rows.push(row(
            "Cursor subscription",
            "through cursor-agent",
            AddRow::Cursor,
        ));
    }
    for keyed in providers::key_providers(&installed) {
        let exported = env(keyed.key_env)
            .filter(|value| !value.trim().is_empty())
            .map(|_| keyed.key_env);
        let mut queue = VecDeque::from([PromptField::ApiKey]);
        let detail = if keyed.kind == ProviderKind::CLOUDFLARE {
            queue.push_front(PromptField::AccountId);
            "account id and API token".to_string()
        } else if let Some(var) = exported {
            format!("${var} is set")
        } else {
            "API key".to_string()
        };
        rows.push(row(
            keyed.label,
            &detail,
            AddRow::Ask(ProviderPrompt {
                what: keyed.name.to_string(),
                label: keyed.label.to_string(),
                exported,
                server: false,
                account: String::new(),
                key: String::new(),
                queue,
            }),
        ));
    }
    if has(&ProviderKind::OLLAMA) {
        rows.push(row("Ollama", "models on this machine", AddRow::Ollama));
    }
    if has(&ProviderKind::OPENAI) {
        rows.push(row(
            "OpenAI-compatible server",
            "llama.cpp, LM Studio, vLLM, any /v1",
            AddRow::Ask(ProviderPrompt {
                what: String::new(),
                label: "the server".to_string(),
                exported: None,
                server: true,
                account: String::new(),
                key: String::new(),
                queue: VecDeque::from([PromptField::BaseUrl, PromptField::ApiKey]),
            }),
        ));
    }
    rows
}

/// The `web_search` backend menu (`/settings`): `(id, label, detail)`. The id
/// is what gets written to `[web] search_backend` and (for keyed backends) the
/// `~/.wizard/credentials.toml` key name; the order is the display order.
pub(super) const WEB_BACKENDS: &[(&str, &str, &str)] = &[
    (
        "auto",
        "Automatic",
        "Grok when signed in with xAI, else DuckDuckGo",
    ),
    ("duckduckgo", "DuckDuckGo", "free · no API key"),
    ("brave", "Brave Search", "API key · brave.com/search/api"),
    ("tavily", "Tavily", "API key · tavily.com"),
    ("exa", "Exa", "API key · exa.ai"),
    ("serper", "Serper (Google)", "API key · serper.dev"),
    ("xai", "xAI (Grok)", "sign in with xAI, or API key"),
];

/// Display label for a `web_search` backend id (falls back to the id itself).
pub(super) fn web_backend_label(id: &str) -> &str {
    match id {
        "grok" => "xAI (Grok)",
        other => WEB_BACKENDS
            .iter()
            .find(|(value, _, _)| *value == other)
            .map(|(_, label, _)| *label)
            .unwrap_or(other),
    }
}

/// Whether a keyed `web_search` backend needs a pasted API key (vs DuckDuckGo,
/// which needs none, and xAI, which can use the OAuth session).
pub(super) fn web_backend_needs_key(id: &str) -> bool {
    matches!(id, "brave" | "tavily" | "exa" | "serper")
}

/// Whether an xAI OAuth session already exists on disk (`wizard --login xai`),
/// so web search can reuse it without a fresh sign-in.
pub(super) fn xai_oauth_session_present() -> bool {
    crate::llm::xai_oauth::token_path()
        .map(|path| path.exists())
        .unwrap_or(false)
}

/// The question shown when collecting `field` for the in-progress `prompt`.
pub(super) fn prompt_question(field: PromptField, prompt: &ProviderPrompt) -> String {
    match field {
        PromptField::BaseUrl => {
            "Base URL of the server, like http://127.0.0.1:8080/v1, then enter (esc cancels):"
                .to_string()
        }
        PromptField::AccountId => {
            "Cloudflare account id (dashboard, Workers AI), then enter (esc cancels):".to_string()
        }
        PromptField::ApiKey => match prompt.exported {
            Some(var) => format!(
                "Paste a key for {}, or enter alone to use ${var} (input hidden):",
                prompt.label
            ),
            None if prompt.key_is_optional() => format!(
                "Paste the key for {}, or enter alone if it takes none (input hidden):",
                prompt.label
            ),
            None => format!(
                "Paste your {} key, then enter (input hidden, esc cancels):",
                prompt.label
            ),
        },
    }
}

/// In-flight plan review (plan mode): the model called `exit_plan` and the
/// turn is paused inside the tool until a [`PlanVerdict`] is sent back.
#[derive(Debug)]
pub struct PlanReview {
    /// The plan markdown, rendered in the review modal.
    pub plan: String,
    /// Verdict channel back into the paused `exit_plan` call; taken exactly
    /// once when the review finishes.
    pub(super) respond: Option<tokio::sync::oneshot::Sender<PlanVerdict>>,
    /// `Some` while collecting rejection feedback (the text typed so far).
    pub feedback: Option<String>,
    /// Scroll offset from the top of the plan.
    pub scroll: u16,
}

/// In-flight interview (plan mode): the model called `interview` and the turn
/// is paused inside the tool until the user answers every question or
/// dismisses the modal.
#[derive(Debug)]
pub struct Interview {
    /// The questions, in order.
    pub questions: Vec<InterviewQuestion>,
    /// Answers collected so far, one per answered question (parallel to
    /// `questions[..current]`).
    pub answers: Vec<String>,
    /// Index of the question currently being answered.
    pub current: usize,
    /// The answer being typed for the current question.
    pub input: String,
    /// Answer channel back into the paused `interview` call; taken exactly
    /// once when the interview finishes (`Some(answers)`) or is dismissed
    /// (`None`).
    pub(super) respond: Option<tokio::sync::oneshot::Sender<Option<Vec<String>>>>,
}

impl Interview {
    /// The question now being answered, if any remain.
    pub fn current_question(&self) -> Option<&InterviewQuestion> {
        self.questions.get(self.current)
    }
}

/// A running foreground shell command whose stdin this composer is driving
/// ([`AgentEvent::ConsoleOpened`](crate::agent::AgentEvent::ConsoleOpened)).
///
/// This is not a modal. The transcript keeps scrolling, the agent keeps
/// working, and the only thing that changes is where Enter goes, which is
/// exactly why the composer has to *say* it changed, and why
/// [`crate::tui::ui::draw`] repaints the prompt glyph, the rule above it and the
/// status hints for as long as this is `Some`. A composer that quietly meant
/// something else would be a worse bug than the one consoles fix.
#[derive(Debug)]
pub struct Console {
    /// The command line, so the banner can name what is being typed at.
    pub command: String,
    /// The ticket this console arrived on. Kept so a `ConsoleClosed` for some
    /// *other* command cannot close this one, two `execute` calls in one turn
    /// are sequential today, but "today" is not a thing to key correctness on.
    pub gate: ConsoleGate,
    /// Writer into the child's stdin. Dropping it detaches: the command keeps
    /// running, and its timeout clock, stopped while somebody was there to
    /// answer it, starts again.
    pub(super) writer: ConsoleWriter,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn prompt_for(label: &str, env: &dyn Fn(&str) -> Option<String>) -> ProviderPrompt {
        provider_types(env)
            .into_iter()
            .find_map(|row| match row.row {
                AddRow::Ask(prompt) if row.label == label => Some(prompt),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no `{label}` row"))
    }

    /// A row whose backend is not compiled in would collect a key and then
    /// fail at the first turn, with the key already on disk.
    #[test]
    fn the_add_provider_menu_offers_a_backend_exactly_when_its_plugin_is_compiled_in() {
        let labels: Vec<String> = provider_types(&no_env)
            .into_iter()
            .map(|row| row.label)
            .collect();
        for (compiled_in, label) in [
            (cfg!(feature = "provider-anthropic"), "Anthropic (Claude)"),
            (
                cfg!(feature = "provider-claude-code"),
                "Claude subscription",
            ),
            (
                cfg!(feature = "provider-cloudflare"),
                "Cloudflare Workers AI",
            ),
            (cfg!(feature = "provider-cursor"), "Cursor subscription"),
            (cfg!(feature = "provider-ollama"), "Ollama"),
            (cfg!(feature = "provider-openai"), "OpenAI"),
            (cfg!(feature = "provider-openai"), "OpenRouter"),
            (
                cfg!(feature = "provider-openai"),
                "OpenAI-compatible server",
            ),
            (cfg!(feature = "provider-xai"), "xAI (Grok)"),
            (cfg!(feature = "provider-xai"), "xAI (Grok) sign-in"),
        ] {
            assert_eq!(
                labels.iter().any(|row| row == label),
                compiled_in,
                "`{label}` in the add-provider menu"
            );
        }
    }

    /// The menu asks for a key and nothing else: the model and the URL come
    /// from the list, and an exported key needs no typing at all.
    #[test]
    #[cfg(feature = "provider-openai")]
    fn a_keyed_row_asks_only_for_the_key() {
        use crate::commands::ProviderAction;
        let mut prompt = prompt_for("OpenAI", &no_env);
        assert_eq!(prompt.queue, [PromptField::ApiKey]);
        assert!(!prompt.key_is_optional());
        prompt.key = "sk-test".to_string();
        assert_eq!(
            prompt.command(),
            ProviderAction::Connect {
                what: "openai".to_string(),
                args: vec!["sk-test".to_string()],
            }
        );

        let env = |name: &str| (name == "OPENAI_API_KEY").then(|| "sk-env".to_string());
        let exported = prompt_for("OpenAI", &env);
        assert!(exported.key_is_optional());
        assert!(prompt_question(PromptField::ApiKey, &exported).contains("$OPENAI_API_KEY"));
        assert_eq!(
            exported.command(),
            ProviderAction::Connect {
                what: "openai".to_string(),
                args: Vec::new(),
            }
        );
    }

    /// A server is asked for its URL and a key it may not want. The old
    /// prompt cancelled on an empty key, so a keyless local server could not
    /// be added from the menu at all.
    #[test]
    #[cfg(feature = "provider-openai")]
    fn a_server_row_asks_for_the_url_and_an_optional_key() {
        use crate::commands::ProviderAction;
        let mut prompt = prompt_for("OpenAI-compatible server", &no_env);
        assert_eq!(prompt.queue, [PromptField::BaseUrl, PromptField::ApiKey]);
        // as the URL answer leaves it
        prompt.what = "http://127.0.0.1:8080/v1".to_string();
        assert!(prompt.key_is_optional());
        assert!(prompt_question(PromptField::ApiKey, &prompt).contains("if it takes none"));
        assert_eq!(
            prompt.command(),
            ProviderAction::Connect {
                what: "http://127.0.0.1:8080/v1".to_string(),
                args: Vec::new(),
            }
        );
    }

    #[test]
    #[cfg(feature = "provider-cloudflare")]
    fn cloudflare_asks_for_the_account_then_the_token() {
        use crate::commands::ProviderAction;
        let mut prompt = prompt_for("Cloudflare Workers AI", &no_env);
        assert_eq!(prompt.queue, [PromptField::AccountId, PromptField::ApiKey]);
        prompt.account = "acct".to_string();
        prompt.key = "token".to_string();
        assert_eq!(
            prompt.command(),
            ProviderAction::Connect {
                what: "cloudflare".to_string(),
                args: vec!["token".to_string(), "acct".to_string()],
            }
        );
    }
}

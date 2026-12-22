//! What an ACP client can choose per session: the model (every configured
//! provider, with the models it can run), the reasoning effort, and the mode.
//!
//! A model is named `<provider>/<model>`, where `<provider>` is the `name` of
//! a `[[providers]]` entry in `~/.wizard/config.toml` — or `local` when none
//! is configured and Wizard falls back to its llama.cpp default. Provider
//! names never contain a `/`, so the id splits at its first one and the model
//! part keeps any slashes of its own (`openrouter/anthropic/claude-sonnet-5`).
//!
//! A choice applies to its session. The client's pick is recorded in a
//! [`Selection`] and the session's agent is built from a copy of the config
//! with that selection applied, so a session running a different model does
//! not rewrite `active_provider` for the TUI or any other session. The full
//! looks ask for the user's picks to be saved as the default as well, which is
//! [`crate::config::defaults`].
//!
//! The model list comes from each provider's own `list_models`, fetched off
//! the request path and cached in `~/.wizard/cache/acp-models.json`, so a
//! `session/new` answers without waiting on the network once the cache is
//! warm. A provider's configured model is always offered, cached or not.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use agent_client_protocol::schema::v1::{
    SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOption,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::agent::permissions::PermissionMode;
use crate::config::{Config, Mode, ProviderConfig, ProviderKind, ReasoningEffort};

/// Config option id for the model select (category `model`).
pub(super) const MODEL_OPTION: &str = "model";
/// Config option id for the reasoning-effort select (category `thought_level`).
pub(super) const EFFORT_OPTION: &str = "thought_level";
/// Config option id for Wizard's genie, sovereign or chat mode. Deliberately not
/// category `mode`: ACP clients read that one as a permission mode, and
/// Wizard never asks for permission in either.
pub(super) const MODE_OPTION: &str = "wizard_mode";
/// Config option id for the permission mode, advertised only while permissions
/// are on (a mode, rule or sandbox was asked for; Wizard asks nothing
/// otherwise). Category `mode`, the one ACP clients read as a permission mode.
pub(super) const PERMISSION_OPTION: &str = "permission_mode";
/// Config option id for the `web_search` backend.
pub(super) const SEARCH_OPTION: &str = "search_backend";

/// Every backend name `search_backend` accepts, `xai` aside (it is read as
/// `grok`).
const SEARCH_BACKENDS: [&str; 7] = [
    "auto",
    "grok",
    "duckduckgo",
    "brave",
    "tavily",
    "exa",
    "serper",
];

/// The effort value that leaves the provider's default in place.
const EFFORT_DEFAULT: &str = "default";

/// How long a cached model list is trusted before a background refresh.
const CATALOG_TTL: Duration = Duration::from_secs(12 * 60 * 60);

/// Bound on one provider's `list_models` during a refresh.
const LIST_TIMEOUT: Duration = Duration::from_secs(8);

/// One provider's models, or `None` when it failed or did not answer within
/// [`LIST_TIMEOUT`].
pub(super) async fn fetch(provider: &ProviderConfig) -> Option<Vec<String>> {
    // One with no key or no server would only spend the timeout.
    if !ready(provider) {
        return None;
    }
    let listed = async {
        let client = provider.build()?;
        client.list_models().await
    };
    match tokio::time::timeout(LIST_TIMEOUT, listed).await {
        Ok(Ok(models)) => Some(models),
        Ok(Err(err)) => {
            tracing::debug!("acp: listing models for {} failed: {err:#}", provider.name);
            None
        }
        Err(_) => {
            tracing::debug!("acp: listing models for {} timed out", provider.name);
            None
        }
    }
}

/// What one session runs: a provider and model, an effort, and a mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Selection {
    pub provider: String,
    pub model: String,
    pub effort: Option<ReasoningEffort>,
    pub mode: Mode,
    /// `[web] search_backend` for this session, as chosen (`auto` stays
    /// `auto`; what it resolves to is shown in the option's description).
    pub search_backend: String,
    /// The permission mode in force, `None` while permissions are off. Set
    /// from the session's own policy once its agent is built.
    pub permission: Option<PermissionMode>,
}

impl Selection {
    /// The config's own defaults: the active provider and its model.
    pub fn from_config(config: &Config) -> Self {
        let active = config.active();
        Self {
            provider: active.name,
            model: active.model,
            effort: config.reasoning_effort,
            mode: config.mode,
            search_backend: parse_search_backend(&config.web.search_backend)
                .unwrap_or_else(|| config.web.search_backend.trim().to_ascii_lowercase()),
            permission: None,
        }
    }

    /// `<provider>/<model>`, the id the model select carries.
    pub fn model_id(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    /// A copy of `config` that builds an agent for this selection.
    pub fn apply(&self, config: &Config) -> Config {
        let mut config = config.clone();
        config.reasoning_effort = self.effort;
        config.mode = self.mode;
        config.web.search_backend = self.search_backend.clone();
        match config
            .providers
            .iter_mut()
            .find(|provider| provider.name == self.provider)
        {
            Some(provider) => {
                provider.model = self.model.clone();
                config.active_provider = Some(self.provider.clone());
            }
            // No providers configured: `Config::active` synthesizes the local
            // default from the legacy `model` field.
            None => config.model = self.model.clone(),
        }
        config
    }
}

/// The providers a session can pick from: every configured one, or the
/// synthesized local default when there are none.
pub(super) fn providers(config: &Config) -> Vec<ProviderConfig> {
    if config.providers.is_empty() {
        vec![config.active()]
    } else {
        config.providers.clone()
    }
}

/// Whether `provider` can take a turn as this machine sees it; see
/// [`crate::config::providers::state`].
fn ready(provider: &ProviderConfig) -> bool {
    use crate::config::providers::{State, state};
    state(provider) == State::Ready
}

/// Split a `<provider>/<model>` id against the configured providers. `None`
/// when it names no provider this config has, or no model.
pub(super) fn parse_model_id(id: &str, config: &Config) -> Option<(String, String)> {
    let (provider, model) = id.split_once('/')?;
    if model.trim().is_empty() {
        return None;
    }
    providers(config)
        .iter()
        .any(|p| p.name == provider)
        .then(|| (provider.to_string(), model.to_string()))
}

/// Parse an effort select value: `Some(None)` is the provider default.
pub(super) fn parse_effort(value: &str) -> Option<Option<ReasoningEffort>> {
    Some(match value {
        EFFORT_DEFAULT => None,
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" => Some(ReasoningEffort::Xhigh),
        _ => return None,
    })
}

/// Parse a mode select value.
pub(super) fn parse_mode(value: &str) -> Option<Mode> {
    Mode::parse(value)
}

/// The permission modes a client may pick between, in the order Shift+Tab
/// walks them. `plan` is left out: Wizard's plan mode is its own switch
/// (`/plan`), not a permission mode.
pub(super) const PERMISSION_CHOICES: [(PermissionMode, &str, &str); 5] = [
    (
        PermissionMode::Default,
        "Default",
        "Asks before edits, commands, the web and MCP tools",
    ),
    (
        PermissionMode::AcceptEdits,
        "Accept edits",
        "File edits in the project run; other side effects ask",
    ),
    (
        PermissionMode::Auto,
        "Auto",
        "A short model call judges each edit, command and web call against your request",
    ),
    (
        PermissionMode::DontAsk,
        "Don't ask",
        "Read-only calls and calls an allow rule names; everything else is refused",
    ),
    (
        PermissionMode::BypassPermissions,
        "Bypass permissions",
        "Nothing is checked except deny and ask rules",
    ),
];

/// Parse a `permission_mode` value.
pub(super) fn parse_permission(value: &str) -> Option<PermissionMode> {
    PERMISSION_CHOICES
        .iter()
        .map(|(mode, _, _)| *mode)
        .find(|mode| mode.as_str() == value)
}

fn mode_value(mode: Mode) -> &'static str {
    mode.as_str()
}

/// Parse a `search_backend` value: one of [`SEARCH_BACKENDS`], any case, with
/// `xai` read as `grok` and a blank as `auto`.
pub(super) fn parse_search_backend(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let value = match value.as_str() {
        "" => "auto",
        "xai" => "grok",
        other => other,
    };
    SEARCH_BACKENDS.contains(&value).then(|| value.to_string())
}

/// The `search_backend` select: automatic, Grok and DuckDuckGo always, and a
/// keyed backend only when it is the one selected (a client cannot supply the
/// key, so offering the others would offer a search that fails).
fn search_choices(selection: &Selection, xai_credentials: bool) -> Vec<SessionConfigSelectOption> {
    let resolved = crate::config::resolve_search_backend("auto", xai_credentials);
    let auto = format!("Grok when signed in with xAI, else DuckDuckGo (now: {resolved})");
    let mut rows = vec![
        SessionConfigSelectOption::new("auto", "Automatic").description(auto),
        SessionConfigSelectOption::new("grok", "Grok")
            .description("xAI's server-side web search, with your xAI sign-in or key".to_string()),
        SessionConfigSelectOption::new("duckduckgo", "DuckDuckGo")
            .description("No key needed".to_string()),
    ];
    if !matches!(
        selection.search_backend.as_str(),
        "auto" | "grok" | "duckduckgo"
    ) {
        rows.push(
            SessionConfigSelectOption::new(
                selection.search_backend.clone(),
                selection.search_backend.clone(),
            )
            .description("From your config, with its stored API key".to_string()),
        );
    }
    rows
}

/// Whether a tag from a provider's model list is something the agent can chat
/// with. `/models` endpoints also list image, video, speech, and embedding
/// models, which would only fail the first turn.
pub(super) fn is_chat_model(tag: &str) -> bool {
    const NOT_CHAT: [&str; 12] = [
        "image",
        "imagine",
        "video",
        "embed",
        "tts",
        "whisper",
        "audio",
        "realtime",
        "transcribe",
        "moderation",
        "dall-e",
        "speech",
    ];
    let tag = tag.trim().to_ascii_lowercase();
    !tag.is_empty() && !NOT_CHAT.iter().any(|word| tag.contains(word))
}

/// Bumped when a stored list's meaning changes (2: lists are newest first; 3:
/// Claude Code's are ids; 4: Cursor's are not cut at 60), so an older cache is
/// refetched instead of shown.
const CATALOG_VERSION: u32 = 4;

/// Model tags per provider, as the providers themselves listed them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Catalog {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    providers: BTreeMap<String, CatalogEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CatalogEntry {
    /// `<kind>|<base_url>`: a provider renamed onto another backend is
    /// refetched rather than offered the old backend's models.
    fingerprint: String,
    /// Unix seconds of the fetch.
    fetched_at: u64,
    models: Vec<String>,
}

fn fingerprint(provider: &ProviderConfig) -> String {
    format!("{}|{}", provider.kind.as_str(), provider.base_url)
}

pub(super) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

impl Catalog {
    /// `~/.wizard/cache/acp-models.json`.
    pub fn path() -> Result<PathBuf> {
        Ok(Config::wizard_dir()?.join("cache").join("acp-models.json"))
    }

    /// The cached catalog, or an empty one when there is none or it is
    /// unreadable (a cache is never worth failing a session over).
    pub fn load() -> Self {
        Self::path()
            .ok()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .filter(|catalog| catalog.version == CATALOG_VERSION)
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).context("serializing model catalog")?;
        let staging = path.with_extension("json.tmp");
        std::fs::write(&staging, text).with_context(|| format!("writing {}", staging.display()))?;
        std::fs::rename(&staging, &path).with_context(|| format!("writing {}", path.display()))
    }

    fn entry(&self, provider: &ProviderConfig) -> Option<&CatalogEntry> {
        self.providers
            .get(&provider.name)
            .filter(|entry| entry.fingerprint == fingerprint(provider))
    }

    /// Whether some configured provider has never been listed, so a
    /// `session/new` would offer only its configured model.
    pub fn is_missing_any(&self, config: &Config) -> bool {
        providers(config).iter().any(|p| self.entry(p).is_none())
    }

    /// Whether a background refresh is due: something is missing, or the
    /// oldest list is past its TTL.
    pub fn needs_refresh(&self, config: &Config, now: u64) -> bool {
        providers(config).iter().any(|p| match self.entry(p) {
            None => true,
            Some(entry) => now.saturating_sub(entry.fetched_at) > CATALOG_TTL.as_secs(),
        })
    }

    /// List every provider's models concurrently. A provider that fails or
    /// times out keeps its previous list, if it had one.
    pub async fn refresh(&self, config: &Config) -> Self {
        let fetches = providers(config).into_iter().map(|provider| async move {
            let models = fetch(&provider).await;
            (provider, models)
        });
        let now = now_secs();
        let mut next = Self {
            version: CATALOG_VERSION,
            ..Self::default()
        };
        for (provider, models) in futures_util::future::join_all(fetches).await {
            match models {
                Some(models) => next.record(&provider, models, now),
                None => {
                    if let Some(previous) = self.entry(&provider) {
                        next.providers
                            .insert(provider.name.clone(), previous.clone());
                    }
                }
            }
        }
        next
    }

    /// Put what `provider` listed in the catalog: its chat models, newest
    /// first, at most [`ProviderConfig::model_list_cap`].
    pub fn record(&mut self, provider: &ProviderConfig, models: Vec<String>, fetched_at: u64) {
        let mut kept: Vec<String> = Vec::new();
        for tag in models {
            if is_chat_model(&tag) && !kept.contains(&tag) {
                kept.push(tag);
            }
        }
        kept.truncate(provider.model_list_cap());
        self.version = CATALOG_VERSION;
        self.providers.insert(
            provider.name.clone(),
            CatalogEntry {
                fingerprint: fingerprint(provider),
                fetched_at,
                models: kept,
            },
        );
    }

    /// Drop the lists of providers `config` no longer has.
    pub fn retain_configured(&mut self, config: &Config) {
        let names: Vec<String> = providers(config).into_iter().map(|p| p.name).collect();
        self.providers.retain(|name, _| names.contains(name));
    }

    /// Drop `name`'s list, so the next refresh asks that provider again.
    /// Returns whether there was one.
    pub fn forget(&mut self, name: &str) -> bool {
        self.providers.remove(name).is_some()
    }

    #[cfg(test)]
    fn with(mut self, provider: &ProviderConfig, fetched_at: u64, models: &[&str]) -> Self {
        self.providers.insert(
            provider.name.clone(),
            CatalogEntry {
                fingerprint: fingerprint(provider),
                fetched_at,
                models: models.iter().map(|m| m.to_string()).collect(),
            },
        );
        self
    }
}

/// One row of the model select.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Choice {
    pub id: String,
    pub label: String,
    pub description: String,
}

/// Every model a session can pick: the selected provider first, then the
/// rest that are `ready`, in config order; within a provider, what it listed
/// (newest first), then its configured model and the current selection when
/// it didn't list them, the selection is always present. A provider with no
/// key or no server is left out: its models could only fail.
pub(super) fn choices(
    config: &Config,
    catalog: &Catalog,
    selection: &Selection,
    ready: &dyn Fn(&ProviderConfig) -> bool,
) -> Vec<Choice> {
    let mut providers = providers(config);
    providers.retain(|p| p.name == selection.provider || ready(p));
    providers.sort_by_key(|p| p.name != selection.provider);
    let mut rows: Vec<(ProviderConfig, String)> = Vec::new();
    for provider in providers {
        let mut tags = Vec::new();
        if let Some(entry) = catalog.entry(&provider) {
            tags.extend(entry.models.iter().cloned());
        }
        tags.push(provider.model.clone());
        if provider.name == selection.provider {
            tags.push(selection.model.clone());
        }
        let mut seen: Vec<String> = Vec::new();
        for tag in tags {
            if tag.trim().is_empty() || seen.contains(&tag) {
                continue;
            }
            seen.push(tag.clone());
            rows.push((provider.clone(), tag));
        }
    }
    rows.iter()
        .map(|(provider, tag)| {
            // The same tag under two providers (an API key and an account on
            // one vendor) needs the provider to tell the rows apart.
            let shared = rows
                .iter()
                .filter(|(other, other_tag)| other_tag == tag && other.name != provider.name)
                .count()
                > 0;
            let named = (provider.kind == ProviderKind::CLAUDE_CODE)
                .then(|| {
                    let listed = catalog.entry(provider).map_or(&[][..], |e| &e.models);
                    crate::llm::claude_names::title(tag, listed)
                })
                .flatten();
            let name = named.as_ref().unwrap_or(tag);
            let label = if shared {
                format!("{name} ({})", provider.name)
            } else {
                name.clone()
            };
            let backend = provider
                .descriptor()
                .map(|descriptor| descriptor.display_name().to_string())
                .unwrap_or_else(|| provider.kind.as_str().to_string());
            let mut description = format!("{backend} · {}", provider.name);
            if named.is_some() {
                description.push_str(&format!(" · {tag}"));
            }
            if *tag == provider.model {
                description.push_str(" · configured");
            }
            Choice {
                id: format!("{}/{tag}", provider.name),
                label,
                description,
            }
        })
        .collect()
}

/// The config options a session advertises in `session/new`,
/// `session/load`, and every `session/set_config_option` answer.
pub(super) fn config_options(
    config: &Config,
    catalog: &Catalog,
    selection: &Selection,
) -> Vec<SessionConfigOption> {
    let models: Vec<SessionConfigSelectOption> = choices(config, catalog, selection, &ready)
        .into_iter()
        .map(|choice| {
            SessionConfigSelectOption::new(choice.id, choice.label).description(choice.description)
        })
        .collect();
    let efforts = [
        (EFFORT_DEFAULT, "Default", "The provider's own default"),
        ("low", "Low", "Fastest, least reasoning"),
        ("medium", "Medium", "Balanced"),
        ("high", "High", "Deeper reasoning"),
        (
            "xhigh",
            "Extra high",
            "Grok 4.6 and later; others treat it as high",
        ),
    ]
    .into_iter()
    .map(|(value, name, description)| {
        SessionConfigSelectOption::new(value, name).description(description.to_string())
    })
    .collect::<Vec<_>>();
    let modes = vec![
        SessionConfigSelectOption::new("genie", "Genie")
            .description("Interactive: acts on each request and reports back".to_string()),
        SessionConfigSelectOption::new("sovereign", "Sovereign")
            .description("Autonomous: keeps working toward the goal on its own".to_string()),
        SessionConfigSelectOption::new("chat", "Chat")
            .description("Conversation with web search; no file, shell or edit tools".to_string()),
    ];
    let permission = selection.permission.map(|current| {
        let choices = PERMISSION_CHOICES
            .iter()
            .map(|(mode, name, description)| {
                SessionConfigSelectOption::new(mode.as_str(), *name)
                    .description((*description).to_string())
            })
            .collect::<Vec<_>>();
        SessionConfigOption::select(PERMISSION_OPTION, "Permissions", current.as_str(), choices)
            .category(SessionConfigOptionCategory::Mode)
            .description("How tool calls are checked".to_string())
    });
    let mut options = vec![
        SessionConfigOption::select(MODEL_OPTION, "Model", selection.model_id(), models)
            .category(SessionConfigOptionCategory::Model)
            .description("Provider and model this session runs".to_string()),
        SessionConfigOption::select(
            EFFORT_OPTION,
            "Reasoning",
            selection
                .effort
                .map_or(EFFORT_DEFAULT, ReasoningEffort::as_str),
            efforts,
        )
        .category(SessionConfigOptionCategory::ThoughtLevel)
        .description(
            "Reasoning effort, for models that take one (Grok 4.x, GPT-5, o-series)".to_string(),
        ),
        SessionConfigOption::select(MODE_OPTION, "Mode", mode_value(selection.mode), modes)
            .description("Wizard's personality mode".to_string()),
        SessionConfigOption::select(
            SEARCH_OPTION,
            "Web search",
            selection.search_backend.clone(),
            search_choices(selection, crate::config::xai_search_credentials()),
        )
        .description("Backend the web_search tool uses".to_string()),
    ];
    options.extend(permission);
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, kind: &'static str, model: &str) -> ProviderConfig {
        ProviderConfig {
            name: name.to_string(),
            kind: ProviderKind::known(kind),
            base_url: format!("https://{name}.test/v1"),
            model: model.to_string(),
            api_key_env: None,
            gguf_path: None,
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        }
    }

    fn config(providers: Vec<ProviderConfig>, active: Option<&str>) -> Config {
        Config {
            providers,
            active_provider: active.map(str::to_string),
            ..Config::default()
        }
    }

    #[test]
    fn claude_codes_models_are_named_with_their_versions() {
        let claude = provider("claude-code", "claudecode", "opus");
        let config = config(vec![claude.clone()], None);
        let catalog = Catalog::default().with(&claude, 0, &["claude-opus-5-5", "claude-fable-5-2"]);
        let rows = choices(&config, &catalog, &Selection::from_config(&config), &|_| {
            true
        });
        let rows: Vec<_> = rows.iter().map(|r| (&*r.id, &*r.label)).collect();
        assert_eq!(
            rows,
            [
                ("claude-code/claude-opus-5-5", "Opus 5.5"),
                ("claude-code/claude-fable-5-2", "Fable 5.2"),
                ("claude-code/opus", "Opus 5.5 (opus)"),
            ]
        );
    }

    /// A provider with no key or no server used to be offered like any
    /// other, and picking one of its models could only fail.
    #[test]
    fn a_provider_that_is_not_ready_is_left_out_unless_the_session_is_on_it() {
        let config = config(
            vec![
                provider("xai", "xaioauth", "grok-4.6"),
                provider("chatgpt", "chatgptoauth", "gpt-5.6-sol"),
            ],
            Some("xai"),
        );
        let ids = |ready: &dyn Fn(&ProviderConfig) -> bool| -> Vec<String> {
            choices(
                &config,
                &Catalog::default(),
                &Selection::from_config(&config),
                ready,
            )
            .into_iter()
            .map(|choice| choice.id)
            .collect()
        };
        assert_eq!(ids(&|_| true), ["xai/grok-4.6", "chatgpt/gpt-5.6-sol"]);
        assert_eq!(ids(&|p| p.name != "chatgpt"), ["xai/grok-4.6"]);
        assert_eq!(ids(&|_| false), ["xai/grok-4.6"], "its own always stays");
    }

    #[test]
    fn a_selection_starts_from_the_active_provider_and_applies_to_a_copy() {
        let config = config(
            vec![
                provider("xai", "xaioauth", "grok-4.6"),
                provider("chatgpt", "chatgptoauth", "gpt-5.6-sol"),
            ],
            Some("xai"),
        );
        let mut selection = Selection::from_config(&config);
        assert_eq!(selection.model_id(), "xai/grok-4.6");

        selection.provider = "chatgpt".into();
        selection.model = "gpt-5.6-mini".into();
        selection.effort = Some(ReasoningEffort::High);
        selection.mode = Mode::Sovereign;
        let applied = selection.apply(&config);
        assert_eq!(applied.active().name, "chatgpt");
        assert_eq!(applied.active().model, "gpt-5.6-mini");
        assert_eq!(applied.reasoning_effort, Some(ReasoningEffort::High));
        assert_eq!(applied.mode, Mode::Sovereign);
        // The original is untouched: a session's pick is its own.
        assert_eq!(config.active().name, "xai");
        assert_eq!(config.active().model, "grok-4.6");
    }

    #[test]
    fn with_no_providers_the_local_default_is_the_one_choice() {
        let config = config(Vec::new(), None);
        let selection = Selection::from_config(&config);
        assert_eq!(selection.provider, "local");
        assert_eq!(
            parse_model_id("local/qwen3-coder:30b", &config),
            Some(("local".into(), "qwen3-coder:30b".into()))
        );
        let mut picked = selection.clone();
        picked.model = "qwen3-coder:30b".into();
        assert_eq!(picked.apply(&config).active().model, "qwen3-coder:30b");
    }

    #[test]
    fn model_ids_split_at_the_first_slash_and_name_a_configured_provider() {
        let config = config(
            vec![provider(
                "openrouter",
                "openrouter",
                "anthropic/claude-sonnet-5",
            )],
            None,
        );
        assert_eq!(
            parse_model_id("openrouter/anthropic/claude-sonnet-5", &config),
            Some(("openrouter".into(), "anthropic/claude-sonnet-5".into()))
        );
        assert_eq!(parse_model_id("elsewhere/gpt-5", &config), None);
        assert_eq!(parse_model_id("openrouter/", &config), None);
        assert_eq!(parse_model_id("no-slash", &config), None);
    }

    #[test]
    fn efforts_and_modes_parse_their_select_values() {
        assert_eq!(parse_effort("default"), Some(None));
        assert_eq!(parse_effort("xhigh"), Some(Some(ReasoningEffort::Xhigh)));
        assert_eq!(parse_effort("max"), None);
        assert_eq!(parse_mode("sovereign"), Some(Mode::Sovereign));
        assert_eq!(parse_mode("chat"), Some(Mode::Chat));
        assert_eq!(parse_mode("yolo"), None);
    }

    #[test]
    fn search_backends_parse_with_xai_read_as_grok() {
        assert_eq!(parse_search_backend("auto").as_deref(), Some("auto"));
        assert_eq!(parse_search_backend("").as_deref(), Some("auto"));
        assert_eq!(parse_search_backend("Grok").as_deref(), Some("grok"));
        assert_eq!(parse_search_backend("xai").as_deref(), Some("grok"));
        assert_eq!(
            parse_search_backend("duckduckgo").as_deref(),
            Some("duckduckgo")
        );
        assert_eq!(parse_search_backend("brave").as_deref(), Some("brave"));
        assert_eq!(parse_search_backend("bing"), None);
    }

    /// A session's search backend is its own, like its model: applied to the
    /// copy the agent is built from, never to the config it came from.
    #[test]
    fn a_selected_search_backend_applies_to_the_session_copy_only() {
        let mut config = config(vec![provider("xai", "xaioauth", "grok-4.6")], None);
        config.web.search_backend = "xai".into();
        let mut selection = Selection::from_config(&config);
        assert_eq!(selection.search_backend, "grok");

        selection.search_backend = "duckduckgo".into();
        selection.mode = Mode::Chat;
        let applied = selection.apply(&config);
        assert_eq!(applied.web.search_backend, "duckduckgo");
        assert_eq!(applied.mode, Mode::Chat);
        assert_eq!(config.web.search_backend, "xai");
    }

    #[test]
    fn the_search_select_says_what_auto_resolves_to() {
        let config = config(vec![provider("xai", "xaioauth", "grok-4.6")], None);
        let selection = Selection::from_config(&config);
        assert_eq!(selection.search_backend, "auto");
        let values = |rows: Vec<SessionConfigSelectOption>| -> Vec<serde_json::Value> {
            serde_json::to_value(rows)
                .unwrap()
                .as_array()
                .unwrap()
                .clone()
        };
        let signed_in = values(search_choices(&selection, true));
        let signed_out = values(search_choices(&selection, false));
        assert_eq!(signed_in.len(), 3);
        assert_eq!(signed_in[0]["value"], "auto");
        assert!(
            signed_in[0]["description"]
                .as_str()
                .unwrap()
                .ends_with("(now: grok)")
        );
        assert!(
            signed_out[0]["description"]
                .as_str()
                .unwrap()
                .ends_with("(now: duckduckgo)")
        );

        // A keyed backend from the config is offered only as the current pick.
        let mut keyed = selection.clone();
        keyed.search_backend = "brave".into();
        let rows = values(search_choices(&keyed, false));
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3]["value"], "brave");
    }

    #[test]
    fn only_chat_models_are_offered() {
        for tag in ["grok-4.6", "gpt-5.6-sol", "claude-opus-5-5", "qwen3:30b"] {
            assert!(is_chat_model(tag), "{tag}");
        }
        for tag in [
            "grok-imagine-image",
            "grok-2-image-1212",
            "text-embedding-3-large",
            "gpt-4o-mini-tts",
            "whisper-1",
            "",
        ] {
            assert!(!is_chat_model(tag), "{tag}");
        }
    }

    #[test]
    fn choices_put_the_selected_provider_first_newest_models_first() {
        let xai = provider("xai", "xaioauth", "grok-4.6");
        let key = provider("xai-key", "xai", "grok-4.6");
        let config = config(vec![key.clone(), xai.clone()], Some("xai"));
        let catalog = Catalog::default()
            .with(&xai, 1, &["grok-4.7", "grok-4.6", "grok-4.6-fast"])
            .with(&key, 1, &["grok-4.6"]);
        let selection = Selection::from_config(&config);
        let rows = choices(&config, &catalog, &selection, &|_| true);
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "xai/grok-4.7",
                "xai/grok-4.6",
                "xai/grok-4.6-fast",
                "xai-key/grok-4.6"
            ]
        );
        assert_eq!(rows[0].label, "grok-4.7");
        assert_eq!(rows[1].label, "grok-4.6 (xai)");
        assert!(rows[1].description.ends_with("· configured"));
    }

    #[test]
    fn an_unlisted_selection_follows_the_listed_models() {
        let xai = provider("xai", "xaioauth", "grok-legacy");
        let config = config(vec![xai.clone()], Some("xai"));
        let catalog = Catalog::default().with(&xai, 1, &["grok-4.7", "grok-4.6"]);
        let rows = choices(&config, &catalog, &Selection::from_config(&config), &|_| {
            true
        });
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["xai/grok-4.7", "xai/grok-4.6", "xai/grok-legacy"]);
    }

    #[test]
    fn cursor_keeps_every_model_it_lists() {
        // `cursor-agent models` puts gpt-6.3-astra past row 150.
        let listed: Vec<String> = (0..200).map(|i| format!("model-{i}")).collect();
        let mut catalog = Catalog::default();
        let cursor = provider("cursor", "cursor", "auto");
        catalog.record(&cursor, listed.clone(), 1);
        assert_eq!(catalog.providers["cursor"].models.len(), 200);
        let router = provider("openrouter", "openai", "auto");
        catalog.record(&router, listed, 1);
        assert_eq!(catalog.providers["openrouter"].models.len(), 60);
    }

    #[test]
    fn a_catalog_for_another_backend_is_not_offered() {
        let before = provider("main", "openai", "gpt-5.6");
        let mut after = before.clone();
        after.base_url = "http://127.0.0.1:11434".into();
        let catalog = Catalog::default().with(&before, 1, &["gpt-5.6", "gpt-5.6-mini"]);
        let config = config(vec![after], None);
        assert!(catalog.is_missing_any(&config));
        let rows = choices(&config, &catalog, &Selection::from_config(&config), &|_| {
            true
        });
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn a_stale_or_missing_list_is_due_for_refresh() {
        let xai = provider("xai", "xaioauth", "grok-4.6");
        let config = config(vec![xai.clone()], None);
        let now = 1_000_000;
        assert!(Catalog::default().needs_refresh(&config, now));
        let fresh = Catalog::default().with(&xai, now - 60, &["grok-4.6"]);
        assert!(!fresh.needs_refresh(&config, now));
        assert!(!fresh.is_missing_any(&config));
        let stale = Catalog::default().with(&xai, now - CATALOG_TTL.as_secs() - 1, &[]);
        assert!(stale.needs_refresh(&config, now));
    }

    #[test]
    fn the_options_carry_the_categories_clients_read() {
        let config = config(vec![provider("xai", "xaioauth", "grok-4.6")], None);
        let mut selection = Selection::from_config(&config);
        selection.effort = Some(ReasoningEffort::Medium);
        let options =
            serde_json::to_value(config_options(&config, &Catalog::default(), &selection)).unwrap();
        assert_eq!(options[0]["id"], MODEL_OPTION);
        assert_eq!(options[0]["category"], "model");
        assert_eq!(options[0]["type"], "select");
        assert_eq!(options[0]["currentValue"], "xai/grok-4.6");
        assert_eq!(options[0]["options"][0]["value"], "xai/grok-4.6");
        assert_eq!(options[1]["id"], EFFORT_OPTION);
        assert_eq!(options[1]["category"], "thought_level");
        assert_eq!(options[1]["currentValue"], "medium");
        assert_eq!(options[2]["id"], MODE_OPTION);
        assert!(options[2].get("category").is_none());
        assert_eq!(options[2]["currentValue"], "genie");
        let modes: Vec<&str> = options[2]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["value"].as_str().unwrap())
            .collect();
        assert_eq!(modes, ["genie", "sovereign", "chat"]);
        assert_eq!(options[3]["id"], SEARCH_OPTION);
        assert!(options[3].get("category").is_none());
        assert_eq!(options[3]["currentValue"], "auto");
        assert_eq!(
            options.as_array().unwrap().len(),
            4,
            "no permissions, no option"
        );
    }

    #[test]
    fn permissions_on_add_a_mode_option_with_auto_in_it() {
        let config = config(vec![provider("xai", "xaioauth", "grok-4.6")], None);
        let mut selection = Selection::from_config(&config);
        selection.permission = Some(PermissionMode::Auto);
        let options =
            serde_json::to_value(config_options(&config, &Catalog::default(), &selection)).unwrap();
        assert_eq!(options[4]["id"], PERMISSION_OPTION);
        assert_eq!(options[4]["category"], "mode");
        assert_eq!(options[4]["currentValue"], "auto");
        let modes: Vec<&str> = options[4]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["value"].as_str().unwrap())
            .collect();
        assert_eq!(
            modes,
            [
                "default",
                "acceptEdits",
                "auto",
                "dontAsk",
                "bypassPermissions"
            ]
        );
        assert_eq!(parse_permission("auto"), Some(PermissionMode::Auto));
        assert_eq!(parse_permission("plan"), None);
    }
}

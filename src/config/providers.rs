//! Providers: the ones Wizard can add, what is already on this machine, and
//! the state of the ones configured. The first run, `/provider` on the house
//! screen and `/provider` over ACP (every look) all read this file, so they
//! offer the same rows with the same defaults.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::Duration;

use super::{Config, Credentials, ProviderConfig, ProviderKind};
use crate::llm::registry::{self, defaults};
use crate::llm::xai_oauth;
use crate::platform::{credentials, host};

/// OpenAI models offered in pickers (first is the default).
pub const OPENAI_MODELS: &[&str] = &[
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.3-codex",
];

/// Anthropic models offered in pickers (first is the default).
pub const ANTHROPIC_MODELS: &[&str] = &[
    "claude-fable-5-2",
    "claude-opus-5-6",
    "claude-sonnet-5-6",
    "claude-haiku-5-5",
];

/// xAI models offered in pickers. The first is the offline floor,
/// `llm::xai_oauth::DEFAULT_MODEL`: an unpinned provider replaces it with the
/// newest flagship the next time a launch can reach the model list.
pub const XAI_MODELS: &[&str] = &[
    xai_oauth::DEFAULT_MODEL,
    "grok-4.5",
    "grok-4.3",
    "grok-4.20-0309-reasoning",
    "grok-build-0.1",
];

pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434";
pub const OPENAI_KEY_ENV: &str = "OPENAI_API_KEY";
pub const ANTHROPIC_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// OpenRouter's default here. Not the Auto Router: it can hand a
/// tool-calling turn to a model without tool support.
pub const OPENROUTER_MODEL: &str = "anthropic/claude-sonnet-5.6";

/// TrustedRouter's default here, a named model for the same reason.
pub const TRUSTEDROUTER_MODEL: &str = "anthropic/claude-sonnet-5.6";

/// One cloud provider that needs only a key.
pub struct KeyProvider {
    pub label: &'static str,
    /// The word the first screen's row uses for it.
    pub short: &'static str,
    /// Its name in `config.toml`, and what `/provider add` calls it.
    pub name: &'static str,
    pub kind: ProviderKind,
    pub base_url: &'static str,
    /// The models a picker offers; the first is the default.
    pub models: &'static [&'static str],
    pub key_env: &'static str,
}

impl KeyProvider {
    /// The default model.
    pub fn model(&self) -> &'static str {
        self.models.first().copied().unwrap_or_default()
    }
}

/// The keyed clouds, then every OpenAI-compatible preset. Cloudflare has no
/// base URL here: it is built from the account id.
pub fn key_providers(installed: &[ProviderKind]) -> Vec<KeyProvider> {
    let mut rows = vec![
        KeyProvider {
            label: "xAI (Grok)",
            short: "xAI",
            name: "xai",
            kind: ProviderKind::XAI,
            base_url: xai_oauth::DEFAULT_BASE_URL,
            models: XAI_MODELS,
            key_env: xai_oauth::DEFAULT_KEY_ENV,
        },
        KeyProvider {
            label: "Anthropic (Claude)",
            short: "Anthropic",
            name: "claude",
            kind: ProviderKind::ANTHROPIC,
            base_url: ANTHROPIC_BASE_URL,
            models: ANTHROPIC_MODELS,
            key_env: ANTHROPIC_KEY_ENV,
        },
        KeyProvider {
            label: "OpenAI",
            short: "OpenAI",
            name: "openai",
            kind: ProviderKind::OPENAI,
            base_url: OPENAI_BASE_URL,
            models: OPENAI_MODELS,
            key_env: OPENAI_KEY_ENV,
        },
        KeyProvider {
            label: "OpenRouter",
            short: "OpenRouter",
            name: "openrouter",
            kind: ProviderKind::OPENROUTER,
            base_url: defaults::OPENROUTER_BASE_URL,
            models: &[OPENROUTER_MODEL, defaults::OPENROUTER_MODEL],
            key_env: defaults::OPENROUTER_KEY_ENV,
        },
        KeyProvider {
            label: "TrustedRouter",
            short: "TrustedRouter",
            name: "trustedrouter",
            kind: ProviderKind::TRUSTEDROUTER,
            base_url: defaults::TRUSTEDROUTER_BASE_URL,
            models: &[TRUSTEDROUTER_MODEL, defaults::TRUSTEDROUTER_MODEL],
            key_env: defaults::TRUSTEDROUTER_KEY_ENV,
        },
        KeyProvider {
            label: "MartLLM",
            short: "MartLLM",
            name: "martllm",
            kind: ProviderKind::MARTLLM,
            base_url: defaults::MARTLLM_BASE_URL,
            models: &[
                defaults::MARTLLM_MODEL,
                "z-ai/glm-5.1",
                "moonshotai/kimi-k3",
            ],
            key_env: defaults::MARTLLM_KEY_ENV,
        },
        KeyProvider {
            label: "Cloudflare Workers AI",
            short: "Cloudflare",
            name: "cloudflare",
            kind: ProviderKind::CLOUDFLARE,
            base_url: "",
            models: &[defaults::CLOUDFLARE_MODEL, "@cf/zai-org/glm-4.7-flash"],
            key_env: defaults::CLOUDFLARE_KEY_ENV,
        },
    ];
    for preset in crate::llm::compat::PRESETS {
        rows.push(KeyProvider {
            label: preset.label,
            short: match preset.name {
                "gemini" => "Gemini",
                _ => preset.label.split(' ').next().unwrap_or(preset.label),
            },
            name: preset.name,
            kind: ProviderKind::OPENAI,
            base_url: preset.base_url,
            models: preset.models,
            key_env: preset.key_env,
        });
    }
    rows.retain(|row| installed.contains(&row.kind));
    rows
}

/// The entry a key for `name` earns. `api_key_env` names no variable, so a
/// stale export cannot shadow the key stored under `name`. `None` for a name
/// this build has no backend for, and for Cloudflare, whose URL needs an
/// account id.
pub fn keyed_provider(name: &str) -> Option<ProviderConfig> {
    key_providers(&registry::kinds())
        .into_iter()
        .find(|row| row.name == name && !row.base_url.is_empty())
        .map(|row| ProviderConfig {
            name: row.name.to_string(),
            model: row.model().to_string(),
            kind: row.kind,
            base_url: row.base_url.to_string(),
            api_key_env: Some(String::new()),
            ..ProviderConfig::default()
        })
}

/// Whether a configured provider can take a turn, judged from this machine
/// alone. No request is sent, so a key the provider would refuse still reads
/// as ready; [`check`] is the one that asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ready,
    /// No key stored or exported.
    NeedsKey,
    /// Its `claude` or `cursor-agent` is not installed.
    NotInstalled,
    /// No sign-in on disk.
    SignedOut,
    /// A server on this machine that accepts no connection.
    NotRunning,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Ready => "ready",
            State::NeedsKey => "needs key",
            State::NotInstalled => "not installed",
            State::SignedOut => "signed out",
            State::NotRunning => "not running",
        }
    }

    /// [`label`](Self::label) as what follows a provider's name in a sentence.
    fn after_name(self) -> &'static str {
        match self {
            State::Ready => "is ready",
            State::NeedsKey => "needs a key",
            State::NotInstalled => "is not installed",
            State::SignedOut => "is signed out",
            State::NotRunning => "is not running",
        }
    }
}

pub fn state(provider: &ProviderConfig) -> State {
    match provider.credentials() {
        Credentials::Account { .. } => account_state(&provider.kind),
        Credentials::ApiKey { .. } if !provider.api_key().is_empty() => State::Ready,
        // llama.cpp with a model file is started when a turn needs it.
        Credentials::Local if provider.gguf_path.is_some() => State::Ready,
        // No key. A server on this machine is fine if it is up, a vendor's
        // own endpoint never is, and any other host may want none.
        _ => match host::local_port(&provider.base_url) {
            Some(port) if listening(port) => State::Ready,
            Some(_) => State::NotRunning,
            None if vendor_host(&provider.base_url) => State::NeedsKey,
            None => State::Ready,
        },
    }
}

/// Whether `base_url` is on a host from the key list, where every request
/// needs a key. A proxy or a gateway on some other host may take none.
fn vendor_host(base_url: &str) -> bool {
    let host = url_host(base_url);
    host == "api.cloudflare.com"
        || key_providers(&registry::kinds())
            .iter()
            .any(|row| !row.base_url.is_empty() && url_host(row.base_url) == host)
}

fn account_state(kind: &ProviderKind) -> State {
    if *kind == ProviderKind::CLAUDE_CODE
        && crate::llm::providers::claude_code::Cli::find().is_none()
    {
        return State::NotInstalled;
    }
    if *kind == ProviderKind::CURSOR && crate::llm::providers::cursor::Cli::find().is_none() {
        return State::NotInstalled;
    }
    if *kind == ProviderKind::CHATGPT_OAUTH && !chatgpt_signed_in() {
        return State::SignedOut;
    }
    if *kind == ProviderKind::XAI_OAUTH && !xai_oauth::signed_in() {
        return State::SignedOut;
    }
    State::Ready
}

/// Whether a ChatGPT sign-in is on disk (`~/.wizard/chatgpt_oauth.json`).
pub fn chatgpt_signed_in() -> bool {
    crate::llm::providers::chatgpt::oauth::token_path().is_ok_and(|path| path.exists())
}

/// Whether anything on this machine accepts a connection on `port`.
fn listening(port: u16) -> bool {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
    .iter()
    .any(|addr| TcpStream::connect_timeout(addr, Duration::from_millis(200)).is_ok())
}

/// What to do about a provider in `state`, as one line. `None` when ready.
pub fn fix(provider: &ProviderConfig, state: State) -> Option<String> {
    let name = &provider.name;
    Some(match state {
        State::Ready => return None,
        State::NeedsKey => match provider.key_env_name() {
            Some(var) => format!("/provider add {name} <key>, or export {var}"),
            None => format!("/provider add {name} <key>"),
        },
        State::NotInstalled if provider.kind == ProviderKind::CURSOR => {
            "install cursor-agent, then sign in with `cursor-agent login`".to_string()
        }
        State::NotInstalled => "install Claude Code, then sign in with `claude`".to_string(),
        State::SignedOut => match provider.credentials() {
            Credentials::Account { login } => format!("wizard --login {login}"),
            _ => "sign in again".to_string(),
        },
        State::NotRunning => format!("start the server at {}", provider.base_url),
    })
}

/// Something on this machine a provider can be added from with no more
/// typing: `/provider add <add>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub add: &'static str,
    pub why: String,
}

/// What is here and not yet configured: exported keys, a running Ollama, an
/// installed `claude` or `cursor-agent`, an xAI or ChatGPT sign-in.
pub fn found(config: &Config, env: &dyn Fn(&str) -> Option<String>) -> Vec<Found> {
    let has = |kind: &ProviderKind| config.providers.iter().any(|p| &p.kind == kind);
    let named = |name: &str| config.providers.iter().any(|p| p.name == name);
    let mut found: Vec<Found> = key_providers(&registry::kinds())
        .into_iter()
        .filter(|row| !row.base_url.is_empty() && !named(row.name))
        .filter(|row| exported(env, row.key_env).is_some())
        .map(|row| Found {
            add: row.name,
            why: format!("${} is set", row.key_env),
        })
        .collect();
    let ollama = ollama_url(config, env);
    if registry::installed(&ProviderKind::OLLAMA).is_some()
        && !has(&ProviderKind::OLLAMA)
        && host::local_port(&ollama).is_some_and(listening)
    {
        found.push(Found {
            add: "ollama",
            why: format!("running at {ollama}"),
        });
    }
    if !has(&ProviderKind::CLAUDE_CODE) && crate::llm::providers::claude_code::Cli::find().is_some()
    {
        found.push(Found {
            add: "claude-code",
            why: "Claude Code is installed".to_string(),
        });
    }
    if !has(&ProviderKind::CURSOR) && crate::llm::providers::cursor::Cli::find().is_some() {
        found.push(Found {
            add: "cursor",
            why: "cursor-agent is installed".to_string(),
        });
    }
    if registry::installed(&ProviderKind::CHATGPT_OAUTH).is_some()
        && !has(&ProviderKind::CHATGPT_OAUTH)
        && !named("chatgpt")
        && chatgpt_signed_in()
    {
        found.push(Found {
            add: "chatgpt",
            why: "signed in to ChatGPT".to_string(),
        });
    }
    if !has(&ProviderKind::XAI_OAUTH)
        && !found.iter().any(|f| f.add == "xai")
        && !named("xai")
        && xai_oauth::signed_in()
    {
        found.push(Found {
            add: "xai",
            why: "signed in to xAI".to_string(),
        });
    }
    found
}

/// What has to be typed before a provider can be added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    Key,
    /// Cloudflare: the account id, then the token.
    AccountAndKey,
    /// A server: its base URL, then a key it may not want.
    Url,
}

impl Needs {
    /// The word for it in the answer to `/provider add`, which the looks read.
    pub fn word(self) -> &'static str {
        match self {
            Needs::Nothing => "no key needed",
            Needs::Key => "key",
            Needs::AccountAndKey => "account and key",
            Needs::Url => "url",
        }
    }
}

/// The id of the add-menu row for a server given by its base URL.
pub const SERVER: &str = "url";

/// One row of the add menu, the same on every surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addable {
    /// What `/provider add` takes for it; [`SERVER`] stands for a typed URL.
    pub id: &'static str,
    pub label: &'static str,
    pub needs: Needs,
    /// What is already on this machine for it, in which case nothing needs
    /// typing: an exported key, a running Ollama, an installed program.
    pub found: Option<String>,
}

/// Everything this build can add, with what was found on this machine
/// first.
pub fn addable(config: &Config, env: &dyn Fn(&str) -> Option<String>) -> Vec<Addable> {
    let here = found(config, env);
    let found = |id: &str| here.iter().find(|f| f.add == id).map(|f| f.why.clone());
    let installed = registry::kinds();
    let mut rows: Vec<Addable> = key_providers(&installed)
        .into_iter()
        .map(|row| Addable {
            id: row.name,
            label: row.label,
            needs: match (found(row.name), row.kind == ProviderKind::CLOUDFLARE) {
                (Some(_), _) => Needs::Nothing,
                (None, true) => Needs::AccountAndKey,
                (None, false) => Needs::Key,
            },
            found: found(row.name),
        })
        .collect();
    let mut keyless = |kind: &ProviderKind, id: &'static str, label: &'static str| {
        if installed.contains(kind) {
            rows.push(Addable {
                id,
                label,
                needs: Needs::Nothing,
                found: found(id),
            });
        }
    };
    keyless(
        &ProviderKind::CLAUDE_CODE,
        "claude-code",
        "Claude subscription",
    );
    keyless(&ProviderKind::CURSOR, "cursor", "Cursor subscription");
    keyless(
        &ProviderKind::CHATGPT_OAUTH,
        "chatgpt",
        "ChatGPT subscription",
    );
    keyless(&ProviderKind::OLLAMA, "ollama", "Ollama");
    if installed.contains(&ProviderKind::OPENAI) {
        rows.push(Addable {
            id: SERVER,
            label: "OpenAI-compatible server",
            needs: Needs::Url,
            found: None,
        });
    }
    rows.sort_by_key(|row| row.found.is_none());
    rows
}

/// The answer to a bare `/provider add`: the add menu as a list the looks
/// read (`- id · label · needs[ · found]`), then the usage for scripts.
pub fn add_menu(config: &Config, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = "providers to add:".to_string();
    for row in addable(config, env) {
        out.push_str(&format!(
            "\n- {} · {} · {}",
            row.id,
            row.label,
            row.needs.word()
        ));
        if let Some(found) = row.found {
            out.push_str(&format!(" · {found}"));
        }
    }
    format!("{out}\n\n{}", add_usage())
}

/// The process environment, as [`found`] and [`plan_add`] read it.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The answer to `/provider list`: every configured provider with its state
/// and what to do about one that is not ready, then what [`found`] turned up,
/// then the three verbs. `current` is the provider the asking session is on.
/// The rows are markdown list items, because a look renders an answer as
/// markdown and plain lines would run together.
pub fn listing(config: &Config, current: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = if config.providers.is_empty() {
        "no provider is set up.".to_string()
    } else {
        "configured providers:".to_string()
    };
    for provider in &config.providers {
        let state = state(provider);
        out.push_str(&format!(
            "\n- {} ({}) {}{} · {}",
            provider.name,
            provider.kind,
            provider.model,
            ProviderConfig::at_url(&provider.base_url),
            state.label()
        ));
        if let Some(fix) = fix(provider, state) {
            out.push_str(&format!(": {fix}"));
        }
        if provider.name == current {
            out.push_str(" (current)");
        }
    }
    let found = found(config, env);
    if !found.is_empty() {
        out.push_str("\n\nfound here, not added yet:");
        for item in found {
            out.push_str(&format!("\n- /provider add {} · {}", item.add, item.why));
        }
    }
    out.push_str(
        "\n\n/provider add <name> [key] adds one (/provider add lists the names), \
         /provider use <name> switches, /provider remove <name> removes.",
    );
    out
}

/// `text`, a listing or a refusal from here, for a surface where `/login`
/// signs in without leaving it.
pub fn in_place(text: String) -> String {
    text.replace("wizard --login ", "/login ")
}

/// Why a turn on the provider named `current` cannot work, with the
/// listing, or `None` when it can be tried. Lets a surface answer at once
/// instead of sending a request that is known to fail.
pub fn blocked(
    config: &Config,
    current: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let listing = || listing(config, current, env);
    let Some(provider) = config.providers.iter().find(|p| p.name == current) else {
        // The built-in local default, with nothing configured.
        return (state(&config.active()) != State::Ready).then(listing);
    };
    let state = state(provider);
    let fix = fix(provider, state)?;
    Some(format!(
        "{current} {}: {fix}\n\n{}",
        state.after_name(),
        listing()
    ))
}

/// Whether `what` is a server's address rather than a provider's name.
fn looks_like_url(what: &str) -> bool {
    let port = |(_, rest): (&str, &str)| rest.starts_with(|c: char| c.is_ascii_digit());
    what.contains("://")
        || what == "localhost"
        || what.contains(['.', '/'])
        || what.rsplit_once(':').is_some_and(port)
}

/// A server address as typed, made a base URL: `http://` for one on this
/// machine or a private network, `https://` for any other that names no scheme.
pub fn with_scheme(typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    let wrong =
        || format!("{typed} is not a server address. Write it like http://127.0.0.1:8080/v1");
    let url = if typed.contains("://") {
        typed.to_string()
    } else {
        let host = reqwest::Url::parse(&format!("http://{typed}")).map_err(|_| wrong())?;
        let host = host.host_str().ok_or_else(wrong)?;
        let private = match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(ip)) => {
                ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
            }
            Ok(std::net::IpAddr::V6(ip)) => {
                ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
            }
            // a name with no dot is a machine on this network
            Err(_) => !host.contains('.') || host.ends_with(".local"),
        };
        format!("{}://{typed}", if private { "http" } else { "https" })
    };
    match reqwest::Url::parse(&url) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() => {
            Ok(url.trim_end_matches('/').to_string())
        }
        _ => Err(wrong()),
    }
}

/// The exported value of `name`, when it has one that is not blank.
fn exported(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name).filter(|value| !value.trim().is_empty())
}

/// Where Ollama listens: `$OLLAMA_HOST` the way Ollama reads it (a bare
/// `host:port` is fine), else the configured `ollama_host`.
pub fn ollama_url(config: &Config, env: &dyn Fn(&str) -> Option<String>) -> String {
    match exported(env, "OLLAMA_HOST") {
        Some(host) if host.contains("://") => host.trim().trim_end_matches('/').to_string(),
        Some(host) => format!("http://{}", host.trim()),
        None => config.ollama_host.clone(),
    }
}

/// The models the Ollama at `base_url` has, asked over its HTTP API. Empty
/// when nothing answers within a second or this build has no Ollama backend.
/// Runs on a thread of its own so it can be called from anywhere, inside a
/// runtime or not.
pub fn ollama_models(base_url: &str) -> Vec<String> {
    if host::local_port(base_url).is_some_and(|port| !listening(port)) {
        return Vec::new();
    }
    let provider = ProviderConfig {
        name: "ollama".to_string(),
        kind: ProviderKind::OLLAMA,
        base_url: base_url.to_string(),
        ..ProviderConfig::default()
    };
    let ask = move || {
        let client = provider.build().ok()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(1), client.list_models()).await
            })
            .ok()?
            .ok()
    };
    std::thread::spawn(ask)
        .join()
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// A provider about to be added: the entry, and a key to store under its name.
#[derive(Debug, Clone)]
pub struct Add {
    pub provider: ProviderConfig,
    pub key: Option<String>,
    /// This is a configured provider getting a new key, not a new entry.
    pub rekeys: bool,
}

/// What `/provider add` says when it cannot tell what to add.
pub fn add_usage() -> String {
    let names: Vec<&str> = key_providers(&registry::kinds())
        .iter()
        .map(|row| row.name)
        .collect();
    format!(
        "usage: /provider add <name> [key] [model]\n\
         names: {}, ollama, claude-code, cursor, chatgpt\n\
         or any OpenAI-compatible server: /provider add <base url> [key] [model]",
        names.join(", ")
    )
}

/// Resolve `/provider add <what> [args]` to an entry. `what` is a name from
/// the key list, `ollama`, `claude-code`, `cursor`, `chatgpt`, or the base
/// URL of an OpenAI-compatible server. `args` are `[key] [model]`, with `-`
/// for no key; Ollama and ChatGPT take only a model, and Cloudflare takes
/// `<token> <account id>`.
///
/// A key that is not given comes from the provider's exported variable. A
/// model that is not given is the list's default, or for a server the first
/// one it lists, which [`check`] fills in.
pub fn plan_add(
    what: &str,
    args: &[&str],
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Add, String> {
    // `-` holds a place: no key, when a model has to follow.
    let arg = |index: usize| {
        args.get(index)
            .filter(|value| !value.is_empty() && **value != "-")
            .map(|value| value.to_string())
    };
    // A configured provider and a key: that entry gets the key and keeps its
    // server and model. Cloudflare's second word is the account, which is
    // part of the server, so naming one sets the entry up afresh.
    if let Some(existing) = config.providers.iter().find(|p| p.name == what)
        && matches!(existing.credentials(), Credentials::ApiKey { .. })
        && let Some(key) = arg(0)
        && !(existing.kind == ProviderKind::CLOUDFLARE && arg(1).is_some())
    {
        let mut provider = existing.clone();
        // the typed key wins over an exported one
        provider.api_key_env = Some(String::new());
        if let Some(model) = arg(1) {
            provider.model = model;
        }
        return Ok(Add {
            provider,
            key: Some(key),
            rekeys: true,
        });
    }
    if looks_like_url(what) {
        let what = &with_scheme(what)?;
        if registry::installed(&ProviderKind::OPENAI).is_none() {
            return Err(registry::unknown(&ProviderKind::OPENAI).to_string());
        }
        let url = reqwest::Url::parse(what).map_err(|err| format!("{what}: {err}"))?;
        let base_url = what.trim_end_matches('/').to_string();
        return Ok(Add {
            provider: ProviderConfig {
                name: server_name(&url, &base_url, config),
                kind: ProviderKind::OPENAI,
                base_url,
                model: arg(1).unwrap_or_default(),
                // No variable: a server the user typed in must not be sent
                // whatever `OPENAI_API_KEY` happens to be exported.
                api_key_env: Some(String::new()),
                ..ProviderConfig::default()
            },
            key: arg(0),
            rekeys: false,
        });
    }
    match what {
        "ollama" if registry::installed(&ProviderKind::OLLAMA).is_some() => {
            let base_url = ollama_url(config, env);
            if host::local_port(&base_url).is_some_and(|port| !listening(port)) {
                return Err(format!(
                    "Ollama is not running at {base_url}: start it, then add it again"
                ));
            }
            Ok(Add {
                provider: ProviderConfig {
                    name: "ollama".to_string(),
                    kind: ProviderKind::OLLAMA,
                    base_url,
                    model: arg(0).unwrap_or_default(),
                    ..ProviderConfig::default()
                },
                key: None,
                rekeys: false,
            })
        }
        "claude-code" => Ok(Add {
            provider: crate::llm::providers::claude_code::provider_config(),
            key: None,
            rekeys: false,
        }),
        "cursor" => Ok(Add {
            provider: crate::llm::providers::cursor::provider_config(),
            key: None,
            rekeys: false,
        }),
        "chatgpt" if registry::installed(&ProviderKind::CHATGPT_OAUTH).is_some() => {
            if !chatgpt_signed_in() {
                return Err(
                    "not signed in to ChatGPT: run `/login chatgpt` (or `wizard --login \
                     chatgpt`), then add it again"
                        .to_string(),
                );
            }
            let mut provider = crate::llm::providers::chatgpt::oauth::provider_config();
            if let Some(model) = arg(0) {
                provider.model = model;
            }
            Ok(Add {
                provider,
                key: None,
                rekeys: false,
            })
        }
        "cloudflare" if registry::installed(&ProviderKind::CLOUDFLARE).is_some() => {
            let (Some(token), Some(account)) = (arg(0), arg(1)) else {
                return Err("usage: /provider add cloudflare <api token> <account id>".to_string());
            };
            Ok(Add {
                provider: ProviderConfig {
                    name: "cloudflare".to_string(),
                    kind: ProviderKind::CLOUDFLARE,
                    base_url: defaults::cloudflare_base_url(&account),
                    model: defaults::CLOUDFLARE_MODEL.to_string(),
                    api_key_env: Some(String::new()),
                    ..ProviderConfig::default()
                },
                key: Some(token),
                rekeys: false,
            })
        }
        name => plan_keyed(name, arg(0), arg(1), env),
    }
}

fn plan_keyed(
    name: &str,
    key: Option<String>,
    model: Option<String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Add, String> {
    let rows = key_providers(&registry::kinds());
    let Some(row) = rows.iter().find(|row| row.name == name) else {
        return Err(format!("no provider called '{name}'\n{}", add_usage()));
    };
    let mut provider = keyed_provider(name).ok_or_else(add_usage)?;
    if let Some(model) = model {
        provider.model = model;
    }
    if key.is_none() {
        if exported(env, row.key_env).is_some() {
            provider.api_key_env = Some(row.key_env.to_string());
        } else if name == "xai" && xai_oauth::signed_in() {
            provider = xai_oauth::provider_config();
        } else if credentials::get(name).is_none() {
            return Err(format!(
                "{} needs a key: /provider add {name} <key>, or export {} and add it again",
                row.label, row.key_env
            ));
        }
    }
    Ok(Add {
        provider,
        key,
        rekeys: false,
    })
}

/// A name for the server at `url`: `local` on this machine, otherwise the
/// domain's own name (`api.together.xyz` is `together`). A name already
/// taken by another server gets the port added.
fn server_name(url: &reqwest::Url, base_url: &str, config: &Config) -> String {
    let host = url.host_str().unwrap_or_default();
    let name = if host::local_port(base_url).is_some() {
        "local"
    } else if host.parse::<std::net::IpAddr>().is_ok() {
        "server"
    } else {
        host.rsplit('.').nth(1).unwrap_or(host)
    };
    let taken = config
        .providers
        .iter()
        .any(|p| p.name == name && p.base_url != base_url);
    match (taken, url.port()) {
        (true, Some(port)) => format!("{name}-{port}"),
        _ => name.to_string(),
    }
}

/// The verdict of one request to a provider before it is saved.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    Ok,
    /// The provider answered and refused, or cannot be used as it is.
    Rejected(String),
    /// No verdict: nothing answered in time.
    Unreachable(String),
}

/// How long a check waits for an answer.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// One request to the provider in `add`, before anything is written: its key
/// is held in memory for the request. A server added without a model takes
/// the first one it lists, so one that does not answer cannot be added
/// without naming a model.
pub async fn check(add: &mut Add) -> Check {
    let name = add.provider.name.clone();
    if let Some(key) = &add.key {
        credentials::stage(&name, key);
    }
    let verdict = ask(&mut add.provider).await;
    credentials::unstage(&name);
    match verdict {
        Check::Ok | Check::Unreachable(_) if add.provider.model.is_empty() => {
            Check::Rejected(format!(
                "{} did not list its models: name one, /provider add {} <key, or - for none> \
                 <model>",
                url_host(&add.provider.base_url),
                add.provider.base_url
            ))
        }
        verdict => verdict,
    }
}

/// What a server lists under `/models`: empty when it lists none or says nothing in
/// [`CHECK_TIMEOUT`], an error when it refuses the key. The first-run setup offers
/// these, where [`check`] takes the first.
///
/// An address with no `/v1` that answers 404 is asked once more with it, and the
/// second value is that address when it is the one that answers.
pub async fn server_models(
    provider: &ProviderConfig,
) -> (Result<Vec<String>, String>, Option<String>) {
    let mut answer = list_models_of(provider).await;
    let mut moved = None;
    let base = provider.base_url.trim_end_matches('/');
    if matches!(answer, Listing::NotFound) && !base.ends_with("/v1") {
        let mut with = provider.clone();
        with.base_url = format!("{base}/v1");
        match list_models_of(&with).await {
            Listing::NotFound | Listing::Nothing => {}
            found => (answer, moved) = (found, Some(with.base_url)),
        }
    }
    let models = match answer {
        Listing::Models(models) => Ok(models),
        Listing::Refused(reason) => Err(reason),
        Listing::NotFound | Listing::Nothing => Ok(Vec::new()),
    };
    (models, moved)
}

enum Listing {
    Models(Vec<String>),
    Refused(String),
    NotFound,
    Nothing,
}

async fn list_models_of(provider: &ProviderConfig) -> Listing {
    let Ok(client) = provider.build() else {
        return Listing::Nothing;
    };
    match tokio::time::timeout(CHECK_TIMEOUT, client.list_models()).await {
        Ok(Ok(models)) => Listing::Models(models),
        Ok(Err(err)) if status_of(&err) == Some(404) => Listing::NotFound,
        Ok(Err(err)) => match rejection(&url_host(&provider.base_url), &err) {
            Check::Rejected(reason) => Listing::Refused(reason),
            Check::Ok | Check::Unreachable(_) => Listing::Nothing,
        },
        Err(_) => Listing::Nothing,
    }
}

/// The HTTP status a provider's error came with.
pub fn status_of(err: &anyhow::Error) -> Option<u16> {
    err.downcast_ref::<crate::llm::ProviderError>()
        .and_then(|provider| provider.status)
}

async fn ask(provider: &mut ProviderConfig) -> Check {
    let host = url_host(&provider.base_url);
    let client = match provider.build() {
        Ok(client) => client,
        Err(err) => return Check::Rejected(format!("{err:#}")),
    };
    let answer = async {
        if provider.model.is_empty() {
            let models = client.list_models().await?;
            provider.model = models.into_iter().next().unwrap_or_default();
            return Ok(());
        }
        client.health().await
    };
    match tokio::time::timeout(CHECK_TIMEOUT, answer).await {
        Ok(Ok(())) => Check::Ok,
        // `claude` and `cursor-agent` have no host; their own words say what
        // is wrong (not installed, signed out).
        Ok(Err(err)) if host.is_empty() => Check::Rejected(format!("{err:#}")),
        Ok(Err(err)) => rejection(&host, &err),
        Err(_) => Check::Unreachable(format!(
            "{host} did not answer in {} seconds",
            CHECK_TIMEOUT.as_secs()
        )),
    }
}

/// Plain words for a failed check: the status, never the response body.
pub fn rejection(host: &str, err: &anyhow::Error) -> Check {
    let status = status_of(err);
    // Cloudflare answers 403 to a wrong account id as readily as to a bad
    // token, so its line names both.
    let what = if host.contains("cloudflare") {
        "that token or account id"
    } else {
        "that key"
    };
    match status {
        Some(code @ (401 | 403)) => Check::Rejected(format!("{host} rejected {what} ({code})")),
        Some(code) => Check::Unreachable(format!("{host} answered HTTP {code}")),
        None => Check::Unreachable(format!("cannot reach {host}")),
    }
}

/// `api.anthropic.com` out of `https://api.anthropic.com/v1`.
pub fn url_host(url: &str) -> String {
    url.split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
        .to_string()
}

/// Take `name` out of `config` and forget its stored key. The active
/// provider can go too: the first one left becomes active. `Ok` is the line
/// that says what happened. The caller saves the config.
pub fn remove(config: &mut Config, name: &str) -> Result<String, String> {
    if !config.providers.iter().any(|p| p.name == name) {
        return Err(format!("no provider named '{name}'"));
    }
    let mut said = format!("removed {name}");
    if credentials::get(name).is_some() {
        credentials::remove(name)
            .map_err(|err| format!("could not remove the stored key for '{name}': {err:#}"))?;
        said.push_str(" and its stored key");
    }
    let was_active = config.active().name == name;
    config.providers.retain(|p| p.name != name);
    if was_active {
        config.active_provider = config.providers.first().map(|p| p.name.clone());
    }
    if config.providers.is_empty() {
        said.push_str(". No provider is left: add one with /provider add <name> [key]");
    }
    Ok(said)
}

/// What can be done about a turn that failed on the provider. [`advice`] and
/// [`advise_shell`] both word this, so they cannot disagree about the case.
enum Remedy {
    /// An API key provider refused its key.
    NewKey,
    /// A subscription refused the sign-in. Each is a command as typed: inside
    /// wizard (`/…` is a slash command there), and from a shell.
    SignIn { inside: String, shell: String },
    /// A server with no key or account refused the request.
    Refused,
    /// The request got no answer at all, not one that broke off half way.
    Silent,
}

/// `None` for a failure that is not the provider's setup.
fn remedy(err: &anyhow::Error, provider: &ProviderConfig) -> Option<Remedy> {
    let failed = err.downcast_ref::<crate::llm::ProviderError>()?;
    Some(match failed.status {
        Some(401 | 403) => match provider.credentials() {
            Credentials::ApiKey { .. } => Remedy::NewKey,
            Credentials::Local => Remedy::Refused,
            Credentials::Account { login } => {
                let (inside, shell) = match login.as_str() {
                    // These two sign in with their own program. `wizard
                    // --login` leaves a sign-in it believes in alone.
                    "claude" => (
                        crate::llm::providers::claude_code::LOGIN_COMMAND.to_string(),
                        None,
                    ),
                    "cursor" => (
                        crate::llm::providers::cursor::LOGIN_COMMAND.to_string(),
                        None,
                    ),
                    // `--login xai` keeps the session that was just refused.
                    "xai" => (
                        "/login xai force".to_string(),
                        Some("/login xai force` inside `wizard".to_string()),
                    ),
                    other => (
                        format!("/login {other}"),
                        Some(format!("wizard --login {other}")),
                    ),
                };
                let shell = shell.unwrap_or_else(|| inside.clone());
                Remedy::SignIn { inside, shell }
            }
        },
        None if err.chain().any(|cause| {
            cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|source| source.is_connect() || source.is_request())
        }) =>
        {
            Remedy::Silent
        }
        _ => return None,
    })
}

/// The variable this provider's key was to come from, when there is no key.
fn unset_key_var(provider: &ProviderConfig) -> Option<String> {
    provider
        .key_env_name()
        .filter(|_| provider.api_key().is_empty())
}

/// What to do about a turn `provider` failed, as a line to print under the
/// error inside wizard. `None` for a failure that is not the provider's setup.
pub fn advice(err: &anyhow::Error, provider: &ProviderConfig) -> Option<String> {
    Some(match remedy(err, provider)? {
        Remedy::NewKey => {
            let name = &provider.name;
            if let Some(var) = unset_key_var(provider)
                && !name.contains(char::is_whitespace)
            {
                return Some(format!(
                    "${var} is not set (or is empty), so no key was sent. Set it and start \
                     Wizard again, store a key with `/provider add {name} <key>`, or switch \
                     with `/provider`."
                ));
            }
            // A name with a space in it cannot be typed as one word.
            if name.contains(char::is_whitespace) {
                format!(
                    "The provider refused the key: check the key under '{name}' in \
                     credentials.toml, or switch with `/provider`."
                )
            } else {
                // Cloudflare's line takes an account id too, but only to add.
                format!(
                    "The provider refused the key. Replace it with \
                     `/provider add {name} <key>`, or switch with `/provider`."
                )
            }
        }
        Remedy::SignIn { inside, .. } => {
            format!("Sign in again with `{inside}`, or switch with `/provider`.")
        }
        Remedy::Refused => {
            "The server refused the request. `/provider` shows what is set up and switches."
                .to_string()
        }
        Remedy::Silent => {
            "Nothing answered. `/provider` shows what is set up and switches.".to_string()
        }
    })
}

/// [`advice`] for a run started from a shell, where `/provider` cannot be
/// typed, put on the error so every way of printing it says it.
pub fn advise_shell(err: anyhow::Error, provider: &ProviderConfig) -> anyhow::Error {
    let other = "or pick another provider with --provider <name>.";
    let advice = match remedy(&err, provider) {
        Some(Remedy::SignIn { shell, .. }) => format!("Sign in again with `{shell}`, {other}"),
        Some(Remedy::NewKey) if let Some(var) = unset_key_var(provider) => format!(
            "${var} is not set (or is empty), so no key was sent. Export ${var} and run \
             again, {other}"
        ),
        Some(Remedy::NewKey) => {
            let place = match provider.key_env_name() {
                Some(var) => format!("in ${var}"),
                None => format!("under '{}' in credentials.toml", provider.name),
            };
            format!("The provider refused the key: check the key {place}, {other}")
        }
        Some(Remedy::Silent) => {
            format!("Nothing answered. Check that the server is running, {other}")
        }
        Some(Remedy::Refused) | None => return err,
    };
    err.context(crate::llm::Advice(advice))
}

// The names these tests add are OpenAI's and Anthropic's.
#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn config_with(providers: &[(&str, &str)]) -> Config {
        Config {
            providers: providers
                .iter()
                .map(|(name, base_url)| ProviderConfig {
                    name: name.to_string(),
                    kind: ProviderKind::OPENAI,
                    base_url: base_url.to_string(),
                    model: "m".to_string(),
                    api_key_env: Some(String::new()),
                    ..ProviderConfig::default()
                })
                .collect(),
            ..Config::default()
        }
    }

    /// A port nothing listens on: bound, read, and closed again.
    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        listener.local_addr().expect("addr").port()
    }

    #[test]
    fn a_name_and_a_key_are_enough_to_add_a_keyed_provider() {
        let add = plan_add("openai", &["sk-test"], &Config::default(), &no_env).expect("planned");
        assert_eq!(add.provider.name, "openai");
        assert_eq!(add.provider.kind, ProviderKind::OPENAI);
        assert_eq!(add.provider.base_url, OPENAI_BASE_URL);
        assert_eq!(add.provider.model, OPENAI_MODELS[0]);
        assert_eq!(add.key.as_deref(), Some("sk-test"));
        // the typed key wins over a stale export
        assert_eq!(add.provider.api_key_env.as_deref(), Some(""));

        let other = plan_add(
            "claude",
            &["k", "claude-haiku-4-5"],
            &Config::default(),
            &no_env,
        )
        .expect("planned");
        assert_eq!(other.provider.model, "claude-haiku-4-5");
    }

    #[test]
    fn an_exported_key_is_used_and_a_missing_one_says_what_to_do() {
        let env = |name: &str| (name == "OPENAI_API_KEY").then(|| "sk-env".to_string());
        let add = plan_add("openai", &[], &Config::default(), &env).expect("planned");
        assert_eq!(add.key, None);
        assert_eq!(add.provider.api_key_env.as_deref(), Some("OPENAI_API_KEY"));

        let err = plan_add("deepseek", &[], &Config::default(), &no_env).expect_err("no key");
        assert_eq!(
            err,
            "DeepSeek needs a key: /provider add deepseek <key>, or export DEEPSEEK_API_KEY \
             and add it again"
        );
        let unknown = plan_add("nope", &[], &Config::default(), &no_env).expect_err("unknown");
        assert!(
            unknown.starts_with("no provider called 'nope'"),
            "{unknown}"
        );
        assert!(
            unknown.contains("openai") && unknown.contains("ollama"),
            "{unknown}"
        );
    }

    #[test]
    fn an_address_without_a_scheme_gets_one() {
        for (typed, url) in [
            ("127.0.0.1:18765", "http://127.0.0.1:18765"),
            ("localhost:8080/v1/", "http://localhost:8080/v1"),
            ("192.168.1.9:8000/v1", "http://192.168.1.9:8000/v1"),
            ("[::1]:8080", "http://[::1]:8080"),
            ("gpubox:8000", "http://gpubox:8000"),
            ("api.example.com/v1", "https://api.example.com/v1"),
            ("http://api.example.com/v1", "http://api.example.com/v1"),
        ] {
            assert_eq!(with_scheme(typed).as_deref(), Ok(url), "{typed}");
        }
        for typed in ["", "ftp://host/v1", "http://", "two words"] {
            assert!(with_scheme(typed).is_err(), "{typed}");
        }
        let add = plan_add("127.0.0.1:18765", &[], &Config::default(), &|_| None).expect("adds");
        assert_eq!(add.provider.base_url, "http://127.0.0.1:18765");
    }

    #[test]
    fn a_base_url_adds_a_server_that_gets_no_exported_key() {
        let env = |name: &str| (name == "OPENAI_API_KEY").then(|| "sk-real".to_string());
        let add =
            plan_add("http://127.0.0.1:8080/v1/", &[], &Config::default(), &env).expect("planned");
        assert_eq!(add.provider.name, "local");
        assert_eq!(add.provider.base_url, "http://127.0.0.1:8080/v1");
        assert_eq!(add.provider.kind, ProviderKind::OPENAI);
        assert_eq!(add.provider.model, "", "the check asks the server");
        assert_eq!(add.key, None);
        assert_eq!(
            add.provider.api_key(),
            "",
            "OPENAI_API_KEY must not reach it"
        );

        let remote = plan_add(
            "https://api.together.xyz/v1",
            &["k", "some/model"],
            &Config::default(),
            &no_env,
        )
        .expect("planned");
        assert_eq!(remote.provider.name, "together");
        assert_eq!(remote.provider.model, "some/model");
        assert_eq!(remote.key.as_deref(), Some("k"));
        assert!(plan_add("http://", &[], &Config::default(), &no_env).is_err());
    }

    #[test]
    fn a_second_local_server_keeps_the_first() {
        let config = config_with(&[("local", "http://127.0.0.1:8080/v1")]);
        let same = plan_add("http://127.0.0.1:8080/v1", &[], &config, &no_env).expect("planned");
        assert_eq!(same.provider.name, "local", "the same server is replaced");
        let other = plan_add("http://127.0.0.1:1234/v1", &[], &config, &no_env).expect("planned");
        assert_eq!(other.provider.name, "local-1234");
    }

    #[test]
    fn ollama_is_added_where_ollama_host_points() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let host = format!("127.0.0.1:{port}");
        let env = |name: &str| (name == "OLLAMA_HOST").then(|| host.clone());
        let add = plan_add("ollama", &["qwen3:8b"], &Config::default(), &env).expect("planned");
        assert_eq!(add.provider.kind, ProviderKind::OLLAMA);
        assert_eq!(add.provider.base_url, format!("http://{host}"));
        assert_eq!(add.provider.model, "qwen3:8b");

        let down = format!("127.0.0.1:{}", closed_port());
        let env = |name: &str| (name == "OLLAMA_HOST").then(|| down.clone());
        assert_eq!(
            plan_add("ollama", &[], &Config::default(), &env).expect_err("not running"),
            format!("Ollama is not running at http://{down}: start it, then add it again")
        );
    }

    /// Serve one HTTP answer with `body` on a free port, and return the port.
    fn serve_once(body: &'static str) -> u16 {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            // The first connection is the port probe; the second asks.
            for stream in listener.incoming().take(2) {
                let mut stream = stream.expect("accept");
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.read(&mut [0u8; 1024]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        port
    }

    /// Models come from the HTTP API, not `ollama list`, which says nothing
    /// about an Ollama in a container or on `$OLLAMA_HOST`.
    #[test]
    fn ollama_models_come_from_its_http_api() {
        let port = serve_once(r#"{"models":[{"name":"qwen3:8b"},{"name":"llama3.3:latest"}]}"#);
        assert_eq!(
            ollama_models(&format!("http://127.0.0.1:{port}")),
            ["qwen3:8b", "llama3.3:latest"]
        );
        let down = closed_port();
        assert!(ollama_models(&format!("http://127.0.0.1:{down}")).is_empty());
    }

    #[test]
    fn the_add_menu_puts_what_is_already_here_first_with_nothing_to_type() {
        let env = |name: &str| (name == "GROQ_API_KEY").then(|| "k".to_string());
        let rows = addable(&Config::default(), &env);
        assert_eq!(
            rows[0],
            Addable {
                id: "groq",
                label: "Groq",
                needs: Needs::Nothing,
                found: Some("$GROQ_API_KEY is set".to_string()),
            }
        );
        let needs = |id: &str| rows.iter().find(|row| row.id == id).map(|row| row.needs);
        assert_eq!(needs("openai"), Some(Needs::Key));
        assert_eq!(needs(SERVER), Some(Needs::Url));
        assert_eq!(needs("cloudflare"), Some(Needs::AccountAndKey));
        if registry::installed(&ProviderKind::CHATGPT_OAUTH).is_some() {
            assert_eq!(needs("chatgpt"), Some(Needs::Nothing));
            let row = rows.iter().find(|row| row.id == "chatgpt").unwrap();
            assert_eq!(row.label, "ChatGPT subscription");
        }
        let text = add_menu(&Config::default(), &env);
        assert!(
            text.starts_with(
                "providers to add:\n- groq · Groq · no key needed · $GROQ_API_KEY is set\n"
            ),
            "{text}"
        );
        assert!(text.contains("\n- openai · OpenAI · key\n"), "{text}");
        assert!(
            text.contains("\n- url · OpenAI-compatible server · url\n"),
            "{text}"
        );
        assert!(text.contains("\n\nusage: /provider add <name>"), "{text}");
    }

    #[test]
    fn exported_keys_are_found_until_their_provider_is_added() {
        let env = |name: &str| (name == "GEMINI_API_KEY").then(|| "k".to_string());
        let found_now = found(&Config::default(), &env);
        assert!(
            found_now.contains(&Found {
                add: "gemini",
                why: "$GEMINI_API_KEY is set".to_string()
            }),
            "{found_now:?}"
        );
        let added = config_with(&[("gemini", "https://generativelanguage.googleapis.com")]);
        assert!(!found(&added, &env).iter().any(|f| f.add == "gemini"));
        let blank = |name: &str| (name == "GEMINI_API_KEY").then(|| "  ".to_string());
        assert!(
            !found(&Config::default(), &blank)
                .iter()
                .any(|f| f.add == "gemini")
        );
    }

    #[test]
    fn state_is_read_from_the_key_and_the_local_port() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let up = listener.local_addr().expect("addr").port();
        let server = |port: u16| ProviderConfig {
            name: "unit-test-no-such-key".to_string(),
            kind: ProviderKind::OPENAI,
            base_url: format!("http://127.0.0.1:{port}/v1"),
            api_key_env: Some(String::new()),
            ..ProviderConfig::default()
        };
        assert_eq!(state(&server(up)), State::Ready);
        let down = server(closed_port());
        assert_eq!(state(&down), State::NotRunning);
        assert_eq!(
            fix(&down, State::NotRunning),
            Some(format!("start the server at {}", down.base_url))
        );

        let cloud = ProviderConfig {
            base_url: OPENAI_BASE_URL.to_string(),
            ..server(0)
        };
        assert_eq!(state(&cloud), State::NeedsKey);
        assert_eq!(
            fix(&cloud, State::NeedsKey).as_deref(),
            Some("/provider add unit-test-no-such-key <key>")
        );
        assert_eq!(fix(&cloud, State::Ready), None);
        // a gateway on a host of its own may take no key
        let gateway = ProviderConfig {
            base_url: "https://llm.example.internal/v1".to_string(),
            ..server(0)
        };
        assert_eq!(state(&gateway), State::Ready);
    }

    #[test]
    fn the_listing_says_each_state_and_what_to_do_about_it() {
        let port = closed_port();
        let mut config = config_with(&[
            ("down", &format!("http://127.0.0.1:{port}/v1")),
            ("cloud", OPENAI_BASE_URL),
        ]);
        config.providers[1].name = "unit-test-no-such-key".to_string();
        let env = |name: &str| (name == "GROQ_API_KEY").then(|| "k".to_string());
        let text = listing(&config, "down", &env);
        assert!(
            text.contains(&format!(
                "- down (openai) m @ http://127.0.0.1:{port}/v1 · not running: start the \
                 server at http://127.0.0.1:{port}/v1 (current)"
            )),
            "{text}"
        );
        assert!(
            text.contains(
                "- unit-test-no-such-key (openai) m @ https://api.openai.com/v1 · needs key: \
                 /provider add unit-test-no-such-key <key>"
            ),
            "{text}"
        );
        assert!(
            text.contains("- /provider add groq · $GROQ_API_KEY is set"),
            "{text}"
        );
        assert!(
            listing(&Config::default(), "local", &no_env).starts_with("no provider is set up."),
        );
    }

    #[test]
    fn a_provider_without_a_key_is_said_in_a_sentence() {
        let mut config = config_with(&[("cloud", OPENAI_BASE_URL)]);
        config.providers[0].name = "unit-test-no-such-key".to_string();
        let why = blocked(&config, "unit-test-no-such-key", &no_env).expect("blocked");
        assert!(
            why.starts_with("unit-test-no-such-key needs a key: /provider add"),
            "{why}"
        );
    }

    #[test]
    fn a_turn_is_blocked_only_when_its_provider_cannot_answer() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let up = listener.local_addr().expect("addr").port();
        let down = closed_port();
        let config = config_with(&[
            ("up", &format!("http://127.0.0.1:{up}/v1")),
            ("down", &format!("http://127.0.0.1:{down}/v1")),
        ]);
        assert_eq!(blocked(&config, "up", &no_env), None);
        let why = blocked(&config, "down", &no_env).expect("blocked");
        assert!(
            why.starts_with(&format!(
                "down is not running: start the server at http://127.0.0.1:{down}/v1\n\n\
                 configured providers:"
            )),
            "{why}"
        );
        // nothing configured, and no llama-server on the default port
        let empty = Config {
            llamacpp_host: format!("http://127.0.0.1:{down}"),
            ..Config::default()
        };
        let why = blocked(&empty, "local", &no_env).expect("blocked");
        assert!(why.starts_with("no provider is set up."), "{why}");
    }

    #[test]
    fn removing_the_active_provider_moves_to_the_next() {
        let mut config = config_with(&[("a", "http://a"), ("b", "http://b")]);
        config.active_provider = Some("b".to_string());
        assert_eq!(remove(&mut config, "b"), Ok("removed b".to_string()));
        assert_eq!(config.active().name, "a");
        assert_eq!(
            remove(&mut config, "b"),
            Err("no provider named 'b'".to_string())
        );
        assert_eq!(
            remove(&mut config, "a"),
            Ok(
                "removed a. No provider is left: add one with /provider add <name> [key]"
                    .to_string()
            )
        );
        assert!(config.providers.is_empty());
        assert_eq!(config.active_provider, None);
    }

    #[test]
    fn removing_another_provider_leaves_the_active_one() {
        let mut config = config_with(&[("a", "http://a"), ("b", "http://b")]);
        config.active_provider = Some("b".to_string());
        assert_eq!(remove(&mut config, "a"), Ok("removed a".to_string()));
        assert_eq!(config.active_provider.as_deref(), Some("b"));
    }

    #[test]
    fn a_rejected_key_is_reported_in_plain_words_never_the_body() {
        let body = r#"{"type":"error","error":{"message":"API key is invalid."}}"#;
        let err = anyhow::Error::new(crate::llm::ProviderError::http(
            401,
            format!("https://api.anthropic.com returned HTTP 401: {body}"),
        ));
        assert_eq!(
            rejection("api.anthropic.com", &err),
            Check::Rejected("api.anthropic.com rejected that key (401)".to_string())
        );
        let forbidden = anyhow::Error::new(crate::llm::ProviderError::http(403, "nope"));
        assert_eq!(
            rejection("api.cloudflare.com", &forbidden),
            Check::Rejected(
                "api.cloudflare.com rejected that token or account id (403)".to_string()
            )
        );
        let transport = anyhow::anyhow!("connection refused");
        assert_eq!(
            rejection("api.openai.com", &transport),
            Check::Unreachable("cannot reach api.openai.com".to_string())
        );
        let server = anyhow::Error::new(crate::llm::ProviderError::http(500, "boom"));
        assert_eq!(
            rejection("api.openai.com", &server),
            Check::Unreachable("api.openai.com answered HTTP 500".to_string())
        );
    }

    #[test]
    fn hosts_are_cut_the_same_way_every_time() {
        assert_eq!(url_host("https://api.anthropic.com"), "api.anthropic.com");
        assert_eq!(url_host("https://api.openai.com/v1"), "api.openai.com");
        assert_eq!(url_host("localhost:8000/v1"), "localhost:8000");
    }

    #[tokio::test]
    async fn an_address_without_v1_is_asked_again_with_it() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = [0; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let (status, body) = match request[..read].starts_with(b"GET /v1/models ") {
                    true => ("200 OK", r#"{"data":[{"id":"m"}]}"#),
                    false => ("404 Not Found", "no"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let url = format!("http://127.0.0.1:{port}");
        let mut provider = config_with(&[("fake", url.as_str())]).providers.remove(0);
        let (models, moved) = server_models(&provider).await;
        assert_eq!(models, Ok(vec!["m".to_string()]));
        assert_eq!(moved, Some(format!("{url}/v1")));

        provider.base_url = format!("{url}/v1");
        assert_eq!(server_models(&provider).await.1, None);
    }

    #[tokio::test]
    async fn a_server_that_is_down_cannot_be_added_without_a_model() {
        let url = format!("http://127.0.0.1:{}/v1", closed_port());
        let mut add = plan_add(&url, &[], &Config::default(), &no_env).expect("planned");
        match check(&mut add).await {
            Check::Rejected(reason) => {
                assert!(reason.contains("did not list its models"), "{reason}");
            }
            other => panic!("expected a rejection, got {other:?}"),
        }
        // named, it is saved with a warning instead
        let mut named = plan_add(&url, &["-", "m"], &Config::default(), &no_env).expect("planned");
        assert_eq!(named.key, None);
        assert!(matches!(check(&mut named).await, Check::Unreachable(_)));
    }

    #[tokio::test]
    async fn advice_is_for_a_refused_key_and_a_silent_server_only() {
        let provider = keyed_provider("openai").expect("a preset");
        let advice = |err: &anyhow::Error| advice(err, &provider);
        let refused = anyhow::Error::new(crate::llm::ProviderError::http(401, "no"));
        assert!(advice(&refused).is_some_and(|line| line.contains("/provider add")));
        let refusal = reqwest::Client::new()
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .expect_err("nothing listens there");
        let silent =
            anyhow::Error::new(refusal).context(crate::llm::ProviderError::transport("refused"));
        assert!(advice(&silent).is_some_and(|line| line.contains("/provider")));
        // a reply that broke off half way: something did answer
        let cut = anyhow::Error::new(crate::llm::ProviderError::transport("stream dropped"));
        assert_eq!(advice(&cut), None);
        let limited = anyhow::Error::new(crate::llm::ProviderError::http(429, "slow down"));
        assert_eq!(advice(&limited), None);
        assert_eq!(advice(&anyhow::anyhow!("a tool failed")), None);
    }

    /// The commands a line of advice names, each between backticks.
    fn commands(line: &str) -> Vec<String> {
        line.split('`')
            .skip(1)
            .step_by(2)
            .map(|command| command.replace("<key>", "sk-new"))
            .collect()
    }

    #[test]
    fn every_command_the_advice_names_works_for_every_kind() {
        use crate::commands::{ProviderAction, SlashCommand};
        use clap::Parser;

        let mut providers: Vec<ProviderConfig> = registry::kinds()
            .into_iter()
            .map(|kind| ProviderConfig {
                name: kind.as_str().to_string(),
                kind,
                base_url: "http://127.0.0.1:1/v1".to_string(),
                model: "m".to_string(),
                ..ProviderConfig::default()
            })
            .collect();
        // an endpoint of your own, under the name setup writes and another
        for name in ["custom", "fake"] {
            let mut own = config_with(&[(name, "http://127.0.0.1:1/v1")]).providers;
            providers.append(&mut own);
        }
        let refused = anyhow::Error::new(crate::llm::ProviderError::http(401, "no"));
        let mut keyless = providers.last().expect("a provider").clone();
        keyless.api_key_env = Some("WIZARD_TEST_NEVER_SET".to_string());
        let shell = anyhow::Error::new(crate::llm::ProviderError::http(401, "no"));
        let shell = format!("{:#}", advise_shell(shell, &keyless));
        for line in [shell, advice(&refused, &keyless).expect("advice")] {
            assert!(line.contains("$WIZARD_TEST_NEVER_SET is not set"), "{line}");
        }
        for provider in providers {
            let config = Config {
                providers: vec![provider.clone()],
                ..Config::default()
            };
            let inside = advice(&refused, &provider).expect("advice");
            let by_key = matches!(provider.credentials(), Credentials::ApiKey { .. });
            assert_eq!(
                inside.contains("key"),
                by_key,
                "{}: {inside}",
                provider.name
            );
            let shell = advise_shell(
                anyhow::Error::new(crate::llm::ProviderError::http(401, "no")),
                &provider,
            );
            let shell = format!("{shell:#}");
            for command in commands(&inside).into_iter().chain(commands(&shell)) {
                let words: Vec<&str> = command.split_whitespace().collect();
                match words[0] {
                    "claude" => assert_eq!(command, "claude auth login"),
                    "cursor-agent" => assert_eq!(command, "cursor-agent login"),
                    "wizard" => {
                        crate::cli::Cli::try_parse_from(words).expect("parses");
                    }
                    _ => match SlashCommand::parse(&command).expect("a slash command") {
                        Ok(SlashCommand::Provider(ProviderAction::Connect { what, args })) => {
                            let args: Vec<&str> = args.iter().map(String::as_str).collect();
                            let add = plan_add(&what, &args, &config, &no_env)
                                .unwrap_or_else(|err| panic!("{command}: {err}"));
                            assert!(add.rekeys, "{command}");
                            assert_eq!(add.key.as_deref(), Some("sk-new"));
                            assert_eq!(add.provider.base_url, provider.base_url);
                            assert_eq!(add.provider.kind, provider.kind);
                        }
                        Ok(_) => {}
                        Err(err) => panic!("{command}: {err}"),
                    },
                }
            }
        }
    }
}

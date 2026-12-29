//! The provider table: what `kind = "..."` in `config.toml` actually means.
//!
//! [`ProviderKind`] is a newtype over the exact string on disk, and everything
//! a per-provider `match` would answer, the display name, the default key env
//! var, whether a key is needed at all, how to build the client, how to get
//! the backend ready, is a field on a [`ProviderDescriptor`] that each provider
//! module supplies. [`installed`] and [`kinds`] read the table of them below.
//!
//! # Why the id is the on-disk string and nothing else
//!
//! `kind = "xaioauth"` is in every `config.toml`. The lookup key is that
//! string, byte for byte, so a config written by one build loads into another
//! and back out identically. There is no id-to-string table anywhere, because
//! a table is a place the two can drift.
//!
//! # Why an unknown kind still parses
//!
//! A config written by a newer Wizard may name a kind this one lacks, and it
//! must still load so the user can `/provider use` something else. Parsing
//! therefore accepts any non-empty id and the error moves to the point of use,
//! [`unknown`], raised by `ProviderConfig::build` and by the two places that
//! validate a kind typed by a human. The message lists the kinds in the table
//! rather than a hand-maintained literal.

use std::borrow::Cow;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::provider::LlmProvider;
use crate::config::ProviderConfig;

/// Which backend a [`ProviderConfig`] talks to, as the stable string that is
/// written to `config.toml`.
///
/// `Cow` rather than `String` so the shipped kinds are compile-time constants
/// with no allocation, and rather than `&'static str` so an id read from
/// a file needs no leak. It is deliberately *not* `Copy`: a string-backed id
/// cannot be.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProviderKind(Cow<'static, str>);

impl ProviderKind {
    /// A kind whose id is known at compile time.
    pub const fn known(id: &'static str) -> Self {
        Self(Cow::Borrowed(id))
    }

    /// A kind whose id was computed, read from a config file, typed at a
    /// prompt.
    pub fn new(id: impl Into<String>) -> Self {
        Self(Cow::Owned(id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/* ---------------------------------------------------------------------- */
/* The ids the shipped providers register under                           */
/* ---------------------------------------------------------------------- */

// Every constant below is a place core knows the name of one specific
// backend. They are gathered here rather than left as literals at each site so
// that `grep -r 'ProviderKind::'` lists every such place exactly. The sites
// are:
//
//   - `Config::active` synthesizes a llama.cpp provider when nothing is
//     configured, so core has to know a local default exists.
//   - `WIZARD_GGUF_PATH` writes through to the active provider only when that
//     provider is llama.cpp.
//   - Onboarding's menu, the TUI's add-provider picker and the settings
//     sheet's presets each name backends in their rows, filtered by `kinds()`.
//     The label and the sentence beside it answer "which of these should you
//     pick" rather than "what is this backend called", a question no
//     descriptor is asked.
//   - `tools/image.rs` picks an image endpoint per backend. That belongs on a
//     capability the descriptor does not have; see the module docs there.
//   - `tools/web.rs` and `tools/image.rs` reach xAI's search and image APIs,
//     which are not chat and so are not behind a `kind` at all.
impl ProviderKind {
    /// Local llama.cpp `llama-server`. The default local backend, and the one
    /// `Config::active` synthesizes when nothing is configured.
    pub const LLAMACPP: Self = Self::known("llamacpp");
    /// Local Ollama server (native `/api/chat`).
    pub const OLLAMA: Self = Self::known("ollama");
    /// Any OpenAI-compatible Chat Completions endpoint. Also how vLLM, LM
    /// Studio, DeepSeek and every `compat.rs` preset are reached.
    pub const OPENAI: Self = Self::known("openai");
    /// Anthropic Messages API.
    pub const ANTHROPIC: Self = Self::known("anthropic");
    /// OpenRouter, with a plain API key.
    pub const OPENROUTER: Self = Self::known("openrouter");
    /// TrustedRouter, with a plain API key.
    pub const TRUSTEDROUTER: Self = Self::known("trustedrouter");
    /// MartLLM, with a plain API key.
    pub const MARTLLM: Self = Self::known("martllm");
    /// xAI (Grok), with a plain API key.
    pub const XAI: Self = Self::known("xai");
    /// xAI via account sign-in (`wizard --login xai`).
    pub const XAI_OAUTH: Self = Self::known("xaioauth");
    /// ChatGPT subscription via account sign-in (`wizard --login chatgpt`).
    pub const CHATGPT_OAUTH: Self = Self::known("chatgptoauth");
    /// Cloudflare Workers AI.
    pub const CLOUDFLARE: Self = Self::known("cloudflare");
    /// Claude on a Pro or Max subscription, through the user's own Claude Code.
    pub const CLAUDE_CODE: Self = Self::known("claudecode");
    /// Cursor models on a subscription, through the user's own `cursor-agent`.
    pub const CURSOR: Self = Self::known("cursor");
}

/// The on-disk strings a stock build's backends default to.
///
/// A default base URL, the env var a key is looked up in and the model tag
/// written into a fresh `config.toml` are *text a user would otherwise type*,
/// so onboarding, the TUI provider picker and the settings sheet can prefill a
/// form with them without naming the type behind a kind.
///
/// Only backends core actually spells out are here. A provider whose defaults
/// nothing outside it reads keeps them to itself; llama.cpp, Ollama and the
/// OpenAI kind have no entries for exactly that reason.
pub mod defaults {
    /// OpenRouter's Chat Completions base URL.
    pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
    /// OpenRouter's Auto Router, which picks a model per prompt.
    pub const OPENROUTER_MODEL: &str = "openrouter/auto";
    /// Env var holding an OpenRouter API key.
    pub const OPENROUTER_KEY_ENV: &str = "OPENROUTER_API_KEY";

    /// TrustedRouter's Chat Completions base URL.
    pub const TRUSTEDROUTER_BASE_URL: &str = "https://api.trustedrouter.com/v1";
    /// TrustedRouter's automatic route, which picks a model per prompt.
    pub const TRUSTEDROUTER_MODEL: &str = "trustedrouter/auto";
    /// Env var holding a TrustedRouter API key.
    pub const TRUSTEDROUTER_KEY_ENV: &str = "TRUSTEDROUTER_API_KEY";

    /// MartLLM's Chat Completions base URL.
    pub const MARTLLM_BASE_URL: &str = "https://api.martllm.com/v1";
    /// MartLLM's default, a model that calls tools (MartLLM has no auto route).
    pub const MARTLLM_MODEL: &str = "deepseek/deepseek-v4.1-flash";
    /// Env var holding a MartLLM API key.
    pub const MARTLLM_KEY_ENV: &str = "MARTLLM_API_KEY";

    /// Workers AI's OpenAI-compatible base URL, with the account id left as
    /// [`CLOUDFLARE_ACCOUNT_ID_PLACEHOLDER`] for onboarding to fill in.
    pub const CLOUDFLARE_BASE_URL_TEMPLATE: &str =
        "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1";
    /// The token in [`CLOUDFLARE_BASE_URL_TEMPLATE`] a configured account id
    /// replaces. Written out rather than formatted so the unsubstituted
    /// template can be shown in a form and detected when it comes back
    /// unedited.
    pub const CLOUDFLARE_ACCOUNT_ID_PLACEHOLDER: &str = "{account_id}";
    /// Default Workers AI model: GLM 5.2 (Z.ai), the most capable text model
    /// in the catalog.
    pub const CLOUDFLARE_MODEL: &str = "@cf/zai-org/glm-5.2";
    /// Env var holding a Workers AI API token.
    pub const CLOUDFLARE_KEY_ENV: &str = "CLOUDFLARE_API_TOKEN";

    /// The Workers AI base URL for one account.
    pub fn cloudflare_base_url(account_id: &str) -> String {
        CLOUDFLARE_BASE_URL_TEMPLATE.replace(CLOUDFLARE_ACCOUNT_ID_PLACEHOLDER, account_id.trim())
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Quoted, so a kind nested in a `{:?}` of `ProviderConfig` still reads
        // as the string it is on disk rather than as a bare word.
        f.debug_tuple("ProviderKind").field(&self.0).finish()
    }
}

impl Serialize for ProviderKind {
    /// A bare string, exactly as written in `config.toml`. Changing this
    /// changes every `config.toml` on disk.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ProviderKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KindVisitor;

        impl Visitor<'_> for KindVisitor {
            type Value = ProviderKind;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a provider kind, e.g. \"llamacpp\" or \"anthropic\"")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                // An empty id is the one string that can never name anything:
                // `kind = ""` is a broken file, not a kind this build lacks, so it
                // fails here.
                if value.is_empty() {
                    return Err(E::custom("provider kind is empty"));
                }
                // `--provider` takes both spellings, so the file does too.
                if value == "claude-code" {
                    return Ok(ProviderKind::CLAUDE_CODE);
                }
                Ok(ProviderKind::new(value))
            }
        }

        deserializer.deserialize_str(KindVisitor)
    }
}

/* ---------------------------------------------------------------------- */
/* Descriptors                                                            */
/* ---------------------------------------------------------------------- */

/// How a backend proves who is asking.
///
/// One field replacing four separate exhaustive matches that had each drifted
/// into their own shape: `usage::self_hosted` (is this billed?),
/// `app::session::is_local_kind` (does this run here?), `gui::settings`'s
/// `default_key_env` and `key_source` (where does the key come from?), and
/// onboarding's closing "next steps" advice. All four were asking this one
/// question, and all four had to be edited in lockstep for a new backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credentials {
    /// Runs on this machine. No key, no account, and the tokens cost
    /// electricity rather than money.
    Local,
    /// A bearer key, resolved from the configured env var, then
    /// `default_env`, then `credentials.toml`, see
    /// [`ProviderConfig::api_key`].
    ApiKey {
        /// The env var consulted when the config names none. `None` for
        /// backends where there is no conventional variable to guess.
        default_env: Option<String>,
    },
    /// An account sign-in, with tokens in a file under `~/.wizard`.
    Account {
        /// The argument to `wizard --login`, which is what the user is told
        /// to run when the token store is empty.
        login: String,
    },
}

impl Credentials {
    /// True for a backend that runs on this machine, so its tokens are not
    /// billed and `/cost` reports them as free.
    pub fn is_local(&self) -> bool {
        matches!(self, Credentials::Local)
    }

    /// The env var this backend falls back to when the config names none.
    pub fn default_env(&self) -> Option<&str> {
        match self {
            Credentials::ApiKey { default_env } => default_env.as_deref(),
            Credentials::Local | Credentials::Account { .. } => None,
        }
    }
}

/// Construct the client for one configured provider.
pub type BuildFn = Arc<dyn Fn(&ProviderConfig) -> Result<Arc<dyn LlmProvider>> + Send + Sync>;

/// Get the backend ready to answer, reporting progress as it goes.
///
/// Owned arguments rather than references because the future has to be
/// `'static` to be boxed, and this runs once per startup, the clone is
/// nothing against the process spawn it is about to wait on. The second
/// argument is the *effective* model, which is not always
/// `ProviderConfig::model`: an agent built with a `/model` override has to
/// pull the tag it will actually ask for.
pub type PrepareFn = Arc<
    dyn Fn(ProviderConfig, String) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>
        + Send
        + Sync,
>;

/// Everything core needs to know about one backend without naming its type.
///
/// Every site that needs per-provider behaviour reads a field off one of
/// these, found by kind in the table below.
#[derive(Clone)]
pub struct ProviderDescriptor {
    kind: ProviderKind,
    display_name: String,
    credentials: Credentials,
    local_server: bool,
    build: BuildFn,
    prepare: Option<PrepareFn>,
}

impl ProviderDescriptor {
    /// The four things every backend must declare. Everything else is opt-in.
    pub fn new<F>(
        kind: ProviderKind,
        display_name: impl Into<String>,
        credentials: Credentials,
        build: F,
    ) -> Self
    where
        F: Fn(&ProviderConfig) -> Result<Arc<dyn LlmProvider>> + Send + Sync + 'static,
    {
        Self {
            kind,
            display_name: display_name.into(),
            credentials,
            local_server: false,
            build: Arc::new(build),
            prepare: None,
        }
    }

    /// Declare a readiness step run once, before the first health probe.
    ///
    /// This is what lets the agent's startup path stop knowing that llama.cpp
    /// needs a server spawned and Ollama needs a model pulled. Both were
    /// open-coded, identically, in two places.
    pub fn with_prepare<F, Fut>(mut self, prepare: F) -> Self
    where
        F: Fn(ProviderConfig, String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.prepare = Some(Arc::new(move |config, model| {
            Box::pin(prepare(config, model))
        }));
        self
    }

    /// Declare that `/server` manages this backend's process.
    ///
    /// Narrower than [`Credentials::Local`] and deliberately a separate flag:
    /// Ollama also runs on this machine, but Wizard neither spawns nor stops
    /// it, so `/server status` against an Ollama provider has to keep saying
    /// the command does not apply.
    pub fn with_local_server(mut self) -> Self {
        self.local_server = true;
        self
    }

    pub fn kind(&self) -> &ProviderKind {
        &self.kind
    }

    /// The name a human reads: "xAI", "llama.cpp", "OpenAI-compatible".
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn credentials(&self) -> &Credentials {
        &self.credentials
    }

    /// Whether `/server` manages this backend's process.
    pub fn manages_local_server(&self) -> bool {
        self.local_server
    }

    /// Build the client for `config`.
    pub fn build(&self, config: &ProviderConfig) -> Result<Arc<dyn LlmProvider>> {
        // These two are programs on this machine and never read it.
        let program = [ProviderKind::CLAUDE_CODE, ProviderKind::CURSOR].contains(&config.kind);
        if !program && config.base_url.trim().is_empty() {
            anyhow::bail!(
                "provider '{}' in config.toml needs a `base_url`",
                config.name
            );
        }
        (self.build)(config)
    }

    /// Run the readiness step, if this backend has one.
    pub async fn prepare(&self, config: &ProviderConfig, model: &str) -> Result<()> {
        match &self.prepare {
            Some(prepare) => prepare(config.clone(), model.to_string()).await,
            None => Ok(()),
        }
    }
}

impl fmt::Debug for ProviderDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderDescriptor")
            .field("kind", &self.kind)
            .field("display_name", &self.display_name)
            .field("credentials", &self.credentials)
            .field("local_server", &self.local_server)
            .finish_non_exhaustive()
    }
}

/* ---------------------------------------------------------------------- */
/* The table                                                              */
/* ---------------------------------------------------------------------- */

/// Every provider Wizard ships, sorted by kind. A plain table: nothing
/// registers, nothing is withdrawn, and a lookup is a scan of ten rows.
fn table() -> Vec<ProviderDescriptor> {
    use super::providers::{
        anthropic, chatgpt, claude_code, cloudflare, cursor, llamacpp, ollama, openai, xai,
    };
    let mut rows = vec![
        anthropic::descriptor(),
        chatgpt::oauth::descriptor(),
        claude_code::descriptor(),
        cloudflare::descriptor(),
        cursor::descriptor(),
        llamacpp::descriptor(),
        ollama::descriptor(),
        openai::descriptor(),
        openai::openrouter::descriptor(),
        openai::trustedrouter::descriptor(),
        openai::martllm::descriptor(),
        xai::key_descriptor(),
        xai::oauth_descriptor(),
    ];
    rows.sort_by(|a, b| a.kind.cmp(&b.kind));
    rows
}

/// The descriptor for `kind`, or `None` when it is not one Wizard ships.
pub fn installed(kind: &ProviderKind) -> Option<ProviderDescriptor> {
    table().into_iter().find(|row| row.kind == *kind)
}

/// Every kind, sorted.
pub fn kinds() -> Vec<ProviderKind> {
    table().into_iter().map(|row| row.kind).collect()
}

/// The error every site raises for a kind nothing answers to.
///
/// One function so the message is identical whether the kind came from a
/// config file, a `/provider add`, or a settings form.
pub fn unknown(kind: &ProviderKind) -> anyhow::Error {
    let known = kinds()
        .iter()
        .map(ProviderKind::to_string)
        .collect::<Vec<_>>()
        .join("|");
    anyhow::anyhow!("unknown provider kind '{kind}' ({known})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_serializes_as_the_bare_string_it_is_on_disk() {
        #[derive(Serialize, Deserialize)]
        struct Probe {
            kind: ProviderKind,
        }

        for id in [
            "llamacpp",
            "ollama",
            "openai",
            "anthropic",
            "openrouter",
            "trustedrouter",
            "martllm",
            "xai",
            "xaioauth",
            "chatgptoauth",
            "cloudflare",
        ] {
            let raw = format!("kind = \"{id}\"\n");
            let probe: Probe = toml::from_str(&raw).expect("parse");
            assert_eq!(probe.kind.as_str(), id);
            assert_eq!(toml::to_string(&probe).expect("serialize"), raw);
        }
    }

    /// A kind nothing has registered parses, and the complaint arrives at the
    /// point of use.
    #[test]
    fn an_unregistered_kind_parses_and_fails_later() {
        #[derive(Deserialize)]
        struct Probe {
            kind: ProviderKind,
        }

        let probe: Probe = toml::from_str("kind = \"banana\"").expect("parse");
        assert!(installed(&probe.kind).is_none());
        let message = unknown(&probe.kind).to_string();
        assert!(message.contains("banana"), "{message}");
        // The list of valid kinds is the table, not typed out.
        assert!(message.contains("openai"), "{message}");
    }

    #[test]
    fn an_empty_kind_is_still_refused_at_parse() {
        #[derive(Deserialize)]
        struct Probe {
            #[allow(dead_code)]
            kind: ProviderKind,
        }

        assert!(toml::from_str::<Probe>("kind = \"\"").is_err());
    }

    #[test]
    fn credentials_answer_the_four_questions_that_used_to_be_four_matches() {
        assert!(Credentials::Local.is_local());
        assert_eq!(Credentials::Local.default_env(), None);

        let keyed = Credentials::ApiKey {
            default_env: Some("SOME_KEY".to_string()),
        };
        assert!(!keyed.is_local());
        assert_eq!(keyed.default_env(), Some("SOME_KEY"));

        let account = Credentials::Account {
            login: "xai".to_string(),
        };
        assert!(!account.is_local());
        assert_eq!(account.default_env(), None);
    }
}

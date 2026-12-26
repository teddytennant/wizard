//! One model call for a program that keeps the conversation itself: the
//! engine behind `wizard sample`.
//!
//! A call goes down the same road a step of Wizard's own loop does: the same
//! stream collection, the same retry ladder and breaker, and the same
//! assembly of the assistant message. So a caller that appends the message it
//! gets back to the messages it sent has the history the loop would have had.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::sync::{OnceCell, mpsc};

use crate::config::{Config, ProviderConfig, ProviderKind, ReasoningEffort};
use crate::llm::provider::LlmProvider;
use crate::llm::refusal::is_refusal;
use crate::llm::usage::{PriceInputs, PriceSource, estimate_cost, self_hosted};
use crate::llm::{
    ChatMessage, ChatOptions, ChatRequest, ProviderError, ToolSpec, TruncatedToolCall,
    error_is_context_overflow, is_context_overflow, is_length_cutoff,
};

use super::turn::{RETRY_ATTEMPTS, Sink, StepUsage, Streamed, assistant_message, climb};
use super::{EMPTY_COMPLETION_NUDGE, breaker, completion_is_empty, error_is_transient, retry};

/// Times in all a model that answers with nothing is asked, as in the loop.
const EMPTY_TRIES: u32 = 4;

/// How long a backend has to say how large its context window is.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(30);

/// One request.
#[derive(Debug, Clone)]
pub struct Ask {
    /// A provider's name in `config.toml`; the active one when `None`.
    pub provider: Option<String>,
    /// The provider's configured model when `None`.
    pub model: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSpec>,
    /// The configured effort when `None`.
    pub effort: Option<ReasoningEffort>,
}

/// What a request reports before it is answered.
#[derive(Debug, Clone)]
pub enum Update {
    Text(String),
    Thinking(String),
    /// A transient failure being waited out. Anything streamed so far belongs
    /// to the failed attempt.
    Retry {
        in_secs: f64,
        error: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct Reply {
    /// Append this to the request's messages to go on.
    pub message: ChatMessage,
    /// `end_turn`, `tool_use`, `max_tokens` or `refusal`.
    pub stop: &'static str,
    /// The model that answered, and the entry in `config.toml` it was reached by.
    pub model: String,
    pub provider: String,
    pub usage: Usage,
    /// List price, also when a subscription pays. `None` when unknown.
    pub cost_usd: Option<f64>,
    pub window: Option<u32>,
    pub secs: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Usage {
    /// The whole prompt, cached tokens included.
    pub prompt: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// The part of `cache_write` kept for an hour.
    pub cache_write_1h: u64,
    pub output: u64,
    /// The part of `output` spent reasoning.
    pub reasoning: u64,
}

impl Usage {
    fn from_step(step: &StepUsage) -> Self {
        let tokens = step.tokens();
        let cached = tokens.cache_read.saturating_add(tokens.cache_write);
        // Every adapter reports the whole prompt. One that reported only the
        // uncached part would show less than its own cache counts.
        let prompt = if tokens.prompt < cached {
            tokens.prompt.saturating_add(cached)
        } else {
            tokens.prompt
        };
        Self {
            prompt,
            cache_read: tokens.cache_read,
            cache_write: tokens.cache_write,
            cache_write_1h: tokens.cache_write_1h,
            output: tokens.completion,
            reasoning: tokens.reasoning,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Auth,
    Request,
    Context,
    Unavailable,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct Failure {
    pub kind: Kind,
    pub message: String,
}

impl Failure {
    pub fn request(message: impl Into<String>) -> Self {
        Self {
            kind: Kind::Request,
            message: message.into(),
        }
    }

    fn of(err: &anyhow::Error) -> Self {
        let status = err
            .downcast_ref::<ProviderError>()
            .and_then(|provider| provider.status);
        let kind = if error_is_context_overflow(err)
            || err
                .downcast_ref::<TruncatedToolCall>()
                .is_some_and(|cut| is_context_overflow(&cut.reason))
        {
            Kind::Context
        } else if matches!(status, Some(401 | 403)) {
            Kind::Auth
        } else if err.is::<TruncatedToolCall>() || !error_is_transient(err) {
            Kind::Request
        } else {
            Kind::Unavailable
        };
        Self {
            kind,
            message: format!("{err:#}"),
        }
    }
}

/// One provider entry at one model, shared by every request that asks for it.
struct Backend {
    provider: ProviderConfig,
    client: Arc<dyn LlmProvider>,
    breaker: breaker::LlmBreaker,
    /// llama.cpp's server is up, Ollama's model is pulled.
    ready: OnceCell<()>,
    window: OnceCell<Option<u32>>,
}

/// Answers requests, any number at once.
pub struct Sampler {
    config: Config,
    backends: Mutex<HashMap<(String, String), Arc<Backend>>>,
}

impl Sampler {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            backends: Mutex::default(),
        }
    }

    /// Answer `ask`, sending deltas and waits to `updates` as they happen.
    /// Dropping the future cancels the call and kills its model process.
    pub async fn sample(
        &self,
        ask: Ask,
        updates: mpsc::UnboundedSender<Update>,
    ) -> Result<Reply, Failure> {
        if ask.messages.is_empty() {
            return Err(Failure::request(
                "`messages` is empty; there is nothing to answer",
            ));
        }
        let started = Instant::now();
        let backend = self.backend(ask.provider.as_deref(), ask.model.as_deref())?;
        backend
            .ready
            .get_or_try_init(|| backend.provider.prepare(&backend.provider.model))
            .await
            .map_err(|err| Failure::of(&err))?;
        let model = backend.provider.model.clone();
        let request = ChatRequest {
            model: model.clone(),
            messages: ask.messages,
            tools: ask.tools,
            stream: true,
            options: Some(ChatOptions {
                temperature: Some(self.config.mode.temperature()),
                num_ctx: None,
                reasoning_effort: ask
                    .effort
                    .or(self.config.reasoning_effort)
                    .map(|effort| effort.as_str().to_string()),
            }),
        };

        let sink = Sink::Sample(updates);
        // The window is read beside the call, so it adds nothing to the wait.
        let (streamed, window) = tokio::join!(
            self.answered(&backend, request, &sink),
            backend.window.get_or_init(|| async {
                tokio::time::timeout(WINDOW_TIMEOUT, backend.client.context_window(&model))
                    .await
                    .ok()
                    .flatten()
            }),
        );
        let mut streamed = streamed?;

        let served = streamed.served_by.take().unwrap_or(model);
        let usage = Usage::from_step(&streamed.usage);
        let reason = streamed.done_reason.as_deref();
        let stop = if !streamed.tool_calls.is_empty() {
            "tool_use"
        } else if reason.is_some_and(is_length_cutoff) {
            "max_tokens"
        } else if is_refusal(reason) {
            "refusal"
        } else {
            "end_turn"
        };
        // fast mode is in the name the reply was billed under
        let billed = streamed.model.as_deref();
        let billed = billed.filter(|model| crate::llm::usage::fast_of(model).is_some());
        let cost_usd = list_price(
            &backend.provider,
            billed.unwrap_or(&served),
            &streamed.usage,
        );
        let images = sink
            .absorb(streamed.images, None, super::ImageSource::Assistant)
            .await;
        Ok(Reply {
            message: assistant_message(
                streamed.content,
                images,
                streamed.tool_calls,
                streamed.reasoning,
            ),
            stop,
            model: served,
            provider: backend.provider.name.clone(),
            usage,
            cost_usd,
            window: *window,
            secs: started.elapsed().as_secs_f64(),
        })
    }

    /// A reply with something in it, on the retry ladder.
    async fn answered(
        &self,
        backend: &Backend,
        mut request: ChatRequest,
        sink: &Sink,
    ) -> Result<Streamed, Failure> {
        let ladder = retry::Ladder {
            breaker: &backend.breaker,
            budget: Some(RETRY_ATTEMPTS),
            // The breaker is shared by every request to this backend, so one
            // burst of failures opens it for all of them. They wait it out
            // rather than fail together.
            wait_out_outage: true,
            patience: None,
            deadline: None,
            base_secs: self.config.retry_base_secs,
            max_secs: self.config.retry_max_secs,
            cancel: None,
            sink,
        };
        for tried in 1..=EMPTY_TRIES {
            let climbed = climb(
                &ladder,
                &backend.client,
                &request,
                sink,
                None,
                true,
                None,
                |_, _| async {},
            )
            .await
            .map_err(|err| Failure::of(&err))?;
            let retry::Climbed::Done(streamed) = climbed else {
                return Err(Failure {
                    kind: Kind::Cancelled,
                    message: "cancelled".to_string(),
                });
            };
            if !streamed.images.is_empty()
                || !completion_is_empty(&streamed.content, &streamed.tool_calls)
            {
                return Ok(streamed);
            }
            let reason = streamed.done_reason.as_deref();
            if is_refusal(reason) {
                return Err(Failure::request(
                    "the model declined the request; rephrase it or use another model",
                ));
            }
            if reason.is_some_and(is_context_overflow) {
                return Err(Failure {
                    kind: Kind::Context,
                    message: "the conversation no longer fits the model's context window; \
                              shorten the messages"
                        .to_string(),
                });
            }
            // The loop's own nudge, on this request only.
            if tried == 1 {
                request
                    .messages
                    .push(ChatMessage::user(EMPTY_COMPLETION_NUDGE));
            }
        }
        Err(Failure {
            kind: Kind::Unavailable,
            message: format!("the model returned an empty response {EMPTY_TRIES} times in a row"),
        })
    }

    fn backend(
        &self,
        provider: Option<&str>,
        model: Option<&str>,
    ) -> Result<Arc<Backend>, Failure> {
        let mut provider =
            resolve(&self.config, provider).map_err(|err| Failure::request(format!("{err:#}")))?;
        if let Some(model) = model {
            provider.model = model.to_string();
        }
        if provider.kind == ProviderKind::CLAUDE_CODE
            && crate::llm::providers::claude_code::Cli::find().is_none()
        {
            return Err(Failure {
                kind: Kind::Auth,
                message: format!(
                    "Claude Code is not installed. Run `wizard --login claude`, or install it \
                     with: {}",
                    crate::llm::providers::claude_code::INSTALL_COMMAND
                ),
            });
        }
        let key = (provider.name.clone(), provider.model.clone());
        let mut backends = self.backends.lock().expect("backends lock");
        if let Some(backend) = backends.get(&key) {
            return Ok(Arc::clone(backend));
        }
        let client = provider
            .build()
            .with_context(|| format!("building provider '{}'", provider.name))
            .map_err(|err| Failure::request(format!("{err:#}")))?;
        // One breaker per provider, whichever of its models is asked for.
        let breaker = backends
            .iter()
            .find(|((name, _), _)| *name == provider.name)
            .map_or_else(breaker::LlmBreaker::new, |(_, other)| other.breaker.clone());
        let backend = Arc::new(Backend {
            provider,
            client,
            breaker,
            ready: OnceCell::new(),
            window: OnceCell::new(),
        });
        backends.insert(key, Arc::clone(&backend));
        Ok(backend)
    }
}

/// The provider a request names. `claude` and `claude-code` work without a
/// `config.toml` entry, as `--provider` does.
fn resolve(config: &Config, name: Option<&str>) -> Result<ProviderConfig> {
    let Some(name) = name else {
        return Ok(config.active());
    };
    if let Some(provider) = config.providers.iter().find(|p| p.name == name) {
        return Ok(provider.clone());
    }
    if matches!(name, "claude" | "claude-code" | "claudecode") {
        return Ok(config
            .providers
            .iter()
            .find(|p| p.kind == ProviderKind::CLAUDE_CODE)
            .cloned()
            .unwrap_or_else(crate::llm::providers::claude_code::provider_config));
    }
    let known: Vec<_> = config.providers.iter().map(|p| p.name.as_str()).collect();
    anyhow::bail!(
        "no provider named '{name}' in config.toml (have: {}); add it with `/provider` or name one of those",
        known.join(", ")
    )
}

/// What the call's tokens cost at list price.
fn list_price(provider: &ProviderConfig, model: &str, usage: &StepUsage) -> Option<f64> {
    let local = self_hosted(&provider.kind);
    let (input, output) = provider.list_rates();
    let priced = estimate_cost(
        usage.tokens(),
        &PriceInputs {
            model,
            endpoint: &provider.base_url,
            usd_per_mtok_in: input,
            usd_per_mtok_out: output,
            self_hosted: local,
        },
    );
    (priced.source != PriceSource::Fallback).then_some(priced.usd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::CacheTokens;

    #[test]
    fn the_prompt_count_includes_the_cached_tokens() {
        let step = |prompt| StepUsage {
            prompt: Some(prompt),
            completion: Some(7),
            cache: CacheTokens {
                read: 900,
                write: 60,
                write_1h: 0,
            },
            reasoning: Some(3),
            billed_ticks: None,
            waited_ms: 0,
        };
        let whole = Usage {
            prompt: 1000,
            cache_read: 900,
            cache_write: 60,
            output: 7,
            reasoning: 3,
            cache_write_1h: 0,
        };
        assert_eq!(Usage::from_step(&step(1000)), whole);
        // Anthropic's wire counts only the uncached part.
        assert_eq!(Usage::from_step(&step(40)), whole);
        assert_eq!(
            Usage::from_step(&StepUsage::default()),
            Usage {
                prompt: 0,
                cache_read: 0,
                cache_write: 0,
                output: 0,
                reasoning: 0,
                cache_write_1h: 0,
            }
        );
    }

    #[test]
    fn a_subscription_is_priced_at_list_and_an_unknown_model_at_nothing() {
        let subscription = crate::llm::providers::claude_code::provider_config();
        let usage = StepUsage {
            prompt: Some(1_000_000),
            completion: Some(1_000_000),
            ..StepUsage::default()
        };
        assert_eq!(
            list_price(&subscription, "claude-sonnet-5-6", &usage),
            Some(12.0)
        );
        assert_eq!(list_price(&subscription, "no-such-model", &usage), None);
    }

    #[test]
    fn errors_are_named_by_what_the_caller_can_do() {
        let kind = |err: anyhow::Error| Failure::of(&err).kind;
        assert_eq!(kind(ProviderError::http(401, "bad key").into()), Kind::Auth);
        assert_eq!(
            kind(ProviderError::http(400, "no such tool").into()),
            Kind::Request
        );
        assert_eq!(
            kind(ProviderError::http(400, "prompt is too long").into()),
            Kind::Context
        );
        assert_eq!(
            kind(ProviderError::http(503, "overloaded").into()),
            Kind::Unavailable
        );
    }
}

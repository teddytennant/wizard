//! A ChatGPT **subscription**: the Responses API at `chatgpt.com/backend-api/codex`,
//! reached with OAuth tokens from [`oauth`] rather than an API key.
//!
//! Transport and sign-in ship together, unlike xAI's, because nothing outside
//! this plugin reads the ChatGPT token store: no tool authenticates against
//! OpenAI's non-chat APIs with it, so the store has exactly one consumer and
//! belongs with it. What is shared with xAI is the loopback redirect the
//! browser comes back on, and that stayed in [`crate::llm::oauth_callback`].
//!
//! The same client also serves `api.openai.com/v1/responses` with a plain API
//! key ([`ChatgptProvider::with_api_key`]), which is how `kind = "openai"`
//! reaches the models that refuse tools on Chat Completions. In that mode it
//! sends the bearer and none of the subscription's headers, and never touches
//! the token store.
//!
//! This is not the OpenAI Chat Completions API: the request is the Responses
//! shape (`instructions` + `input` items), the stream is Responses SSE
//! (`response.output_text.delta`, `response.output_item.done`, …), and every
//! call carries the ChatGPT account id and the Codex client identity that the
//! endpoint requires. Wizard's native [`ChatRequest`] is translated in and the
//! SSE is decoded back into Wizard's [`ChatChunk`] stream, so the agent core
//! sees the same interface as every other provider.
//!
//! One consequence of the Responses shape is worth stating up front: this
//! client sends `store: false`, so the endpoint remembers *nothing* between
//! requests and the whole conversation is re-sent every step, reasoning
//! included. That is why [`build_input`] replays a `reasoning` item for every
//! thinking block it is handed, and why [`decode_sse`] keeps the encrypted
//! reasoning the request asks for in `include`. Without both halves a
//! reasoning model re-derives its entire chain of thought on every step of a
//! multi-step turn, and is billed for it every time.

pub mod limits;
pub mod oauth;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use futures_util::{Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::llm::provider::LlmProvider;
use crate::llm::{
    CacheTokens, ChatChunk, ChatMessage, ChatRequest, ChatStream, ContentBlock, FunctionCall,
    ProviderError, Role, ThinkingBlock, ToolCall,
};
use oauth::StoredTokens;

/// Static fallback model list; the live list comes from `GET /models`.
const FALLBACK_MODELS: &[&str] = &[
    "gpt-6-astra",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.5",
];

/// Manages the stored OAuth tokens: hands out the bearer + account id, and
/// refreshes proactively (near expiry) or after a 401.
#[derive(Debug)]
pub struct ChatgptTokens {
    path: PathBuf,
    /// The tokens and when they were last replaced, under one lock that is
    /// held *across* the refresh call. See [`ChatgptTokens::refresh`].
    cache: Mutex<TokenCache>,
}

/// The cached tokens plus the moment they were last refreshed.
#[derive(Debug, Default)]
struct TokenCache {
    tokens: Option<StoredTokens>,
    /// When [`ChatgptTokens::refresh`] last succeeded; `None` before the first
    /// one. Read by [`ChatgptTokens::refresh_after_unauthorized`] to tell a
    /// 401 that still needs answering from one somebody else has already
    /// answered.
    refreshed_at: Option<std::time::Instant>,
}

impl ChatgptTokens {
    pub fn new() -> Result<Self> {
        Ok(Self {
            path: oauth::token_path()?,
            cache: Mutex::new(TokenCache::default()),
        })
    }

    /// Load the tokens into `cache` on first use and hand back a copy.
    ///
    /// "Not signed in" is a permanent 401 rather than a bare message: no
    /// backoff produces a token file that is not there, and an untyped error
    /// takes [`error_is_transient`](crate::llm::error_is_transient)'s
    /// permissive fallback, which spends the whole retry ladder and a
    /// circuit-breaker trip before showing the user the one line that helps.
    fn ensure_loaded(&self, cache: &mut TokenCache) -> Result<StoredTokens> {
        if cache.tokens.is_none() {
            cache.tokens = oauth::load_tokens(&self.path)?;
        }
        cache.tokens.clone().ok_or_else(|| {
            anyhow::Error::new(ProviderError::http(
                401,
                "not signed in to ChatGPT; run `/login chatgpt` (or `wizard --login chatgpt`) first",
            ))
        })
    }

    /// The `(access_token, account_id)` to authorize a request, refreshing the
    /// access token first if it is close to expiry.
    async fn credentials(&self) -> Result<(String, Option<String>)> {
        let mut cache = self.cache.lock().await;
        let tokens = self.ensure_loaded(&mut cache)?;
        if oauth::expires_soon(&tokens.access_token)
            && let Some(refreshed) = self.refresh(&mut cache).await?
        {
            return Ok((refreshed.access_token, refreshed.account_id));
        }
        Ok((tokens.access_token, tokens.account_id))
    }

    /// Force a refresh after a 401, unless somebody already did.
    ///
    /// The 401 being reacted to happened strictly before this call started, so
    /// a refresh that *completed* after it started has already replaced the
    /// rejected token and there is nothing left to do. Skipping the second
    /// refresh is not an optimization: OpenAI rotates the refresh token, so a
    /// burst of parallel subagents meeting one expiry would queue N refreshes
    /// here, each spending a grant the previous one had just superseded, and
    /// the first to be judged stale comes back as a `RevokedGrant`, which
    /// *deletes the token file* and signs the user out of a session that was
    /// perfectly valid.
    ///
    /// The timestamp is read before the lock deliberately: the wait for the
    /// lock is exactly the window in which another task's refresh lands.
    async fn refresh_after_unauthorized(&self) -> Result<bool> {
        let entered = std::time::Instant::now();
        let mut cache = self.cache.lock().await;
        if cache
            .refreshed_at
            .is_some_and(|refreshed| refreshed >= entered)
        {
            return Ok(true);
        }
        Ok(self.refresh(&mut cache).await?.is_some())
    }

    /// Exchange the refresh token for new tokens, persist, and cache them.
    /// `None` when there is no refresh token to use.
    ///
    /// Takes the locked cache rather than acquiring it, so the whole
    /// read-refresh-write is one critical section. Dropping the lock around
    /// the HTTP call would let two callers read the same single-use refresh
    /// token and spend it twice.
    async fn refresh(&self, cache: &mut TokenCache) -> Result<Option<StoredTokens>> {
        let current = self.ensure_loaded(cache)?;
        let Some(refresh_token) = current.refresh_token.clone() else {
            return Ok(None);
        };
        let response = match oauth::refresh(&refresh_token).await {
            Ok(response) => response,
            // A revoked/expired grant never refreshes again: forget the stored
            // tokens so the next run re-prompts for sign-in (as xai_oauth does).
            Err(err) if err.is::<oauth::RevokedGrant>() => {
                let _ = oauth::clear_tokens(&self.path);
                cache.tokens = None;
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        // A refresh may omit the refresh token or id_token; keep what we had.
        let id_token = response.id_token.or(current.id_token);
        let account_id = id_token
            .as_deref()
            .and_then(oauth::account_id_from_id_token)
            .or(current.account_id);
        let merged = StoredTokens {
            access_token: response.access_token,
            refresh_token: response.refresh_token.or(current.refresh_token),
            id_token,
            account_id,
        };
        // Persisted before it is cached, so a re-exec or a second Wizard picks
        // up the token this one just minted rather than replaying the spent
        // refresh token still on disk.
        oauth::save_tokens(&self.path, &merged)?;
        cache.tokens = Some(merged.clone());
        cache.refreshed_at = Some(std::time::Instant::now());
        Ok(Some(merged))
    }
}

/// How a request proves who is asking.
#[derive(Debug)]
enum Auth {
    /// A ChatGPT subscription: stored OAuth tokens and the Codex client
    /// identity the subscription endpoint requires.
    Account(Arc<ChatgptTokens>),
    /// An OpenAI API key, for `api.openai.com/v1/responses`. Sent as the
    /// bearer and nothing else.
    ApiKey(String),
}

/// Client for one Responses API endpoint: a ChatGPT-subscription account, or
/// OpenAI's own API with a key.
#[derive(Debug)]
pub struct ChatgptProvider {
    http: reqwest::Client,
    base_url: String,
    model: String,
    auth: Auth,
    /// A stable id for this process's requests (the endpoint expects one).
    session_id: String,
    /// Set once the endpoint says this account cannot use the default model,
    /// so later requests go straight to [`oauth::ROLLOUT_FALLBACK_MODEL`].
    default_unavailable: std::sync::atomic::AtomicBool,
}

impl ChatgptProvider {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Result<Self> {
        let auth = Auth::Account(Arc::new(ChatgptTokens::new()?));
        Ok(Self::with_auth(base_url, model, auth))
    }

    /// A client for OpenAI's own Responses API, authorized by an API key.
    pub fn with_api_key(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self::with_auth(base_url, model, Auth::ApiKey(api_key.into()))
    }

    fn with_auth(base_url: impl Into<String>, model: impl Into<String>, auth: Auth) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = crate::llm::chat_http_builder(crate::llm::client_read_timeout_for(&base_url))
            .build()
            .unwrap_or_default();
        Self {
            http,
            base_url,
            model: model.into(),
            auth,
            session_id: session_id(),
            default_unavailable: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// The subscription's `GET /models` refuses a request without
    /// `client_version` (HTTP 400, "Field required"), the way the Codex CLI it
    /// expects always sends one. OpenAI's own API takes no such parameter.
    fn models_url(&self) -> String {
        match self.auth {
            Auth::Account(_) => format!(
                "{}/models?client_version={}",
                self.base_url,
                env!("CARGO_PKG_VERSION")
            ),
            Auth::ApiKey(_) => self.url("/models"),
        }
    }

    /// Attach the auth + Codex-client headers a subscription request needs,
    /// or the bearer alone for an API key.
    async fn authed(&self, builder: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        let tokens = match &self.auth {
            Auth::Account(tokens) => tokens,
            Auth::ApiKey(key) => return Ok(builder.bearer_auth(key)),
        };
        let (access, account) = tokens.credentials().await?;
        let mut builder = builder
            .header("Authorization", format!("Bearer {access}"))
            .header("originator", oauth::API_ORIGINATOR)
            .header("User-Agent", user_agent())
            .header("session-id", &self.session_id)
            .header("OpenAI-Beta", "responses=experimental");
        if let Some(account) = account {
            builder = builder.header("ChatGPT-Account-ID", account);
        }
        Ok(builder)
    }

    fn build_request_body(&self, request: &ChatRequest) -> Value {
        let cache_project = matches!(self.auth, Auth::Account(_)) && crate::config::fast_harness();
        let (instructions, input) = build_input(&request.messages, cache_project);
        let mut body = json!({
            "model": request.model,
            "input": input,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            // The subscription endpoint is stateless per call for this client.
            "store": false,
            "stream": true,
            "include": ["reasoning.encrypted_content"],
        });
        if !instructions.is_empty() {
            body["instructions"] = Value::String(instructions);
        }
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|spec| {
                json!({
                    "type": "function",
                    "name": spec.function.name,
                    "description": spec.function.description,
                    "parameters": spec.function.parameters,
                })
            })
            .collect();
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(options) = &request.options
            && let Some(effort) = &options.reasoning_effort
        {
            // A model outside the table is sent what was asked for, as before.
            let effort =
                crate::llm::wire::reasoning_effort_for(&request.model, effort).unwrap_or(effort);
            body["reasoning"] = json!({ "effort": effort, "summary": "auto" });
        }
        // The same routing key the Chat Completions client sends this API.
        if matches!(self.auth, Auth::ApiKey(_))
            && let Some(key) = crate::llm::wire::prompt_cache_key(&request.model, &request.messages)
        {
            body["prompt_cache_key"] = json!(key);
        }
        body
    }

    async fn post_responses(&self, request: &ChatRequest) -> Result<reqwest::Response> {
        let body = self.build_request_body(request);
        let send = || async {
            self.authed(self.http.post(self.url("/responses")).json(&body))
                .await?
                .header("Accept", "text/event-stream")
                .send()
                .await
                .with_context(|| format!("chat request to {} failed", self.base_url))
        };
        let mut response = send().await?;
        // One refresh-and-retry on 401, exactly as the keyed OpenAI client does.
        // An API key has nothing to refresh.
        if let Auth::Account(tokens) = &self.auth
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
            && tokens.refresh_after_unauthorized().await.unwrap_or(false)
        {
            response = send().await?;
        }
        Ok(response)
    }

    /// Error for a non-success HTTP response. Takes the response whole so the
    /// server's `Retry-After` is read before `text()` consumes it: a plan
    /// usage limit is exactly the case where the endpoint knows the wait and
    /// our ladder does not.
    async fn http_failure(&self, response: reqwest::Response) -> anyhow::Error {
        let status = response.status();
        let retry_after = crate::llm::retry_after_from_headers(response.headers());
        let body = response.text().await.unwrap_or_default();
        let message = match self.auth {
            Auth::Account(_) => {
                let hint = if status == reqwest::StatusCode::UNAUTHORIZED {
                    " — sign in again from Settings"
                } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    " — your ChatGPT plan's usage limit was reached"
                } else {
                    ""
                };
                format!("ChatGPT returned HTTP {status}{hint}: {body}")
            }
            Auth::ApiKey(_) => format!("{} returned HTTP {status}: {body}", self.base_url),
        };
        crate::llm::http_error_with_retry_after(status.as_u16(), message, retry_after)
    }
}

#[async_trait]
impl LlmProvider for ChatgptProvider {
    async fn health(&self) -> Result<()> {
        let mut response = self
            .authed(self.http.get(self.models_url()))
            .await?
            .send()
            .await
            .with_context(|| format!("cannot reach {}", self.base_url))?;
        if !response.status().is_success() {
            return Err(self.http_failure(response).await);
        }

        // Headless startup keeps this client for /responses. Finish the body
        // so HTTP/1.1 can reuse the socket, but health depends only on status.
        const MAX_BYTES: u64 = 256 * 1024;
        if response.content_length().is_none_or(|len| len <= MAX_BYTES) {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(100), async {
                let mut remaining = MAX_BYTES;
                while let Ok(Some(chunk)) = response.chunk().await {
                    if chunk.len() as u64 >= remaining {
                        break;
                    }
                    remaining -= chunk.len() as u64;
                }
            })
            .await;
        }
        Ok(())
    }

    async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
        Ok(true)
    }

    async fn list_models(&self) -> Result<Vec<String>> {
        let response = match self.authed(self.http.get(self.models_url())).await {
            Ok(builder) => builder.send().await,
            Err(_) => return Ok(fallback_models()),
        };
        let Ok(response) = response else {
            return Ok(fallback_models());
        };
        if !response.status().is_success() {
            return Ok(fallback_models());
        }
        match response.json::<ModelsResponse>().await {
            Ok(models) => {
                let ids = models.ids();
                if ids.is_empty() {
                    Ok(fallback_models())
                } else {
                    Ok(ids)
                }
            }
            Err(_) => Ok(fallback_models()),
        }
    }

    async fn chat_stream(&self, request: ChatRequest) -> Result<ChatStream> {
        use std::sync::atomic::Ordering;
        let mut request = request;
        // The rollout fallback is about what a subscription may use. A key
        // that cannot reach a model is told so by the API.
        let asks_default =
            matches!(self.auth, Auth::Account(_)) && request.model == oauth::DEFAULT_MODEL;
        if asks_default && self.default_unavailable.load(Ordering::Relaxed) {
            request.model = oauth::ROLLOUT_FALLBACK_MODEL.to_string();
        }
        let mut response = self.post_responses(&request).await?;
        if asks_default
            && request.model == oauth::DEFAULT_MODEL
            && model_may_be_unavailable(response.status())
        {
            let status = response.status();
            let retry_after = crate::llm::retry_after_from_headers(response.headers());
            let body = response.text().await.unwrap_or_default();
            if !names_unavailable_model(&body) {
                return Err(crate::llm::http_error_with_retry_after(
                    status.as_u16(),
                    format!("ChatGPT returned HTTP {status}: {body}"),
                    retry_after,
                ));
            }
            tracing::warn!(
                "{} is not available on this ChatGPT account yet; using {}",
                oauth::DEFAULT_MODEL,
                oauth::ROLLOUT_FALLBACK_MODEL
            );
            self.default_unavailable.store(true, Ordering::Relaxed);
            request.model = oauth::ROLLOUT_FALLBACK_MODEL.to_string();
            response = self.post_responses(&request).await?;
        }
        // Every reply carries the plan's windows, the refusal at the limit
        // included, which is the one `/usage` is most wanted after.
        if let Some(reading) = limits::from_headers(response.headers()) {
            limits::record(reading);
        }
        if !response.status().is_success() {
            return Err(self.http_failure(response).await);
        }
        let bytes = response
            .bytes_stream()
            .map(|item| match item {
                Ok(chunk) => Ok(chunk.to_vec()),
                Err(e) => Err(anyhow!(e).context(ProviderError::transport(
                    "ChatGPT response stream was interrupted",
                ))),
            })
            .boxed();
        Ok(decode_sse(bytes))
    }

    async fn context_window(&self, model: &str) -> Option<u32> {
        crate::llm::wire::context_window(model)
    }

    fn label(&self) -> String {
        let vendor = match self.auth {
            Auth::Account(_) => "chatgpt",
            Auth::ApiKey(_) => "openai",
        };
        format!("{vendor}:{}", self.model)
    }
}

/// Statuses the endpoint answers a model the account cannot use with.
fn model_may_be_unavailable(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 400 | 403 | 404)
}

/// Whether an error body is about the model itself rather than the request.
fn names_unavailable_model(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    body.contains("model")
        && [
            "not supported",
            "not found",
            "does not exist",
            "not available",
            "unsupported",
            "no access",
            "access to model",
        ]
        .iter()
        .any(|phrase| body.contains(phrase))
}

fn fallback_models() -> Vec<String> {
    FALLBACK_MODELS.iter().map(|m| m.to_string()).collect()
}

/// A per-process request id. `getrandom` avoids the `Date`/`rand` bans in some
/// build contexts and is already a dependency.
fn session_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn user_agent() -> String {
    format!("codex_cli_rs/{} (wizard)", env!("CARGO_PKG_VERSION"))
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    /// OpenAI's shape: `{"data": [{"id": ...}]}`.
    #[serde(default)]
    data: Vec<ModelEntry>,
    /// The Codex backend's shape: `{"models": [{"slug": ...}]}`.
    #[serde(default)]
    models: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
}

impl ModelsResponse {
    fn ids(self) -> Vec<String> {
        self.data
            .into_iter()
            .chain(self.models)
            .filter_map(|m| m.slug.or(m.id))
            .filter(|id| !id.is_empty())
            .collect()
    }
}

/// Translate native messages into `(instructions, input)`: system messages join
/// into `instructions`; user/assistant/tool turns become Responses `input`
/// items. Assistant tool calls become `function_call` items carrying the
/// `call_id` the provider itself issued, and each `tool_result` block becomes
/// a `function_call_output` item bound to that id, so a parallel batch
/// yields N consecutive outputs with nothing interleaved between them.
///
/// An assistant turn's reasoning is replayed too, as a `reasoning` item
/// ahead of the text and the calls it produced. That is not a nicety. The
/// request carries `store: false`, so the endpoint holds no state between
/// calls; a reasoning model handed back its own tool results but *not* its
/// own reasoning has to re-derive the whole chain of thought before it can
/// use them, on every step of every multi-step turn, and the account is
/// billed for those tokens every time. The request already asks for
/// `reasoning.encrypted_content`; this is the half that spends it.
fn build_input(messages: &[ChatMessage], cache_project: bool) -> (String, Vec<Value>) {
    let mut instructions: Vec<String> = Vec::new();
    let mut input: Vec<Value> = Vec::new();

    for (index, message) in messages.iter().enumerate() {
        match message.role {
            Role::System => {
                // The subscription can cache a long project section in input.
                // Only move text marked by the agent, never infer it from layout.
                let text = if cache_project
                    && index == 0
                    && let [
                        ContentBlock::Text(prefix),
                        ContentBlock::Text(project),
                        ContentBlock::Text(suffix),
                    ] = message.content.as_slice()
                    && project.is_project
                    && project.text.len() >= crate::llm::PROJECT_CACHE_MIN_BYTES
                {
                    input.push(json!({
                        "type": "message", "role": "developer",
                        "content": [{"type": "input_text", "text": project.text}],
                    }));
                    format!("{}{}", prefix.text, suffix.text)
                } else {
                    message.text()
                };
                if !text.is_empty() {
                    instructions.push(text);
                }
            }
            Role::User => {
                let mut content = vec![json!({ "type": "input_text", "text": message.text() })];
                // Responses takes images as `input_image` parts carrying a data
                // URI: the same base64 the other providers get, differently
                // wrapped.
                for image in message.images() {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": image.data_uri(),
                    }));
                }
                input.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": content,
                }));
            }
            Role::Assistant => {
                // What the turn *said*, assembled before its reasoning is
                // prepended: the API accepts a replayed `reasoning` item only
                // when the item it produced still follows it, so a turn with
                // nothing after the reasoning replays no reasoning either.
                let mut turn: Vec<Value> = Vec::new();
                // An assistant turn carries no image content on this API
                // either: images the model generated are named in its text.
                let text = crate::llm::assistant_content(message);
                if !text.is_empty() {
                    turn.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text }],
                    }));
                }
                for call in message.tool_calls() {
                    // Responses wants arguments as a JSON string, not an object.
                    let arguments = match &call.function.arguments {
                        Value::Null => "{}".to_string(),
                        other => other.to_string(),
                    };
                    turn.push(json!({
                        "type": "function_call",
                        "name": call.function.name,
                        "arguments": arguments,
                        "call_id": call.id,
                    }));
                }
                if turn.is_empty() {
                    continue;
                }
                // Reasoning first, which is the order the model emitted it in:
                // it thinks, then it answers or calls a tool. The agent loop
                // builds the assistant message the same way round.
                for block in &message.content {
                    match block {
                        ContentBlock::Thinking(thinking) => {
                            input.extend(reasoning_item(thinking));
                        }
                        ContentBlock::Text(_)
                        | ContentBlock::Image(_)
                        | ContentBlock::ToolUse(_)
                        | ContentBlock::ToolResult(_) => {}
                    }
                }
                input.append(&mut turn);
            }
            Role::Tool => {
                for result in message.tool_results() {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": result.tool_use_id,
                        "output": result.content,
                    }));
                }
            }
        }
    }
    (instructions.join("\n\n"), input)
}

/// The `reasoning` input item that replays one thinking block, or `None` when
/// there is nothing this endpoint can take back.
///
/// The reasoning itself is opaque: the endpoint hands it over encrypted (the
/// request's `include: ["reasoning.encrypted_content"]`) and only it can read
/// it back. A block without that payload is a summary with no reasoning
/// behind it (an Anthropic-signed thinking block from a session that changed
/// providers, or a stream where `include` was refused), and replaying it
/// would spend context on prose the model gains nothing from.
///
/// The item id rides in [`ThinkingBlock::signature`], which is the field for
/// "the opaque token this provider needs echoed back verbatim"; on Anthropic
/// the same field carries a `thinking.signature`. It is omitted rather than
/// invented when the stream did not carry one.
fn reasoning_item(block: &ThinkingBlock) -> Option<Value> {
    let encrypted = block.data.as_deref()?;
    // The summary is what the stream also emitted as `reasoning_summary_text`
    // deltas; it goes back in the shape it arrived in, and an item that never
    // had one goes back with an empty list rather than an empty string part.
    let summary = if block.thinking.is_empty() {
        Vec::new()
    } else {
        vec![json!({ "type": "summary_text", "text": block.thinking })]
    };
    let mut item = json!({
        "type": "reasoning",
        "encrypted_content": encrypted,
        "summary": summary,
    });
    if let Some(id) = block.signature.as_deref().filter(|id| !id.is_empty()) {
        item["id"] = Value::String(id.to_string());
    }
    Some(item)
}

/* --- SSE decoding --------------------------------------------------------- */

/// One decoded Responses SSE event (the subset Wizard acts on).
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum Event {
    #[serde(rename = "response.output_text.delta")]
    TextDelta { delta: String },
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningDelta { delta: String },
    #[serde(rename = "response.output_item.done")]
    ItemDone { item: OutputItem },
    #[serde(rename = "response.completed")]
    Completed { response: CompletedResponse },
    /// A reply the endpoint stopped early (the output-token ceiling, the
    /// context window). Carries the same payload as `response.completed` plus
    /// `incomplete_details.reason`, and it is the *only* place this API says
    /// so, which is why it cannot be lumped in with the unknown events.
    #[serde(rename = "response.incomplete")]
    Incomplete { response: CompletedResponse },
    #[serde(rename = "response.failed")]
    Failed { response: FailedResponse },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum OutputItem {
    #[serde(rename = "function_call")]
    FunctionCall {
        name: String,
        /// Arguments as a JSON string, per the Responses wire format.
        #[serde(default)]
        arguments: String,
        /// The id the Responses API issued for this call. It comes straight
        /// back as the `function_call_output`'s `call_id`. Re-inventing it
        /// would make a parallel batch impossible to answer.
        #[serde(default)]
        call_id: String,
    },
    /// The model's reasoning for this turn. The request asks for
    /// `reasoning.encrypted_content`, so the payload arrives encrypted and
    /// is kept verbatim to be replayed on the next step (see
    /// [`reasoning_item`]); dropping it is what made a `store: false`
    /// reasoning model start every step from a blank slate.
    #[serde(rename = "reasoning")]
    Reasoning {
        /// The `rs_…` id the endpoint issued for this item.
        #[serde(default)]
        id: String,
        /// The reasoning itself, opaque and readable only by the endpoint.
        #[serde(default)]
        encrypted_content: Option<String>,
        /// The readable summary the stream also emitted as
        /// `response.reasoning_summary_text` deltas.
        #[serde(default)]
        summary: Vec<ReasoningSummary>,
    },
    #[serde(other)]
    Other,
}

/// One `summary_text` part of a reasoning item.
#[derive(Debug, Deserialize)]
struct ReasoningSummary {
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
struct CompletedResponse {
    #[serde(default)]
    usage: Option<Usage>,
    /// Why the reply stopped short, on a `response.incomplete`.
    #[serde(default)]
    incomplete_details: Option<IncompleteDetails>,
}

/// Why the endpoint ended a reply early: `max_output_tokens`, or a context
/// window that ran out.
#[derive(Debug, Deserialize)]
struct IncompleteDetails {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    /// The Responses API's nesting for the cached-prefix counter.
    #[serde(default)]
    input_tokens_details: Option<InputTokensDetails>,
    /// The Responses API's nesting for the reasoning-token counter.
    #[serde(default)]
    output_tokens_details: Option<OutputTokensDetails>,
    /// Only read to settle whether `output_tokens` already contains the
    /// reasoning tokens; see [`crate::llm::completion_with_reasoning`]. On
    /// this endpoint it always does, and the check says so rather than
    /// assuming it.
    #[serde(default)]
    total_tokens: Option<u64>,
}

/// `usage.input_tokens_details` (subset): the breakdown of `input_tokens`.
#[derive(Debug, Deserialize)]
struct InputTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

/// `usage.output_tokens_details` (subset): the breakdown of `output_tokens`.
#[derive(Debug, Deserialize)]
struct OutputTokensDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

impl Usage {
    /// Prompt tokens the endpoint served from its cache.
    ///
    /// A **subset** of `input_tokens`, the way OpenAI counts everywhere: the
    /// cached part is billed at a discount but still counted, so the two are
    /// never summed. This client sends `store: false` and re-sends the whole
    /// conversation every step, so on a multi-step turn this is most of the
    /// prompt and it is the difference between a turn priced honestly and one
    /// priced at up to 10x.
    fn cached_tokens(&self) -> u64 {
        self.input_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or(0)
    }

    /// Reasoning tokens the model generated, when the endpoint reports them.
    /// A **subset** of [`Self::output_tokens_total`].
    fn reasoning_tokens(&self) -> Option<u64> {
        self.output_tokens_details
            .as_ref()
            .and_then(|details| details.reasoning_tokens)
    }

    /// Every token the reply was billed for at the output rate. The Responses
    /// API counts reasoning inside `output_tokens` already, so this normally
    /// returns it untouched.
    fn output_tokens_total(&self) -> Option<u64> {
        crate::llm::completion_with_reasoning(
            self.input_tokens,
            self.output_tokens,
            self.reasoning_tokens(),
            self.total_tokens,
        )
    }
}

#[derive(Debug, Deserialize)]
struct FailedResponse {
    #[serde(default)]
    error: Option<FailedError>,
}

#[derive(Debug, Deserialize)]
struct FailedError {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

struct SseState<S> {
    bytes: S,
    buf: Vec<u8>,
    tool_calls: Vec<ToolCall>,
    /// Reasoning items seen this response, in arrival order, for replay on
    /// the next request.
    reasoning: Vec<ThinkingBlock>,
    prompt_tokens: Option<u64>,
    output_tokens: Option<u64>,
    /// Reasoning tokens the model generated (a subset of `output_tokens`),
    /// when the endpoint reports them. See [`Usage::reasoning_tokens`].
    reasoning_tokens: Option<u64>,
    /// Prompt tokens the endpoint served from its cache (a subset of
    /// `prompt_tokens`). See [`Usage::cached_tokens`].
    cached_prompt_tokens: u64,
    done: bool,
    /// The endpoint *said* the response was over: `response.completed`,
    /// `response.incomplete`, `response.failed`, or the `[DONE]` sentinel.
    /// EOF also sets [`SseState::done`], and separating the two is what stops
    /// a connection cut mid-generation from being handed to the agent as a
    /// complete, shorter reply, a success it has no reason to retry.
    terminated: bool,
    /// Why the reply ended, when the endpoint said it ended early.
    done_reason: Option<String>,
    emitted_final: bool,
    failure: Option<String>,
    /// Payloads that were not JSON, for the error a cut stream raises.
    unreadable: crate::llm::Unreadable,
}

/// Decode a Responses SSE byte stream into a [`ChatStream`]: text and reasoning
/// summary deltas are emitted live; completed `reasoning` and `function_call`
/// items are accumulated and flushed in one synthesized `done: true` chunk at
/// the end.
pub(crate) fn decode_sse<S>(bytes: S) -> ChatStream
where
    S: Stream<Item = Result<Vec<u8>>> + Send + Unpin + 'static,
{
    let state = SseState {
        bytes,
        buf: Vec::new(),
        tool_calls: Vec::new(),
        reasoning: Vec::new(),
        prompt_tokens: None,
        output_tokens: None,
        reasoning_tokens: None,
        cached_prompt_tokens: 0,
        done: false,
        terminated: false,
        done_reason: None,
        emitted_final: false,
        failure: None,
        unreadable: crate::llm::Unreadable::default(),
    };
    stream::try_unfold(state, |mut state| async move {
        loop {
            if state.emitted_final {
                return Ok(None);
            }
            while let Some(payload) = crate::llm::sse::next_data(&mut state.buf) {
                let payload = payload.as_str();
                if payload == "[DONE]" {
                    state.done = true;
                    state.terminated = true;
                    continue;
                }
                // Codex reads this event on its websocket transport. The
                // substring test keeps the second parse off every delta.
                if payload.contains("\"codex.rate_limits\"") {
                    if let Some(reading) = serde_json::from_str::<Value>(payload)
                        .ok()
                        .as_ref()
                        .and_then(limits::from_event)
                    {
                        limits::record(reading);
                    }
                    continue;
                }
                let event: Event = match serde_json::from_str(payload) {
                    Ok(event) => event,
                    Err(_) => {
                        state.unreadable.note(payload);
                        continue;
                    }
                };
                match event {
                    Event::TextDelta { delta } if !delta.is_empty() => {
                        return Ok(Some((ChatChunk::text(delta, false), state)));
                    }
                    Event::ReasoningDelta { delta } if !delta.is_empty() => {
                        return Ok(Some((ChatChunk::text(delta, true), state)));
                    }
                    Event::ItemDone {
                        item:
                            OutputItem::FunctionCall {
                                name,
                                arguments,
                                call_id,
                            },
                    } => {
                        let arguments = serde_json::from_str(&arguments).unwrap_or(Value::Null);
                        state.tool_calls.push(ToolCall {
                            id: call_id,
                            function: FunctionCall { name, arguments },
                        });
                    }
                    Event::ItemDone {
                        item:
                            OutputItem::Reasoning {
                                id,
                                encrypted_content,
                                summary,
                            },
                    } => {
                        let thinking: String = summary.into_iter().map(|part| part.text).collect();
                        // Kept even when the payload is missing: what makes a
                        // block replayable is `reasoning_item`'s call, and a
                        // session file that records what the model thought is
                        // worth more than one that records nothing.
                        state.reasoning.push(ThinkingBlock {
                            thinking,
                            signature: (!id.is_empty()).then_some(id),
                            data: encrypted_content,
                        });
                    }
                    Event::Completed { response } | Event::Incomplete { response } => {
                        if let Some(usage) = response.usage {
                            state.prompt_tokens = usage.input_tokens;
                            state.output_tokens = usage.output_tokens_total();
                            state.reasoning_tokens = usage.reasoning_tokens();
                            state.cached_prompt_tokens = usage.cached_tokens();
                        }
                        // A reply the endpoint cut short has to reach the agent
                        // as a finish reason, not as an ordinary stop: when the
                        // ceiling lands mid `function_call`, the arguments
                        // string is half-written and decodes to nothing usable,
                        // and dispatching that runs a *different* action than
                        // the model asked for (see
                        // `agent::turn::truncated_tool_call`).
                        if let Some(reason) = response
                            .incomplete_details
                            .and_then(|details| details.reason)
                        {
                            state.done_reason = Some(reason);
                        }
                        state.done = true;
                        state.terminated = true;
                    }
                    Event::Failed { response } => {
                        // Both halves when both are there: the code names the
                        // failure ("context_length_exceeded") and the message
                        // explains it.
                        let message = match response.error {
                            Some(FailedError {
                                message: Some(message),
                                code: Some(code),
                            }) => format!("{message} ({code})"),
                            Some(FailedError {
                                message: Some(text),
                                code: None,
                            })
                            | Some(FailedError {
                                message: None,
                                code: Some(text),
                            }) => text,
                            _ => "the response failed".to_string(),
                        };
                        state.failure = Some(message);
                        state.done = true;
                        state.terminated = true;
                    }
                    _ => {}
                }
            }
            if state.done {
                if let Some(message) = state.failure.take() {
                    // A failed response is the server's fault and worth a
                    // retry, except the one that says the prompt does not fit:
                    // that is the 400 it would have been up front, which the
                    // loop answers by compacting.
                    let status = if crate::llm::says_context_overflow(&message) {
                        400
                    } else {
                        502
                    };
                    return Err(anyhow!(ProviderError::http(status, message)));
                }
                if !state.terminated {
                    return Err(state.unreadable.cut("the ChatGPT stream"));
                }
                state.emitted_final = true;
                return Ok(Some((build_final(&mut state), state)));
            }
            match state.bytes.next().await {
                Some(Ok(data)) => state.buf.extend_from_slice(&data),
                Some(Err(e)) => return Err(e),
                None => {
                    if !state.buf.is_empty() && state.buf.last() != Some(&b'\n') {
                        state.buf.push(b'\n');
                    }
                    state.done = true;
                }
            }
        }
    })
    .boxed()
}

fn build_final<S>(state: &mut SseState<S>) -> ChatChunk {
    let mut tool_calls = std::mem::take(&mut state.tool_calls);
    // The Responses API always sends a `call_id`; this only covers a proxy
    // that does not.
    crate::llm::ensure_tool_call_ids(&mut tool_calls);
    // Reasoning ahead of the calls it produced: that is the order the endpoint
    // emitted them in, and the order `build_input` has to replay them in.
    let mut content: Vec<ContentBlock> = std::mem::take(&mut state.reasoning)
        .into_iter()
        .map(ContentBlock::Thinking)
        .collect();
    content.extend(tool_calls.into_iter().map(ContentBlock::ToolUse));
    ChatChunk {
        message: Some(ChatMessage::new(Role::Assistant, content)),
        done: true,
        // Only an early ending is reported; anything else stopped normally.
        done_reason: Some(
            state
                .done_reason
                .take()
                .unwrap_or_else(|| "stop".to_string()),
        ),
        eval_count: state.output_tokens,
        prompt_eval_count: state.prompt_tokens,
        // No write count: like the Chat Completions endpoints, the Responses
        // prompt cache is automatic and bills no separate cache write, so
        // zero is the only honest reading here.
        cache: CacheTokens {
            read: state.cached_prompt_tokens,
            write: 0,
            write_1h: 0,
        },
        reasoning_eval_count: state.reasoning_tokens,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn models_are_requested_with_a_client_version() {
        let url = super::ChatgptProvider::new("https://chatgpt.example/backend-api/codex/", "m")
            .unwrap()
            .models_url();
        assert_eq!(
            url,
            format!(
                "https://chatgpt.example/backend-api/codex/models?client_version={}",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    #[test]
    fn both_models_list_shapes_parse() {
        let openai: super::ModelsResponse =
            serde_json::from_str(r#"{"data":[{"id":"gpt-5.6-sol"}]}"#).unwrap();
        assert_eq!(openai.ids(), vec!["gpt-5.6-sol"]);
        let codex: super::ModelsResponse = serde_json::from_str(
            r#"{"models":[{"slug":"gpt-6-astra","display_name":"GPT-6 Astra"},{"slug":"gpt-5.6-sol"}]}"#,
        )
        .unwrap();
        assert_eq!(codex.ids(), vec!["gpt-6-astra", "gpt-5.6-sol"]);
    }

    #[test]
    fn only_a_model_error_triggers_the_rollout_fallback() {
        use super::{model_may_be_unavailable, names_unavailable_model};
        use reqwest::StatusCode;
        assert!(model_may_be_unavailable(StatusCode::BAD_REQUEST));
        assert!(model_may_be_unavailable(StatusCode::NOT_FOUND));
        assert!(!model_may_be_unavailable(StatusCode::TOO_MANY_REQUESTS));
        assert!(!model_may_be_unavailable(StatusCode::UNAUTHORIZED));
        assert!(names_unavailable_model(
            r#"{"detail":"The 'gpt-6-astra' model is not supported when using Codex with a ChatGPT account."}"#
        ));
        assert!(names_unavailable_model(
            r#"{"error":{"message":"Model gpt-6-astra does not exist"}}"#
        ));
        assert!(!names_unavailable_model(
            r#"{"detail":"Instructions are not valid"}"#
        ));
        assert!(!names_unavailable_model(
            r#"{"detail":"Unsupported parameter: reasoning.summary"}"#
        ));
    }

    use super::*;
    use crate::llm::ToolSpec;

    fn request(messages: Vec<ChatMessage>, tools: Vec<ToolSpec>) -> ChatRequest {
        ChatRequest {
            model: "gpt-5.2".to_string(),
            messages,
            tools,
            stream: true,
            options: None,
        }
    }

    fn provider() -> ChatgptProvider {
        // No tokens needed to test request translation.
        ChatgptProvider {
            http: reqwest::Client::new(),
            base_url: oauth::BASE_URL.to_string(),
            model: "gpt-5.2".to_string(),
            auth: Auth::Account(Arc::new(ChatgptTokens {
                path: PathBuf::from("/nonexistent"),
                cache: Mutex::new(TokenCache::default()),
            })),
            session_id: "test".to_string(),
            default_unavailable: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn keyed() -> ChatgptProvider {
        ChatgptProvider::with_api_key("https://api.openai.com/v1/", "gpt-6-astra", "sk-test")
    }

    #[tokio::test]
    async fn health_leaves_the_connection_reusable() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = keyed();
        client.base_url = format!("http://{}", listener.local_addr().unwrap());
        client.http = reqwest::Client::builder().no_proxy().build().unwrap();
        let server = async move {
            let (socket, _) = listener.accept().await.unwrap();
            drop(listener); // Both probes must use this one socket.
            let mut socket = BufReader::new(socket);
            // Larger than the initial read buffer: dropping the response at
            // the headers would leave unread data on the connection.
            let body = vec![b' '; 128 * 1024];
            for len in [body.len(), 0] {
                let mut line = String::new();
                while line != "\r\n" {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                }
                let headers = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n");
                socket.write_all(headers.as_bytes()).await.unwrap();
                socket.write_all(&body[..len]).await.unwrap();
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, async {
                client.health().await.unwrap();
                client.health().await.unwrap();
            });
        })
        .await
        .expect("two health checks on one connection");
    }

    /// An API key is the bearer and nothing else: the Codex client identity
    /// belongs to the subscription endpoint, and OpenAI's own API has no use
    /// for an account id it never issued.
    #[tokio::test]
    async fn an_api_key_request_carries_only_the_bearer() {
        let provider = keyed();
        let request = provider
            .authed(provider.http.post(provider.url("/responses")))
            .await
            .expect("a key needs no token store")
            .build()
            .expect("request");
        assert_eq!(
            request.url().as_str(),
            "https://api.openai.com/v1/responses"
        );
        let headers = request.headers();
        assert_eq!(headers["authorization"], "Bearer sk-test");
        assert_eq!(headers.len(), 1, "{headers:?}");

        assert_eq!(provider.models_url(), "https://api.openai.com/v1/models");
        assert_eq!(provider.label(), "openai:gpt-6-astra");
    }

    /// The subscription's headers, for contrast: the same builder with stored
    /// tokens sends the whole Codex identity.
    #[tokio::test]
    async fn a_subscription_request_carries_the_codex_identity() {
        let mut provider = provider();
        provider.auth = Auth::Account(Arc::new(ChatgptTokens {
            path: PathBuf::from("/nonexistent"),
            cache: Mutex::new(TokenCache {
                tokens: Some(StoredTokens {
                    // Not a JWT, so `expires_soon` has nothing to refresh on.
                    access_token: "access".to_string(),
                    refresh_token: None,
                    id_token: None,
                    account_id: Some("acct".to_string()),
                }),
                refreshed_at: None,
            }),
        }));
        let request = provider
            .authed(provider.http.post(provider.url("/responses")))
            .await
            .expect("tokens are cached")
            .build()
            .expect("request");
        let headers = request.headers();
        assert_eq!(headers["authorization"], "Bearer access");
        assert_eq!(headers["chatgpt-account-id"], "acct");
        for name in ["originator", "session-id", "openai-beta"] {
            assert!(headers.contains_key(name), "{name}");
        }
    }

    /// The body an API key sends is the stateless one the subscription sends,
    /// plus the cache routing key the Chat Completions client sends this API.
    /// The key is a digest of the system prompt and the model, so it is the
    /// same on every step and the re-sent conversation stays a cached prefix.
    #[test]
    fn an_api_key_request_keeps_the_stateless_shape_and_adds_a_cache_key() {
        let mut first = request(
            vec![
                ChatMessage::system("You are Wizard."),
                ChatMessage::user("hi"),
            ],
            Vec::new(),
        );
        first.model = "gpt-6-astra".to_string();
        let mut second = first.clone();
        second.messages.push(ChatMessage::assistant("hello"));
        second.messages.push(ChatMessage::user("again"));

        let body = keyed().build_request_body(&first);
        assert_eq!(body["store"], false);
        assert_eq!(body["include"][0], "reasoning.encrypted_content");
        let key = body["prompt_cache_key"].as_str().expect("a cache key");
        assert!(key.starts_with("wz-"), "{key}");
        let next = keyed().build_request_body(&second);
        assert_eq!(next["prompt_cache_key"], key);
        assert_eq!(next["instructions"], body["instructions"]);
        assert_eq!(next["input"][0], body["input"][0]);

        assert!(
            provider()
                .build_request_body(&first)
                .get("prompt_cache_key")
                .is_none(),
            "the subscription request is unchanged"
        );
    }

    /// `xhigh` reaches the models that have it and is clamped to `high` for
    /// the ones that answer it with a 400, on this API as on Chat Completions.
    #[test]
    fn xhigh_is_sent_only_to_the_models_that_take_it() {
        let effort_for = |model: &str| {
            let mut request = request(vec![ChatMessage::user("hi")], Vec::new());
            request.model = model.to_string();
            request.options = Some(crate::llm::ChatOptions {
                temperature: None,
                num_ctx: None,
                reasoning_effort: Some("xhigh".to_string()),
            });
            keyed().build_request_body(&request)["reasoning"]["effort"].clone()
        };
        for model in ["gpt-6-astra", "gpt-5.6-sol", "gpt-5.5", "gpt-5.2"] {
            assert_eq!(effort_for(model), "xhigh", "{model}");
        }
        for model in ["gpt-5", "gpt-5.1", "o3", "o4-mini"] {
            assert_eq!(effort_for(model), "high", "{model}");
        }
        // A tag the table does not know is sent what was asked for.
        assert_eq!(effort_for("codex-mini-latest"), "xhigh");
    }

    #[test]
    fn project_cache_only_moves_the_first_project_on_fast_subscriptions() {
        let project = format!(
            "## Project instructions\n\n{}\n\n## Memory\n\nmore rules",
            "x".repeat(8192)
        );
        let system = |middle: &str| {
            ChatMessage::new(
                Role::System,
                vec![
                    ContentBlock::text("prefix\n\n"),
                    ContentBlock::project_text(middle),
                    ContentBlock::text("\n\nsuffix"),
                ],
            )
        };
        let later = system(&"later policy".repeat(800));
        let req = request(
            vec![
                system(&project),
                ChatMessage::user("question"),
                later.clone(),
            ],
            vec![],
        );
        let flat = request(
            vec![
                ChatMessage::system(req.messages[0].text()),
                ChatMessage::user("question"),
                later.clone(),
            ],
            vec![],
        );
        let api = keyed();
        assert_eq!(api.build_request_body(&req), api.build_request_body(&flat));
        let subscription = provider();
        let body = subscription.build_request_body(&req);
        let plain = subscription.build_request_body(&flat);
        assert_eq!(
            plain["instructions"],
            format!("{}\n\n{}", req.messages[0].text(), later.text())
        );
        assert_eq!(plain["input"].as_array().unwrap().len(), 1);
        if crate::config::fast_harness() {
            assert_eq!(
                body["instructions"],
                format!("prefix\n\n\n\nsuffix\n\n{}", later.text())
            );
            assert_eq!(
                body["input"],
                json!([
                    {"type":"message", "role":"developer", "content":[{"type":"input_text", "text":project}]},
                    plain["input"][0]
                ])
            );
        } else {
            assert_eq!(body, plain);
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("project_cache_only_moves_the_first_project_on_fast_subscriptions")
                .env("WIZARD_FAST", "1")
                .status()
                .unwrap();
            assert!(status.success());
        }
        let short = system(&"x".repeat(8191));
        let (instructions, input) = build_input(std::slice::from_ref(&short), true);
        assert_eq!(instructions, short.text());
        assert!(input.is_empty());
    }

    #[test]
    fn project_cache_keeps_unmarked_and_deserialized_policy_in_instructions() {
        let policy = "x".repeat(8192);
        let mut message = ChatMessage::new(
            Role::System,
            vec![
                ContentBlock::text("prefix"),
                ContentBlock::text(&policy),
                ContentBlock::text("suffix"),
            ],
        );
        let expected = (message.text(), vec![]);
        assert_eq!(build_input(std::slice::from_ref(&message), true), expected);

        let ordinary = message.content.clone();
        message.content[1] = ContentBlock::project_text(&policy);
        let mut session = json!(message);
        assert_eq!(session["content"], json!(ordinary));
        for forged in [false, true] {
            if forged {
                session["content"][1]["is_project"] = json!(true);
            }
            let restored: ChatMessage = serde_json::from_value(session.clone()).unwrap();
            assert_eq!(restored.content, ordinary);
            assert_eq!(build_input(&[restored], true), expected);
        }
    }

    #[test]
    fn translates_messages_to_responses_input() {
        let mut assistant = ChatMessage::assistant("Reading it.");
        assistant.push_tool_call(ToolCall::new("read_file", json!({ "path": "src/main.rs" })));
        let call_id = assistant.tool_calls()[0].id.clone();
        let body = provider().build_request_body(&request(
            vec![
                ChatMessage::system("You are Wizard."),
                ChatMessage::user("read it"),
                assistant,
                ChatMessage::tool_result(&call_id, "read_file", "fn main() {}"),
            ],
            vec![ToolSpec::function(
                "read_file",
                "Read a file.",
                json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            )],
        ));

        assert_eq!(body["model"], "gpt-5.2");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["instructions"], "You are Wizard.");

        let input = body["input"].as_array().unwrap();
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[0]["content"][0]["type"], "input_text");

        // assistant text, then its function_call
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["name"], "read_file");
        assert_eq!(
            input[2]["call_id"], call_id,
            "the provider's own id, verbatim"
        );
        // arguments are a JSON *string*
        assert_eq!(input[2]["arguments"], "{\"path\":\"src/main.rs\"}");

        // the tool result, correlated back to the call by id
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], call_id);
        assert_eq!(input[3]["output"], "fn main() {}");

        // tools use the flat Responses shape
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "read_file");
        assert_eq!(body["tools"][0]["parameters"]["type"], "object");
    }

    /// A two-call batch: `parallel_tool_calls` is on in every request this
    /// client sends, so this is the ordinary case, and there was no test for
    /// it. Each result becomes its own `function_call_output` item, all of
    /// them consecutive, each bound to its call by the id the API issued.
    #[test]
    fn a_parallel_batch_becomes_consecutive_function_call_outputs() {
        let mut assistant = ChatMessage::assistant("");
        assistant.push_tool_call(ToolCall::new("read_file", json!({ "path": "a" })));
        assistant.push_tool_call(ToolCall::new("read_file", json!({ "path": "b" })));
        let ids: Vec<String> = assistant
            .tool_calls()
            .iter()
            .map(|call| call.id.clone())
            .collect();
        let mut results = ChatMessage::tool_result(&ids[0], "read_file", "contents of a");
        results.push_tool_result(&ids[1], "read_file", "contents of b");

        let (_instructions, input) = build_input(&[assistant, results], false);
        assert_eq!(input.len(), 4, "two calls, then one output per result");
        assert_eq!(input[0]["type"], "function_call");
        assert_eq!(input[0]["call_id"], ids[0]);
        assert_eq!(input[1]["call_id"], ids[1]);
        // Both calls name the same tool: only the ids tell them apart.
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["call_id"], ids[0]);
        assert_eq!(input[2]["output"], "contents of a");
        assert_eq!(input[3]["call_id"], ids[1]);
        assert_eq!(input[3]["output"], "contents of b");
    }

    /// The same two-call batch as above, but starting from the wire rather
    /// than from hand-built messages: a recorded Responses SSE frame set with
    /// two `function_call` items for the *same* tool, decoded and then replayed.
    ///
    /// This is the half [`a_parallel_batch_becomes_consecutive_function_call_outputs`]
    /// cannot see. Two calls to one tool are indistinguishable by name, so if
    /// the decoder drops or reuses `call_id` the batch is unanswerable, and
    /// the replay above would still pass because it was handed ids that a test
    /// invented. Here every id in the request comes from the stream.
    #[tokio::test]
    async fn a_two_call_batch_from_the_wire_keeps_both_ids_apart() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"gAAAAAB-opaque\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"read both\"}]}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\",\"call_id\":\"call_a\"}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"b.rs\\\"}\",\"call_id\":\"call_b\"}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":12,\"output_tokens\":8}}}\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut assistant = None;
        while let Some(chunk) = out.next().await {
            let chunk = chunk.expect("ok");
            if chunk.done {
                assistant = chunk.message;
            }
        }
        let assistant = assistant.expect("the final chunk carries the turn");
        let calls = assistant.tool_calls();
        assert_eq!(calls.len(), 2, "both calls survived the stream");
        assert_eq!(calls[0].id, "call_a");
        assert_eq!(calls[1].id, "call_b");
        assert_eq!(calls[0].function.arguments["path"], "a.rs");
        assert_eq!(calls[1].function.arguments["path"], "b.rs");

        // The batch is answered on one `tool` message, the shape the agent
        // loop accumulates (see `agent::turn`), and replayed.
        let mut results = ChatMessage::tool_result("call_a", "read_file", "contents of a");
        results.push_tool_result("call_b", "read_file", "contents of b");
        let (_instructions, input) = build_input(&[assistant, results], false);

        assert_eq!(
            input.len(),
            5,
            "reasoning, two calls, two outputs: {input:?}"
        );
        assert_eq!(input[0]["type"], "reasoning");
        assert_eq!(input[0]["encrypted_content"], "gAAAAAB-opaque");
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[1]["call_id"], "call_a");
        assert_eq!(input[2]["call_id"], "call_b");
        // Nothing is interleaved between the two outputs, and each is bound to
        // its own call by an id neither this test nor the adapter invented.
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_a");
        assert_eq!(input[3]["output"], "contents of a");
        assert_eq!(input[4]["type"], "function_call_output");
        assert_eq!(input[4]["call_id"], "call_b");
        assert_eq!(input[4]["output"], "contents of b");
    }

    #[test]
    fn user_images_become_input_image_parts() {
        let body = provider().build_request_body(&request(
            vec![ChatMessage::user_with_images(
                "look",
                vec![crate::llm::Image::new("QUJD", "image/png")],
            )],
            Vec::new(),
        ));
        let content = &body["input"][0]["content"];
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], "look");
        assert_eq!(content[1]["type"], "input_image");
        assert_eq!(content[1]["image_url"], "data:image/png;base64,QUJD");
    }

    #[test]
    fn reasoning_effort_rides_in_the_reasoning_field() {
        let mut with_effort = request(vec![ChatMessage::user("hi")], Vec::new());
        with_effort.options = Some(crate::llm::ChatOptions {
            temperature: None,
            num_ctx: None,
            reasoning_effort: Some("high".to_string()),
        });
        let body = provider().build_request_body(&with_effort);
        assert_eq!(body["reasoning"]["effort"], "high");

        let without =
            provider().build_request_body(&request(vec![ChatMessage::user("hi")], Vec::new()));
        assert!(without.get("reasoning").is_none());
    }

    /// A result whose call is not in the slice (a compacted history, a
    /// resumed session) still goes back bound to the id it recorded: nothing
    /// here re-derives a `call_id` from the tool name or from position.
    #[test]
    fn a_tool_result_carries_its_own_call_id_with_no_call_in_sight() {
        let (_instructions, input) = build_input(
            &[ChatMessage::tool_result(
                "call_read_file",
                "read_file",
                "out",
            )],
            false,
        );
        assert_eq!(input[0]["type"], "function_call_output");
        assert_eq!(input[0]["call_id"], "call_read_file");
    }

    /// The reasoning round trip, end to end: what `decode_sse` pulls off the
    /// stream is what `build_input` hands back on the next step.
    ///
    /// This client sends `store: false`, so nothing is remembered server-side.
    /// Before the `reasoning` item existed here, the encrypted payload the
    /// request paid to `include` was decoded and dropped, and every step after
    /// the first made the model re-derive its whole chain of thought: wrong
    /// answers on long turns, and the same reasoning billed once per step.
    #[tokio::test]
    async fn reasoning_is_replayed_on_the_next_step_rather_than_regenerated() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"read it first\"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"encrypted_content\":\"gAAAAAB-opaque\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"read it first\"}]}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\",\"call_id\":\"call_1\"}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.completed\",\"response\":{}}\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut assistant = None;
        while let Some(chunk) = out.next().await {
            let chunk = chunk.expect("ok");
            if chunk.done {
                assistant = chunk.message;
            }
        }
        let assistant = assistant.expect("the final chunk carries the turn");

        // Step two of the same turn: the assistant turn goes back with the
        // answer to the call it made.
        let (_instructions, input) = build_input(
            &[
                ChatMessage::user("read it"),
                assistant,
                ChatMessage::tool_result("call_1", "read_file", "fn main() {}"),
            ],
            false,
        );

        assert_eq!(input.len(), 4, "user, reasoning, call, output");
        assert_eq!(input[1]["type"], "reasoning");
        assert_eq!(
            input[1]["encrypted_content"], "gAAAAAB-opaque",
            "the encrypted reasoning goes back verbatim"
        );
        assert_eq!(input[1]["id"], "rs_1", "and so does the item id");
        assert_eq!(input[1]["summary"][0]["type"], "summary_text");
        assert_eq!(input[1]["summary"][0]["text"], "read it first");
        // Order matters: the item a reasoning block produced has to follow it.
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[2]["call_id"], "call_1");
        assert_eq!(input[3]["type"], "function_call_output");
        assert_eq!(input[3]["call_id"], "call_1");
    }

    /// A thinking block with no encrypted payload is a summary with no
    /// reasoning behind it (an Anthropic-signed block from a session that
    /// changed providers, say). Replaying it would spend context on prose the
    /// endpoint cannot decrypt and the model cannot resume from.
    #[test]
    fn a_thinking_block_with_no_encrypted_payload_is_not_replayed() {
        let mut assistant = ChatMessage::new(
            Role::Assistant,
            vec![crate::llm::ContentBlock::thinking(
                "mused about it",
                Some("anthropic-signature".to_string()),
            )],
        );
        assistant.push_tool_call(ToolCall::new("read_file", json!({ "path": "a" })));

        let (_instructions, input) = build_input(&[assistant], false);
        assert_eq!(input.len(), 1, "only the call survives");
        assert_eq!(input[0]["type"], "function_call");
    }

    /// The API rejects a `reasoning` item that is not followed by the item it
    /// produced, so a turn that said nothing at all replays nothing at all.
    #[test]
    fn reasoning_with_nothing_after_it_is_left_out_entirely() {
        let assistant = ChatMessage::new(
            Role::Assistant,
            vec![ContentBlock::Thinking(ThinkingBlock {
                thinking: String::new(),
                signature: Some("rs_1".to_string()),
                data: Some("gAAAAAB-opaque".to_string()),
            })],
        );
        let (_instructions, input) = build_input(&[assistant], false);
        assert!(
            input.is_empty(),
            "an orphaned reasoning item is a 400, not a saving: {input:?}"
        );
    }

    /// `response.incomplete` is the only place this API says a reply stopped
    /// at a limit, and it has to reach the agent as the finish reason: the
    /// half-written `arguments` string of the call that was in flight decodes
    /// to nothing usable, and dispatching that runs a different action.
    #[tokio::test]
    async fn an_output_token_cutoff_is_reported_as_the_finish_reason() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"name\":\"execute\",\"arguments\":\"{\\\"command\\\": \\\"rm -rf \",\"call_id\":\"call_1\"}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":9,\"output_tokens\":4}}}\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut final_chunk = None;
        while let Some(chunk) = out.next().await {
            let chunk = chunk.expect("ok");
            if chunk.done {
                final_chunk = Some(chunk);
            }
        }
        let final_chunk = final_chunk.expect("a final chunk");
        assert_eq!(
            final_chunk.done_reason.as_deref(),
            Some("max_output_tokens")
        );
        assert!(
            crate::llm::is_length_cutoff(final_chunk.done_reason.as_deref().expect("a reason")),
            "the agent's refusal keys off this predicate"
        );
        // Usage still lands, so the tokens the cut-off attempt cost are billed.
        assert_eq!(final_chunk.prompt_eval_count, Some(9));
        // And this is the call that must never be dispatched: the arguments
        // did not survive.
        let calls = final_chunk.message.expect("message").take_tool_calls();
        assert_eq!(calls[0].function.arguments, Value::Null);
    }

    /// A reply that ended normally still reports `stop`, so the cutoff check
    /// stays a cutoff check.
    #[tokio::test]
    async fn a_completed_response_still_reports_stop() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n".to_vec(),
        )];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let final_chunk = out.next().await.expect("final").expect("ok");
        assert_eq!(final_chunk.done_reason.as_deref(), Some("stop"));
    }

    /// Unreadable data in a stream that then stops early marks the error as a
    /// malformed stream, so the retry ladder does not climb the whole way.
    #[tokio::test]
    async fn a_cut_stream_with_unreadable_data_is_malformed() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"par\"}\n\n".to_vec()),
            Ok(b"data: }}}not json\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());
        out.next().await.expect("text").expect("ok");
        let err = out.next().await.expect("an item").expect_err("cut");
        let provider = err.downcast_ref::<ProviderError>().expect("typed");
        assert!(provider.is_malformed_stream(), "{err:#}");
    }

    /// The cached share of the prompt has to leave the adapter, because this
    /// client sends `store: false` and re-sends the whole conversation on
    /// every step of every turn. That re-send is the cached prefix, so on a
    /// multi-step turn most of the input is a cache read, and billing it as
    /// fresh input is the difference between a plausible cost column and one
    /// several times too large.
    #[tokio::test]
    async fn the_cached_share_of_the_prompt_leaves_the_adapter() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":48000,\"output_tokens\":120,\"input_tokens_details\":{\"cached_tokens\":46080}}}}\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut last = None;
        while let Some(chunk) = out.next().await {
            last = Some(chunk.expect("chunk decodes"));
        }
        let last = last.expect("a final chunk");
        assert_eq!(
            last.prompt_eval_count,
            Some(48_000),
            "the Responses API counts cached tokens inside input_tokens, so \
             the prompt size is the reported number and nothing is summed"
        );
        assert_eq!(
            last.cache,
            CacheTokens {
                read: 46_080,
                write: 0,
                write_1h: 0,
            }
        );
    }

    /// Reasoning is most of what a gpt-5 turn generates and all of it is
    /// billed at the output rate, so the split has to leave the adapter or
    /// `/cost` cannot say where the money went. The Responses API counts it
    /// inside `output_tokens` already, and `total_tokens` says so.
    #[tokio::test]
    async fn the_reasoning_share_of_the_output_leaves_the_adapter() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":32,\"output_tokens\":180,\"total_tokens\":212,\"output_tokens_details\":{\"reasoning_tokens\":160}}}}\n\n".to_vec(),
        )];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut last = None;
        while let Some(chunk) = out.next().await {
            last = Some(chunk.expect("chunk decodes"));
        }
        let last = last.expect("a final chunk");
        assert_eq!(last.eval_count, Some(180), "reasoning is already inside it");
        assert_eq!(last.reasoning_eval_count, Some(160));
    }

    /// No `output_tokens_details` (a proxy, an older version, a model with no
    /// reasoning mode) reports no split instead of a zero one.
    #[tokio::test]
    async fn a_response_without_a_reasoning_breakdown_reports_none() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":11,\"output_tokens\":3}}}\n\n"
                .to_vec(),
        )];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut last = None;
        while let Some(chunk) = out.next().await {
            last = Some(chunk.expect("chunk decodes"));
        }
        let last = last.expect("a final chunk");
        assert_eq!(last.eval_count, Some(3));
        assert_eq!(last.reasoning_eval_count, None);
    }

    /// A stream that reports no `input_tokens_details`, an older API
    /// version, a proxy, prices as all-fresh rather than guessing.
    #[tokio::test]
    async fn a_response_without_a_cache_breakdown_prices_as_all_fresh() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":11,\"output_tokens\":3}}}\n\n"
                .to_vec(),
        )];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut last = None;
        while let Some(chunk) = out.next().await {
            last = Some(chunk.expect("chunk decodes"));
        }
        assert_eq!(last.expect("a final chunk").cache, CacheTokens::NONE);
    }

    #[tokio::test]
    async fn decodes_text_and_a_tool_call() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello \"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"world\"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\\\"a.rs\\\"}\",\"call_id\":\"call_1\"}}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":11,\"output_tokens\":3}}}\n\n".to_vec()),
        ];
        let bytes = stream::iter(parts).boxed();
        let mut out = decode_sse(bytes);

        let mut text = String::new();
        let mut final_chunk = None;
        while let Some(chunk) = out.next().await {
            let chunk = chunk.unwrap();
            if chunk.done {
                final_chunk = Some(chunk);
            } else if let Some(msg) = &chunk.message {
                text.push_str(&msg.text());
            }
        }
        assert_eq!(text, "Hello world");
        let final_chunk = final_chunk.expect("a final chunk");
        assert_eq!(final_chunk.prompt_eval_count, Some(11));
        assert_eq!(final_chunk.eval_count, Some(3));
        let calls = final_chunk.message.unwrap().take_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "read_file");
        assert_eq!(
            calls[0].id, "call_1",
            "the call_id the stream carried, not one we invented"
        );
        assert_eq!(calls[0].function.arguments["path"], "a.rs");
    }

    #[tokio::test]
    async fn reasoning_deltas_are_flagged_thinking() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(
                b"data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"hmm\"}\n\n"
                    .to_vec(),
            ),
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.completed\",\"response\":{}}\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());

        let first = out.next().await.expect("reasoning").expect("ok");
        assert!(first.thinking, "reasoning delta is flagged");
        assert_eq!(first.message.expect("message").text(), "hmm");
        let second = out.next().await.expect("text").expect("ok");
        assert!(!second.thinking, "visible text is not flagged");
        assert!(out.next().await.expect("final").expect("ok").done);
        assert!(out.next().await.is_none());
    }

    #[tokio::test]
    async fn split_frames_and_a_trailing_line_without_a_newline_still_decode() {
        // A frame split mid-JSON and a last event with no trailing newline:
        // the decoder must reassemble across the read boundary and flush what
        // the peer never terminated. Unparseable function_call arguments
        // become null rather than failing the stream.
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {\"type\":\"response.outpu".to_vec()),
            Ok(b"t_text.delta\",\"delta\":\"Hi\"}\n\n".to_vec()),
            Ok(
                b"data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"name\":\"go\",\"arguments\":\"not json\"}}\n\ndata: {\"type\":\"response.completed\",\"response\":{}}"
                    .to_vec(),
            ),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());

        let first = out.next().await.expect("text").expect("ok");
        assert_eq!(first.message.expect("message").text(), "Hi");
        let last = out.next().await.expect("final").expect("ok");
        assert!(last.done);
        let calls = last.message.expect("message").take_tool_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "go");
        assert_eq!(calls[0].function.arguments, Value::Null);
        assert!(out.next().await.is_none());
    }

    /// A stream that stops before the endpoint says the response is over is a
    /// failure, not a short answer.
    ///
    /// Flushing it into a clean `done: true` carrying whatever had arrived
    /// would give the agent a well-formed completion to end the turn on, with
    /// no error anywhere, so the cut has to be typed and transient instead.
    #[tokio::test]
    async fn a_stream_cut_before_response_completed_is_a_transient_failure() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"half a sen\"}\n\n"
                .to_vec(),
        )];
        let mut out = decode_sse(stream::iter(parts).boxed());

        let first = out.next().await.expect("text").expect("ok");
        assert_eq!(first.message.expect("message").text(), "half a sen");

        let err = out
            .next()
            .await
            .expect("an item")
            .expect_err("a cut stream is not a completed reply");
        let provider = err
            .downcast_ref::<ProviderError>()
            .expect("typed, or the ladder cannot classify it");
        assert_eq!(provider.status, None);
        assert!(provider.is_transient());
    }

    #[tokio::test]
    async fn malformed_and_unknown_events_are_skipped() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(b"data: {broken json\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.created\"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n".to_vec()),
            Ok(b"data: [DONE]\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());

        let first = out.next().await.expect("text").expect("ok");
        assert_eq!(first.message.expect("message").text(), "ok");
        assert!(out.next().await.expect("final").expect("ok").done);
        assert!(out.next().await.is_none());
    }

    #[tokio::test]
    async fn a_rate_limit_event_is_remembered_and_not_shown() {
        let parts: Vec<Result<Vec<u8>>> = vec![
            Ok(br#"data: {"type":"codex.rate_limits","plan_type":"plus","rate_limits":{"primary":{"used_percent":9.0,"window_minutes":300,"reset_at":1790550600},"secondary":null}}"#.to_vec()),
            Ok(b"\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n".to_vec()),
            Ok(b"data: [DONE]\n\n".to_vec()),
        ];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let first = out.next().await.expect("text").expect("ok");
        assert_eq!(first.message.expect("message").text(), "hi");
        assert!(out.next().await.expect("final").expect("ok").done);
        let latest = limits::latest().expect("recorded");
        assert_eq!(latest.plan_type.as_deref(), Some("plus"));
        assert_eq!(latest.primary.expect("primary").used_percent, 9.0);
        assert_eq!(latest.secondary, None);
    }

    /// The Responses API reports a prompt that does not fit as a failed
    /// response inside a 200 stream. It has to reach the loop as an overflow,
    /// not as a server error to retry.
    #[tokio::test]
    async fn a_failed_response_that_says_overflow_is_a_context_overflow() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"Your input exceeds the context window of this model. Please adjust your input and try again.\"}}}\n\n".to_vec(),
        )];
        let mut out = decode_sse(stream::iter(parts).boxed());
        let mut overflow = false;
        while let Some(chunk) = out.next().await {
            if let Err(err) = chunk {
                overflow = crate::llm::error_is_context_overflow(&err);
                assert!(!crate::llm::error_is_transient(&err), "{err:#}");
            }
        }
        assert!(overflow);
    }

    #[tokio::test]
    async fn a_failed_response_becomes_an_error() {
        let parts: Vec<Result<Vec<u8>>> = vec![Ok(
            b"data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"slow down\"}}}\n\n".to_vec(),
        )];
        let bytes = stream::iter(parts).boxed();
        let mut out = decode_sse(bytes);
        let mut saw_error = false;
        while let Some(chunk) = out.next().await {
            if let Err(err) = chunk {
                saw_error = true;
                assert!(format!("{err:#}").contains("slow down"));
            }
        }
        assert!(saw_error);
    }
}

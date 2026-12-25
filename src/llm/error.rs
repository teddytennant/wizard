//! How a provider call fails: cut-off replies, context overflow, truncated tool
//! calls and [`ProviderError`].

/// Whether a provider's finish reason means "the model ran out of room"
/// rather than "the model finished". Every backend spells it differently:
/// OpenAI-compatible endpoints and Ollama say `length`, Anthropic says
/// `max_tokens`, the Responses API says `max_output_tokens`, and a context
/// window that overflowed mid-reply is `model_context_window_exceeded` or
/// `context_length_exceeded`.
///
/// The two kinds of "no room" have different remedies, which is what
/// [`is_context_overflow`] is for, but they have the same consequence for the
/// only caller of this predicate: the reply stopped in the middle, so a tool
/// call inside it was cut off in the middle, and dispatching a half-decoded
/// arguments object runs a *different* action (see [`TruncatedToolCall`]).
/// Narrowing this to the output ceiling alone did not make the overflow case
/// recoverable, it made it dispatch: `execute` ran with `{}`. Refusing both is
/// the safe half of the trade, and the error says which condition it was and
/// what fixes it.
pub fn is_length_cutoff(done_reason: &str) -> bool {
    let reason = done_reason.trim().to_ascii_lowercase();
    matches!(
        reason.as_str(),
        "length" | "max_tokens" | "max_output_tokens"
    ) || is_context_overflow(done_reason)
}

/// Whether a finish reason means the *conversation* no longer fits the
/// model's context window, as opposed to the reply hitting its own
/// output-token ceiling.
///
/// The distinction is the user's next move, and it is the opposite one in
/// each case: an output ceiling is a per-reply budget the next request gets
/// again in full (ask for less in one go), while an overflow is the history
/// itself being too big (compact it, or start a new session). Exposed so a
/// caller that can drive compaction, rather than only report, can tell them
/// apart.
pub fn is_context_overflow(done_reason: &str) -> bool {
    matches!(
        done_reason.trim().to_ascii_lowercase().as_str(),
        "model_context_window_exceeded" | "context_length_exceeded"
    )
}

/// A completion the provider cut off while the model was still writing a tool
/// call, either at its output-token ceiling or because the context window
/// overflowed.
///
/// This is the one truncation that cannot be handled by just keeping what
/// arrived. Every provider's decoder has to turn a half-written arguments
/// string into *some* JSON value, so a cut-off call silently degrades to `{}`
/// or to a bare string, and dispatching that runs the tool with empty
/// arguments, which for a shell command or a file edit is not a smaller
/// version of what the model meant, it is a different action.
///
/// `Display` is written by hand rather than derived because the two cutoffs
/// need opposite advice: one asks for a smaller reply, the other for a smaller
/// history. A user who is told "the output limit" when their context window
/// filled up will retry until they give up.
#[derive(Debug)]
pub struct TruncatedToolCall {
    /// The provider's own finish reason, verbatim.
    pub reason: String,
    /// Name of the tool whose arguments were cut off.
    pub tool: String,
}

impl std::fmt::Display for TruncatedToolCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (what, remedy) = if is_context_overflow(&self.reason) {
            (
                "ran out of context window",
                "compact the conversation (`/compact`) or start a new session, then ask again",
            )
        } else {
            (
                "hit the output-token limit",
                "ask for the work in smaller steps, or raise the model's output limit",
            )
        };
        write!(
            f,
            "the model's reply {what} ({}) while it was still writing the arguments for `{}`; \
             the truncated call was discarded rather than run with whatever arguments survived \
             {remedy}",
            self.reason, self.tool
        )
    }
}

impl std::error::Error for TruncatedToolCall {}

/// Typed error returned by every HTTP-based provider adapter for failed
/// responses and transport failures. Always reachable from the `anyhow`
/// chain via `err.downcast_ref::<ProviderError>()`, so the agent loop can
/// classify retries uniformly across providers.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProviderError {
    /// HTTP status of the failed response; `None` for transport failures
    /// (connect/timeout/mid-stream drop) where no status was received.
    pub status: Option<u16>,
    /// Human-readable error, including a snippet of the API's response body
    /// so users see the real API message.
    pub message: String,
    /// The stream ended early *and* carried data that was not JSON; see
    /// [`ProviderError::malformed_stream`].
    pub malformed: bool,
}

impl ProviderError {
    /// Error for a non-success HTTP response `status`.
    pub fn http(status: u16, message: impl Into<String>) -> Self {
        Self {
            status: Some(status),
            message: without_page(message.into()),
            malformed: false,
        }
    }

    /// Error for a transport failure (no HTTP status was received).
    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
            malformed: false,
        }
    }

    /// A transport failure whose stream held data lines that did not parse.
    /// Still transient, so it is retried, but only [`MALFORMED_STREAM_TRIES`]
    /// times.
    pub fn malformed_stream(message: impl Into<String>) -> Self {
        Self {
            malformed: true,
            ..Self::transport(message)
        }
    }

    /// Whether this is a [`ProviderError::malformed_stream`].
    pub fn is_malformed_stream(&self) -> bool {
        self.malformed
    }

    /// Whether a retry after backoff may succeed: transport failures
    /// (`status == None`), timeouts (408), rate limits (429), and server
    /// errors (5xx) are transient; other 4xx (bad request, auth, missing
    /// model) are not.
    ///
    /// `status == None` is the load-bearing arm and the reason every adapter
    /// funnels its transport failures through [`ProviderError::transport`]: a
    /// connection reset, a refused connect, a failed TLS handshake, a DNS
    /// miss, a read timeout and a stream that ended mid-response all arrive
    /// without a status, and every one of them is a retry away from working.
    /// An untyped error would be classified by
    /// [`crate::llm::error_is_transient`]'s permissive fallback and get the
    /// same answer, but only by accident; the type is what makes it a
    /// decision.
    pub fn is_transient(&self) -> bool {
        match self.status {
            None => true,
            Some(408) | Some(429) => true,
            // 5xx as a class, which is what carries 529 ("overloaded",
            // Anthropic's own spelling and not a registered code) without a
            // table of every vendor's extension.
            Some(status) => status >= 500,
        }
    }

    /// Whether this failure is the *conversation* no longer fitting the
    /// model's context window, rather than any other bad request.
    ///
    /// Every provider in the tree reports it as a plain HTTP 400, which
    /// [`ProviderError::is_transient`] correctly calls permanent: re-sending
    /// the identical oversized prompt cannot work. But it is the one permanent
    /// failure with a *mechanical* remedy, compact the history and send
    /// again, so a caller that can drive compaction needs to tell it apart
    /// from a 400 that means the request was malformed, and the only place the
    /// distinction survives is the body text ([`says_context_overflow`]).
    /// Anything unrecognized reads as `false`, so a caller that acts on this
    /// fails towards reporting the error rather than towards compacting a
    /// history that was never the problem.
    ///
    /// A 413 needs no body: the status itself says the request is too large.
    /// An overflow reported inside a 200 stream is typed as a 400 by the
    /// adapter that decodes it, so it lands here too.
    ///
    /// The agent loop is the consumer: it compacts and sends the step again
    /// (`recover_overflow` in `agent/turn.rs`).
    pub fn is_context_overflow(&self) -> bool {
        match self.status {
            Some(413) => true,
            Some(400) => says_context_overflow(&self.message),
            _ => false,
        }
    }
}

/// A failed model call in the words a person needs: what was tried, what the
/// server or the network said, and nothing about which layer of Wizard saw it.
///
/// `{err:#}` is for the log. It repeats a refused connection's URL and cause
/// once per layer and quotes the response body as raw JSON. Errors that are
/// not a [`ProviderError`] come back as `{err:#}`.
pub fn plain_error(err: &anyhow::Error) -> String {
    let Some(provider) = err.downcast_ref::<ProviderError>() else {
        return format!("{err:#}");
    };
    let chain: Vec<String> = err.chain().map(ToString::to_string).collect();
    // What the retry loop said about giving up is worth keeping; the layers
    // that only name the step that failed are not.
    let gave_up = chain
        .iter()
        .take_while(|layer| **layer != provider.message)
        .find(|layer| layer.contains("gave up ") || layer.starts_with("giving up "));
    let said = match provider.status {
        Some(_) => server_message(&provider.message),
        None => {
            let cause = chain.last().filter(|last| **last != provider.message);
            unreachable_message(&provider.message, cause.map(String::as_str))
        }
    };
    let said = match gave_up {
        Some(gave_up) => format!("{gave_up}: {said}"),
        None => said,
    };
    match err.downcast_ref::<Advice>() {
        Some(advice) => format!("{said}\n{advice}"),
        None => said,
    }
}

/// A proxy answers for a dead server with a whole HTML page. Keep its title,
/// or its first line of text, and whatever follows it.
fn without_page(message: String) -> String {
    let lower = message.to_ascii_lowercase();
    let Some(at) = ["<!doctype html", "<html", "<head", "<body"]
        .iter()
        .filter_map(|tag| lower.find(&format!(": {tag}")))
        .min()
    else {
        return message;
    };
    let start = at + 2;
    let end = lower.rfind('>').map_or(message.len(), |end| end + 1);
    let page = &message[start..end.max(start)];
    let title = between(page, "<title", "</title>").and_then(|rest| rest.split_once('>'));
    let said = match title {
        Some((_, title)) if !title.trim().is_empty() => title.to_string(),
        _ => first_text(page),
    };
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let said: String = said.chars().take(120).collect();
    let said = if said.is_empty() {
        "an HTML page".to_string()
    } else {
        said
    };
    format!("{}{said}{}", &message[..start], &message[end.max(start)..])
}

/// The part of `text` between the first `open` and the `close` after it, the
/// tags matched in any case.
fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let lower = text.to_ascii_lowercase();
    let from = lower.find(open)? + open.len();
    let to = from + lower[from..].find(close)?;
    Some(&text[from..to])
}

/// The first run of text a page would show: nothing inside a tag, a script or
/// a style sheet.
fn first_text(page: &str) -> String {
    let mut rest = page;
    while let Some(at) = rest.find('<') {
        if !rest[..at].trim().is_empty() {
            return rest[..at].to_string();
        }
        let tag = rest[at..].to_ascii_lowercase();
        let skip = ["<script", "<style"]
            .iter()
            .find(|open| tag.starts_with(*open))
            .and_then(|open| tag.find(&format!("</{}>", &open[1..])))
            .or_else(|| tag.find('>'));
        let Some(skip) = skip else {
            return String::new();
        };
        // Past the `>` of the tag found, the closing one for a script.
        let close = tag[skip..]
            .find('>')
            .map_or(tag.len(), |end| skip + end + 1);
        rest = &rest[at + close..];
    }
    rest.to_string()
}

/// What to do about a failure, carried as context so [`plain_error`] says it
/// after what went wrong.
#[derive(Debug)]
pub struct Advice(pub String);

impl std::fmt::Display for Advice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `... returned HTTP 401 Unauthorized: {"error": {"message": "bad key"}}` with
/// the JSON replaced by its message.
fn server_message(message: &str) -> String {
    let Some(at) = message.find(": {") else {
        return message.to_string();
    };
    let (head, body) = (&message[..at], &message[at + 2..]);
    let mut values = serde_json::Deserializer::from_str(body).into_iter::<serde_json::Value>();
    let Some(Ok(value)) = values.next() else {
        return message.to_string();
    };
    // Whatever follows the body is a hint about what to do, and stays.
    let rest = &body[values.byte_offset()..];
    let text = [
        &value["error"]["message"],
        &value["message"],
        &value["error"],
    ]
    .into_iter()
    .find_map(serde_json::Value::as_str);
    match text {
        Some(text) => format!("{head}: {text}{rest}"),
        None => message.to_string(),
    }
}

/// A connection that failed before any response. reqwest's own words name the
/// URL again and not the reason, which is at the bottom of the chain.
fn unreachable_message(message: &str, cause: Option<&str>) -> String {
    let url = message
        .strip_prefix("HTTP request to ")
        .and_then(|rest| rest.split_once(" failed: "))
        .or_else(|| {
            message
                .strip_prefix("cannot reach ")
                .and_then(|rest| rest.split_once(": error sending request"))
        })
        .map(|(url, _)| url);
    match (url, cause) {
        // what reqwest says of an address with no scheme, or with the host as one
        (Some(url), Some("relative URL without a base" | "URL scheme is not allowed")) => {
            format!("cannot reach {url}: a base_url starts with http:// or https://")
        }
        (Some(url), Some(cause)) => format!("cannot reach {url}: {cause}"),
        _ => message.to_string(),
    }
}

/// Whether a provider's error text says the prompt does not fit the model's
/// context window. A case-insensitive substring match on the phrases the
/// endpoints Wizard is pointed at really send:
///
/// - OpenAI chat, Azure, OpenRouter, vLLM, DeepSeek, Mistral, Fireworks: "This
///   model's maximum context length is 128000 tokens. However, your messages
///   resulted in 130075 tokens", with `"code": "context_length_exceeded"`
///   (Groq and Cerebras send the code with other wording).
/// - OpenAI Responses and the ChatGPT backend: "Your input exceeds the context
///   window of this model."
/// - Anthropic: "prompt is too long: 213462 tokens > 200000 maximum", and
///   "input length and `max_tokens` exceed context limit: 188240 + 21333 >
///   200000".
/// - xAI: "This model's maximum prompt length is 131072 but the request
///   contains 537812 tokens."
/// - Gemini's OpenAI endpoint: "The input token count (1196265) exceeds the
///   maximum number of tokens allowed (1048575)".
/// - llama.cpp: "the request exceeds the available context size, try
///   increasing it". LM Studio: "... is greater than the context length".
///   Ollama: "prompt too long; exceeded max context length by 4 tokens".
///
/// Not matched, on purpose: "max_tokens is too large" (the output ceiling, a
/// different fix), and rate limits that mention tokens per minute.
pub(crate) fn says_context_overflow(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "maximum context length",
        "context window",
        "model_context_window_exceeded",
        "prompt is too long",
        "exceed context limit",
        "maximum prompt length",
        "exceeds the maximum number of tokens",
        "exceeds the available context",
        "greater than the context length",
        "exceeded max context length",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// The HTTP status the provider answered with, when the failure was an answer.
pub fn error_status(err: &anyhow::Error) -> Option<u16> {
    err.downcast_ref::<ProviderError>()?.status
}

/// Whether `err` is a provider refusing the prompt as too long
/// ([`ProviderError::is_context_overflow`]).
pub fn error_is_context_overflow(err: &anyhow::Error) -> bool {
    err.downcast_ref::<ProviderError>()
        .is_some_and(ProviderError::is_context_overflow)
}

/// The typed failure for a response stream that stopped before the provider
/// said it was finished.
///
/// Every streaming decoder in this module synthesizes its own `done: true`
/// chunk, so it has to decide what an unterminated stream means. Treating it
/// as a normal ending is the worst available answer: the agent receives a
/// perfectly well-formed completion that happens to be short, or empty, and
/// ends the turn, which is what "it randomly stops" looks like from the
/// outside. A dropped connection, a proxy that timed the upstream out
/// mid-generation and a server that was restarted under the request all land
/// here, and all three are worth another attempt, so it carries no status and
/// is therefore transient.
///
/// `what` names the transport for the message the user sees ("the xAI
/// response stream ...").
pub(crate) fn stream_ended_early(what: &str) -> anyhow::Error {
    anyhow::Error::new(ProviderError::transport(format!(
        "{what} ended before the model finished (no completion marker); \
         the connection was cut mid-response"
    )))
}

/// How many times in all (the first attempt included) a call may get a
/// malformed stream ([`ProviderError::is_malformed_stream`]) before it is
/// reported instead of retried. A dropped connection is worth waiting out; a
/// server that answers with garbage is not going to get better because the
/// same request was sent again and again.
pub const MALFORMED_STREAM_TRIES: u32 = 3;

/// The `data:` payloads of one response stream that did not parse. A decoder
/// keeps one, calls [`Unreadable::note`] where it would otherwise skip such a
/// line silently, and asks it for the error when the stream ends with no
/// finish marker.
#[derive(Debug, Default)]
pub(crate) struct Unreadable {
    count: usize,
    first: String,
}

impl Unreadable {
    pub(crate) fn note(&mut self, payload: &str) {
        if payload.is_empty() {
            return;
        }
        self.count += 1;
        if self.first.is_empty() {
            self.first = payload.chars().take(48).collect();
        }
    }

    /// The error for a stream that ended without saying the reply was over.
    pub(crate) fn cut(&self, what: &str) -> anyhow::Error {
        if self.count == 0 {
            return stream_ended_early(what);
        }
        let lines = if self.count == 1 { "line" } else { "lines" };
        anyhow::Error::new(ProviderError::malformed_stream(format!(
            "{what} sent {} {lines} that could not be read (first: {:?}) and ended before the model finished",
            self.count, self.first
        )))
    }
}
/// Whether an LLM error is worth retrying after backoff. Typed provider
/// errors classify themselves; unknown errors (mid-stream drops surface as
/// plain `anyhow` context chains) stay transient for robustness.
pub fn error_is_transient(err: &anyhow::Error) -> bool {
    // A request that could not be built (a base URL with no scheme) is the
    // same request the next time.
    let unbuildable = |cause: &(dyn std::error::Error + 'static)| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_builder)
    };
    if err.chain().any(unbuildable) {
        return false;
    }
    // One downcast, not one per backend. Every provider puts a
    // `ProviderError` at the head of its `anyhow` chain — Ollama's `typed()`
    // wraps its own error type under one deliberately, and the two
    // classifications are the same predicate over the same statuses, so a
    // second arm could never be reached, and adding one per plugin is exactly
    // the thing a plugin boundary exists to stop.
    if let Some(provider) = err.downcast_ref::<ProviderError>() {
        return provider.is_transient();
    }
    true
}

#[cfg(test)]
mod unbuildable_tests {
    use super::*;

    #[tokio::test]
    async fn an_address_with_no_scheme_is_not_tried_again() {
        for url in ["127.0.0.1:1/v1", "localhost:1/v1"] {
            let source = reqwest::Client::new()
                .get(url)
                .send()
                .await
                .expect_err("cannot be sent");
            let message = format!("HTTP request to {url} failed: {source}");
            let err = anyhow::Error::new(source).context(ProviderError::transport(message));
            assert!(!error_is_transient(&err), "{url}: {err:#}");
            let said = plain_error(&err);
            assert!(said.contains("starts with http://"), "{said}");
        }
    }
}

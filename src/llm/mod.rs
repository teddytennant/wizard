//! Talking to models: the [`provider::LlmProvider`] trait and the
//! [`registry`] that maps a config's `kind` to one, the [`providers`]
//! themselves, and what they share: [`message`] types, [`http`] clients,
//! [`retry`] timing and [`error`] classification.

pub mod claude_names;
pub mod compat;
mod error;
mod http;
mod message;
pub mod oauth_callback;
pub mod provider;
pub mod providers;
pub mod refusal;
pub mod registry;
mod retry;
pub mod server;
pub mod sse;
pub mod subscription_usage;
#[cfg(test)]
pub(crate) mod test_support;
pub mod usage;
pub mod warm;
pub mod wire;
pub mod xai_oauth;

pub use self::error::*;
pub(crate) use self::http::*;
pub use self::message::*;
pub use self::retry::*;

use std::pin::Pin;

use anyhow::Result;
use futures_util::Stream;
use serde::Deserialize;

/// Boxed stream of [`ChatChunk`]s yielded by every provider's `chat_stream`.
/// Shared by [`wire`] and by every provider.
pub type ChatStream = Pin<Box<dyn Stream<Item = Result<ChatChunk>> + Send>>;

/// Conservative `max_tokens` for an Anthropic-compatible model this table
/// does not know. Every Claude model since 3.5 accepts at least this much, so
/// an unrecognized tag (a new release, a proxy's own naming) gets a request
/// that is smaller than it could be rather than a hard 400 that kills the
/// turn with no retry.
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 8_192;

/// Largest `max_tokens` an Anthropic-compatible model will accept.
///
/// The Messages API has no implicit cap (`max_tokens` is required on every
/// request), and a value above the model's own ceiling is a 400, which
/// [`ProviderError::is_transient`] correctly classifies as permanent, so the
/// turn dies outright. One hardcoded number therefore cannot serve a fleet
/// that spans model generations; the ceiling belongs here, next to the other
/// shared per-model tables, so every caller sees the same answer.
///
/// Matching is on a lowercased *substring* so vendor-prefixed tags
/// (`anthropic.claude-opus-5` on Bedrock) and dated snapshots
/// (`claude-3-5-sonnet-20241022`) resolve to the same entry as the bare
/// alias. Order is most-specific-first; unknown tags fall through to
/// [`DEFAULT_ANTHROPIC_MAX_TOKENS`].
pub fn anthropic_max_output_tokens(model: &str) -> u32 {
    let model = model.to_ascii_lowercase();
    // 128k output: the 4.6-and-newer Opus/Sonnet line, plus Fable and Mythos.
    if model.contains("fable")
        || model.contains("mythos")
        || model.contains("opus-5")
        || model.contains("opus-4-8")
        || model.contains("opus-4-7")
        || model.contains("opus-4-6")
        || model.contains("sonnet-5")
        || model.contains("sonnet-4-6")
    {
        return 128_000;
    }
    // 64k output: Haiku 4.5, the 4.5 Opus/Sonnet pair, Sonnet 4, Sonnet 3.7.
    if model.contains("haiku-4-5")
        || model.contains("opus-4-5")
        || model.contains("sonnet-4-5")
        || model.contains("sonnet-4")
        || model.contains("3-7-sonnet")
    {
        return 64_000;
    }
    // 32k output: Opus 4 and 4.1.
    if model.contains("opus-4") {
        return 32_000;
    }
    // 8k output: the 3.5 generation.
    if model.contains("3-5-sonnet") || model.contains("3-5-haiku") {
        return 8_192;
    }
    // 4k output: the Claude 3 generation.
    if model.contains("3-opus") || model.contains("3-sonnet") || model.contains("3-haiku") {
        return 4_096;
    }
    DEFAULT_ANTHROPIC_MAX_TOKENS
}

/// USD per billed tick. See [`ChatChunk::billed_ticks`].
pub const USD_PER_TICK: f64 = 1e-10;

/// A USD amount as billed ticks, rounded to the nearest one.
pub fn usd_to_ticks(usd: f64) -> u64 {
    (usd / USD_PER_TICK).round() as u64
}

/// Reconcile a provider's completion count with its reasoning count, so what
/// leaves an adapter is always the summed form [`ChatChunk::eval_count`]
/// promises.
///
/// Providers disagree about whether `completion_tokens` already contains the
/// reasoning tokens. OpenAI's does. xAI's does not, and its own `total_tokens`
/// is the proof: a `grok-4.5` reply with `prompt_tokens: 212`,
/// `completion_tokens: 1` and `reasoning_tokens: 20` reports
/// `total_tokens: 233`, which only adds up if all three are siblings. Counting
/// the visible token alone there under-states the call by 21x.
///
/// So the arithmetic decides, not the vendor name. Two things prove the
/// exclusive convention: prompt + completion + reasoning being exactly the
/// total the provider reported, or a reasoning count larger than the
/// completion count, which a subset can never be. Failing both, the count is
/// left as it came, because inventing tokens is the worse of the two errors.
pub fn completion_with_reasoning(
    prompt: Option<u64>,
    completion: Option<u64>,
    reasoning: Option<u64>,
    total: Option<u64>,
) -> Option<u64> {
    let completion = completion?;
    let reasoning = reasoning.unwrap_or(0);
    if reasoning == 0 {
        return Some(completion);
    }
    let adds_up = match (prompt, total) {
        (Some(prompt), Some(total)) => {
            prompt.saturating_add(completion).saturating_add(reasoning) == total
        }
        // No total to check against: a usage object that reports neither is
        // rare (Wizard asks for usage on every stream and gets the whole
        // object), and the one thing still knowable is the inequality.
        _ => false,
    };
    if adds_up || reasoning > completion {
        Some(completion.saturating_add(reasoning))
    } else {
        Some(completion)
    }
}

/// The prompt-cache split of one model call's prompt tokens.
///
/// Both counts are **subsets** of [`ChatChunk::prompt_eval_count`], never
/// additions to it. Providers disagree about whether their own wire field is:
/// OpenAI's `prompt_tokens` already contains
/// `prompt_tokens_details.cached_tokens`, while Anthropic's `input_tokens`
/// excludes both `cache_read_input_tokens` and `cache_creation_input_tokens`.
/// An adapter reconciles that on the way in, it has to anyway, because the
/// context meter needs the real prompt size, and what reaches here is always
/// the subset form. [`crate::llm::usage::TurnTokens`] states the same contract for
/// the counters these feed.
///
/// Zero means "no cache activity reported", which is the same thing as no
/// cache activity for every consumer: the counters ignore it and
/// [`crate::llm::usage::estimate_cost`] prices the whole prompt fresh, which is
/// what a provider with no prompt cache should be billed.
///
/// **Why this is on the chunk rather than in a log line.** A cache read costs
/// a tenth of a fresh input token on Anthropic, so a turn that hits the cache
/// and reports no split is over-billed by up to 10x on the cached portion.
/// The price table and the rollup were both correct before this field
/// existed; the number simply had no channel to travel on, and both adapters
/// decoded it and dropped it into `tracing::debug!`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct CacheTokens {
    /// Prompt tokens the provider served from its cache (Anthropic
    /// `cache_read_input_tokens`, OpenAI and Responses
    /// `..._tokens_details.cached_tokens`).
    #[serde(default)]
    pub read: u64,
    /// Prompt tokens the provider wrote into its cache (Anthropic
    /// `cache_creation_input_tokens`). Providers that do not bill a separate
    /// cache write report 0.
    #[serde(default)]
    pub write: u64,
    /// The part of `write` kept for an hour, which Anthropic charges more for
    /// than a five-minute write. 0 when not reported.
    #[serde(default)]
    pub write_1h: u64,
}

impl CacheTokens {
    /// Nothing was cached, or the backend does not report it.
    pub const NONE: Self = Self {
        read: 0,
        write: 0,
        write_1h: 0,
    };

    /// Whether the provider reported any cache activity at all.
    pub fn is_empty(self) -> bool {
        self.read == 0 && self.write == 0
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use serde_json::json;

    use super::*;

    #[test]
    fn chat_request_serializes_with_block_content() {
        let request = ChatRequest {
            model: "qwen3.6:27b".to_string(),
            messages: vec![
                ChatMessage::system("You are Wizard."),
                ChatMessage::user("hi"),
            ],
            tools: vec![ToolSpec::function(
                "read_file",
                "Read a file.",
                json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }),
            )],
            stream: true,
            options: Some(ChatOptions {
                temperature: Some(0.8),
                num_ctx: None,
                reasoning_effort: None,
            }),
        };

        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["model"], "qwen3.6:27b");
        assert_eq!(value["stream"], true);
        assert_eq!(value["messages"][0]["role"], "system");
        assert_eq!(value["messages"][1]["role"], "user");
        // Content is a block array on the wire Wizard writes; the one backend
        // that wants a flat string (Ollama's native `/api/chat`) rebuilds the
        // messages itself, see `ollama::build_request_body`.
        assert_eq!(value["messages"][1]["content"][0]["type"], "text");
        assert_eq!(value["messages"][1]["content"][0]["text"], "hi");
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(value["tools"][0]["function"]["name"], "read_file");
        assert_eq!(
            value["tools"][0]["function"]["parameters"]["required"][0],
            "path"
        );
        let temperature = value["options"]["temperature"]
            .as_f64()
            .expect("temperature is a number");
        assert!(
            (temperature - 0.8).abs() < 1e-6,
            "temperature survives the f32 round-trip: {temperature}"
        );
        assert!(
            value["options"].get("num_ctx").is_none(),
            "unset options are omitted"
        );
    }

    #[test]
    fn empty_tools_and_options_are_omitted_from_the_wire() {
        let request = ChatRequest {
            model: "m".to_string(),
            messages: vec![ChatMessage::user("hi")],
            tools: Vec::new(),
            stream: false,
            options: None,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert!(value.get("tools").is_none(), "empty tools array is omitted");
        assert!(value.get("options").is_none(), "absent options are omitted");
    }

    #[test]
    fn plain_message_omits_tool_fields() {
        let value = serde_json::to_value(ChatMessage::assistant("done")).unwrap();
        assert!(value.get("tool_calls").is_none());
        assert!(value.get("tool_name").is_none());
        assert!(
            value.get("images").is_none(),
            "text-only traffic is unchanged on the wire"
        );
    }

    /// Smallest possible files of each format we sniff (header bytes are all
    /// that matters).
    fn png_bytes() -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(b"IHDR-and-the-rest");
        bytes
    }

    #[test]
    fn sniffs_the_media_type_from_magic_numbers() {
        assert_eq!(sniff_mime(&png_bytes()), Some("image/png"));
        assert_eq!(
            sniff_mime(&[0xff, 0xd8, 0xff, 0xe0, 0x00]),
            Some("image/jpeg")
        );
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_mime(b"GIF89a....."), Some("image/gif"));
        assert_eq!(sniff_mime(b"GIF87a....."), Some("image/gif"));
        // Not an image, and truncated headers that merely start right.
        assert_eq!(sniff_mime(b"not an image at all"), None);
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0AVI "), None, "RIFF but not WebP");
        assert_eq!(sniff_mime(&[0x89, b'P']), None);
        assert_eq!(sniff_mime(&[]), None);
    }

    #[test]
    fn from_bytes_sniffs_encodes_and_round_trips() {
        let image = Image::from_bytes(&png_bytes()).expect("a PNG");
        assert_eq!(image.mime, "image/png");
        assert_eq!(image.extension(), "png");
        assert!(!image.b64.starts_with("data:"), "no data: prefix on b64");
        assert_eq!(image.decode().expect("decodes"), png_bytes());
        assert_eq!(image.decoded_len(), png_bytes().len());
        assert_eq!(
            image.data_uri(),
            format!("data:image/png;base64,{}", image.b64)
        );

        let err = Image::from_bytes(b"nonsense").expect_err("unknown format");
        assert!(matches!(err, ImageError::UnknownFormat), "{err}");
    }

    #[test]
    fn decoded_len_matches_the_real_payload_at_every_padding() {
        // 0, 1 and 2 padding chars, the three base64 alignments.
        for raw in [&b"abc"[..], &b"a"[..], &b"ab"[..]] {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
            let image = Image::new(b64, "image/png");
            assert_eq!(
                image.decoded_len(),
                raw.len(),
                "size is derived from the base64 without decoding"
            );
        }
    }

    #[test]
    fn from_data_uri_accepts_images_and_refuses_anything_else() {
        let image = Image::from_data_uri("data:image/webp;base64,UklGRg==").expect("a webp");
        assert_eq!(image.mime, "image/webp");
        assert_eq!(image.b64, "UklGRg==");
        assert_eq!(image.extension(), "webp");

        for bad in [
            "https://example.com/cat.png",
            "data:text/plain;base64,aGk=",
            "data:image/png,notbase64encoded",
            "data:image/png;base64,!!!not base64!!!",
        ] {
            assert!(Image::from_data_uri(bad).is_err(), "must refuse {bad}");
        }
    }

    #[test]
    fn oversized_images_are_refused_at_the_seam() {
        let huge = vec![0u8; MAX_IMAGE_BYTES + 1];
        let err = Image::from_bytes(&huge).expect_err("over the cap");
        assert!(
            matches!(err, ImageError::TooLarge { bytes } if bytes == MAX_IMAGE_BYTES + 1),
            "{err}"
        );

        // The base64 path caps too, without decoding the payload.
        let b64 = "A".repeat(MAX_IMAGE_BYTES / 3 * 4 + 8);
        let err = Image::from_base64(&b64, "image/png").expect_err("over the cap");
        assert!(matches!(err, ImageError::TooLarge { .. }), "{err}");
    }

    #[test]
    fn message_images_round_trip_through_the_session_format() {
        let message =
            ChatMessage::user_with_images("what is this?", vec![Image::new("QUJD", "image/jpeg")]);
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["content"][0]["type"], "text");
        assert_eq!(value["content"][1]["type"], "image");
        assert_eq!(value["content"][1]["b64"], "QUJD");
        assert_eq!(value["content"][1]["mime"], "image/jpeg");

        let back: ChatMessage = serde_json::from_value(value).unwrap();
        assert_eq!(back.images(), message.images());
        assert_eq!(back.text(), "what is this?");
    }

    #[test]
    fn chat_chunk_without_images_deserializes_to_none() {
        // Every existing provider's chunks have no `images` field.
        let chunk: ChatChunk =
            serde_json::from_str(r#"{"message":{"role":"assistant","content":"hi"},"done":false}"#)
                .unwrap();
        assert!(chunk.images.is_empty());
    }

    /// `Default` is for struct literals. A chunk off the wire still has to say
    /// whether it is the last one.
    #[test]
    fn chat_chunk_needs_done_on_the_wire() {
        assert!(serde_json::from_str::<ChatChunk>("{}").is_err());
        let chunk: ChatChunk = serde_json::from_str(r#"{"done":true}"#).unwrap();
        assert!(chunk.done && chunk.message.is_none() && chunk.cache.is_empty());
    }

    #[test]
    fn from_path_sniffs_the_bytes_and_caps_the_file_size() {
        let dir = tempfile::tempdir().expect("tempdir");

        // The extension lies (a JPEG named .png): the bytes decide.
        let jpeg = dir.path().join("shot.png");
        std::fs::write(&jpeg, [0xff, 0xd8, 0xff, 0xe0, 0x00]).expect("write");
        let image = Image::from_path(&jpeg).expect("a JPEG");
        assert_eq!(image.mime, "image/jpeg");
        assert_eq!(image.path.as_deref(), Some(jpeg.as_path()));

        // Oversized files are refused on their metadata, before being read.
        let huge = dir.path().join("huge.png");
        std::fs::write(&huge, vec![0u8; MAX_IMAGE_BYTES + 1]).expect("write");
        assert!(matches!(
            Image::from_path(&huge).expect_err("over the cap"),
            ImageError::TooLarge { .. }
        ));

        // Not an image, and not a file at all.
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, b"just words").expect("write");
        assert!(matches!(
            Image::from_path(&text).expect_err("not an image"),
            ImageError::UnknownFormat
        ));
        assert!(matches!(
            Image::from_path(dir.path()).expect_err("a directory"),
            ImageError::Unreadable { .. }
        ));
        assert!(matches!(
            Image::from_path(&dir.path().join("gone.png")).expect_err("missing"),
            ImageError::Unreadable { .. }
        ));
    }

    #[test]
    fn old_transcripts_without_images_still_load() {
        let legacy: ChatMessage =
            serde_json::from_str(r#"{"role":"user","content":"hi"}"#).unwrap();
        assert!(legacy.images().is_empty());
        assert_eq!(legacy.text(), "hi");
    }

    /// The pre-v2 wire shape, folded into blocks in the order a v2 message
    /// would have carried them. Users' session files are full of this and
    /// have to keep loading.
    #[test]
    fn a_pre_v2_message_folds_its_sibling_fields_into_blocks() {
        let legacy: ChatMessage = serde_json::from_str(
            r#"{"role":"assistant","content":"on it","tool_calls":[{"function":{"name":"execute","arguments":{"command":"ls"}}}]}"#,
        )
        .unwrap();
        assert_eq!(legacy.text(), "on it");
        assert_eq!(legacy.tool_calls().len(), 1);
        assert_eq!(legacy.tool_calls()[0].function.name, "execute");
        assert!(
            legacy.tool_calls()[0].id.is_empty(),
            "a legacy file records no id; the session loader pairs them up"
        );
        assert!(
            matches!(legacy.content.first(), Some(ContentBlock::Text(_))),
            "text first, then the calls: the order a v2 message has"
        );

        // A legacy `tool` record: its text *is* the result body.
        let result: ChatMessage = serde_json::from_str(
            r#"{"role":"tool","tool_name":"read_file","content":"fn main() {}"}"#,
        )
        .unwrap();
        assert_eq!(result.tool_results().len(), 1);
        assert_eq!(result.tool_results()[0].name, "read_file");
        assert_eq!(result.tool_results()[0].content, "fn main() {}");
        assert_eq!(result.text(), "fn main() {}");

        // A tool-call-only assistant turn does not gain a stray empty text
        // block on the way in, matching what `assistant_turn` writes.
        let empty: ChatMessage = serde_json::from_str(
            r#"{"role":"assistant","content":"","tool_calls":[{"function":{"name":"go","arguments":{}}}]}"#,
        )
        .unwrap();
        assert_eq!(empty.content.len(), 1);
        assert!(matches!(empty.content[0], ContentBlock::ToolUse(_)));

        // Some OpenAI-compatible servers send `content: null` on a
        // tool-call-only delta; that is an empty message, not a parse error.
        let null: ChatMessage =
            serde_json::from_str(r#"{"role":"assistant","content":null}"#).unwrap();
        assert!(null.content.is_empty());
        assert_eq!(null.text(), "");
    }

    #[test]
    fn every_block_kind_round_trips_through_the_session_format() {
        let message = ChatMessage::new(
            Role::Assistant,
            vec![
                ContentBlock::thinking("weighing it", Some("sig-abc".to_string())),
                ContentBlock::Thinking(ThinkingBlock {
                    thinking: String::new(),
                    signature: None,
                    data: Some("encrypted-payload".to_string()),
                }),
                ContentBlock::text("here goes"),
                ContentBlock::Image(Image::new("QUJD", "image/png")),
                ContentBlock::ToolUse(ToolCall::new("execute", json!({ "command": "ls" }))),
                ContentBlock::tool_result("toolu_1", "execute", "ok"),
            ],
        );
        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["content"][0]["type"], "thinking");
        assert_eq!(value["content"][0]["signature"], "sig-abc");
        assert_eq!(value["content"][1]["data"], "encrypted-payload");
        assert!(
            value["content"][1].get("signature").is_none(),
            "an absent signature is absent on the wire"
        );
        assert_eq!(value["content"][2]["type"], "text");
        assert_eq!(value["content"][3]["type"], "image");
        assert_eq!(value["content"][4]["type"], "tool_use");
        assert_eq!(value["content"][5]["type"], "tool_result");

        let back: ChatMessage = serde_json::from_value(value).unwrap();
        assert_eq!(back.content, message.content);
        // Reasoning is how the model got to the answer, not the answer.
        assert_eq!(back.text(), "here goesok");
    }

    #[test]
    fn synthetic_tool_call_ids_are_unique() {
        let ids: std::collections::BTreeSet<String> =
            (0..64).map(|_| synthetic_tool_call_id()).collect();
        assert_eq!(ids.len(), 64, "two calls must never share an id");

        // Only the calls that arrived without one are given one.
        let mut calls = vec![
            ToolCall {
                id: "toolu_kept".to_string(),
                function: FunctionCall {
                    name: "execute".to_string(),
                    arguments: json!({}),
                },
            },
            ToolCall {
                id: String::new(),
                function: FunctionCall {
                    name: "execute".to_string(),
                    arguments: json!({}),
                },
            },
        ];
        ensure_tool_call_ids(&mut calls);
        assert_eq!(calls[0].id, "toolu_kept");
        assert!(!calls[1].id.is_empty());
    }

    #[test]
    fn estimated_tokens_scales_with_content_and_images() {
        let short = ChatMessage::user("abcd"); // 4 chars → 1 token
        assert_eq!(short.estimated_tokens(), 1);
        let long = ChatMessage::user("a".repeat(400)); // 400 chars → 100 tokens
        assert_eq!(long.estimated_tokens(), 100);
        let with_image =
            ChatMessage::user_with_images("see", vec![Image::new("QUJD", "image/png")]);
        // 3 chars → 1 token + 1000 image allowance
        assert_eq!(with_image.estimated_tokens(), 1_001);
        assert_eq!(
            estimate_history_tokens(&[short, long]),
            101,
            "history sums message estimates"
        );
    }

    #[test]
    fn assistant_tool_call_round_trips() {
        let mut message = ChatMessage::assistant("");
        message.push_tool_call(ToolCall::new("execute", json!({ "command": "cargo test" })));
        let id = message.tool_calls()[0].id.clone();

        let value = serde_json::to_value(&message).unwrap();
        assert_eq!(value["content"][0]["type"], "text");
        assert_eq!(value["content"][1]["type"], "tool_use");
        assert_eq!(value["content"][1]["id"], id);
        assert_eq!(value["content"][1]["function"]["name"], "execute");
        assert_eq!(
            value["content"][1]["function"]["arguments"]["command"],
            "cargo test"
        );

        let back: ChatMessage = serde_json::from_value(value).unwrap();
        assert_eq!(back.tool_calls().len(), 1);
        assert_eq!(back.tool_calls()[0].function.name, "execute");
        assert_eq!(
            back.tool_calls()[0].id,
            id,
            "the id survives the session file; it is the only correlation there is"
        );
    }

    #[test]
    fn tool_result_message_carries_its_call_id_and_tool_name() {
        let value =
            serde_json::to_value(ChatMessage::tool_result("toolu_7", "read_file", "contents"))
                .unwrap();
        assert_eq!(value["role"], "tool");
        assert_eq!(value["content"][0]["type"], "tool_result");
        assert_eq!(value["content"][0]["tool_use_id"], "toolu_7");
        assert_eq!(value["content"][0]["name"], "read_file");
        assert_eq!(value["content"][0]["content"], "contents");
    }

    #[test]
    fn provider_error_transient_classification() {
        // No status: transport failure (connect refused, timeout, dropped
        // stream), retryable.
        assert!(ProviderError::transport("connection reset").is_transient());
        // Retryable statuses.
        for status in [408, 429, 500, 502, 503, 529] {
            assert!(
                ProviderError::http(status, "x").is_transient(),
                "HTTP {status} must be transient"
            );
        }
        // Client errors: retrying the same request cannot succeed.
        for status in [400, 401, 403, 404, 409, 413, 422] {
            assert!(
                !ProviderError::http(status, "x").is_transient(),
                "HTTP {status} must not be transient"
            );
        }
    }

    #[test]
    fn provider_error_downcasts_through_anyhow_context() {
        let err = anyhow::Error::new(ProviderError::http(429, "rate limited"))
            .context("chat request failed");
        let provider = err
            .downcast_ref::<ProviderError>()
            .expect("downcast through context");
        assert_eq!(provider.status, Some(429));
        assert!(provider.is_transient());
        assert_eq!(provider.message, "rate limited");
    }

    /// `2015-10-21T07:28:00Z`, the canonical HTTP-date example.
    const HTTP_DATE_EXAMPLE: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
    const HTTP_DATE_EXAMPLE_EPOCH: u64 = 1_445_412_480;

    fn at_epoch(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn retry_after_is_honoured_in_both_forms_and_capped() {
        // Delta-seconds, the form nearly every API sends.
        assert_eq!(
            parse_retry_after("30", at_epoch(0)),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            parse_retry_after("  30  ", at_epoch(0)),
            Some(Duration::from_secs(30)),
            "surrounding whitespace is not part of the value"
        );

        // HTTP-date, measured against the clock the caller passes in.
        assert_eq!(
            parse_retry_after(HTTP_DATE_EXAMPLE, at_epoch(HTTP_DATE_EXAMPLE_EPOCH - 45)),
            Some(Duration::from_secs(45))
        );
        // Numeric-offset spelling, which proxies sometimes rewrite to.
        assert_eq!(
            parse_retry_after(
                "Wed, 21 Oct 2015 07:28:00 +0000",
                at_epoch(HTTP_DATE_EXAMPLE_EPOCH - 45)
            ),
            Some(Duration::from_secs(45))
        );
        // A deadline already past means "go ahead", not an error.
        assert_eq!(
            parse_retry_after(HTTP_DATE_EXAMPLE, at_epoch(HTTP_DATE_EXAMPLE_EPOCH + 600)),
            Some(Duration::ZERO)
        );

        // Both forms are capped: a hostile or buggy header cannot park a turn.
        assert_eq!(
            parse_retry_after("3600", at_epoch(0)),
            Some(MAX_RETRY_AFTER),
            "an hour-long delta is clamped"
        );
        assert_eq!(
            parse_retry_after(
                HTTP_DATE_EXAMPLE,
                at_epoch(HTTP_DATE_EXAMPLE_EPOCH - 86_400)
            ),
            Some(MAX_RETRY_AFTER),
            "a day-away date is clamped"
        );

        // Unparseable values fall back to our own backoff rather than
        // guessing.
        for bad in [
            "",
            "   ",
            "soon",
            "-5",
            "12.5",
            "Wed, 32 Oct 2015 07:28:00 GMT",
        ] {
            assert_eq!(
                parse_retry_after(bad, at_epoch(0)),
                None,
                "must not invent a delay for {bad:?}"
            );
        }
    }

    #[test]
    fn retry_after_rides_under_the_provider_error_on_the_chain() {
        let err = http_error_with_retry_after(429, "rate limited", Some(Duration::from_secs(30)));
        let provider = err
            .downcast_ref::<ProviderError>()
            .expect("the provider error is still the head of the chain");
        assert_eq!(provider.status, Some(429));
        assert!(provider.is_transient());
        assert_eq!(
            err.to_string(),
            "rate limited",
            "the message users see is the provider's, not the retry hint's"
        );
        assert_eq!(
            err.downcast_ref::<RetryAfter>().map(|hint| hint.0),
            Some(Duration::from_secs(30))
        );

        // No header: nothing extra on the chain.
        let err = http_error_with_retry_after(500, "boom", None);
        assert!(err.downcast_ref::<RetryAfter>().is_none());
        assert_eq!(
            err.downcast_ref::<ProviderError>().unwrap().status,
            Some(500)
        );
    }

    #[test]
    fn retry_after_is_read_off_a_header_map() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

        let mut headers = HeaderMap::new();
        assert_eq!(retry_after_from_headers(&headers), None);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("12"));
        assert_eq!(
            retry_after_from_headers(&headers),
            Some(Duration::from_secs(12))
        );
    }

    #[test]
    fn backoff_is_jittered_so_parallel_retriers_do_not_wake_together() {
        // attempt 3 on the shipped ladder: min(300, 5 * 2^3) = 40s.
        let ceiling = Duration::from_secs(40);
        let delays: std::collections::BTreeSet<u128> = (0..32)
            .map(|_| retry_delay(3, 5, 300, None).as_millis())
            .collect();
        assert!(
            delays.len() > 1,
            "two retriers drawing at the same moment must not get the same delay"
        );
        assert!(
            delays.iter().all(|&millis| millis <= ceiling.as_millis()),
            "the jitter samples within the ladder's ceiling, never past it"
        );
        // A zero ladder (what the tests configure) still sleeps not at all.
        assert_eq!(retry_delay(4, 0, 0, None), Duration::ZERO);
    }

    #[test]
    fn the_jitter_never_eats_the_configured_backoff_floor() {
        // Full jitter (a draw from [0, ceiling)) would let the very first
        // retry after a 429 fire in milliseconds, re-hitting a rate-limited
        // endpoint for a single interactive user. `retry_base_secs` is a
        // floor: every draw waits at least that long.
        for attempt in 0..4 {
            for _ in 0..64 {
                let delay = retry_delay(attempt, 5, 300, None);
                assert!(
                    delay >= Duration::from_secs(5),
                    "attempt {attempt} slept {delay:?}, under the configured base"
                );
            }
        }
        // The floor is not the whole window: attempt 3 still spreads across
        // [5s, 40s], which is what unbunches a fleet.
        let delays: std::collections::BTreeSet<u128> = (0..64)
            .map(|_| retry_delay(3, 5, 300, None).as_millis())
            .collect();
        assert!(
            delays.iter().any(|&millis| millis > 5_000),
            "the draw is a window above the floor, not the floor itself: {delays:?}"
        );
    }

    #[test]
    fn a_server_stated_retry_after_is_a_floor_and_is_capped() {
        for _ in 0..16 {
            let delay = retry_delay(0, 5, 300, Some(Duration::from_secs(30)));
            assert!(
                delay >= Duration::from_secs(30),
                "never retry before the server's own deadline: {delay:?}"
            );
            assert!(
                delay <= Duration::from_secs(30) + RETRY_AFTER_JITTER,
                "only the jitter window is added on top: {delay:?}"
            );
            // A hostile header cannot park the turn, even if it reaches this
            // function without going through the parser's cap.
            let capped = retry_delay(0, 5, 300, Some(Duration::from_secs(3_600)));
            assert!(capped <= MAX_RETRY_AFTER + RETRY_AFTER_JITTER, "{capped:?}");
        }
    }

    #[test]
    fn a_retry_after_of_zero_cannot_pin_the_loop_at_the_endpoints_cadence() {
        // A misconfigured proxy answering every request `429` +
        // `Retry-After: 0` (and an HTTP-date already past, which parses to
        // exactly this) must not bypass the ladder: the header raises the
        // floor, it does not replace it.
        assert_eq!(parse_retry_after("0", at_epoch(0)), Some(Duration::ZERO));
        for _ in 0..16 {
            let first = retry_delay(0, 5, 300, Some(Duration::ZERO));
            assert!(
                first >= Duration::from_secs(5),
                "attempt 0 still waits the configured base: {first:?}"
            );
            let sixth = retry_delay(6, 5, 300, Some(Duration::ZERO));
            assert!(
                sixth >= Duration::from_secs(5),
                "attempt 6 still climbs its own ladder: {sixth:?}"
            );
        }
        // And the climb is real: the sixth attempt's window (min(300, 320) =
        // 300s) reaches far past the first attempt's fixed 5s.
        let sixth: Duration = (0..64)
            .map(|_| retry_delay(6, 5, 300, Some(Duration::ZERO)))
            .max()
            .expect("64 draws");
        assert!(
            sixth > Duration::from_secs(6),
            "the ladder still governs the cadence: {sixth:?}"
        );
    }

    #[test]
    fn anthropic_max_tokens_tracks_each_model_generation() {
        // The 128k line, including the vendor-prefixed Bedrock spelling.
        for model in [
            "claude-opus-5",
            "anthropic.claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-6",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-fable-5",
            "claude-mythos-5",
        ] {
            assert_eq!(anthropic_max_output_tokens(model), 128_000, "{model}");
        }
        // 64k, 32k and the older generations.
        for (model, ceiling) in [
            ("claude-haiku-4-5", 64_000),
            ("claude-haiku-4-5-20251001", 64_000),
            ("claude-opus-4-5", 64_000),
            ("claude-sonnet-4-5-20250929", 64_000),
            ("claude-sonnet-4-20250514", 64_000),
            ("claude-3-7-sonnet-20250219", 64_000),
            ("claude-opus-4-1-20250805", 32_000),
            ("claude-opus-4-20250514", 32_000),
            ("claude-3-5-sonnet-20241022", 8_192),
            ("claude-3-5-haiku-20241022", 8_192),
            ("claude-3-opus-20240229", 4_096),
            ("claude-3-haiku-20240307", 4_096),
        ] {
            assert_eq!(anthropic_max_output_tokens(model), ceiling, "{model}");
        }
        // Case is not load-bearing.
        assert_eq!(anthropic_max_output_tokens("CLAUDE-OPUS-5"), 128_000);
        // Anything unrecognized gets the conservative floor rather than a
        // number that might 400.
        for unknown in ["claude-next", "some-proxy/model", ""] {
            assert_eq!(
                anthropic_max_output_tokens(unknown),
                DEFAULT_ANTHROPIC_MAX_TOKENS,
                "{unknown}"
            );
        }
    }

    #[test]
    fn length_cutoffs_are_recognized_across_provider_spellings() {
        // `length` is the OpenAI-compatible and Ollama spelling, `max_tokens`
        // is Anthropic's, `max_output_tokens` is the Responses API's.
        for reason in [
            "length",
            "max_tokens",
            "max_output_tokens",
            "MAX_TOKENS",
            "Max_Output_Tokens",
            " length ",
        ] {
            assert!(is_length_cutoff(reason), "{reason}");
        }
        for reason in ["stop", "tool_calls", "tool_use", "end_turn", ""] {
            assert!(!is_length_cutoff(reason), "{reason}");
        }
        // A context-window overflow is a different *condition* with a
        // different remedy, but the same consequence for a reply carrying a
        // tool call: it stopped mid-arguments. Leaving it out of this
        // predicate did not make the turn recoverable, it made the half-
        // decoded call dispatch, and `execute` with `{}` for a shell command
        // or a file edit is a different action, not a smaller one.
        for reason in [
            "model_context_window_exceeded",
            "context_length_exceeded",
            "MODEL_CONTEXT_WINDOW_EXCEEDED",
            " context_length_exceeded ",
        ] {
            assert!(is_length_cutoff(reason), "{reason} is a cutoff too");
            assert!(is_context_overflow(reason), "{reason}");
        }
        // The kinds stay distinguishable, which is what lets the two get
        // different advice.
        for reason in ["length", "max_tokens", "max_output_tokens"] {
            assert!(!is_context_overflow(reason), "{reason}");
        }
        for reason in ["stop", "tool_use", ""] {
            assert!(!is_context_overflow(reason), "{reason}");
        }
    }

    /// Adversarial: the refusal is only useful if the user can act on it, and
    /// the two cutoffs need opposite moves. A context overflow told to "ask
    /// for a smaller reply" sends the user round the same loop until they
    /// give up, because the reply was never the problem.
    #[test]
    fn a_truncated_call_names_the_remedy_for_the_cutoff_it_hit() {
        let overflow = TruncatedToolCall {
            reason: "model_context_window_exceeded".to_string(),
            tool: "execute".to_string(),
        }
        .to_string();
        assert!(overflow.contains("context window"), "{overflow}");
        assert!(overflow.contains("/compact"), "{overflow}");
        assert!(overflow.contains("execute"), "{overflow}");
        assert!(
            !overflow.contains("output-token limit"),
            "the wrong remedy is worse than none: {overflow}"
        );

        let ceiling = TruncatedToolCall {
            reason: "length".to_string(),
            tool: "edit_file".to_string(),
        }
        .to_string();
        assert!(ceiling.contains("output-token limit"), "{ceiling}");
        assert!(ceiling.contains("smaller steps"), "{ceiling}");
        assert!(!ceiling.contains("/compact"), "{ceiling}");
        // Both say what was discarded and why, which is the part the agent
        // loop turns into the user-visible failure.
        for message in [overflow, ceiling] {
            assert!(
                message.contains("truncated call was discarded"),
                "{message}"
            );
        }
    }

    #[test]
    fn an_endpoint_on_this_machine_is_local_whatever_provider_kind_serves_it() {
        // The failing case: LM Studio / vLLM / text-generation-webui on
        // loopback, configured as an `openai` provider, must not inherit the
        // 300s cloud read timeout and have a long local prefill killed.
        for local in [
            "http://127.0.0.1:1234/v1",
            "http://127.9.9.9:1234/v1",
            "http://localhost:11435/v1",
            "http://[::1]:8080/v1",
            "http://0.0.0.0:8080/v1",
            "http://[::]:8080/v1",
            "http://user:pass@127.0.0.1:1234/v1",
        ] {
            assert_eq!(endpoint_locality(local), Locality::Local, "{local}");
            assert_eq!(client_read_timeout_for(local), None, "{local}");
        }

        // Hosted APIs (including anything whose host we cannot read) keep the
        // stall detector: silence there really is a dead connection.
        for cloud in [
            "https://api.openai.com/v1",
            "https://openrouter.ai/api/v1",
            "https://api.anthropic.com",
            "https://api.cloudflare.com/client/v4/accounts/acc/ai/v1",
            "https://gpu.example.com:8443/v1",
            // `.localhost` is local, `localhost.example.com` is not.
            "https://localhost.example.com/v1",
            "",
        ] {
            assert_eq!(endpoint_locality(cloud), Locality::Cloud, "{cloud}");
            assert_eq!(
                client_read_timeout_for(cloud),
                Some(CLOUD_READ_TIMEOUT),
                "{cloud}"
            );
        }

        // The scope still wins for a local-inference server reached over a
        // public name (an SSH tunnel, a Tailscale hostname): the two signals
        // are independent and either one is enough.
        assert_eq!(
            with_local_inference_timeouts(|| client_read_timeout_for("https://gpu.example.com")),
            None
        );
    }

    /// A private address is not a local model. It is at least as often a
    /// reverse proxy, a gateway or a corporate egress standing in front of a
    /// hosted API, and that is where a connection goes quiet: one
    /// Terminal-Bench trial sat 604 s on a silent hang through a proxy on
    /// `172.17.0.1` while the detector was switched off for being RFC1918.
    #[test]
    fn a_provider_reached_over_the_network_keeps_the_stall_detector() {
        for reachable in [
            "http://172.17.0.1:8791/v1",
            "http://10.0.0.5:8080/v1",
            "http://172.16.4.4:8080",
            "http://192.168.1.50:11434/v1",
            "http://169.254.7.7:8080",
            "http://[fd00::1]:8080/v1",
            "http://[fe80::1]:8080/v1",
            "http://gpu-box:8080/v1",
            "http://workstation.local:8080/v1",
            "http://inference.lan/v1",
            "http://llm.internal/v1",
            "http://box.home.arpa/v1",
        ] {
            assert_eq!(endpoint_locality(reachable), Locality::Cloud, "{reachable}");
            assert_eq!(
                client_read_timeout_for(reachable),
                Some(CLOUD_READ_TIMEOUT),
                "{reachable}"
            );
        }

        // An inference server Wizard started is exempt wherever it listens:
        // the scope knows what the address cannot say.
        assert_eq!(
            with_local_inference_timeouts(|| client_read_timeout_for("http://192.168.1.50:8080")),
            None
        );
    }

    #[test]
    fn local_inference_drops_the_cloud_read_timeout_for_its_scope_only() {
        assert_eq!(
            client_read_timeout(),
            Some(CLOUD_READ_TIMEOUT),
            "cloud is the default policy"
        );
        let inside = with_local_inference_timeouts(client_read_timeout);
        assert_eq!(
            inside, None,
            "a slow local prefill is not a stalled connection"
        );
        assert_eq!(
            client_read_timeout(),
            Some(CLOUD_READ_TIMEOUT),
            "the scope is restored on the way out"
        );

        // A panic inside the scope must not leave the thread stuck on the
        // local policy for every client it builds afterwards.
        let panicked = std::panic::catch_unwind(|| {
            with_local_inference_timeouts(|| -> Option<Duration> {
                panic!("provider construction blew up")
            })
        });
        assert!(panicked.is_err());
        assert_eq!(client_read_timeout(), Some(CLOUD_READ_TIMEOUT));
    }

    /// A loopback server that answers with headers promising a body and then
    /// never sends one, holding the connection open. That is what a stalled
    /// stream looks like from the client side, and it is the only way to
    /// observe a read timeout: `reqwest` exposes no accessor for the client's
    /// own configuration.
    async fn stalling_server() -> String {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("binding a loopback port");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = [0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\
                              content-length: 64\r\n\r\n",
                        )
                        .await;
                    let _ = socket.flush().await;
                    // The body never arrives, and the socket stays open.
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        format!("http://{addr}/")
    }

    /// Adversarial: the builder itself, not the number that was passed to it.
    /// Every other test here asserts a recorded field, so inverting
    /// `chat_http_builder`'s match (cloud endpoints losing the stall detector,
    /// local ones gaining it, exactly the failure `Locality` exists to
    /// prevent) left the whole suite green.
    #[tokio::test]
    async fn the_read_timeout_reaches_the_client_that_was_built() {
        let url = stalling_server().await;

        // With a stall detector: the body read gives up on its own.
        let detector = chat_http_builder(Some(Duration::from_millis(200)))
            .build()
            .expect("building a client");
        let response = detector.get(&url).send().await.expect("headers arrive");
        let err = response
            .text()
            .await
            .expect_err("a stalled body must time out");
        assert!(
            err.is_timeout() || err.is_body() || err.is_decode(),
            "expected a read timeout, got {err}"
        );

        // Without one: the same stall is simply waited on, which is what a
        // long local prefill needs. Asserted as "still pending well past the
        // window the detector used", so it cannot pass by timing luck.
        let patient = chat_http_builder(None).build().expect("building a client");
        let response = patient.get(&url).send().await.expect("headers arrive");
        assert!(
            tokio::time::timeout(Duration::from_millis(700), response.text())
                .await
                .is_err(),
            "a client with no read timeout must still be waiting"
        );
    }

    /// The one client policy in this module that does have a whole-request
    /// ceiling, and the reason it needs one.
    ///
    /// A token refresh runs on the way into a model call, under the token
    /// source's mutex. A bare `reqwest::Client::new()` has no connect timeout
    /// and no request timeout at all, so a token host that accepts the connection and then
    /// goes silent parks the turn for the lifetime of the process: no error to
    /// classify, no retry to make, and a spinner that never moves. That is
    /// indistinguishable from the agent having stopped.
    ///
    /// Asserted through the builder rather than the shipped constant because
    /// `reqwest` exposes no accessor for a built client's timeouts, and a test
    /// that waited out the real sixty seconds would not be run.
    #[tokio::test]
    async fn an_oauth_client_gives_up_on_a_silent_token_endpoint() {
        let url = stalling_server().await;
        let client = oauth_http_builder(Duration::from_millis(200))
            .build()
            .expect("building a client");
        // `send` resolves on the headers; the ceiling covers the whole
        // exchange, which is where a wedged endpoint actually strands a
        // caller, headers promising a body that never comes.
        let response = client.get(&url).send().await.expect("headers arrive");
        let err = response
            .text()
            .await
            .expect_err("a token endpoint that never answers must time out");
        assert!(
            err.is_timeout() || err.is_body(),
            "expected a timeout, got {err}"
        );

        // And the shipped ceiling is a real one: generous enough for a slow
        // handshake, finite enough that a wedged endpoint ends the call.
        assert!(OAUTH_REQUEST_TIMEOUT >= Duration::from_secs(30));
        assert!(OAUTH_REQUEST_TIMEOUT <= Duration::from_secs(120));
    }

    /// A context-window overflow is the one permanent failure with a
    /// mechanical remedy, so it has to be distinguishable from every other
    /// 400. It stays permanent either way, re-sending the identical
    /// oversized prompt cannot work, but a caller that can compact needs to
    /// know which 400 this is.
    #[test]
    fn a_context_overflow_is_told_apart_from_an_ordinary_bad_request() {
        for body in [
            "https://api.openai.com/v1 returned HTTP 400: {\"error\":{\"code\":\"context_length_exceeded\"}}",
            "This model's maximum context length is 128000 tokens, however you requested 131000",
            "prompt is too long: 213000 tokens > 200000 maximum",
            "MODEL_CONTEXT_WINDOW_EXCEEDED",
            "the request exceeds the available context size",
            // The Responses API and the ChatGPT backend.
            "Your input exceeds the context window of this model. Please adjust your input and try again.",
            // Anthropic, when the input fits but leaves no room for `max_tokens`.
            "input length and `max_tokens` exceed context limit: 188240 + 21333 > 200000, decrease input length or `max_tokens` and try again",
            // xAI.
            "{\"code\":\"Client specified an invalid argument\",\"error\":\"This model's maximum prompt length is 131072 but the request contains 537812 tokens.\"}",
            // Gemini's OpenAI endpoint.
            "The input token count (1196265) exceeds the maximum number of tokens allowed (1048575).",
            // Groq and Cerebras: other wording, the same code.
            "{\"error\":{\"message\":\"Please reduce the length of the messages or completion.\",\"code\":\"context_length_exceeded\"}}",
            // LM Studio and Ollama.
            "The number of tokens to keep from the initial prompt is greater than the context length",
            "prompt too long; exceeded max context length by 4 tokens",
        ] {
            let err = ProviderError::http(400, body);
            assert!(err.is_context_overflow(), "{body}");
            assert!(
                !err.is_transient(),
                "still permanent: the same prompt cannot fit on a second try"
            );
        }
        // A 413 says the request is too large whatever the body is.
        assert!(ProviderError::http(413, "prompt is too long: 9 > 8").is_context_overflow());
        assert!(ProviderError::http(413, "Request Entity Too Large").is_context_overflow());

        // Every other 400, and every status that is not a 400 at all. Nothing
        // here may read as an overflow: a caller acting on this compacts the
        // history, and compacting in response to a malformed request throws
        // away the conversation and fails again.
        for (status, body) in [
            (400, "invalid value for 'temperature'"),
            (400, "unknown tool 'execute'"),
            // The output ceiling is a different limit with a different fix.
            (
                400,
                "max_tokens is too large: 100000. This model supports at most 16384 completion tokens",
            ),
            (400, "Invalid 'messages[3].content': string too long"),
            (400, "tool_use ids were found without tool_result blocks"),
            (401, "prompt is too long"),
            (429, "maximum context length"),
            (
                429,
                "Rate limit reached on tokens per minute (TPM): Limit 6000, Requested 9000",
            ),
            (500, "context_length_exceeded"),
        ] {
            assert!(
                !ProviderError::http(status, body).is_context_overflow(),
                "HTTP {status}: {body}"
            );
        }
        assert!(!ProviderError::transport("connection reset").is_context_overflow());

        // Through an `anyhow` chain with context on top, as the loop sees it.
        let wrapped = anyhow::Error::new(ProviderError::http(400, "prompt is too long"))
            .context("starting chat completion");
        assert!(error_is_context_overflow(&wrapped));
        assert!(!error_is_context_overflow(&anyhow::anyhow!(
            "prompt is too long"
        )));
    }

    /// A stream that stopped before the provider said it was finished is
    /// transient, and typed so the ladder can see that without guessing.
    #[test]
    fn a_stream_that_ended_early_is_a_transient_transport_failure() {
        let err = stream_ended_early("the response stream");
        let provider = err
            .downcast_ref::<ProviderError>()
            .expect("typed, or the ladder classifies it by fallback");
        assert_eq!(provider.status, None);
        assert!(provider.is_transient());
        assert!(provider.message.contains("the response stream"), "{err:#}");
        assert!(
            provider.message.contains("cut mid-response"),
            "the message has to say what happened, not just that something did: {err:#}"
        );
    }

    #[test]
    fn tool_call_with_missing_arguments_deserializes_to_null() {
        // Ollama may omit `arguments` entirely; the agent normalizes null later.
        let call: ToolCall = serde_json::from_str(r#"{"function":{"name":"git_status"}}"#).unwrap();
        assert_eq!(call.function.name, "git_status");
        assert!(call.function.arguments.is_null());
    }
}

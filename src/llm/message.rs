//! The conversation as providers see it: roles, messages and their content
//! blocks, images, tool calls and specs, and the request and chunk types.

use std::time::SystemTime;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::CacheTokens;

/// Message role on the Ollama `/api/chat` wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// Tool result fed back to the model.
    Tool,
}

/// Largest decoded image Wizard carries. Anything bigger is dropped at the
/// seam it arrives on ([`Image::from_bytes`], [`Image::from_path`], the
/// providers' stream decoders, and [`crate::agent::absorb_images`] for
/// anything hand-built) rather than pushed through history, the session file
/// and every surface.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Why an image could not be taken in.
#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("unrecognized image data (not PNG, JPEG, WebP or GIF)")]
    UnknownFormat,
    #[error("image data is not valid base64: {0}")]
    NotBase64(#[from] base64::DecodeError),
    #[error("image is {bytes} bytes, over the {MAX_IMAGE_BYTES} byte cap")]
    TooLarge { bytes: usize },
    #[error("cannot read image {path}: {source}")]
    Unreadable {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// An image travelling through Wizard, in either direction: attached to a
/// [`ChatMessage`] on the way *to* a vision model, or produced *by* a tool
/// ([`crate::tools::ToolOutput::images`]) or by the model itself
/// ([`ChatChunk::images`]).
///
/// `b64` is the base64 of the encoded file bytes with **no** `data:` prefix
/// (providers that want a data URI build one with [`Image::data_uri`]); `mime`
/// is its media type, e.g. `image/png`.
///
/// This diverges from `feat/computer-use`, where images are a bare
/// `Vec<String>` of base64 PNGs: a *generated* image is not always a PNG, so
/// the media type has to ride with the bytes. Reconciling the two branches
/// when that one merges is mechanical, its `Vec<String>` becomes
/// `Image::new(b64, "image/png")` at each construction site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// Base64 of the encoded image file (no `data:` prefix).
    pub b64: String,
    /// Media type of the encoded bytes, e.g. `image/png`.
    pub mime: String,
    /// Where the image was written, once the session's image store took it in
    /// ([`crate::agent::absorb_images`]). `None` before then, a tool that has
    /// just produced an image does not know, and does not need to.
    ///
    /// It is recorded in the session file alongside the base64 purely for
    /// *replay*: a surface rebuilding a transcript from disk (the GUI's, the
    /// TUI's on `--resume`) gets the same path the live
    /// [`AgentEvent::Images`](crate::agent::AgentEvent::Images) carried,
    /// instead of re-deriving it. No provider ever sees this field, every
    /// provider translates `images` into its own shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<std::path::PathBuf>,
}

impl Image {
    /// An image whose base64 and media type are already known (a provider
    /// decoding its own wire format, a tool that knows what it encoded).
    pub fn new(b64: impl Into<String>, mime: impl Into<String>) -> Self {
        Self {
            b64: b64.into(),
            mime: mime.into(),
            path: None,
        }
    }

    /// This image, tagged with where the image store wrote it.
    pub fn at_path(mut self, path: std::path::PathBuf) -> Self {
        self.path = Some(path);
        self
    }

    /// Take in raw encoded image bytes: the media type is sniffed from the
    /// magic number and the bytes are base64-encoded. The natural constructor
    /// for a tool that has just produced or read an image file.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ImageError> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(ImageError::TooLarge { bytes: bytes.len() });
        }
        let mime = sniff_mime(bytes).ok_or(ImageError::UnknownFormat)?;
        use base64::Engine as _;
        Ok(Self::new(
            base64::engine::general_purpose::STANDARD.encode(bytes),
            mime,
        ))
    }

    /// Take in an image file from disk: a user attaching a screenshot, a
    /// pasted file path. The size cap is enforced against the file's metadata
    /// *before* any bytes are read, so an oversized file is refused without
    /// being pulled into memory, and the media type is sniffed from the bytes
    /// rather than guessed from the extension, a `.png` that is really a
    /// JPEG is tagged as what it is.
    ///
    /// The returned image is tagged with the path it came from, so a surface
    /// replaying the transcript can render the file it already has on disk.
    pub fn from_path(path: &std::path::Path) -> Result<Self, ImageError> {
        let unreadable = |source: std::io::Error| ImageError::Unreadable {
            path: path.display().to_string(),
            source,
        };
        let meta = std::fs::metadata(path).map_err(unreadable)?;
        if !meta.is_file() {
            return Err(unreadable(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a file",
            )));
        }
        if meta.len() > MAX_IMAGE_BYTES as u64 {
            return Err(ImageError::TooLarge {
                bytes: usize::try_from(meta.len()).unwrap_or(usize::MAX),
            });
        }
        let bytes = std::fs::read(path).map_err(unreadable)?;
        Ok(Self::from_bytes(&bytes)?.at_path(path.to_path_buf()))
    }

    /// Take in a `data:` URI (`data:image/png;base64,iVBOR...`), the shape
    /// OpenAI-compatible endpoints use for image content parts. `None` when
    /// the string is not a base64 `data:` URI of an image.
    pub fn from_data_uri(uri: &str) -> Result<Self, ImageError> {
        let rest = uri.strip_prefix("data:").ok_or(ImageError::UnknownFormat)?;
        let (mime, payload) = rest.split_once(',').ok_or(ImageError::UnknownFormat)?;
        let mime = mime
            .strip_suffix(";base64")
            .ok_or(ImageError::UnknownFormat)?;
        if !mime.starts_with("image/") {
            return Err(ImageError::UnknownFormat);
        }
        Self::from_base64(payload, mime)
    }

    /// Take in base64 that arrived with its media type stated separately
    /// (`b64_json` payloads). Validates the base64 and the size cap.
    pub fn from_base64(b64: &str, mime: &str) -> Result<Self, ImageError> {
        let image = Self::new(b64.trim(), mime);
        let bytes = image.decoded_len();
        if bytes > MAX_IMAGE_BYTES {
            return Err(ImageError::TooLarge { bytes });
        }
        // Decode once, up front: a provider must never hand a broken payload
        // to a surface that will try to write it to disk.
        image.decode()?;
        Ok(image)
    }

    /// The encoded file bytes.
    pub fn decode(&self) -> Result<Vec<u8>, base64::DecodeError> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode(self.b64.trim())
    }

    /// Size of the decoded image, derived from the base64 length, no decode,
    /// so the size cap can be checked without allocating the payload.
    pub fn decoded_len(&self) -> usize {
        let b64 = self.b64.trim();
        let padding = b64.bytes().rev().take_while(|&byte| byte == b'=').count();
        b64.len().saturating_sub(padding) * 3 / 4
    }

    /// `data:<mime>;base64,<b64>`, how OpenAI-compatible endpoints (and the
    /// GUI's `<img src>`) want an inline image.
    pub fn data_uri(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.b64)
    }

    /// File extension for this media type, for naming the image on disk.
    pub fn extension(&self) -> &'static str {
        match self.mime.as_str() {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            // PNG is both the common case and the safe default: an image whose
            // type we could not name is still written, just conservatively.
            _ => "png",
        }
    }
}

/// Media type of `bytes` from its magic number. Covers the formats every
/// vision model and image endpoint in use speaks; `None` for anything else,
/// which is refused rather than guessed at.
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    None
}

/// One block of a [`ChatMessage`]'s content.
///
/// History is a *list of blocks* rather than a string because both frontier
/// APIs are: a single assistant turn interleaves text, reasoning and any
/// number of `tool_use` blocks in an order the model chose, and flattening
/// that into a string plus a sidecar `Vec<ToolCall>` is exactly what made a
/// parallel tool-call batch unrepresentable.
///
/// Every variant wraps a payload *struct* instead of spelling its fields
/// inline. That is deliberate: a later field on one kind of block (a
/// `cache_control` breakpoint, a reasoning signature) is then one struct's
/// change rather than an edit to every `match` arm in the tree. A whole new
/// *variant* still has to break every match, which is what we want, so this
/// enum is deliberately not `#[non_exhaustive]` and matches over it must stay
/// exhaustive: no wildcard arm.
///
/// The serialized shape is the internally tagged `{"type": "...", ...}`
/// object both Anthropic and OpenAI already speak, which keeps session files
/// legible and each adapter's translation close to an identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Plain text: what the user typed, what the model wrote.
    Text(TextBlock),
    /// An image travelling in either direction: input for a vision model, or
    /// one the model produced.
    Image(Image),
    /// A tool invocation the model requested (assistant messages only).
    ToolUse(ToolCall),
    /// The answer to exactly one [`ContentBlock::ToolUse`], bound to it by id
    /// (`Role::Tool` messages only).
    ToolResult(ToolResultBlock),
    /// Model reasoning ("thinking"), kept in the shape the provider needs to
    /// see it replayed in.
    Thinking(ThinkingBlock),
}

/// A [`ContentBlock::Text`] payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    pub text: String,
    /// Set by prompt composition only; session data cannot designate project instructions.
    #[serde(skip)]
    pub(crate) is_project: bool,
}

/// A [`ContentBlock::ToolResult`] payload: one tool's answer, bound to the
/// call it answers by id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultBlock {
    /// Id of the [`ToolCall`] this answers, verbatim as the provider issued
    /// it. This is the *only* correlation there is: nothing keys off the tool
    /// name or off dispatch order.
    pub tool_use_id: String,
    /// Name of the tool that produced the result. No provider's `tool_result`
    /// shape carries one, so it never reaches the wire; it is kept because
    /// every Wizard surface labels the result card with it and because a
    /// session file has to stay readable on its own.
    pub name: String,
    /// The result text handed back to the model.
    pub content: String,
    /// Whether the call failed. `None` in records written before the flag
    /// existed; never sent to a provider, which reads the error from the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

/// A [`ContentBlock::Thinking`] payload.
///
/// Reasoning is not decoration on the frontier APIs: Anthropic accepts a
/// replayed thinking block only when its `signature` comes back untouched,
/// and both vendors have a redacted form whose payload is an opaque blob
/// rather than text. Both are representable here, so reasoning passthrough is
/// a matter of filling these fields in rather than of changing the type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThinkingBlock {
    /// The reasoning as text. Empty for a redacted block, whose payload lives
    /// in `data`.
    #[serde(default)]
    pub thinking: String,
    /// Provider signature over the block (Anthropic's `thinking.signature`),
    /// which has to be echoed back byte for byte for the block to be accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Opaque encrypted reasoning (Anthropic's `redacted_thinking.data`,
    /// OpenAI's `reasoning.encrypted_content`), carried verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

/// Flat token allowance for one image. Vision costs are model-specific and
/// this only feeds the status-bar meter, so a fixed number is enough.
pub(super) const IMAGE_TOKEN_ALLOWANCE: u64 = 1_000;

impl ContentBlock {
    /// A text block.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(TextBlock {
            text: text.into(),
            is_project: false,
        })
    }

    pub(crate) fn project_text(text: impl Into<String>) -> Self {
        Self::Text(TextBlock {
            text: text.into(),
            is_project: true,
        })
    }

    /// A tool-result block answering the call with id `tool_use_id`.
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self::ToolResult(ToolResultBlock {
            tool_use_id: tool_use_id.into(),
            name: name.into(),
            content: content.into(),
            is_error: None,
        })
    }

    /// A thinking block carrying reasoning text and, when the provider sent
    /// one, the signature that lets it be replayed.
    pub fn thinking(thinking: impl Into<String>, signature: Option<String>) -> Self {
        Self::Thinking(ThinkingBlock {
            thinking: thinking.into(),
            signature,
            data: None,
        })
    }

    /// The text this block contributes to [`ChatMessage::text`]: its own for a
    /// text block, the result body for a tool result (which is what every
    /// surface renders as a `tool`-role message's content). `None` for
    /// everything else, reasoning included, because it is not the answer.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(block) => Some(block.text.as_str()),
            Self::ToolResult(block) => Some(block.content.as_str()),
            Self::Image(_) | Self::ToolUse(_) | Self::Thinking(_) => None,
        }
    }

    /// Rough token cost of this block, for [`ChatMessage::estimated_tokens`].
    fn estimated_tokens(&self) -> u64 {
        match self {
            Self::Text(block) => estimate_tokens_from_chars(block.text.len()),
            Self::Image(_) => IMAGE_TOKEN_ALLOWANCE,
            // `arguments` is already a JSON value; its string form is roughly
            // what the wire payload costs.
            Self::ToolUse(call) => estimate_tokens_from_chars(
                call.function
                    .name
                    .len()
                    .saturating_add(call.function.arguments.to_string().len()),
            ),
            Self::ToolResult(block) => {
                estimate_tokens_from_chars(block.name.len().saturating_add(block.content.len()))
            }
            Self::Thinking(block) => estimate_tokens_from_chars(
                block
                    .thinking
                    .len()
                    .saturating_add(block.data.as_ref().map_or(0, String::len)),
            ),
        }
    }
}

/// In fast mode the first system message can carry three text blocks:
/// policy prefix, project instructions (at least this many bytes), policy suffix.
/// Providers that don't cache the middle block separately use `ChatMessage::text`.
pub(crate) const PROJECT_CACHE_MIN_BYTES: usize = 8 * 1024;

/// Opens the agent loop's note on how full the context is. This note and the
/// next are pushed before one model call and popped after it, and are never
/// written to the session file.
pub const CONTEXT_PRESSURE_HEADING: &str = "[context pressure]";

/// Opens the agent loop's note on the time left.
pub const TIME_BUDGET_HEADING: &str = "[time budget]";

/// Opens the user message a tool's images ride back on.
pub(crate) const TOOL_IMAGES_PREFIX: &str = "Image(s) returned by `";

/// A single chat message. Session files and in-memory history use this shape;
/// provider adapters translate it to each backend's wire format.
///
/// `content` is a [`ContentBlock`] list, not a string. The string
/// constructors ([`ChatMessage::user`] and friends) wrap their argument in a
/// single text block, so the overwhelmingly common text-only message is still
/// one call, and [`ChatMessage::text`] reads it back.
#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub role: Role,
    /// Everything this message says, in the order it was said.
    pub content: Vec<ContentBlock>,
}

impl ChatMessage {
    /// Rough token estimate for this message (`~4` chars per token, plus a
    /// flat allowance for each attached image). Used for the TUI context
    /// meter when the backend has not yet reported a real prompt size
    /// (fresh session, post-`/clear`, post-compaction).
    pub fn estimated_tokens(&self) -> u64 {
        self.content
            .iter()
            .map(ContentBlock::estimated_tokens)
            .fold(0u64, u64::saturating_add)
    }

    /// A message with `role` carrying exactly `content`. The general
    /// constructor: use it when the blocks are not just a line of text (a
    /// provider decoding a tool-call-only reply, a caller interleaving
    /// reasoning with text).
    pub fn new(role: Role, content: Vec<ContentBlock>) -> Self {
        Self { role, content }
    }

    /// A message carrying exactly one text block. Every string constructor
    /// funnels through here.
    fn text_message(role: Role, content: impl Into<String>) -> Self {
        Self::new(role, vec![ContentBlock::text(content)])
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::text_message(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::text_message(Role::User, content)
    }

    /// Whether this is something the model should listen to, and not the agent
    /// loop's note on the step or the images a tool returned.
    pub(crate) fn said_by_user(&self) -> bool {
        let text = self.text();
        self.role == Role::User
            && ![
                CONTEXT_PRESSURE_HEADING,
                TIME_BUDGET_HEADING,
                TOOL_IMAGES_PREFIX,
            ]
            .iter()
            .any(|heading| text.starts_with(heading))
    }

    /// User message carrying images alongside its text. This is how a tool's
    /// images reach the model: a `tool`-role message cannot carry image blocks
    /// on OpenAI, but a user message can on every provider, so the tool result
    /// carries the text and the images follow on a user message (see
    /// `turn.rs`). A non-vision model simply ignores them.
    pub fn user_with_images(content: impl Into<String>, images: Vec<Image>) -> Self {
        let mut message = Self::user(content);
        message
            .content
            .extend(images.into_iter().map(ContentBlock::Image));
        message
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::text_message(Role::Assistant, content)
    }

    /// An assistant turn as an agent loop assembles it: the reply text, then
    /// the images the model produced, then the tool calls it made.
    ///
    /// The text block is dropped when the reply said nothing *and* carried
    /// something else, so a tool-call-only turn does not gain a stray empty
    /// block that a provider would have to be taught to ignore.
    pub fn assistant_turn(
        text: impl Into<String>,
        images: Vec<Image>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        let text = text.into();
        let mut content = Vec::with_capacity(1 + images.len() + tool_calls.len());
        if !text.is_empty() || (images.is_empty() && tool_calls.is_empty()) {
            content.push(ContentBlock::text(text));
        }
        content.extend(images.into_iter().map(ContentBlock::Image));
        content.extend(tool_calls.into_iter().map(ContentBlock::ToolUse));
        Self::new(Role::Assistant, content)
    }

    /// Tool result message answering the [`ToolCall`] with id `tool_use_id`.
    /// A batch of parallel calls is answered by *one* message holding one
    /// block per call ([`ChatMessage::push_tool_result`]), which is what
    /// Anthropic requires and what every other API accepts.
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        tool_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: vec![ContentBlock::tool_result(tool_use_id, tool_name, content)],
        }
    }

    /// The message's text: every text block and tool-result body joined in
    /// order. The read-side counterpart of the string constructors, and what
    /// a surface renders when it wants "what this message said".
    ///
    /// Reasoning is deliberately not part of it: a thinking block is how the
    /// model got to the answer, not the answer.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for block in self.content.iter().filter_map(ContentBlock::as_text) {
            text.push_str(block);
        }
        text
    }

    /// Tool calls this message requests, in order. Empty for every role but
    /// assistant.
    pub fn tool_calls(&self) -> Vec<&ToolCall> {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse(call) => Some(call),
                ContentBlock::Text(_)
                | ContentBlock::Image(_)
                | ContentBlock::ToolResult(_)
                | ContentBlock::Thinking(_) => None,
            })
            .collect()
    }

    /// Append a tool call to this message's content.
    pub fn push_tool_call(&mut self, call: ToolCall) {
        self.content.push(ContentBlock::ToolUse(call));
    }

    /// Tool results this message carries, in order. A parallel batch's
    /// results all live on one message, so this is how many calls it answers.
    pub fn tool_results(&self) -> Vec<&ToolResultBlock> {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult(result) => Some(result),
                ContentBlock::Text(_)
                | ContentBlock::Image(_)
                | ContentBlock::ToolUse(_)
                | ContentBlock::Thinking(_) => None,
            })
            .collect()
    }

    /// Append another tool result to this message, so one `tool`-role message
    /// answers a whole parallel batch.
    pub fn push_tool_result(
        &mut self,
        tool_use_id: impl Into<String>,
        tool_name: impl Into<String>,
        content: impl Into<String>,
    ) {
        self.content
            .push(ContentBlock::tool_result(tool_use_id, tool_name, content));
    }

    /// Name of the tool that produced this message's *first* result, when it
    /// has one. Surfaces that label a single result row use it; anything
    /// handling a batch wants [`ChatMessage::tool_results`].
    pub fn tool_name(&self) -> Option<&str> {
        self.tool_results()
            .first()
            .map(|result| result.name.as_str())
    }

    /// Images attached to this message, in order. On a user message they are
    /// input for a vision model (a screenshot, or an image a tool just
    /// returned); on an assistant message they are what the model itself
    /// produced. Every provider translates them into its own shape
    /// (Ollama's sibling base64 array, OpenAI's `image_url` parts,
    /// Anthropic's base64 `image` blocks).
    pub fn images(&self) -> Vec<&Image> {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Image(image) => Some(image),
                ContentBlock::Text(_)
                | ContentBlock::ToolUse(_)
                | ContentBlock::ToolResult(_)
                | ContentBlock::Thinking(_) => None,
            })
            .collect()
    }

    /// Attach an image to this message.
    pub fn push_image(&mut self, image: Image) {
        self.content.push(ContentBlock::Image(image));
    }

    /// Take this message's images by value, leaving the rest of its content
    /// in place. How the agent loop accumulates a streamed reply's images.
    pub fn take_images(&mut self) -> Vec<Image> {
        let mut images = Vec::new();
        for block in std::mem::take(&mut self.content) {
            match block {
                ContentBlock::Image(image) => images.push(image),
                kept @ (ContentBlock::Text(_)
                | ContentBlock::ToolUse(_)
                | ContentBlock::ToolResult(_)
                | ContentBlock::Thinking(_)) => self.content.push(kept),
            }
        }
        images
    }

    /// Take this message's tool calls by value, leaving the rest of its
    /// content in place.
    pub fn take_tool_calls(&mut self) -> Vec<ToolCall> {
        let mut calls = Vec::new();
        for block in std::mem::take(&mut self.content) {
            match block {
                ContentBlock::ToolUse(call) => calls.push(call),
                kept @ (ContentBlock::Text(_)
                | ContentBlock::Image(_)
                | ContentBlock::ToolResult(_)
                | ContentBlock::Thinking(_)) => self.content.push(kept),
            }
        }
        calls
    }
}

/// `content` as it appears on the wire, in **either** format a session file
/// can hold: the block list, or the bare string of older session files.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum WireContent {
    Blocks(Vec<ContentBlock>),
    Text(String),
}

/// Deserialization shape for [`ChatMessage`], covering both formats.
///
/// Wizard wrote `content` as a bare string with `tool_calls`, `tool_name` and
/// `images` as sibling fields until v2. Those files are on users' disks and
/// must keep loading, so the legacy fields are read here and folded into the
/// block list in the order a v2 message would have carried them. Nothing
/// writes this shape.
///
/// A legacy tool call has no id (none was ever recorded) and neither has the
/// result answering it; both come out with an empty one, and
/// [`crate::agent::session::assign_legacy_tool_call_ids`] pairs them up once,
/// at load, where the whole message sequence is in view.
#[derive(Deserialize)]
pub(super) struct ChatMessageWire {
    role: Role,
    /// Absent or `null` is an empty message rather than an error: some
    /// OpenAI-compatible servers send `"content": null` on a tool-call-only
    /// delta.
    #[serde(default)]
    content: Option<WireContent>,
    #[serde(default)]
    tool_calls: Vec<ToolCall>,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    images: Vec<Image>,
}

impl<'de> Deserialize<'de> for ChatMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = ChatMessageWire::deserialize(deserializer)?;
        let text = match wire.content {
            Some(WireContent::Blocks(blocks)) => {
                // Already v2: the sibling fields cannot be present, so the
                // block list is the whole message.
                return Ok(ChatMessage {
                    role: wire.role,
                    content: blocks,
                });
            }
            Some(WireContent::Text(text)) => Some(text),
            // No `content` key at all (or an explicit `null`): the message
            // said nothing, so it gets no text block rather than an empty
            // one. Any sibling fields still fold in below.
            None => None,
        };
        let mut content = Vec::new();
        match (wire.role, wire.tool_name) {
            // A pre-v2 `tool` record: its text *is* the result body.
            (Role::Tool, name) => content.push(ContentBlock::tool_result(
                String::new(),
                name.unwrap_or_default(),
                text.unwrap_or_default(),
            )),
            // Every other role keeps an empty text block only when it has
            // nothing else to say, so an empty assistant turn that only made
            // tool calls does not gain a stray block.
            _ => {
                if let Some(text) = text
                    && (!text.is_empty() || (wire.images.is_empty() && wire.tool_calls.is_empty()))
                {
                    content.push(ContentBlock::text(text));
                }
            }
        }
        content.extend(wire.images.into_iter().map(ContentBlock::Image));
        content.extend(wire.tool_calls.into_iter().map(ContentBlock::ToolUse));
        Ok(ChatMessage {
            role: wire.role,
            content,
        })
    }
}

/// The text of an assistant message as it goes back on the wire, with any
/// images it produced named in it.
///
/// No chat API accepts image content *inside* an assistant turn, images are
/// user-role input everywhere, so a model's own generated images cannot be
/// replayed as they were produced. They are dropped from the request and named
/// in the text instead: the model still knows what it made (and the user still
/// sees the file, which the surfaces render from
/// [`AgentEvent::Images`](crate::agent::AgentEvent::Images)), and the request
/// stays valid rather than 400-ing on a block the API will not take.
pub(crate) fn assistant_content(message: &ChatMessage) -> String {
    let images = message.images();
    let text = message.text();
    if images.is_empty() {
        return text;
    }
    let kinds: Vec<&str> = images.iter().map(|image| image.mime.as_str()).collect();
    let note = format!(
        "[generated {} image(s) ({}) - delivered to the user]",
        images.len(),
        kinds.join(", ")
    );
    if text.is_empty() {
        note
    } else {
        format!("{text}\n\n{note}")
    }
}

/// Rough token estimate from a character count (`~4` chars per token). Used
/// only when a backend has not reported real usage; never for billing.
pub fn estimate_tokens_from_chars(chars: usize) -> u64 {
    (chars as u64).div_ceil(4)
}

/// Sum of [`ChatMessage::estimated_tokens`] over a history. The status bar
/// falls back to this after `/clear` or compaction, when the last real
/// prompt size is stale or unknown.
pub fn estimate_history_tokens(messages: &[ChatMessage]) -> u64 {
    messages.iter().map(ChatMessage::estimated_tokens).sum()
}

/// A tool invocation requested by the model.
/// Wire shape: `{ "id": ..., "function": { "name": ..., "arguments": {...} } }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// The provider's own id for this call (`toolu_…` on Anthropic, `call_…`
    /// on OpenAI), carried verbatim. It is the sole link between a call and
    /// the [`ContentBlock::ToolResult`] that answers it: without it, results
    /// could only be matched by tool name plus dispatch order, which is wrong
    /// the moment a model emits two calls to the same tool in one turn, and
    /// both Claude and GPT do that by default.
    ///
    /// Empty only in the window between decoding a provider that sent no id
    /// (Ollama's native endpoint) and [`ensure_tool_call_ids`] filling one
    /// in, and on calls read out of a pre-v2 session file.
    #[serde(default)]
    pub id: String,
    pub function: FunctionCall,
}

impl ToolCall {
    /// A call with a synthetic id, for the paths that invent one: a provider
    /// that sent no id, and the JSON-in-text fallback used when a model has
    /// no native tool calling.
    pub fn new(name: impl Into<String>, arguments: serde_json::Value) -> Self {
        Self {
            id: synthetic_tool_call_id(),
            function: FunctionCall {
                name: name.into(),
                arguments,
            },
        }
    }
}

/// Give every call in `calls` that arrived without an id one of ours.
///
/// Called by each adapter on the batch it decoded, so the invariant "a
/// [`ToolCall`] reaching the agent has an id" holds from the seam inward and
/// nothing downstream has to re-check it. Ollama's native endpoint is the
/// provider that needs it (its `tool_calls` have no ids at all); the others
/// use it only as a fallback for a server that omitted one.
pub fn ensure_tool_call_ids(calls: &mut [ToolCall]) {
    for call in calls.iter_mut().filter(|call| call.id.is_empty()) {
        call.id = synthetic_tool_call_id();
    }
}

/// An id for a tool call whose provider did not give it one.
///
/// The counter is seeded from the wall clock rather than from zero because
/// ids have to stay unique across *runs*: a resumed session brings the
/// previous process's synthetic ids back from disk, and a fresh counter would
/// hand the same `wz_1` to a different call in the same conversation.
pub fn synthetic_tool_call_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let seed = *SEED.get_or_init(|| {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64)
    });
    format!("wz_{seed:x}_{:x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The function half of a [`ToolCall`]. `arguments` is a JSON object
/// (already parsed, Ollama's native endpoint sends structured arguments,
/// not a string).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// A tool advertised to the model in the request's `tools` array.
/// Wire shape: `{ "type": "function", "function": { name, description, parameters } }`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionSpec,
}

impl ToolSpec {
    /// Build a `"function"`-typed spec. `parameters` must be a JSON Schema
    /// object describing the arguments.
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            kind: "function".to_string(),
            function: FunctionSpec {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

/// The function half of a [`ToolSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the tool's arguments.
    pub parameters: serde_json::Value,
}

/// Model sampling options forwarded as Ollama's `options` object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u32>,
    /// Reasoning effort (`"low"`/`"medium"`/`"high"`) for models that accept a
    /// `reasoning_effort` request field. Carried as a string so this module
    /// stays decoupled from [`crate::config::ReasoningEffort`]; the
    /// OpenAI-compatible client forwards it only for supporting models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

/// Request body for `POST /api/chat`.
#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<ChatOptions>,
}

/// One streamed JSON line from `POST /api/chat` (`stream: true`).
/// Text arrives as deltas in `message.content`; tool calls arrive complete
/// in `message.tool_calls`; the final chunk has `done == true`.
///
/// `Default` is a live chunk with nothing in it. Struct literals name the
/// fields that matter and take the rest from it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChatChunk {
    #[serde(default)]
    pub message: Option<ChatMessage>,
    /// Images the model produced in this chunk.
    ///
    /// **This is the seam for an image-generating endpoint.** A provider that
    /// receives image content while streaming (an `image_url` part, a
    /// `b64_json` payload — see `wire::decode_sse` for the working
    /// example) decodes it into an [`Image`] and emits it here, on the chunk
    /// it arrived in; the chunk may carry images, text, tool calls, or any
    /// combination. The agent loop accumulates them onto the assistant
    /// [`ChatMessage`], writes them to the session's image directory, and
    /// announces them to the surfaces as [`crate::agent::AgentEvent::Images`].
    /// Nothing else is required of the provider.
    #[serde(default)]
    pub images: Vec<Image>,
    /// True when `message.content` is model reasoning ("thinking") rather
    /// than answer text (Anthropic `thinking_delta`, xAI `reasoning_content`).
    /// The UI renders it dimmed; it is never fed back into history.
    #[serde(default)]
    pub thinking: bool,
    pub done: bool,
    #[serde(default)]
    pub done_reason: Option<String>,
    /// Output token count (final chunk only).
    #[serde(default)]
    pub eval_count: Option<u64>,
    /// Prompt token count (final chunk only).
    #[serde(default)]
    pub prompt_eval_count: Option<u64>,
    /// What the event opening a reply says its prompt cost. It counts only if
    /// the reply is cut off before the closing chunk's totals, so it is apart
    /// from them: whatever adds chunks up does not see it.
    #[serde(skip)]
    pub opening: Option<(u64, CacheTokens)>,
    /// How `prompt_eval_count` splits between the provider's prompt cache and
    /// fresh input (final chunk only). See [`CacheTokens`].
    #[serde(default)]
    pub cache: CacheTokens,
    /// Reasoning ("thinking") tokens the model generated, when the backend
    /// reports a count (final chunk only). A **subset** of `eval_count`, the
    /// way [`CacheTokens`] is a subset of `prompt_eval_count`: providers bill
    /// these at the output rate, so they are already in the total and must
    /// never be added to it. `None` means the backend reports no split, which
    /// is what Anthropic and every local backend do.
    #[serde(default)]
    pub reasoning_eval_count: Option<u64>,
    /// What the provider itself billed for the call, in ticks of 1e-10 USD
    /// (xAI's `usage.cost_in_usd_ticks`), when it reports a bill (final chunk
    /// only). Wins over any price Wizard would estimate from the counts.
    #[serde(default)]
    pub billed_ticks: Option<u64>,
    /// Something the provider wants the user told, such as a request its
    /// safeguards flagged. Not part of the reply.
    #[serde(default)]
    pub notice: Option<String>,
    /// The model that is answering in place of the one asked for, after a
    /// safeguard fallback (final chunk only).
    #[serde(default)]
    pub served_by: Option<String>,
    /// The model the backend says wrote the reply (final chunk only).
    #[serde(default)]
    pub model: Option<String>,
}

impl ChatChunk {
    /// A live `done: false` text chunk; `thinking` marks reasoning deltas.
    pub fn text(content: impl Into<String>, thinking: bool) -> Self {
        Self {
            message: Some(ChatMessage::assistant(content)),
            thinking,
            ..Self::default()
        }
    }
}

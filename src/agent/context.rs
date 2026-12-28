//! Context-window stewardship over a bare message history: how full the next
//! call's prompt is, and what to drop when it is too full.
//!
//! Nothing here knows about [`Agent`](super::Agent). That is the point. The
//! parent turn loop and [`subagent::spawn`](super::subagent::spawn) both run
//! for as long as the model keeps calling tools, and both therefore outgrow the
//! window the same way; until this module existed only the first of them could
//! do anything about it, so a long sub-run walked off the end of its context
//! and came back as a provider error. `/ultra` made that N sub-runs per turn.
//!
//! Two things are shared, and they are separate on purpose: [`pressure`]
//! *measures* and never mutates, because it is also what feeds the live signal
//! the model reads each step; [`compact`] cuts, and is the only thing that
//! does.
//!
//! # What differs between a conversation and a sub-loop
//!
//! One thing: where the kept tail is allowed to begin (see [`Anchor`]). Every
//! other rule, the low-water mark the tail is cut to, the rolling summary,
//! the fallback to truncation, is the same, because the constraint behind
//! them (a request the provider will still accept, carrying what the model
//! needs to keep working) is the same.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde_json::Value;

use crate::ext::hooks::toolmap::{self, ToolClass};
use crate::llm::provider::LlmProvider;
use crate::llm::{
    CONTEXT_PRESSURE_HEADING, CacheTokens, ChatMessage, ChatOptions, ChatRequest, ContentBlock,
    ProviderError, RetryAfter, Role, ToolCall, ToolResultBlock, error_is_context_overflow,
    retry_delay,
};

/// Most-recent messages a compaction pass keeps at the outside.
///
/// A ceiling, not the rule. [`Budget::low_water_tokens`] decides how much of
/// the tail survives, and it cuts deeper than this whenever ten messages are
/// too many tokens. This is also what a `/compact` over a half-empty window
/// folds away: under the low-water mark there is nothing the budget wants cut,
/// and the request is still to cut something.
pub(crate) const KEEP_RECENT: usize = 10;

/// Tool results kept in something like full, counted in results rather than in
/// messages: everything older collapses to [`digest_line`].
///
/// [`KEEP_RECENT`] is the reserve nothing touches at all, and it is a message
/// count, so a batch of five calls uses it up in one step. This is the second
/// band, and it is counted in results because that is the thing being kept:
/// twelve is a couple of dozen steps of ordinary work, far enough back that a
/// result the model has not referred to since is one it is not coming back to,
/// and near enough that the file it read four calls ago is still there whole.
pub(crate) const KEEP_WHOLE_RESULTS: usize = 12;

/// Bytes a tool result outside [`KEEP_WHOLE_RESULTS`] has to be carrying
/// before it is worth replacing with a [`digest_line`].
///
/// The digest is itself about 150 characters, so collapsing a 300-character
/// result would save nothing and lose what it said. Most `execute` results in
/// a real session are under this: a short command and a short answer, which
/// stay verbatim however far back they are.
const DIGEST_MIN_CHARS: usize = 500;

/// Characters one pass has to reclaim before it rewrites anything, at minimum.
///
/// Every rewrite mid-history throws away the provider's cached prefix from
/// that point on, so a pass that runs between compactions has to be worth that
/// much. Without a floor the newest result crossing the [`KEEP_RECENT`]
/// boundary would trigger a rewrite on every single step, paying a full
/// re-prefill of the tail to reclaim a few hundred characters. 16k characters
/// is about 4k tokens.
///
/// It is a floor and not the whole test, because what a rewrite costs is not
/// fixed: see [`RECLAIM_TAIL_DIVISOR`].
///
/// A compaction pass passes `0`: it was going to invalidate that prefix
/// anyway.
pub(crate) const MIN_RECLAIM_CHARS: usize = 16_384;

/// The second half of the same floor: a pass must reclaim at least this
/// fraction (one tenth) of the context its earliest rewrite invalidates.
///
/// A flat floor prices the rewrite wrong, and it prices it wrong in the
/// direction that costs money. What a rewrite costs is not the rewritten
/// message, it is *everything after it*: the cached prefix ends where the
/// first edit lands, so a pass that touches the oldest result in a 150k-token
/// history makes the next request re-prefill ~145k tokens at full price. On
/// grok-4.6 that is $1.50 per million above the cached rate, about 22 cents,
/// to reclaim the 4k tokens a 16k-character floor asks for, which then save
/// half a cent a step. Over a hundred steps to break even.
///
/// A tenth is the break-even for a turn with roughly thirty steps left in it
/// at xAI's ratio (a cache read is a quarter of fresh input, so reclaiming R
/// against a tail T pays off after 3T/R steps). It is deliberately a ratio and
/// not a token price: every provider with a prompt cache has the same shape,
/// only the constant differs, and the pass has no business knowing which
/// endpoint it is running against.
///
/// The effect is that the pass waits and then cuts more at once, instead of
/// nibbling. xAI's own advice is the blunt version of the same point: "never
/// modify earlier messages. Only append new ones."
const RECLAIM_TAIL_DIVISOR: usize = 10;

/// Heading of the note [`compact`] leaves in place of the span it summarized.
/// Public because it is the only handle anything downstream has on that note:
/// it is an ordinary message like any other, and
/// [`ultra::render_context`](super::ultra) has to be able to tell "everything
/// older than the tail, summarized" apart from an ordinary injected note when
/// it briefs a candidate.
pub const COMPACT_SUMMARY_HEADING: &str = "[Compacted progress summary]";

/// The summary block of a compaction note, or `None` when `message` is not
/// one. This is what a surface replaying a transcript shows: the rest of the
/// note repeats, for the model, messages the reader already has above it.
pub fn note_summary(message: &ChatMessage) -> Option<&str> {
    let first = message.content.first()?.as_text()?;
    first.starts_with(COMPACT_SUMMARY_HEADING).then_some(first)
}

/// Fraction of the provider's context window the last prompt may fill before
/// token-aware compaction kicks in.
const COMPACT_WINDOW_FRACTION: f64 = 0.8;

/// Fraction of the window a compaction pass cuts *down* to: the low-water
/// mark against [`COMPACT_WINDOW_FRACTION`]'s high-water trigger.
///
/// Half the trigger, and the gap between the two is the point. See
/// [`Budget::low_water_tokens`] for what happens without one.
const COMPACT_LOW_WATER_FRACTION: f64 = 0.4;

/// Bytes a superseded tool result has to be carrying before
/// [`evict_superseded_reads`] replaces it with a stub.
///
/// Rewriting a message mid-history invalidates the provider's cached prefix
/// from that point on, so an eviction has to save more than the re-write it
/// costs. A result smaller than this is not worth the cache entry, which is
/// also why eviction only ever runs inside a compaction pass, which was going
/// to invalidate that prefix anyway.
const STALE_RESULT_MIN_BYTES: usize = 500;

/// Characters one tool result outside the recent window may carry before
/// [`shrink_old_results`] cuts it down to a head/tail excerpt.
///
/// This is the number that makes a compaction pass cheap, or unnecessary. The
/// summarizer is billed for every character of the span it reads, and on a
/// working session that span is overwhelmingly tool output: a `cargo test`
/// run, a large source file read whole, a directory listing. What a model
/// comes back to in that output is the start (what was asked) and the end
/// (what it found, how it ended); the middle is the part nobody re-reads. So
/// the middle can go for free, before any model is asked to read it, and the
/// pass either summarizes a much smaller span or finds it has nothing left to
/// do.
///
/// 8192 is deliberately generous. A tool result already arrives capped at
/// [`MAX_OUTPUT_BYTES`](crate::tools) (30 KB), so this is roughly a quarter of
/// the worst case and several times what any surface renders of a result. A
/// result under it is one the model can still read end to end, which is the
/// property worth keeping: this is not a place to be clever about what matters,
/// because the cost of guessing wrong is context the model was relying on.
const PRUNE_RESULT_MAX_CHARS: usize = 8_192;

/// Left in place of the middle of a pruned tool result.
///
/// A fixed string rather than a formatted one, and that is what makes pruning
/// idempotent. [`prune_excerpt`] budgets the head and the tail against
/// this marker's length to land the excerpt on exactly
/// [`PRUNE_RESULT_MAX_CHARS`]; a marker whose length depended on how much it
/// elided would make that accounting circular, and an excerpt that came out a
/// few characters over the threshold would be re-pruned by the next pass, and
/// the one after that, each time losing a little more of a result the model
/// can no longer recover.
const PRUNE_OMISSION_MARKER: &str = "\n\n[... middle of this tool result elided \
     to reclaim context; run the tool again if you need the part that is \
     missing ...]\n\n";

/// Soft pressure band: the pressure line starts to show once fill crosses this
/// fraction of the known window (auto-compact still waits for
/// [`COMPACT_WINDOW_FRACTION`]).
pub(crate) const PRESSURE_ELEVATED_FRACTION: f64 = 0.5;

/// Fill below which the `compact` tool does nothing.
///
/// A pass rewrites messages mid-history, which throws away the provider's
/// cached prefix, so the next step pays full price for the whole prompt. Early
/// in a window that costs more than the room it frees: one real session called
/// the tool 46 times at 12 to 26% fill. 60% sits between the `elevated` band
/// (50%) and `high` (70%), so it is past the point where a prompt is a real
/// cost and still a margin short of the 80% auto-compact trigger, which is the
/// safety net.
pub(crate) const COMPACT_TOOL_MIN_FILL: f64 = 0.6;

/// Strong pressure band: the model is told to compact *before* more tool work.
const PRESSURE_HIGH_FRACTION: f64 = 0.7;

/// Times one summary call is tried again after a failure a retry can fix
/// (429, 5xx, a dropped connection), with the run's own backoff between tries.
///
/// Small on purpose. A summary that cannot be written is survivable, since the
/// pass falls back to a note saying what was dropped, and the run's next model
/// call is where an outage gets waited out.
const SUMMARY_RETRIES: u32 = 3;

/// Times a pass halves its chunks after the summarizer itself answered that
/// the prompt was too long. Two halvings cover a window a quarter the size of
/// the one the pass was told about.
const SUMMARY_SHRINKS: u32 = 2;

/// Opens each block of a note that repeats something the user said.
///
/// A note is one message of several text blocks: the summary, then one block
/// per kept user message, then the todo list. The next pass reads the kept
/// messages back off those blocks, so they are carried from note to note
/// without going through the model and without being parsed out of prose.
const REQUEST_TAG: &str = "\n\n[User message, word for word]\n";

/// The block that stands in for user messages a note had no room for.
const REQUESTS_LEFT_OUT: &str = "\n\n[Some earlier user messages are not repeated here, to save \
     context. They are in this session's transcript.]";

/// Opens the block that restates the todo list.
const TODO_TAG: &str = "\n\n[Todo list when this note was written]\n";

/// Characters of user messages a note always has room for, however small the
/// window: enough for a task and its constraints.
const MIN_REQUEST_CHARS: usize = 2_000;

/// Smallest head/tail excerpt a tool result is cut to when a provider has
/// refused the prompt and cutting whole messages was not enough.
const MIN_RESULT_CHARS: usize = 1_000;

/// How long a compaction summary's stream may produce nothing before it is
/// abandoned.
///
/// Shorter than the turn loop's equivalent
/// ([`turn::STREAM_IDLE_TIMEOUT`](super::turn)) because the stakes are the
/// other way round. Abandoning a real completion loses the model's work;
/// abandoning a summary costs a rolling pass and falls back to truncation,
/// which is a worse history but a live one. What must not happen is the third
/// option: a perpetual run parked forever inside a compaction that a proxy
/// stopped answering halfway through, which is silent, indefinite, and
/// indistinguishable from the run having stopped.
const SUMMARY_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// How full the next model call's prompt is, for the live pressure signal and
/// the `compact` tool's reply. Built from the last reported prompt size (or a
/// char/4 estimate) plus the provider's known context window when available.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextPressure {
    /// Tokens that will load into the next model call.
    pub tokens: u64,
    /// Provider context window in tokens, when known.
    pub window: Option<u32>,
    /// `tokens / window` when the window is known; otherwise a byte-threshold
    /// proxy so headless runs without a reported window still get a signal.
    pub fill: f64,
    pub level: PressureLevel,
}

/// Coarse pressure band shown to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureLevel {
    /// Comfortable headroom.
    Ok,
    /// Crossing ~50% of the window (or half the byte threshold), nothing to do
    /// yet: the `compact` tool stays idle below [`COMPACT_TOOL_MIN_FILL`].
    Elevated,
    /// Crossing ~70%, compact before more tool work.
    High,
    /// At or past the auto-compact trigger (~80% / byte threshold).
    Critical,
}

impl PressureLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            PressureLevel::Ok => "ok",
            PressureLevel::Elevated => "elevated",
            PressureLevel::High => "high",
            PressureLevel::Critical => "critical",
        }
    }
}

impl ContextPressure {
    /// Whether the `compact` tool should leave the history alone: fill is under
    /// [`COMPACT_TOOL_MIN_FILL`].
    pub fn below_compact_floor(&self) -> bool {
        self.fill < COMPACT_TOOL_MIN_FILL
    }

    /// One-line note the model sees each step (ephemeral, not persisted).
    pub fn signal_line(&self) -> String {
        let tokens = crate::llm::usage::format_tokens(self.tokens);
        let window = match self.window {
            Some(w) => crate::llm::usage::format_tokens(u64::from(w)),
            None => "unknown window".to_string(),
        };
        let pct = (self.fill * 100.0).round() as i32;
        let advice = match self.level {
            PressureLevel::Ok => "headroom ok",
            PressureLevel::Elevated => "no action needed",
            PressureLevel::High => "call compact before more tool work",
            PressureLevel::Critical => "auto-compact imminent — call compact now",
        };
        format!(
            "{CONTEXT_PRESSURE_HEADING} {} · {tokens} / {window} ({pct}%) — {advice}",
            self.level.as_str()
        )
    }
}

/// The four numbers a pressure reading is derived from, gathered by whoever
/// owns the history. Taken as a struct rather than four arguments because
/// three of them are token counts and transposing two of those is a bug that
/// still compiles.
#[derive(Debug, Clone, Copy)]
pub struct Measured {
    /// Tokens that will load into the next call: the backend's last reported
    /// prompt size when it has one, otherwise a char/4 estimate.
    pub tokens: u64,
    /// The provider's context window for this model, when it is known.
    pub window: Option<u32>,
    /// Serialized size of the history, the fallback measure when it is not.
    pub bytes: usize,
    /// Byte ceiling that fallback is judged against.
    pub byte_threshold: usize,
    /// The last prompt size the backend actually *reported*, as opposed to
    /// [`Self::tokens`], which may be an estimate.
    pub last_prompt: Option<u64>,
}

/// The window a run manages itself against: the provider's, capped by
/// `max_tokens` (`0` means no cap).
///
/// Both [`pressure`] and [`Budget`] measure against a *fraction* of the
/// window, which is the right shape for a 32k local model and the wrong one
/// for grok-4.6, where 80% of 500k is 400k tokens and the trigger simply never
/// arrives: over 89 benchmark trials no run ever compacted, and the biggest
/// per-call prompt was 105k. A prompt that large costs real prefill on every
/// step and is where long-context answers start coming back garbled, so the
/// cap is what makes the fraction mean something again. 150k caps the default
/// trigger at 120k tokens: under every window Wizard is pointed at often
/// enough to matter (128k on GPT-class models, 200k on Claude) the fraction
/// still binds, and above that this does.
pub fn effective_window(window: Option<u32>, max_tokens: u32) -> Option<u32> {
    match window {
        Some(window) if max_tokens > 0 => Some(window.min(max_tokens)),
        other => other,
    }
}

/// Live fill of the next model call against the provider window (or a
/// byte-threshold proxy when the window is unknown). Powers the per-step
/// pressure signal and the `compact` tool's reply.
///
/// Soft bands (`elevated` / `high`) may use a char/4 estimate when the backend
/// has not reported a prompt size yet. The `critical` band, which drives
/// auto-compaction, needs a *reported* last prompt over 80% of a known
/// window; the byte threshold is only the fallback gate when the window is
/// unknown. A known window makes tokens the authoritative measure, the byte
/// proxy (48 KB default, sized for small local models) would otherwise scream
/// "critical" at a few percent of a large window. Estimates never trip
/// auto-compact on their own (they would fire on the system prompt alone and
/// steal the first completion of a short turn).
pub fn pressure(measured: Measured) -> ContextPressure {
    let Measured {
        tokens,
        window,
        bytes,
        byte_threshold,
        last_prompt,
    } = measured;
    let threshold = byte_threshold.max(1);

    let fill = match window {
        Some(w) if w > 0 => tokens as f64 / f64::from(w),
        _ => bytes as f64 / threshold as f64,
    };

    let auto_critical = match window {
        Some(w) if w > 0 => match last_prompt {
            Some(prompt) => prompt as f64 > f64::from(w) * COMPACT_WINDOW_FRACTION,
            None => false,
        },
        _ => bytes > threshold,
    };

    let level = if auto_critical {
        PressureLevel::Critical
    } else if fill >= PRESSURE_HIGH_FRACTION {
        PressureLevel::High
    } else if fill >= PRESSURE_ELEVATED_FRACTION {
        PressureLevel::Elevated
    } else {
        PressureLevel::Ok
    };
    ContextPressure {
        tokens,
        window,
        fill,
        level,
    }
}

/// [`pressure`] for `history`, from what its owner knows: the last prompt size
/// the backend reported (`None` after a compaction, a resume or a `/clear`),
/// the window, and the byte ceiling that stands in for one.
///
/// A reported size is the size of the *previous* request. The reply to it and
/// every tool result since are in the next request and in no report, so they
/// are added at the estimate. Without them a step that added 29k tokens read
/// 100k against a 102k trigger and sent 130k into a 128k window.
///
/// The byte measure leaves the system prompt out. No pass can cut it, and on
/// the default profile it is larger than the default ceiling on its own, so
/// counting it would make every step of a run with an unknown window read
/// critical before and after every pass.
pub fn measure(
    history: &[ChatMessage],
    reported: Option<u64>,
    window: Option<u32>,
    byte_threshold: usize,
) -> ContextPressure {
    let last_prompt = reported.map(|prompt| {
        let since = history
            .iter()
            .rposition(|message| message.role == Role::Assistant)
            .unwrap_or(history.len());
        prompt.saturating_add(crate::llm::estimate_history_tokens(&history[since..]))
    });
    pressure(Measured {
        tokens: last_prompt.unwrap_or_else(|| crate::llm::estimate_history_tokens(history)),
        window,
        bytes: history
            .iter()
            .skip(1)
            .map(|message| message.text().len())
            .sum(),
        byte_threshold,
        last_prompt,
    })
}

/// The size a compaction pass cuts *to*, gathered by whoever owns the
/// history.
///
/// The same two numbers [`Measured`] judges pressure against, and they have to
/// be: a pass that cut to a ceiling unrelated to the one that triggered it is
/// how a run ends up compacting every other step.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// The provider's context window for this model, when it is known.
    pub window: Option<u32>,
    /// Byte ceiling the fallback measure is judged against when it is not.
    pub byte_threshold: usize,
}

impl Budget {
    /// Tokens the kept tail may carry: the low-water mark a pass cuts to.
    ///
    /// This exists because [`KEEP_RECENT`] is a *count*, and a count is not a
    /// size. Ten messages are 2 KB of conversation or 300 KB of tool results,
    /// so a pass that kept ten of them could finish with the history still
    /// over the [`COMPACT_WINDOW_FRACTION`] trigger, which fires compaction
    /// again on the very next step, and the step after that. One real session
    /// took 302 passes in 63 minutes that way; each one is an LLM call, and
    /// each one also rewrites the middle of the history and so throws away the
    /// provider's cached prefix.
    ///
    /// Cutting to 40% of a window that triggers at 80% makes the hysteresis
    /// structural rather than incidental: the conversation has to grow back
    /// through half the window before it can ask to be compacted again.
    fn low_water_tokens(self) -> u64 {
        match self.window {
            Some(window) if window > 0 => (f64::from(window) * COMPACT_LOW_WATER_FRACTION) as u64,
            // No window named, so the trigger is the byte ceiling itself
            // rather than a fraction of one. Same ratio off that instead,
            // converted at the char/4 estimate the rest of this module uses.
            _ => {
                let ratio = COMPACT_LOW_WATER_FRACTION / COMPACT_WINDOW_FRACTION;
                crate::llm::estimate_tokens_from_chars(
                    (self.byte_threshold as f64 * ratio) as usize,
                )
            }
        }
    }

    /// Characters of transcript one summary call is given.
    ///
    /// Half the window at four characters a token, so the span a pass cuts
    /// (about 40% of the window) is normally one call. A small flat size would
    /// split a pass over a few large messages into many calls in series, each
    /// rewriting the summary of the one before. With no window named it is the
    /// byte ceiling, the only size there is.
    fn summary_chunk_chars(self) -> usize {
        match self.window {
            Some(window) if window > 0 => window as usize * 2,
            _ => self.byte_threshold,
        }
    }
}

/// What a compaction pass did, reported back so callers (auto-compaction
/// notices and the `/compact` command) can describe the outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactOutcome {
    /// Too little history between the system prompt and the recent tail.
    Nothing,
    /// Summarized `count` middle messages into one progress note.
    Summarized(usize),
    /// No summarization call was made, but `count` tool results were cut down
    /// mechanically on the way: results a later edit had superseded, replaced
    /// with stubs ([`evict_superseded_reads`]), and oversized results outside
    /// the recent window, cut to a head/tail excerpt ([`shrink_old_results`]).
    ///
    /// One variant for both because both are the same event from every
    /// caller's side: the context shrank, it is worth a notice and not an
    /// error, and the pass cost nothing. A pass that reports this either found
    /// nothing left worth summarizing or found the mechanical passes had
    /// already brought the history under the mark a summary would have cut to,
    /// which is the outcome worth having, because the reclaimed context is
    /// free.
    Evicted(usize),
    /// The summary LLM failed, so `count` middle messages were dropped. The
    /// note that replaced them says so.
    Truncated { count: usize, error: String },
    /// [`Pass::cancel`] fired. The history is as it was before the pass.
    Cancelled,
}

impl CompactOutcome {
    /// One-line notice describing what the pass did, shared by the
    /// auto-compaction events and the `/compact` command.
    pub fn describe(&self) -> String {
        fn messages(count: usize) -> String {
            if count == 1 {
                "1 message".to_string()
            } else {
                format!("{count} messages")
            }
        }
        match self {
            CompactOutcome::Nothing => "nothing to compact yet".to_string(),
            CompactOutcome::Cancelled => "compaction cancelled".to_string(),
            CompactOutcome::Summarized(count) => {
                format!("compacted {} into a summary", messages(*count))
            }
            CompactOutcome::Evicted(count) => {
                let results = if *count == 1 {
                    "1 oversized or stale tool result".to_string()
                } else {
                    format!("{count} oversized or stale tool results")
                };
                format!("elided {results}; no summarization call needed")
            }
            CompactOutcome::Truncated { count, error } => format!(
                "compacted {} by truncation (summary failed: {error})",
                messages(*count)
            ),
        }
    }
}

/// Where the kept tail is allowed to begin, which is the one rule a
/// conversation and a sub-loop do not share.
///
/// Both anchors exist to keep the *shrunken* request legal. A tool result
/// separated from the assistant message that asked for it is rejected by every
/// provider, and Anthropic additionally takes the system prompt as a top-level
/// field, so its adapter hoists every `Role::System` message out of the
/// history, which means the first message left standing has to be one the API
/// accepts as an opener. [`compact`] picks the note's role from whatever the
/// tail now starts with, so a tail that begins on an assistant turn still
/// opens with a user message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// The tail begins at a user or assistant message.
    ///
    /// Anchoring on a user message alone is not enough: mid-turn the only
    /// user message is the prompt at the start of the history, so the walk
    /// back from the token cut would land on it, summarize one note and leave
    /// the fat tool tail (and the pressure) untouched. Stopping on an
    /// assistant turn keeps the tool-call group whole and cuts to the budget.
    Conversation,
    /// The tail begins at the nearest message that is not a tool result.
    ///
    /// A sub-loop's history has exactly *one* user message, the task at index
    /// 1, so even the conversation rule above would sometimes rather start
    /// there. Allowing a system note as well lets a sub-run that already
    /// compacted keep that note as the opener instead of walking onto the
    /// task and finding nothing to cut.
    SubLoop,
}

impl Anchor {
    /// Whether the kept tail may start at `message`.
    fn may_begin_tail(self, message: &ChatMessage) -> bool {
        // It says the message before it is unfinished, so the two stay together.
        if message.role == Role::User && message.text() == super::session::INTERRUPTED_REPLY {
            return false;
        }
        match self {
            // Not a tool result: that would orphan it from the assistant
            // message that asked for it. System notes are skipped so a
            // previous progress note is folded into the next summary
            // rather than becoming the tail opener.
            Anchor::Conversation => message.role == Role::User || message.role == Role::Assistant,
            Anchor::SubLoop => message.role != Role::Tool,
        }
    }
}

/// What the summarization calls of one compaction pass were billed for.
///
/// A pass is one model call per chunk of span ([`Budget::summary_chunk_chars`]).
/// [`summarize_once`] holds a provider, not an [`Agent`](super::Agent), so it
/// cannot record tokens in a counter or in `~/.wizard/usage.jsonl`. The pass
/// hands its bill back and the caller, which has the tracker and the log,
/// records it. On a run that compacts every few steps this is the number a
/// user checks to find out why compaction is expensive.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CompactUsage {
    pub prompt: u64,
    pub completion: u64,
    /// Prompt tokens served from the provider's cache, a *subset* of
    /// [`Self::prompt`] (see [`CacheTokens`]).
    pub cache_read: u64,
    /// Prompt tokens written into the provider's cache, also a subset.
    pub cache_write: u64,
    /// The part of `cache_write` kept for an hour.
    pub cache_write_1h: u64,
    /// Completion tokens the summarizer spent reasoning, a subset of
    /// [`Self::completion`].
    pub reasoning: u64,
    /// What the provider billed for the calls that reported a bill.
    billed: u64,
    /// Calls that reported counts but no bill. Any at all and `billed` is not
    /// the whole pass.
    unbilled_calls: u32,
    /// Whether fast mode served any of the pass, which is billed as such.
    pub fast: bool,
}

impl CompactUsage {
    /// The cache split, as a chunk carries it.
    pub fn cache(&self) -> CacheTokens {
        CacheTokens {
            read: self.cache_read,
            write: self.cache_write,
            write_1h: self.cache_write_1h,
        }
    }

    /// The counts in the shape a turn's are kept and reported in.
    pub fn tokens(&self) -> crate::llm::usage::TurnTokens {
        crate::llm::usage::TurnTokens {
            prompt: self.prompt,
            completion: self.completion,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            cache_write_1h: self.cache_write_1h,
            reasoning: self.reasoning,
        }
    }

    /// Whether any backend reported anything at all.
    pub fn reported(&self) -> bool {
        self.prompt > 0 || self.completion > 0
    }

    /// The provider's bill for the whole pass, when every call reported one.
    pub fn billed_ticks(&self) -> Option<u64> {
        (self.reported() && self.unbilled_calls == 0).then_some(self.billed)
    }

    /// Fold in one model call's final chunk.
    fn add(
        &mut self,
        prompt: Option<u64>,
        completion: Option<u64>,
        cache: CacheTokens,
        reasoning: Option<u64>,
        billed_ticks: Option<u64>,
    ) {
        match billed_ticks {
            Some(ticks) => self.billed = self.billed.saturating_add(ticks),
            None if prompt.is_some() || completion.is_some() => self.unbilled_calls += 1,
            None => {}
        }
        self.prompt = self.prompt.saturating_add(prompt.unwrap_or(0));
        self.completion = self.completion.saturating_add(completion.unwrap_or(0));
        self.cache_read = self.cache_read.saturating_add(cache.read);
        self.cache_write = self.cache_write.saturating_add(cache.write);
        self.cache_write_1h = self.cache_write_1h.saturating_add(cache.write_1h);
        self.reasoning = self.reasoning.saturating_add(reasoning.unwrap_or(0));
    }
}

/// A completed compaction pass: what it did, the note it wrote, and what it
/// cost.
#[derive(Debug, Clone)]
pub struct Compacted {
    pub outcome: CompactOutcome,
    /// The note that replaced the span, for a caller that persists one. `None`
    /// when no message was cut.
    pub note: Option<ChatMessage>,
    /// Tokens the pass spent summarizing. Non-zero even on the truncation
    /// path: a summary that failed halfway still billed for what it read.
    pub usage: CompactUsage,
}

impl Compacted {
    /// A pass that was interrupted. `usage` is what it was billed up to then.
    fn cancelled(usage: CompactUsage) -> Self {
        Self {
            outcome: CompactOutcome::Cancelled,
            note: None,
            usage,
        }
    }

    /// A pass that summarized nothing, having cut `elided` tool results down
    /// mechanically on the way (usually zero). See
    /// [`CompactOutcome::Evicted`].
    fn no_summary(elided: usize) -> Self {
        Self {
            outcome: if elided == 0 {
                CompactOutcome::Nothing
            } else {
                CompactOutcome::Evicted(elided)
            },
            note: None,
            usage: CompactUsage::default(),
        }
    }
}

/// Everything one pass needs from whoever owns the history.
pub struct Pass<'a> {
    /// Where the kept tail may begin.
    pub anchor: Anchor,
    pub budget: Budget,
    pub client: &'a Arc<dyn LlmProvider>,
    pub model: &'a str,
    /// `retry_base_secs` and `retry_max_secs`: the wait between tries of a
    /// summary call that failed in a way a retry can fix.
    pub backoff: (u64, u64),
    /// A user message the system prompt already holds word for word (a
    /// continuous run's pinned mission), which the note does not repeat.
    pub pinned: Option<&'a str>,
    /// The owner's todo list as it stands, rendered, when it has one. The
    /// note restates it, because the calls that wrote it are in the span.
    pub todos: Option<String>,
    /// Estimated size of the prompt the provider just refused as too long.
    /// The pass then aims for half of it, and cuts tool results in the recent
    /// tail if cutting whole messages does not get there.
    pub refused: Option<u64>,
    /// The run's interrupt. It ends a summary call in flight.
    pub cancel: Option<&'a super::CancelHandle>,
    /// `report(done, total)` fires before the first summary call and after
    /// each one, so a bar can fill without inventing a percent.
    pub report: &'a (dyn Fn(u32, u32) + Sync),
}

impl Pass<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(super::CancelHandle::is_cancelled)
    }

    /// Tokens the kept tail may carry. `fixed` is what no pass can cut (the
    /// system prompt), which a refused prompt's half has to leave room for.
    fn low_water(&self, fixed: u64) -> u64 {
        let normal = self.budget.low_water_tokens();
        match self.refused {
            Some(refused) => normal.min((refused / 2).saturating_sub(fixed)),
            None => normal,
        }
    }
}

/// Cut `history` down to `pass.budget`'s low-water mark: everything between
/// the system prompt and the kept tail becomes one note, unconditionally.
/// Callers decide *when* by consulting [`pressure`]; this decides *what*.
///
/// The tail is the newest messages that fit [`Budget::low_water_tokens`], and
/// never more than [`KEEP_RECENT`] of them, so a pass that runs because the
/// window is full leaves the window half empty and the next step has no reason
/// to run another one.
///
/// # What the note keeps
///
/// The summary is the model's and can leave anything out, so three things do
/// not depend on it. What the user said is repeated word for word, within a
/// size limit, with a mark where something was cut or left out. The todo list
/// is restated from the owner's copy. And when the summary call fails, the
/// span still goes (history that cannot be summarized is still history that
/// has to fit) but the note says how many messages were dropped and why.
///
/// The note's role follows the message the tail now starts with: a system note
/// when that is a user message (the conversation case, where the note is
/// context *about* the transcript), and a user message when it is not, because
/// then the note is the only thing left that can open the request, see
/// [`Anchor`].
///
/// # The free passes run first
///
/// [`evict_superseded_reads`] and [`shrink_old_results`] both reclaim context
/// with no model call at all, so both run before the boundary is chosen. That
/// ordering is worth two things. The span the summarizer reads is smaller, so
/// the call it is billed for is cheaper; and when the two of them alone bring
/// the history to the low-water mark this pass was aiming for, there is
/// nothing left for a summary to reclaim and the call is skipped outright.
pub async fn compact(history: &mut Vec<ChatMessage>, pass: Pass<'_>) -> Compacted {
    let _timed = crate::platform::logging::timing::scope(
        crate::platform::logging::timing::Kind::Compaction,
        "",
    );
    if pass.cancelled() {
        return Compacted::cancelled(CompactUsage::default());
    }
    // Kept so a cancel can undo everything below, the free passes included.
    let before = pass.cancel.map(|_| history.clone());
    // First, for free: results the transcript itself proves are out of date.
    // Done before the boundary is chosen so the tail is measured at the size
    // it will actually be sent at, and so the summarizer is not paid to read
    // a file's old contents.
    let evicted = evict_superseded_reads(history);
    // Then, still for free: the middles of tool results too large to be worth
    // carrying whole.
    let pruned = shrink_old_results(history, KEEP_WHOLE_RESULTS, 0);
    let low_water = pass.low_water(history.first().map_or(0, ChatMessage::estimated_tokens));

    // The payoff. Pruning is gated on a per-result size and knows nothing
    // about the window, so it is perfectly capable of reclaiming more than
    // this pass needed; when it has, the summarization call would be spent
    // cutting a history that already fits. Gated on `pruned` rather than on
    // the mechanical passes generally, because eviction has always run ahead
    // of an unconditional cut and a forced `/compact` still means "cut
    // something".
    if pruned > 0 && crate::llm::estimate_history_tokens(history) <= low_water {
        return Compacted::no_summary(evicted + pruned);
    }

    let folded = match cut_boundary(history, pass.anchor, low_water) {
        Some(end) => Some(fold(history, end, low_water, &pass).await),
        None => None,
    };
    // A refused prompt has to come back smaller, and a tail that is one batch
    // of large results is not something cutting whole messages can shrink.
    let capped = if pass.refused.is_some() {
        cap_results(history, low_water)
    } else {
        0
    };
    let compacted = folded.unwrap_or_else(|| Compacted::no_summary(evicted + pruned + capped));
    if pass.cancelled()
        && let Some(before) = before
    {
        *history = before;
        return Compacted::cancelled(compacted.usage);
    }
    compacted
}

/// Replace `history[1..end]` with one note: the summary (or a line saying it
/// could not be written), then what [`carried`] keeps.
async fn fold(
    history: &mut Vec<ChatMessage>,
    end: usize,
    low_water: u64,
    pass: &Pass<'_>,
) -> Compacted {
    const START: usize = 1;
    let span = &history[START..end];
    let count = span.len();
    let mut usage = CompactUsage::default();
    let (head, outcome) = match summarize_span(span, pass, &mut usage).await {
        Ok(summary) => (summary, CompactOutcome::Summarized(count)),
        Err(err) => {
            let error = format!("{err:#}");
            let reason: String = error
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(160)
                .collect();
            let dropped = if count == 1 {
                "1 earlier message was dropped".to_string()
            } else {
                format!("{count} earlier messages were dropped")
            };
            (
                format!(
                    "[No summary could be written ({reason}). {dropped} from this context; \
                     they are in this session's transcript.]"
                ),
                CompactOutcome::Truncated { count, error },
            )
        }
    };
    let mut blocks = vec![ContentBlock::text(format!(
        "{COMPACT_SUMMARY_HEADING}\n{head}"
    ))];
    // A quarter of the low-water mark, in characters.
    let request_chars = (low_water as usize).max(MIN_REQUEST_CHARS);
    blocks.extend(carried(
        span,
        pass.pinned,
        request_chars,
        pass.todos.as_deref(),
    ));
    let role = if history[end].role == Role::User {
        Role::System
    } else {
        Role::User
    };
    let note = ChatMessage::new(role, blocks);
    history.splice(START..end, std::iter::once(note.clone()));
    Compacted {
        outcome,
        note: Some(note),
        usage,
    }
}

/// The blocks a note carries after its summary: what the user said in `span`,
/// word for word within `budget` characters, and the todo list.
///
/// The user's messages are the ones with the user role that the loop did not
/// write itself ([`turn::is_loop_text`](super::turn::is_loop_text): nudges, and
/// tool output under the JSON tool protocol), plus the ones an earlier note in
/// the span was already carrying. `pinned` (the mission a continuous run keeps
/// in its system prompt) is skipped, and so is a repeat.
///
/// The first is the task and always stays. After it the newest that fit stay,
/// and [`REQUESTS_LEFT_OUT`] marks the gap when some do not. No single message
/// gets more than half the budget: a pasted log is cut to its head and tail
/// with a line saying how long it was.
///
/// `todos` is the owner's list when it has one. A resumed session starts with
/// an empty list, so the list an earlier note carried stands in until the
/// model writes a new one.
fn carried(
    span: &[ChatMessage],
    pinned: Option<&str>,
    budget: usize,
    todos: Option<&str>,
) -> Vec<ContentBlock> {
    let mut requests: Vec<String> = Vec::new();
    let mut left_out = false;
    let mut carried_todos = None;
    let mut add = |text: &str| {
        let repeat = requests.iter().any(|kept| kept == text);
        if !text.trim().is_empty() && !repeat && pinned != Some(text) {
            requests.push(text.to_string());
        }
    };
    for message in span {
        if message.text().starts_with(COMPACT_SUMMARY_HEADING) {
            for block in message.content.iter().filter_map(ContentBlock::as_text) {
                if let Some(request) = block.strip_prefix(REQUEST_TAG) {
                    add(request);
                } else if block == REQUESTS_LEFT_OUT {
                    left_out = true;
                } else if let Some(list) = block.strip_prefix(TODO_TAG) {
                    carried_todos = Some(list.to_string());
                }
            }
        } else if message.role == Role::User {
            let mut text = message.text();
            if !super::turn::is_loop_text(&text) {
                let images = message.images().len();
                if images > 0 {
                    text.push_str(&format!("\n[{images} attached image(s) not repeated here]"));
                }
                add(&text);
            }
        }
    }

    let cap = budget / 2;
    let requests: Vec<String> = requests
        .into_iter()
        .map(|request| {
            let marker = format!(
                "\n\n[... cut to save context. This message was {} characters long; all of \
                 it is in this session's transcript ...]\n\n",
                request.chars().count()
            );
            excerpt(&request, cap, &marker).unwrap_or(request)
        })
        .collect();
    // The first always stays. After it, count how many of the newest fit.
    let sizes: Vec<usize> = requests.iter().map(|r| r.chars().count()).collect();
    let mut used = sizes.first().copied().unwrap_or(0);
    let mut newest = 0;
    for size in sizes.iter().skip(1).rev() {
        used += size;
        if used > budget {
            left_out = true;
            break;
        }
        newest += 1;
    }
    let newest_from = requests.len() - newest;

    let mut blocks = Vec::new();
    for (index, request) in requests.into_iter().enumerate() {
        if index == 0 || index >= newest_from {
            blocks.push(ContentBlock::text(format!("{REQUEST_TAG}{request}")));
        }
        if index == 0 && left_out {
            blocks.push(ContentBlock::text(REQUESTS_LEFT_OUT));
        }
    }
    if let Some(list) = todos.map(str::to_string).or(carried_todos) {
        blocks.push(ContentBlock::text(format!("{TODO_TAG}{list}")));
    }
    blocks
}

/// Cut the tool results after the system prompt to head/tail excerpts until
/// they fit `low_water`, and report how many were cut. Only for a pass that
/// answers a refused prompt: these are the newest results, which every other
/// pass leaves whole.
fn cap_results(history: &mut [ChatMessage], low_water: u64) -> usize {
    let Some(rest) = history.get_mut(1..) else {
        return 0;
    };
    if crate::llm::estimate_history_tokens(rest) <= low_water {
        return 0;
    }
    let results: usize = rest.iter().map(|m| m.tool_results().len()).sum();
    let cap = ((low_water as usize).saturating_mul(4) / results.max(1)).max(MIN_RESULT_CHARS);
    let mut capped = 0;
    for message in rest {
        for block in &mut message.content {
            if let ContentBlock::ToolResult(result) = block
                && let Some(short) = excerpt(&result.content, cap, PRUNE_OMISSION_MARKER)
            {
                result.content = short;
                capped += 1;
            }
        }
    }
    capped
}

/// Exclusive end of the span [`compact`] replaces, or `None` when there is
/// nothing worth cutting. The span always starts at index 1, right after the
/// system prompt.
///
/// Two boundaries, and the cut goes to whichever is further:
///
/// * the token one, which keeps the newest messages that fit `low_water` and
///   is the binding constraint whenever the history is actually large, because
///   that is when a tail of ten messages stops being a small tail;
/// * the [`KEEP_RECENT`] one, which is what a forced `/compact` over a
///   half-empty window still folds away.
///
/// Then the [`Anchor`] rule moves it back to somewhere the tail is allowed to
/// begin, which is what keeps an assistant tool-call message with its results.
/// Mid-turn that is the nearest assistant message, not the user prompt at the
/// start of the history: walking onto that user would summarize one note and
/// leave the tool tail (and the pressure) untouched.
fn cut_boundary(history: &[ChatMessage], anchor: Anchor, low_water: u64) -> Option<usize> {
    const START: usize = 1;
    // Need history[0] (system prompt), a non-empty middle and a tail.
    if history.len() < START + 2 {
        return None;
    }

    let mut fits = history.len();
    let mut kept = 0u64;
    while fits > START {
        let with_next = kept.saturating_add(history[fits - 1].estimated_tokens());
        if with_next > low_water {
            break;
        }
        kept = with_next;
        fits -= 1;
    }

    // At least one message stays behind whatever the budget says: a single
    // message larger than the whole low-water mark would otherwise leave the
    // note standing alone, and the anchor walk below indexes `history[end]`.
    // A history shorter than [`KEEP_RECENT`] is cut only by the budget: ten
    // messages of large tool output are a full window all the same.
    let mut end = fits
        .max(history.len().saturating_sub(KEEP_RECENT))
        .min(history.len() - 1);
    while end > START && !anchor.may_begin_tail(&history[end]) {
        end -= 1;
    }
    if end <= START {
        return None;
    }

    // A span whose only real content is the note an earlier pass wrote is the
    // one span never worth summarizing. Every trip through the model loses a
    // little of a summary, that is what makes repeated passes decay into
    // 1.5 KB of vagueness, and here it would be spending a call to lose it,
    // since the handful of messages that joined the note since are smaller
    // than the note itself. Leaving them costs nothing measurable and keeps
    // the note verbatim, and it is also the last thing standing between a
    // pass and re-running on its own output.
    let (notes, fresh): (u64, u64) =
        history[START..end]
            .iter()
            .fold((0, 0), |(notes, fresh), m| {
                let tokens = m.estimated_tokens();
                if m.text().starts_with(COMPACT_SUMMARY_HEADING) {
                    (notes + tokens, fresh)
                } else {
                    (notes, fresh + tokens)
                }
            });
    if fresh < notes {
        return None;
    }
    Some(end)
}

/// Replace tool results that a later edit has provably superseded with a
/// one-line stub, and report how many were replaced.
///
/// A `read_file` result is a snapshot. Once a `write_file` or `edit_file`
/// later in the same history has changed that path, the snapshot is not merely
/// stale, it is *wrong*, and it keeps being re-sent on every step until a full
/// compaction pass happens to sweep it up. Eviction is the cheap version of
/// that sweep: it drops the bytes without spending a summarization call, and
/// it leaves the model a note saying where they went.
///
/// Deliberately conservative, because the cost of guessing wrong is deleting
/// context the model is relying on:
///
/// * only `read_file`, and only against `write_file` / `edit_file` /
///   `apply_patch` on the same path string. A shell command that rewrote the
///   file is invisible here and stays that way.
/// * only when the edit came in a *later* message than the read. Two calls in
///   one assistant turn are not ordered against each other.
/// * only for results big enough to be worth the cache invalidation
///   ([`STALE_RESULT_MIN_BYTES`]).
///
/// The stub replaces the result's *content*, never the block: a `tool_result`
/// separated from the `tool_use` that asked for it is a hard 400 from every
/// provider.
fn evict_superseded_reads(history: &mut [ChatMessage]) -> usize {
    /// Path argument of a call, normalized just enough that `./src/x.rs` and
    /// `src/x.rs` compare equal. Anything cleverer (canonicalizing, resolving
    /// against the project root) would start matching paths that only look
    /// alike, which is the direction that loses context.
    fn normal(path: &str) -> String {
        path.trim().trim_start_matches("./").to_string()
    }

    // Last message index that wrote each path, and every read that might be
    // behind one, keyed by the call id its result carries.
    let mut edited: HashMap<String, usize> = HashMap::new();
    let mut reads: Vec<(usize, String, String)> = Vec::new();
    for (index, message) in history.iter().enumerate() {
        for call in message.tool_calls() {
            let args = &call.function.arguments;
            let path = args.get("path").and_then(Value::as_str).map(normal);
            match (call.function.name.as_str(), path) {
                ("write_file" | "edit_file", Some(path)) => {
                    edited.insert(path, index);
                }
                ("apply_patch", _) => {
                    for path in crate::tools::patch::targets(args) {
                        edited.insert(normal(&path), index);
                    }
                }
                ("read_file", Some(path)) => reads.push((index, call.id.clone(), path)),
                _ => {}
            }
        }
    }
    if edited.is_empty() {
        return 0;
    }
    let stale: HashMap<&str, &str> = reads
        .iter()
        .filter(|(index, _, path)| edited.get(path).is_some_and(|edit| edit > index))
        .map(|(_, id, path)| (id.as_str(), path.as_str()))
        .collect();
    if stale.is_empty() {
        return 0;
    }

    let mut evicted = 0;
    for message in history.iter_mut() {
        for block in &mut message.content {
            let crate::llm::ContentBlock::ToolResult(result) = block else {
                continue;
            };
            let Some(path) = stale.get(result.tool_use_id.as_str()) else {
                continue;
            };
            if result.content.len() < STALE_RESULT_MIN_BYTES {
                continue;
            }
            let lines = result.content.lines().count();
            result.content = format!(
                "[read_file {path}: {lines} lines elided, superseded by a later edit to that file; read it again if you need it]"
            );
            evicted += 1;
        }
    }
    evicted
}

/// Shrink the tool results this history no longer needs whole, and report how
/// many it rewrote.
///
/// The mechanical half of compaction, and the half that costs nothing. Three
/// bands, newest to oldest:
///
/// * the last [`KEEP_RECENT`] messages: untouched. Those are the results of
///   the calls the model just made, so they are the ones it is most likely
///   still working from, and [`cut_boundary`] refuses to summarize past them
///   for the same reason.
/// * older than that, but inside the last `keep_whole` results: cut to a
///   head/tail excerpt ([`prune_excerpt`]). The model can still read what was
///   asked and how it ended.
/// * older than `keep_whole` results: one [`digest_line`] naming the tool, its
///   subject, and whether it succeeded.
///
/// Nothing is rewritten at all unless the whole pass reclaims `min_reclaim`
/// characters, because each rewrite costs the provider's cached prefix from
/// that point on (see [`MIN_RECLAIM_CHARS`]). A compaction pass passes `0`:
/// that prefix was going already.
///
/// Like [`evict_superseded_reads`] this replaces the result's *content*, never
/// the block: a `tool_result` separated from the `tool_use` that asked for it
/// is a hard 400 from every provider.
///
/// None of it reaches the transcript on disk. A session file is append-only
/// ([`session::Session::append`](super::session)): each result was written
/// whole as it landed and no later pass rewrites those lines, so what is cut
/// here is cut from what the model is sent and from nothing else. The full
/// result is still in `~/.wizard/sessions/`, which is what makes this safe to
/// do without asking anyone.
pub(crate) fn shrink_old_results(
    history: &mut [ChatMessage],
    keep_whole: usize,
    min_reclaim: usize,
) -> usize {
    shrink_old_results_with(
        history,
        keep_whole,
        min_reclaim,
        crate::agent::token_profile::current().safe(),
    )
}

/// [`shrink_old_results`] with argument digest chosen by the caller, so a
/// test can exercise both. On for [`crate::agent::token_profile::TokenProfile::safe`]
/// and above; `stock` leaves arguments whole.
fn shrink_old_results_with(
    history: &mut [ChatMessage],
    keep_whole: usize,
    min_reclaim: usize,
    digest_args: bool,
) -> usize {
    let recent = history.len().saturating_sub(KEEP_RECENT);
    let results: usize = history
        .iter()
        .map(|message| message.tool_results().len())
        .sum();
    let digest_before = results.saturating_sub(keep_whole);

    // Planned first, applied second, and not only to keep the borrow checker
    // happy about reading the calls while writing the results: a pass that
    // reclaims too little must not rewrite anything at all, and that is not
    // known until every candidate has been costed.
    let mut planned: Vec<(usize, usize, String)> = Vec::new();
    let mut planned_args: Vec<(usize, usize, Value)> = Vec::new();
    let mut reclaimed = 0usize;
    {
        let calls = calls_by_id(history);
        let mut seen = 0usize;
        // Calls whose results fall in the digest band: their arguments are as
        // far back as their results, and on `safe` and above they go too.
        let mut old_calls: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (index, message) in history.iter().enumerate() {
            for (block_index, block) in message.content.iter().enumerate() {
                let crate::llm::ContentBlock::ToolResult(result) = block else {
                    continue;
                };
                let ordinal = seen;
                seen += 1;
                if index >= recent {
                    continue;
                }
                if ordinal < digest_before {
                    old_calls.insert(result.tool_use_id.as_str());
                }
                let before = result.content.chars().count();
                let shrunk = if ordinal < digest_before {
                    if before < DIGEST_MIN_CHARS {
                        continue;
                    }
                    digest_line(result, calls.get(result.tool_use_id.as_str()).copied())
                } else {
                    match prune_excerpt(&result.content) {
                        Some(excerpt) => excerpt,
                        None => continue,
                    }
                };
                let after = shrunk.chars().count();
                if after >= before {
                    continue;
                }
                reclaimed += before - after;
                planned.push((index, block_index, shrunk));
            }
        }
        if digest_args {
            for (index, message) in history.iter().enumerate().take(recent) {
                for (block_index, block) in message.content.iter().enumerate() {
                    let crate::llm::ContentBlock::ToolUse(call) = block else {
                        continue;
                    };
                    if !old_calls.contains(call.id.as_str()) {
                        continue;
                    }
                    let before = call.function.arguments.to_string().chars().count();
                    if before < DIGEST_MIN_CHARS {
                        continue;
                    }
                    let Some(digested) = digest_call_args(&call.function.arguments) else {
                        continue;
                    };
                    let after = digested.to_string().chars().count();
                    if after >= before {
                        continue;
                    }
                    reclaimed += before - after;
                    planned_args.push((index, block_index, digested));
                }
            }
        }
    }

    if reclaimed < min_reclaim {
        return 0;
    }
    // Arguments are planned after results, so the earliest rewrite may be an
    // argument; the tail check below has to see it.
    planned.sort_by_key(|(index, _, _)| *index);
    let first_arg = planned_args.iter().map(|(index, _, _)| *index).min();
    // The other half of the floor. What a rewrite costs is not the message it
    // rewrites, it is every token after it: the provider's cached prefix ends
    // at the first edit. So the pass is also priced against the tail its
    // earliest edit invalidates. See [`RECLAIM_TAIL_DIVISOR`].
    let first = planned
        .first()
        .map(|(index, _, _)| *index)
        .into_iter()
        .chain(first_arg)
        .min();
    if min_reclaim > 0
        && let Some(first) = first
    {
        let invalidated = crate::llm::estimate_history_tokens(&history[first..]);
        let reclaimed_tokens = crate::llm::estimate_tokens_from_chars(reclaimed);
        if reclaimed_tokens < invalidated / RECLAIM_TAIL_DIVISOR as u64 {
            return 0;
        }
    }
    let shrunk = planned.len() + planned_args.len();
    for (index, block_index, content) in planned {
        if let crate::llm::ContentBlock::ToolResult(result) =
            &mut history[index].content[block_index]
        {
            result.content = content;
        }
    }
    for (index, block_index, arguments) in planned_args {
        if let crate::llm::ContentBlock::ToolUse(call) = &mut history[index].content[block_index] {
            call.function.arguments = arguments;
        }
    }
    shrunk
}

/// A string argument longer than this in an old tool call is cut down by
/// [`digest_call_args`].
const ARG_KEEP_CHARS: usize = 200;

/// Head of a long string argument kept in front of the elision note.
const ARG_HEAD_CHARS: usize = 120;

/// `arguments` with every string longer than [`ARG_KEEP_CHARS`] cut to a head
/// and a note, or `None` when nothing is that long.
///
/// The call stays a valid JSON object with every key it had, because a
/// provider rejects a `tool_use` whose input does not parse, and the head says
/// what the call was about (the command, the start of the edit). The digested
/// string is shorter than [`ARG_KEEP_CHARS`], so a second pass leaves it
/// alone. Old arguments are the file contents a `write_file` wrote and the
/// text an `edit_file` replaced, which are on disk, and the full call is in
/// the session file.
pub(crate) fn digest_call_args(arguments: &Value) -> Option<Value> {
    fn walk(value: &Value, changed: &mut bool) -> Value {
        match value {
            Value::String(text) if text.chars().count() > ARG_KEEP_CHARS => {
                *changed = true;
                let head: String = text.chars().take(ARG_HEAD_CHARS).collect();
                Value::String(format!(
                    "{head}… [{} chars, {} lines elided from this old call]",
                    text.chars().count(),
                    text.lines().count()
                ))
            }
            Value::Array(items) => Value::Array(items.iter().map(|v| walk(v, changed)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), walk(v, changed)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    let mut changed = false;
    let digested = walk(arguments, &mut changed);
    changed.then_some(digested)
}

/// Every tool call in `history`, by the id its result carries.
fn calls_by_id(history: &[ChatMessage]) -> HashMap<&str, &ToolCall> {
    history
        .iter()
        .flat_map(ChatMessage::tool_calls)
        .map(|call| (call.id.as_str(), call))
        .collect()
}

/// The one line left in place of a tool result too far back to carry.
///
/// Says what ran, what it was about, and how it ended, because the two things
/// a model comes back to an old result for are "did that work" and "what did I
/// call it on". Whether it worked is read off the result itself: a failure
/// arrives prefixed `Error:` (turn.rs `result_body`), and
/// the digest has to keep saying so: a result that succeeded and then got
/// elided must not read like one that failed, and a result that failed must
/// not read like one that succeeded.
fn digest_line(result: &ToolResultBlock, call: Option<&ToolCall>) -> String {
    let status = if result.content.starts_with("Error: ") {
        "error"
    } else {
        "ok"
    };
    let lines = result.content.lines().count();
    let subject = call.and_then(call_subject).unwrap_or_default();
    // Only a call that changes nothing is safe to suggest repeating.
    let again = match toolmap::class(&result.name) {
        ToolClass::Read | ToolClass::Web => "run it again if you need it",
        _ => "it has already run, so do not repeat it only to see the output",
    };
    format!(
        "[{}{subject}: {status}, {lines} lines elided to reclaim context. The full output is \
         in this session's transcript; {again}.]",
        result.name
    )
}

/// The argument of `call` worth naming in a digest (` `cargo test` `), or
/// `None` when it has no obvious one.
fn call_subject(call: &ToolCall) -> Option<String> {
    const NAMED: [&str; 5] = ["command", "path", "pattern", "query", "url"];
    const MAX_CHARS: usize = 60;
    let subject = NAMED.iter().find_map(|key| {
        call.function
            .arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })?;
    let mut short: String = subject.chars().take(MAX_CHARS).collect();
    if subject.chars().nth(MAX_CHARS).is_some() {
        short.push_str("...");
    }
    Some(format!(" `{}`", short.replace('\n', " ")))
}

/// `content` cut to a bounded head, [`PRUNE_OMISSION_MARKER`], and a bounded
/// tail, or `None` when it already fits [`PRUNE_RESULT_MAX_CHARS`].
fn prune_excerpt(content: &str) -> Option<String> {
    excerpt(content, PRUNE_RESULT_MAX_CHARS, PRUNE_OMISSION_MARKER)
}

/// `content` cut to a head, `marker`, and a tail of `max_chars` characters in
/// all, or `None` when it already fits.
///
/// Two properties this has to hold, because a compaction pass may run over the
/// same history any number of times and each trip through here is
/// unrecoverable:
///
/// * an excerpt is *exactly* `max_chars` characters, so a second pass over it
///   with the same limit takes the `None` branch and changes nothing. That is
///   what a marker of known length buys: the head and the tail are budgeted
///   against it rather than against a count of what they omitted.
/// * an excerpt is strictly smaller than the content that produced it, since
///   this only runs on content strictly over the limit. A pruning pass
///   therefore always terminates and never grows a result.
///
/// Counted and cut in `char`s, never bytes, so a multibyte result cannot be
/// split down the middle of a code point and arrive at the provider as
/// mojibake. The same care [`truncate_output`](crate::tools) takes, for the
/// same reason. The tail gets three quarters of the budget because a tool
/// result ends in its conclusion: the failing assertion, the exit status, the
/// summary line.
fn excerpt(content: &str, max_chars: usize, marker: &str) -> Option<String> {
    let total = content.chars().count();
    if total <= max_chars {
        return None;
    }
    // A marker wider than the budget it is being fitted into would make the
    // "excerpt" longer than the limit, which breaks both properties above.
    let budget = max_chars.checked_sub(marker.chars().count())?;
    let head = budget / 4;
    let tail = budget - head;

    // Byte offsets of char boundaries, so the slices below cannot land inside
    // a code point. `total > max_chars` guarantees the tail starts after the
    // head ends, so the two never overlap.
    let boundary = |index: usize| {
        content
            .char_indices()
            .nth(index)
            .map_or(content.len(), |(at, _)| at)
    };
    let head_end = boundary(head);
    let tail_start = boundary(total - tail);
    Some(format!(
        "{}{marker}{}",
        &content[..head_end],
        &content[tail_start..]
    ))
}

/// `span` as the text the summarizer reads: one `role: text` entry per
/// message.
///
/// An assistant message's tool calls are named (`[execute `cargo test`]`),
/// because [`ChatMessage::text`] leaves them out and a result with no command
/// in front of it says little. A tool result is cut to the head and tail a
/// result outside the recent window is carried at anyway ([`prune_excerpt`]):
/// the summarizer is billed for every character and the middle of a build log
/// is not what a progress note is made of.
fn render(span: &[ChatMessage]) -> String {
    let mut out = String::new();
    for message in span {
        out.push_str(match message.role {
            Role::System => "system: ",
            Role::User => "user: ",
            Role::Assistant => "assistant: ",
            Role::Tool => "tool: ",
        });
        for block in &message.content {
            match block {
                ContentBlock::Text(text) => out.push_str(&text.text),
                ContentBlock::ToolResult(result) => match prune_excerpt(&result.content) {
                    Some(short) => out.push_str(&short),
                    None => out.push_str(&result.content),
                },
                ContentBlock::ToolUse(call) => {
                    let subject = call_subject(call).unwrap_or_default();
                    out.push_str(&format!("[{}{subject}]", call.function.name));
                }
                ContentBlock::Image(_) | ContentBlock::Thinking(_) => {}
            }
        }
        out.push('\n');
    }
    out
}

/// `text` in pieces of at most `max_bytes`, cut on character boundaries.
/// Never empty: an empty transcript is one empty piece.
fn chunks(text: &str, max_bytes: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    while rest.len() > max_bytes {
        let mut cut = max_bytes;
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            // A limit smaller than one character: take that character whole.
            cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let (piece, tail) = rest.split_at(cut);
        pieces.push(piece);
        rest = tail;
    }
    if !rest.is_empty() || pieces.is_empty() {
        pieces.push(rest);
    }
    pieces
}

/// Summarize `span`, in one call when it fits
/// [`Budget::summary_chunk_chars`] and as a rolling summary when it does not:
/// each further chunk is summarized together with the summary of everything
/// before it, so a span of any size is fully represented.
///
/// The window a pass is told about can be wrong (it is often a guess from the
/// model's name), so when the summarizer itself answers that the prompt is too
/// long the chunks are halved and the summary starts again, up to
/// [`SUMMARY_SHRINKS`] times.
async fn summarize_span(
    span: &[ChatMessage],
    pass: &Pass<'_>,
    usage: &mut CompactUsage,
) -> Result<String> {
    let transcript = render(span);
    let mut chunk_chars = pass.budget.summary_chunk_chars();
    let mut shrinks = 0;
    loop {
        match summarize_chunks(&transcript, chunk_chars, pass, usage).await {
            Err(err) if shrinks < SUMMARY_SHRINKS && error_is_context_overflow(&err) => {
                shrinks += 1;
                chunk_chars /= 2;
            }
            done => return done,
        }
    }
}

/// One summary of `span`, for `/rewind`'s "summarize from here": the same call a
/// compaction makes, over a span the caller chose rather than the oldest one.
pub async fn summarize(span: &[ChatMessage], pass: &Pass<'_>) -> (Result<String>, CompactUsage) {
    let mut usage = CompactUsage::default();
    let summary = summarize_span(span, pass, &mut usage).await;
    (summary, usage)
}

/// One rolling summary of `transcript` in chunks of `chunk_chars`.
async fn summarize_chunks(
    transcript: &str,
    chunk_chars: usize,
    pass: &Pass<'_>,
    usage: &mut CompactUsage,
) -> Result<String> {
    let chunks = chunks(transcript, chunk_chars);
    let total = chunks.len() as u32;
    (pass.report)(0, total);
    let mut summary: Option<String> = None;
    for (index, chunk) in chunks.iter().enumerate() {
        let blob = match &summary {
            None => chunk.to_string(),
            Some(prev) => format!(
                "[Progress summary of the transcript so far]\n{prev}\n\n\
                 [Transcript continues]\n{chunk}"
            ),
        };
        summary = Some(summarize_transcript(&blob, pass, usage).await?);
        (pass.report)(index as u32 + 1, total);
    }
    summary.ok_or_else(|| anyhow::anyhow!("nothing to summarize"))
}

/// Summarize a transcript blob into a terse progress note via the model,
/// trying again up to [`SUMMARY_RETRIES`] times when the provider fails in a
/// way it classifies as transient. The token counts the backend reports are
/// folded into `usage` so the caller can bill them.
///
/// Only a typed [`ProviderError`] is retried. An empty summary or a stream
/// that went silent for [`SUMMARY_IDLE_TIMEOUT`] is not: the first is the
/// model's answer, and waiting out the second four times would park a run for
/// eight minutes inside a pass that has a fallback.
async fn summarize_transcript(
    blob: &str,
    pass: &Pass<'_>,
    usage: &mut CompactUsage,
) -> Result<String> {
    let mut attempt = 0;
    loop {
        let err = match summarize_once(blob, pass, usage).await {
            Ok(summary) => return Ok(summary),
            Err(err) => err,
        };
        let transient = err
            .downcast_ref::<ProviderError>()
            .is_some_and(ProviderError::is_transient);
        if !transient || attempt >= SUMMARY_RETRIES {
            return Err(err);
        }
        let stated = err.downcast_ref::<RetryAfter>().map(|hint| hint.0);
        let (base_secs, max_secs) = pass.backoff;
        tokio::select! {
            () = super::cancelled(pass.cancel) => return Err(err),
            () = tokio::time::sleep(retry_delay(attempt, base_secs, max_secs, stated)) => {}
        }
        attempt += 1;
    }
}

/// One summary call. Deltas are not forwarded to any UI.
async fn summarize_once(blob: &str, pass: &Pass<'_>, usage: &mut CompactUsage) -> Result<String> {
    let request = ChatRequest {
        model: pass.model.to_string(),
        messages: vec![
            ChatMessage::system(
                "Summarize the following Wizard agent transcript into a compact progress \
                 note. Preserve: the mission/goal, decisions made, files changed, commands \
                 run, what worked/failed, and open next steps. Preserve the current todo \
                 list state verbatim (every item and its status) if one was maintained, \
                 and mention the plan file path (.wizard/plan.md) if a plan was written. \
                 Be terse and factual.",
            ),
            ChatMessage::user(blob.to_string()),
        ],
        tools: Vec::new(),
        stream: true,
        options: Some(ChatOptions {
            temperature: Some(0.2),
            num_ctx: None,
            // Internal summarization stays at the provider default; the user's
            // `/effort` applies to real turns, not compaction.
            reasoning_effort: None,
        }),
    };

    let mut stream = tokio::select! {
        biased;
        () = super::cancelled(pass.cancel) => anyhow::bail!("interrupted"),
        started = pass.client.chat_stream(request) => {
            started.context("starting compaction summary")?
        }
    };
    let mut summary = String::new();
    loop {
        let next = tokio::select! {
            biased;
            () = super::cancelled(pass.cancel) => anyhow::bail!("interrupted"),
            next = tokio::time::timeout(SUMMARY_IDLE_TIMEOUT, stream.next()) => next,
        };
        let Some(chunk) = next.map_err(|_elapsed| {
            anyhow::anyhow!(
                "the compaction summary stream produced nothing for {}s",
                SUMMARY_IDLE_TIMEOUT.as_secs()
            )
        })?
        else {
            break;
        };
        let chunk = chunk.context("reading compaction stream")?;
        // Billed before the reply is judged: an empty summary still cost
        // whatever the backend charged for reading the span.
        usage.fast |= chunk
            .model
            .as_deref()
            .is_some_and(|model| crate::llm::usage::fast_of(model).is_some());
        usage.add(
            chunk.prompt_eval_count,
            chunk.eval_count,
            chunk.cache,
            chunk.reasoning_eval_count,
            chunk.billed_ticks,
        );
        if let Some(message) = chunk.message
            && !chunk.thinking
        {
            summary.push_str(&message.text());
        }
        if chunk.done {
            break;
        }
    }
    if summary.trim().is_empty() {
        anyhow::bail!("empty summary");
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::llm::{ChatChunk, ChatStream, ToolCall};

    /// The window every budgeted test measures against, and the mark a pass
    /// cuts to.
    const WINDOW: u32 = 100_000;
    const LOW_WATER: u64 = 40_000;

    /// Provider that answers every summarization call with the same note and
    /// the same bill.
    struct StubSummarizer;

    /// What [`StubSummarizer`] reports for one call.
    const STUB_PROMPT: u64 = 1_200;
    const STUB_COMPLETION: u64 = 80;
    const STUB_CACHE: CacheTokens = CacheTokens {
        read: 900,
        write: 100,
        write_1h: 0,
    };

    #[async_trait::async_trait]
    impl LlmProvider for StubSummarizer {
        async fn health(&self) -> Result<()> {
            Ok(())
        }

        async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
            Ok(true)
        }

        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        async fn chat_stream(&self, _request: ChatRequest) -> Result<ChatStream> {
            let chunk = ChatChunk {
                message: Some(ChatMessage::assistant("everything so far")),
                done: true,
                eval_count: Some(STUB_COMPLETION),
                prompt_eval_count: Some(STUB_PROMPT),
                cache: STUB_CACHE,
                ..Default::default()
            };
            Ok(Box::pin(futures_util::stream::once(
                async move { Ok(chunk) },
            )))
        }

        fn label(&self) -> String {
            "stub".to_string()
        }
    }

    fn stub() -> Arc<dyn LlmProvider> {
        Arc::new(StubSummarizer)
    }

    fn budget() -> Budget {
        Budget {
            window: Some(WINDOW),
            byte_threshold: 48_000,
        }
    }

    /// A pass with no backoff, no todo list and no refused prompt.
    fn pass<'a>(
        anchor: Anchor,
        budget: Budget,
        client: &'a Arc<dyn LlmProvider>,
        model: &'a str,
    ) -> Pass<'a> {
        Pass {
            anchor,
            budget,
            client,
            model,
            backoff: (0, 0),
            pinned: None,
            todos: None,
            refused: None,
            cancel: None,
            report: &|_, _| {},
        }
    }

    async fn compact(
        history: &mut Vec<ChatMessage>,
        anchor: Anchor,
        budget: Budget,
        client: &Arc<dyn LlmProvider>,
        model: &str,
    ) -> Compacted {
        super::compact(history, pass(anchor, budget, client, model)).await
    }

    /// A history of `count` user messages of `tokens` each, behind a system
    /// prompt. Every message is a legal tail start under either anchor, so
    /// what a pass does to it is decided by size alone.
    fn history_of(count: usize, tokens: usize) -> Vec<ChatMessage> {
        let mut history = vec![ChatMessage::system("you are wizard")];
        for index in 0..count {
            history.push(ChatMessage::user(format!(
                "{index} {}",
                "x".repeat(tokens * 4)
            )));
        }
        history
    }

    /// The whole point of the low-water mark: a pass triggered at 80% of the
    /// window leaves the history near 40%, so the next step has no reason to
    /// run another one. Ten messages is not a size, and ten messages this big
    /// would have left the history over the trigger it just fired on.
    #[tokio::test]
    async fn a_pass_cuts_to_the_low_water_mark_and_the_next_one_finds_nothing() {
        // 12 messages of 10k tokens: 120k against a 100k window.
        let mut history = history_of(12, 10_000);
        let before = crate::llm::estimate_history_tokens(&history);
        assert!(before > u64::from(WINDOW), "the history is over the window");

        let first = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        assert!(
            matches!(first.outcome, CompactOutcome::Summarized(_)),
            "{:?}",
            first.outcome
        );
        let after = crate::llm::estimate_history_tokens(&history);
        assert!(
            after <= LOW_WATER + 1_000,
            "cut to the low-water mark, not to a message count: {after} tokens"
        );
        assert!(
            history.len() < 1 + KEEP_RECENT,
            "the tail is shorter than the message reserve, because the tokens bind: {}",
            history.len()
        );

        // The anti-thrash property: nothing is left that a second pass would
        // spend another model call on.
        let second = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        assert_eq!(second.outcome, CompactOutcome::Nothing);
        assert_eq!(
            second.usage,
            CompactUsage::default(),
            "and it billed nothing"
        );
    }

    /// The degenerate case the note itself creates: a history whose cuttable
    /// span is the summary an earlier pass wrote plus a couple of short
    /// messages. Re-summarizing a summary costs a call and loses a little of
    /// it every time, so a pass declines instead and the note is carried
    /// through verbatim.
    #[tokio::test]
    async fn a_span_that_is_mostly_an_earlier_note_is_left_alone() {
        let mut history = vec![
            ChatMessage::system("you are wizard"),
            ChatMessage::system(format!(
                "{COMPACT_SUMMARY_HEADING}\nwhat happened so far: {}",
                "detail, ".repeat(100)
            )),
        ];
        for index in 0..KEEP_RECENT + 3 {
            history.push(ChatMessage::user(format!("tail {index}")));
        }

        let compacted = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        assert_eq!(compacted.outcome, CompactOutcome::Nothing);
        assert!(
            history[1].text().contains("what happened so far"),
            "the note survived verbatim rather than going through the model again"
        );
    }

    /// Every summarization call is billed back to the caller. Nothing here
    /// can record usage itself, that is the point of the module, so a pass
    /// that did not hand its bill back would spend tokens that appear in no
    /// counter and no line of `usage.jsonl`.
    #[tokio::test]
    async fn a_pass_reports_what_its_summaries_cost() {
        let mut history = history_of(12, 10_000);
        let compacted = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;

        // One call per chunk of span; the span here is past half the window,
        // so the count is what the rolling pass made.
        let calls = compacted.usage.prompt / STUB_PROMPT;
        assert!(calls >= 2, "a large span is summarized in chunks: {calls}");
        assert_eq!(compacted.usage.completion, calls * STUB_COMPLETION);
        assert_eq!(compacted.usage.cache_read, calls * STUB_CACHE.read);
        assert_eq!(compacted.usage.cache_write, calls * STUB_CACHE.write);
        assert!(compacted.usage.reported());
    }

    /// A `read_file` result for a file edited later is not stale, it is
    /// wrong, and it rides along on every step until something removes it.
    /// What must survive is the pairing: the stub replaces the result's
    /// content, never the block.
    #[test]
    fn a_read_superseded_by_a_later_edit_becomes_a_stub() {
        fn call(name: &str, path: &str) -> (ChatMessage, String) {
            let call = ToolCall::new(name, json!({ "path": path }));
            let id = call.id.clone();
            let mut message = ChatMessage::assistant("");
            message.push_tool_call(call);
            (message, id)
        }

        let (read, read_id) = call("read_file", "src/x.rs");
        let (edit, edit_id) = call("edit_file", "./src/x.rs");
        let (other, other_id) = call("read_file", "src/y.rs");
        let (again, again_id) = call("read_file", "src/x.rs");
        let body = "line\n".repeat(200);
        let mut history = vec![
            ChatMessage::system("you are wizard"),
            read,
            ChatMessage::tool_result(&read_id, "read_file", &body),
            other,
            ChatMessage::tool_result(&other_id, "read_file", &body),
            edit,
            ChatMessage::tool_result(&edit_id, "edit_file", "edited"),
            again,
            ChatMessage::tool_result(&again_id, "read_file", &body),
        ];

        assert_eq!(evict_superseded_reads(&mut history), 1);
        let stub = history[2].tool_results()[0];
        assert_eq!(
            stub.tool_use_id, read_id,
            "the block still answers its call"
        );
        assert!(stub.content.contains("src/x.rs"), "{}", stub.content);
        assert!(
            stub.content.contains("200 lines elided"),
            "{}",
            stub.content
        );
        assert_eq!(
            history[4].tool_results()[0].content,
            body,
            "a read of a file nobody edited is untouched"
        );
        assert_eq!(
            history[8].tool_results()[0].content,
            body,
            "and so is a read taken after the edit"
        );

        assert_eq!(
            evict_superseded_reads(&mut history),
            0,
            "a second sweep finds nothing: the stub is already below the size floor"
        );
    }

    #[test]
    fn a_patch_supersedes_reads_of_the_files_it_names() {
        let read = ToolCall::new("read_file", json!({ "path": "src/x.rs" }));
        let patch = ToolCall::new(
            "apply_patch",
            json!({ "patch": "*** Update File: ./src/x.rs\n-a\n+b\n" }),
        );
        let (read_id, patch_id) = (read.id.clone(), patch.id.clone());
        let mut history = vec![ChatMessage::system("you are wizard")];
        for (call, id, result) in [
            (read, &read_id, "line\n".repeat(200)),
            (
                patch,
                &patch_id,
                "Edited src/x.rs: 1 hunk (line 1)".to_string(),
            ),
        ] {
            let mut message = ChatMessage::assistant("");
            let name = call.function.name.clone();
            message.push_tool_call(call);
            history.push(message);
            history.push(ChatMessage::tool_result(id, &name, &result));
        }
        assert_eq!(evict_superseded_reads(&mut history), 1);
    }

    /// The mark is half the trigger whichever measure is in play, so the
    /// hysteresis does not disappear on a backend that names no window.
    #[test]
    fn the_low_water_mark_is_half_the_trigger() {
        let known = Budget {
            window: Some(200_000),
            byte_threshold: 48_000,
        };
        assert_eq!(known.low_water_tokens(), 80_000);
        assert!(
            (known.low_water_tokens() as f64) < f64::from(200_000u32) * COMPACT_WINDOW_FRACTION,
            "a pass has to leave the history under the level that triggered it"
        );

        let unknown = Budget {
            window: None,
            byte_threshold: 48_000,
        };
        assert_eq!(
            unknown.low_water_tokens(),
            crate::llm::estimate_tokens_from_chars(24_000),
            "half the byte ceiling, at the same char/4 estimate"
        );
    }

    /// Mid-turn: one user prompt, then a long assistant/tool loop whose
    /// results overshoot the low-water mark. The cut must not walk back onto
    /// that user: the span would be a single earlier note and the fat tail
    /// (and the pressure that made the model call `compact`) would stay.
    #[tokio::test]
    async fn a_mid_turn_pass_cuts_the_tool_loop_instead_of_one_earlier_note() {
        let mut history = vec![
            ChatMessage::system("you are wizard"),
            ChatMessage::system(format!(
                "{COMPACT_SUMMARY_HEADING}\nwhat happened so far: {}",
                "detail, ".repeat(100)
            )),
            ChatMessage::user("keep going"),
        ];
        for step in 0..12 {
            history.push(ChatMessage::assistant(format!("step {step}")));
            // 10k tokens each, so a handful fill the 40k low-water mark and
            // the leftover tail is shorter than KEEP_RECENT. Smaller results
            // would leave a second pass something the message-count rule
            // still wants to fold.
            history.push(ChatMessage::tool_result(
                format!("id{step}"),
                "probe",
                "x".repeat(40_000),
            ));
        }
        let before = history.len();

        let compacted = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        match compacted.outcome {
            CompactOutcome::Summarized(count) => {
                assert!(
                    count > 1,
                    "a mid-turn pass has to fold more than the earlier note: {count}"
                );
            }
            other => panic!("expected a real cut, got {other:?}"),
        }
        let after = crate::llm::estimate_history_tokens(&history);
        assert!(
            after <= LOW_WATER + 1_000,
            "the tool tail was cut to the budget, not left standing: {after}"
        );

        let assistant = history
            .iter()
            .rposition(|m| m.role == Role::Assistant)
            .expect("an assistant turn survived in the tail");
        assert_eq!(
            history[assistant + 1].role,
            Role::Tool,
            "the in-flight tool-call group stayed paired"
        );
        assert!(
            history.len() < before,
            "history shrank: {before} → {}",
            history.len()
        );

        // The anti-thrash property still holds: a second pass does not spend
        // another call re-summarizing the note it just wrote.
        let second = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        assert_eq!(second.outcome, CompactOutcome::Nothing);
        assert_eq!(second.usage, CompactUsage::default());
    }

    /// Conversation will not open the tail on a system note, so a previous
    /// progress note is folded into the next summary. SubLoop will, because
    /// a sub-run that already compacted has that note as the only opener it
    /// can keep without walking onto the task.
    #[test]
    fn conversation_skips_a_system_note_that_a_sub_loop_would_keep() {
        let history = [
            ChatMessage::system("you are a worker"),
            ChatMessage::user("the task"),
            ChatMessage::system(format!("{COMPACT_SUMMARY_HEADING}\nso far")),
            ChatMessage::assistant("step"),
            ChatMessage::tool_result("id", "probe", "output"),
        ];
        let note = 2;

        let mut end = note;
        while end > 1 && !Anchor::Conversation.may_begin_tail(&history[end]) {
            end -= 1;
        }
        assert_eq!(
            history[end].role,
            Role::User,
            "conversation walks past the note onto the user"
        );

        let mut end = note;
        while end > 1 && !Anchor::SubLoop.may_begin_tail(&history[end]) {
            end -= 1;
        }
        assert_eq!(
            history[end].role,
            Role::System,
            "a sub-loop can open on the note it already wrote"
        );
        assert!(
            history[end].text().starts_with(COMPACT_SUMMARY_HEADING),
            "{}",
            history[end].text()
        );
    }

    /// A history in the shape a tool loop leaves behind: the system prompt,
    /// then paired assistant tool-call and tool-result messages. Results
    /// landing before the [`KEEP_RECENT`] reserve carry `old`, results inside
    /// it carry `recent`, so a test says in one line which half it wants fat.
    fn tool_loop_history(old: &str, recent: &str) -> Vec<ChatMessage> {
        const STEPS: usize = 10;
        let reserve = (1 + STEPS * 2) - KEEP_RECENT;
        let mut history = vec![ChatMessage::system("you are wizard")];
        for step in 0..STEPS {
            history.push(ChatMessage::assistant(format!("step {step}")));
            // `len()` before the push is the index this result will occupy.
            let body = if history.len() < reserve { old } else { recent };
            history.push(ChatMessage::tool_result(format!("id{step}"), "probe", body));
        }
        history
    }

    /// Under the `lean` profile an old call's long arguments go with its
    /// result: every key survives, the long strings are cut to a head, the
    /// recent calls are untouched, and a second pass is a no-op.
    #[test]
    fn lean_digests_old_call_arguments_and_leaves_recent_ones() {
        const STEPS: usize = 20;
        let content = "fn main() {}\n".repeat(400);
        let mut history = vec![ChatMessage::system("you are wizard")];
        for step in 0..STEPS {
            let mut call_message = ChatMessage::assistant(format!("step {step}"));
            let mut call = crate::llm::ToolCall::new(
                "write_file",
                serde_json::json!({ "path": format!("src/f{step}.rs"), "content": content }),
            );
            call.id = format!("id{step}");
            call_message.push_tool_call(call);
            history.push(call_message);
            history.push(ChatMessage::tool_result(
                format!("id{step}"),
                "write_file",
                "wrote it",
            ));
        }

        let without = history.clone();
        let mut untouched = without.clone();
        assert_eq!(
            shrink_old_results_with(&mut untouched, KEEP_WHOLE_RESULTS, 0, false),
            0,
            "stock leaves arguments alone"
        );

        let shrunk = shrink_old_results_with(&mut history, KEEP_WHOLE_RESULTS, 0, true);
        assert_eq!(shrunk, STEPS - KEEP_WHOLE_RESULTS);
        let calls: Vec<&crate::llm::ToolCall> =
            history.iter().flat_map(ChatMessage::tool_calls).collect();
        for (step, call) in calls.iter().enumerate() {
            let args = &call.function.arguments;
            assert_eq!(
                args["path"],
                format!("src/f{step}.rs"),
                "short keys survive"
            );
            let text = args["content"].as_str().expect("content stays a string");
            if step < STEPS - KEEP_WHOLE_RESULTS {
                assert!(
                    text.contains("elided from this old call"),
                    "step {step}: {text}"
                );
                assert!(text.chars().count() < ARG_KEEP_CHARS);
            } else {
                assert_eq!(text, content, "step {step} is recent and stays whole");
            }
        }
        assert_eq!(
            shrink_old_results_with(&mut history, KEEP_WHOLE_RESULTS, 0, true),
            0,
            "a second pass finds nothing left to digest"
        );
    }

    /// Old `write_file` bodies are the largest thing a long session re-sends,
    /// and on `safe` they are digested with the old results. `stock` still
    /// sends them whole. The printed counts are
    /// [`crate::llm::estimate_history_tokens`] for this fixture.
    #[test]
    fn safe_digests_old_write_arguments() {
        const STEPS: usize = 28;
        let content = "x".repeat(8 * 1024);
        let mut history = vec![ChatMessage::system("you are wizard")];
        for step in 0..STEPS {
            let mut call_message = ChatMessage::assistant(format!("step {step}"));
            let mut call = crate::llm::ToolCall::new(
                "write_file",
                serde_json::json!({ "path": format!("src/f{step}.rs"), "content": content }),
            );
            call.id = format!("id{step}");
            call_message.push_tool_call(call);
            history.push(call_message);
            history.push(ChatMessage::tool_result(
                format!("id{step}"),
                "write_file",
                "wrote it",
            ));
        }

        let before = crate::llm::estimate_history_tokens(&history);
        let mut stock = history.clone();
        assert_eq!(
            shrink_old_results_with(&mut stock, KEEP_WHOLE_RESULTS, 0, false),
            0,
            "stock leaves the write bodies in the prompt"
        );
        assert_eq!(crate::llm::estimate_history_tokens(&stock), before);

        let digested = STEPS - KEEP_WHOLE_RESULTS;
        let shrunk = shrink_old_results_with(&mut history, KEEP_WHOLE_RESULTS, 0, true);
        let after = crate::llm::estimate_history_tokens(&history);
        assert_eq!(shrunk, digested);
        eprintln!(
            "write-arg digest fixture: {before} est. tokens before, {after} after, {digested} of {STEPS} calls digested"
        );
        assert!(
            after * 2 < before,
            "digesting the old write bodies should cut this history by more than half: {before} -> {after}"
        );

        // The production path follows the process profile, which defaults to
        // `safe` and therefore digests. A profile already chosen for this
        // process (the flag is process-global) is honored instead.
        if crate::agent::token_profile::current().safe() {
            let mut via_profile = stock;
            assert_eq!(
                shrink_old_results(&mut via_profile, KEEP_WHOLE_RESULTS, 0),
                digested
            );
            assert_eq!(crate::llm::estimate_history_tokens(&via_profile), after);
        }
    }

    /// A tool result several times the per-result budget.
    fn oversized() -> String {
        "y".repeat(PRUNE_RESULT_MAX_CHARS * 5)
    }

    /// Pruning has to be a fixed point after one application, because a
    /// compaction pass can run over the same history any number of times and
    /// every trip through the excerpt is unrecoverable. So an excerpt lands
    /// *at* the threshold rather than near it: strictly smaller than what
    /// triggered the cut, and small enough that the next pass declines.
    #[test]
    fn pruning_a_second_time_changes_nothing() {
        let body = oversized();
        let mut history = tool_loop_history(&body, &body);
        assert_eq!(shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0), 5);

        let reserve = history.len() - KEEP_RECENT;
        for result in history[..reserve]
            .iter()
            .flat_map(ChatMessage::tool_results)
        {
            let length = result.content.chars().count();
            assert_eq!(
                length, PRUNE_RESULT_MAX_CHARS,
                "an excerpt lands exactly on the threshold"
            );
            assert!(
                length < body.chars().count(),
                "and is strictly smaller than the result that triggered the cut"
            );
            assert!(result.content.contains(PRUNE_OMISSION_MARKER));
        }

        let settled: Vec<_> = history.iter().map(|m| m.content.clone()).collect();
        assert_eq!(
            shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0),
            0,
            "a second pass finds nothing over the threshold"
        );
        for (message, before) in history.iter().zip(&settled) {
            assert_eq!(&message.content, before, "and rewrote nothing");
        }
    }

    /// The reserve is the one notion of "recent" this module has: the results
    /// of the calls the model just made are the ones it is most likely still
    /// working from, and [`cut_boundary`] already refuses to summarize past
    /// them. Pruning stops in the same place.
    #[test]
    fn the_recent_reserve_is_not_pruned() {
        let body = oversized();
        let mut history = tool_loop_history(&body, &body);
        let reserve = history.len() - KEEP_RECENT;

        shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0);

        for result in history[reserve..]
            .iter()
            .flat_map(ChatMessage::tool_results)
        {
            assert_eq!(
                result.content, body,
                "a result inside the reserve is carried whole"
            );
        }
    }

    /// A result is cut in `char`s, never bytes: a cut through the middle of a
    /// code point would reach the provider as mojibake, and the tail of a tool
    /// result (the failing assertion, the exit status) is the half worth
    /// keeping.
    #[test]
    fn a_multibyte_result_is_cut_on_char_boundaries() {
        let content = format!("héad{}táil", "ü".repeat(PRUNE_RESULT_MAX_CHARS * 3));
        assert!(
            content.len() > content.chars().count(),
            "the fixture is genuinely multibyte"
        );

        let excerpt = prune_excerpt(&content).expect("over the threshold");
        assert_eq!(excerpt.chars().count(), PRUNE_RESULT_MAX_CHARS);
        assert!(excerpt.starts_with("héad"), "{}", &excerpt[..16]);
        assert!(excerpt.ends_with("táil"));
        assert!(excerpt.contains(PRUNE_OMISSION_MARKER));
        assert!(
            excerpt.chars().all(|c| c != char::REPLACEMENT_CHARACTER),
            "nothing was split down the middle of a code point"
        );

        assert_eq!(
            prune_excerpt("héad"),
            None,
            "a result already under the threshold is left alone"
        );
    }

    /// The payoff. Pruning knows nothing about the window, so it can reclaim
    /// more than the pass needed; when it has, the summarization call would be
    /// spent cutting a history that already fits, and it is skipped. The pass
    /// still reports what it did and still bills nothing.
    #[tokio::test]
    async fn pruning_alone_can_meet_the_budget_and_skip_the_summary() {
        let mut history = tool_loop_history(&oversized(), "ok");
        let before = crate::llm::estimate_history_tokens(&history);
        assert!(
            before > LOW_WATER,
            "the history is over the mark a pass cuts to: {before}"
        );
        assert!(
            cut_boundary(&history, Anchor::Conversation, LOW_WATER).is_some(),
            "and a summarization pass had a span it would have paid to read"
        );
        let length = history.len();

        let compacted = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;

        assert_eq!(compacted.outcome, CompactOutcome::Evicted(5));
        assert_eq!(
            compacted.usage,
            CompactUsage::default(),
            "no model was called"
        );
        assert!(compacted.note.is_none());
        assert!(
            compacted
                .outcome
                .describe()
                .contains("no summarization call"),
            "{}",
            compacted.outcome.describe()
        );

        let after = crate::llm::estimate_history_tokens(&history);
        assert!(
            after <= LOW_WATER,
            "the free pass alone got the history under the mark: {after}"
        );
        assert_eq!(
            history.len(),
            length,
            "and nothing was folded away to do it"
        );
        assert!(
            history
                .iter()
                .all(|m| !m.text().starts_with(COMPACT_SUMMARY_HEADING)),
            "no summary note was written"
        );
    }

    /// The common case: results the model can still read end to end. Pruning
    /// leaves every one of them byte for byte, and the pass it runs inside
    /// still does what it always did. A free win that did not happen must not
    /// stand in for the summary, or a `/compact` over a history of ordinary
    /// tool output would quietly stop cutting anything.
    #[tokio::test]
    async fn small_results_are_left_whole_and_the_ordinary_pass_still_runs() {
        let mut history = tool_loop_history("ok", "ok");
        let before: Vec<_> = history.iter().map(|m| m.content.clone()).collect();

        assert_eq!(shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0), 0);
        for (message, original) in history.iter().zip(&before) {
            assert_eq!(&message.content, original, "nothing was rewritten");
        }

        let compacted = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        assert!(
            matches!(compacted.outcome, CompactOutcome::Summarized(_)),
            "{:?}",
            compacted.outcome
        );
        assert!(compacted.usage.reported());
    }

    /// A history in the shape a long working session leaves behind: one
    /// `execute` per step, each with its own command and its own output.
    fn worked_history(steps: usize, output: &dyn Fn(usize) -> String) -> Vec<ChatMessage> {
        let mut history = vec![ChatMessage::system("you are wizard")];
        for step in 0..steps {
            let call = ToolCall::new(
                "execute",
                json!({ "command": format!("cargo test --lib step{step}") }),
            );
            let id = call.id.clone();
            let mut assistant = ChatMessage::assistant("");
            assistant.push_tool_call(call);
            history.push(assistant);
            history.push(ChatMessage::tool_result(&id, "execute", output(step)));
        }
        history
    }

    /// The oldest results stop being carried at all: one line naming the
    /// command and saying how it ended. What that line must never do is read
    /// like the command failed, because a model that thinks its build broke
    /// goes and fixes a build that is fine.
    #[test]
    fn the_oldest_results_collapse_to_a_line_that_keeps_the_verdict() {
        const STEPS: usize = 20;
        let failed = 3;
        let mut history = worked_history(STEPS, &|step| {
            if step == failed {
                format!("Error: exit 1\n{}", "assertion failed\n".repeat(200))
            } else {
                "ok\n".repeat(600)
            }
        });

        let shrunk = shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0);
        assert_eq!(
            shrunk,
            STEPS - KEEP_WHOLE_RESULTS,
            "everything past the last {KEEP_WHOLE_RESULTS} results"
        );

        let digests: Vec<&str> = history
            .iter()
            .flat_map(ChatMessage::tool_results)
            .map(|result| result.content.as_str())
            .filter(|content| content.contains("lines elided"))
            .collect();
        assert_eq!(digests.len(), shrunk);
        assert!(
            digests[0].contains("execute `cargo test --lib step0`"),
            "the digest names what ran: {}",
            digests[0]
        );
        assert!(
            digests[0].contains("do not repeat it"),
            "a command with side effects is not offered for a rerun: {}",
            digests[0]
        );
        assert!(
            digests[0].contains("session's transcript"),
            "and where the full output went: {}",
            digests[0]
        );

        let (errors, oks): (Vec<&&str>, Vec<&&str>) =
            digests.iter().partition(|line| line.contains(": error,"));
        assert_eq!(errors.len(), 1, "one command failed, and its line says so");
        assert!(errors[0].contains("step3"), "{}", errors[0]);
        for line in &oks {
            assert!(line.contains(": ok,"), "{line}");
            assert!(
                !line.starts_with("Error:") && !line.contains("error"),
                "a result that succeeded cannot come back reading like one that failed: {line}"
            );
        }

        // The newest results are untouched, and a second pass changes nothing.
        let kept: Vec<String> = history
            .iter()
            .flat_map(ChatMessage::tool_results)
            .skip(shrunk)
            .map(|result| result.content.clone())
            .collect();
        assert_eq!(kept.len(), KEEP_WHOLE_RESULTS);
        assert!(kept.iter().all(|content| content.len() > DIGEST_MIN_CHARS));
        assert_eq!(
            shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0),
            0,
            "a settled history is a fixed point"
        );
    }

    /// Between compactions a pass has to pay for itself. Rewriting one message
    /// in the middle of the history throws away the provider's cached prefix
    /// from there on, so a step that would reclaim a few hundred characters
    /// leaves the history exactly as it is and waits for one that reclaims
    /// something.
    #[test]
    fn a_pass_that_would_reclaim_too_little_rewrites_nothing() {
        let mut history = worked_history(20, &|step| {
            if step == 0 {
                "y".repeat(DIGEST_MIN_CHARS + 200)
            } else {
                "ok".to_string()
            }
        });
        let before: Vec<_> = history
            .iter()
            .map(|message| message.content.clone())
            .collect();

        assert_eq!(
            shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, MIN_RECLAIM_CHARS),
            0
        );
        for (message, original) in history.iter().zip(&before) {
            assert_eq!(&message.content, original, "nothing was rewritten");
        }

        assert_eq!(
            shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0),
            1,
            "the same pass inside a compaction, which pays that cost anyway, still cuts"
        );
    }

    /// A flat floor is not enough on a long history, because what a rewrite
    /// costs grows with the history and the floor does not.
    ///
    /// Here one old result is worth a little more than [`MIN_RECLAIM_CHARS`]
    /// and the conversation behind it is a quarter of a million characters
    /// that all become uncacheable the moment that result is touched. A flat
    /// floor would take that trade. The tail test says wait, and the same pass
    /// inside a compaction, which is paying for the tail regardless, still
    /// cuts.
    #[test]
    fn a_pass_that_would_reclaim_a_sliver_of_a_long_history_waits() {
        let big = MIN_RECLAIM_CHARS + DIGEST_MIN_CHARS;
        let mut history = worked_history(500, &|step| {
            if step == 0 {
                "y".repeat(big)
            } else {
                // Under DIGEST_MIN_CHARS and under PRUNE_RESULT_MAX_CHARS, so
                // none of these is a candidate: the only thing to reclaim is
                // step 0, and all the rest is the tail it would cost.
                "ok\n".repeat(160)
            }
        });
        let tail = crate::llm::estimate_history_tokens(&history);
        assert!(
            crate::llm::estimate_tokens_from_chars(big) < tail / RECLAIM_TAIL_DIVISOR as u64,
            "the fixture has to be a sliver of its own tail: {big} chars against {tail} tokens"
        );

        let before: Vec<_> = history
            .iter()
            .map(|message| message.content.clone())
            .collect();
        assert_eq!(
            shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, MIN_RECLAIM_CHARS),
            0,
            "over the flat floor, under the tail it would invalidate"
        );
        for (message, original) in history.iter().zip(&before) {
            assert_eq!(&message.content, original, "nothing was rewritten");
        }

        assert_eq!(
            shrink_old_results(&mut history, KEEP_WHOLE_RESULTS, 0),
            1,
            "a compaction pass pays for the tail either way and still cuts"
        );
    }

    /// The trigger is a fraction of the window, which is the right rule at 32k
    /// and useless at 500k: 80% of a grok-4.6 window is 400k tokens, and over
    /// 89 benchmark trials nothing ever got near it. Capping the window is
    /// what puts the trigger back where a long session reaches it.
    #[test]
    fn a_large_window_is_capped_so_the_trigger_arrives() {
        const CAP: u32 = 150_000;
        let huge = Some(500_000);
        assert_eq!(effective_window(huge, CAP), Some(CAP));
        assert_eq!(
            effective_window(Some(128_000), CAP),
            Some(128_000),
            "a window under the cap is its own budget"
        );
        assert_eq!(effective_window(huge, 0), huge, "0 means no cap");
        assert_eq!(effective_window(None, CAP), None);

        let measured = |window| Measured {
            tokens: 121_000,
            window,
            bytes: 500_000,
            byte_threshold: 48_000,
            last_prompt: Some(121_000),
        };
        assert_eq!(
            pressure(measured(effective_window(huge, CAP))).level,
            PressureLevel::Critical,
            "121k of a 150k budget compacts"
        );
        assert_eq!(
            pressure(measured(huge)).level,
            PressureLevel::Ok,
            "and the uncapped window is what let it sail past"
        );

        let budget = Budget {
            window: effective_window(huge, CAP),
            byte_threshold: 48_000,
        };
        assert_eq!(
            budget.low_water_tokens(),
            60_000,
            "a pass still cuts to half the trigger"
        );
    }

    /// What the whole thing is for, on a session shaped like the ones the
    /// benchmark ran: 60 steps of shell work, a third of them producing real
    /// output. Prints the prompt sizes so the numbers in the notes are
    /// reproducible with `cargo test -- --nocapture`.
    #[test]
    fn a_long_session_sends_a_fraction_of_the_prompt_it_used_to() {
        const STEPS: usize = 60;
        const TRIGGER: u64 = 32_000;
        let output = |step: usize| {
            if step.is_multiple_of(3) {
                format!(
                    "running step {step}\n{}",
                    "warning: unused variable\n".repeat(500)
                )
            } else {
                format!("step {step} ok\n")
            }
        };

        // Two runs of the same session: one that never shrinks anything
        // (compaction needs 400k on this model), one that runs the pass the
        // loop runs.
        let mut before = vec![ChatMessage::system("you are wizard")];
        let mut after = vec![ChatMessage::system("you are wizard")];
        let (mut before_total, mut after_total) = (0u64, 0u64);
        for step in 0..STEPS {
            for history in [&mut before, &mut after] {
                let call = ToolCall::new(
                    "execute",
                    json!({ "command": format!("cargo test --lib step{step}") }),
                );
                let id = call.id.clone();
                let mut assistant = ChatMessage::assistant("");
                assistant.push_tool_call(call);
                history.push(assistant);
                history.push(ChatMessage::tool_result(&id, "execute", output(step)));
            }
            if crate::llm::estimate_history_tokens(&after) >= TRIGGER {
                shrink_old_results(&mut after, KEEP_WHOLE_RESULTS, MIN_RECLAIM_CHARS);
            }
            before_total += crate::llm::estimate_history_tokens(&before);
            after_total += crate::llm::estimate_history_tokens(&after);
        }

        let before_last = crate::llm::estimate_history_tokens(&before);
        let after_last = crate::llm::estimate_history_tokens(&after);
        println!(
            "{STEPS} steps: prompt per call {} -> {} tokens on average, \
             {before_last} -> {after_last} at the last step",
            before_total / STEPS as u64,
            after_total / STEPS as u64
        );
        assert!(
            after_total * 3 < before_total * 2,
            "the average prompt is down by a third, over a run whose first half \
             never reaches the trigger: {} -> {}",
            before_total / STEPS as u64,
            after_total / STEPS as u64
        );
        assert!(
            after_last < before_last / 3,
            "and the prompt stops growing: {before_last} -> {after_last} at the last step"
        );
    }

    /// The reported prompt size is what trips auto-compaction, and only
    /// against a window the provider actually named. An estimate must not,
    /// or the system prompt alone would compact a fresh session.
    #[test]
    fn only_a_reported_prompt_against_a_known_window_is_critical() {
        let known = Measured {
            tokens: 90_000,
            window: Some(100_000),
            bytes: 10,
            byte_threshold: 48_000,
            last_prompt: Some(90_000),
        };
        assert_eq!(pressure(known).level, PressureLevel::Critical);
        assert_eq!(
            pressure(Measured {
                last_prompt: None,
                ..known
            })
            .level,
            PressureLevel::High,
            "an estimate reaches the soft bands and stops there"
        );
        assert_eq!(
            pressure(Measured {
                bytes: 100_000,
                window: None,
                ..known
            })
            .level,
            PressureLevel::Critical,
            "with no window the byte proxy is the gate"
        );
    }

    /// A reported prompt is the previous request's size. What was added since
    /// (the reply and its tool results) is in the next request, so it counts.
    #[test]
    fn a_reading_counts_what_was_added_since_the_last_report() {
        let mut history = vec![
            ChatMessage::system("you are wizard"),
            ChatMessage::user("go"),
        ];
        let before = measure(&history, Some(70_000), Some(100_000), 48_000);
        assert_eq!(before.tokens, 70_000);
        assert_eq!(before.level, PressureLevel::High);

        history.push(ChatMessage::assistant("running it"));
        history.push(ChatMessage::tool_result(
            "id",
            "execute",
            "x".repeat(60_000),
        ));
        let after = measure(&history, Some(70_000), Some(100_000), 48_000);
        assert!(after.tokens > 85_000, "{}", after.tokens);
        assert_eq!(
            after.level,
            PressureLevel::Critical,
            "70k reported plus 15k of new tool output is over the 80k trigger"
        );
    }

    /// With no window the byte ceiling is the gate, and the system prompt is
    /// not part of what it measures: no pass can cut it, so a prompt larger
    /// than the ceiling must not read critical on every step.
    #[test]
    fn the_byte_measure_leaves_the_system_prompt_out() {
        let mut history = vec![
            ChatMessage::system("s".repeat(50_000)),
            ChatMessage::user("go"),
        ];
        let reading = measure(&history, None, None, 48_000);
        assert_eq!(reading.level, PressureLevel::Ok, "{reading:?}");
        history.push(ChatMessage::user("x".repeat(48_001)));
        assert_eq!(
            measure(&history, None, None, 48_000).level,
            PressureLevel::Critical
        );
    }

    /// Provider that records every summary request and answers from a script:
    /// `Err(status)` fails the call, `Ok(())` summarizes. Requests over
    /// `limit` characters are refused as a context overflow.
    struct Counting {
        script: std::sync::Mutex<std::collections::VecDeque<Result<(), u16>>>,
        limit: usize,
        seen: std::sync::Mutex<Vec<String>>,
    }

    impl Counting {
        fn new(limit: usize, script: Vec<Result<(), u16>>) -> Arc<Self> {
            Arc::new(Self {
                script: std::sync::Mutex::new(script.into()),
                limit,
                seen: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn calls(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for Counting {
        async fn health(&self) -> Result<()> {
            Ok(())
        }

        async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
            Ok(true)
        }

        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        async fn chat_stream(&self, request: ChatRequest) -> Result<ChatStream> {
            let blob = request.messages[1].text();
            let size = blob.len();
            self.seen.lock().unwrap().push(blob);
            if size > self.limit {
                return Err(ProviderError::http(400, "prompt is too long").into());
            }
            if let Some(Err(status)) = self.script.lock().unwrap().pop_front() {
                return Err(ProviderError::http(status, "scripted failure").into());
            }
            let chunk = ChatChunk {
                message: Some(ChatMessage::assistant("a terse note")),
                images: Vec::new(),
                thinking: false,
                done: true,
                done_reason: None,
                eval_count: None,
                prompt_eval_count: None,
                cache: CacheTokens::NONE,
                reasoning_eval_count: None,
                billed_ticks: None,
                ..ChatChunk::default()
            };
            Ok(Box::pin(futures_util::stream::once(
                async move { Ok(chunk) },
            )))
        }

        fn label(&self) -> String {
            "counting".to_string()
        }
    }

    /// The history a few steps of parallel calls leave: `per` results of
    /// `chars` characters on one tool message per step, behind a request.
    fn batches(steps: usize, per: usize, chars: usize) -> Vec<ChatMessage> {
        let mut history = vec![
            ChatMessage::system("you are wizard"),
            ChatMessage::user("do it"),
        ];
        for step in 0..steps {
            let mut assistant = ChatMessage::assistant("");
            let mut results = Vec::new();
            for part in 0..per {
                let call = ToolCall::new(
                    "execute",
                    json!({ "command": format!("make s{step}p{part}") }),
                );
                results.push(ContentBlock::tool_result(
                    &call.id,
                    "execute",
                    "x".repeat(chars),
                ));
                assistant.push_tool_call(call);
            }
            history.push(assistant);
            history.push(ChatMessage::new(Role::Tool, results));
        }
        history
    }

    /// A working history with a real request in front of it.
    fn requested(request: &str, steps: usize, chars: usize) -> Vec<ChatMessage> {
        let mut history =
            worked_history(steps, &|step| format!("step {step} {}", "x".repeat(chars)));
        history.insert(1, ChatMessage::user(request));
        history
    }

    fn block_texts(note: &ChatMessage) -> Vec<&str> {
        note.content
            .iter()
            .filter_map(ContentBlock::as_text)
            .collect()
    }

    /// The span of a full 128k window is one summary call, not
    /// a couple of dozen small chunks.
    #[tokio::test]
    async fn a_span_that_fits_half_the_window_is_one_call() {
        let provider = Counting::new(usize::MAX, Vec::new());
        let client: Arc<dyn LlmProvider> = provider.clone();
        let budget = Budget {
            window: Some(128_000),
            byte_threshold: 48_000,
        };
        // Five steps of four 28k results: 140k tokens in eleven messages, the
        // shape that took 23 calls.
        let mut history = batches(5, 4, 28_000);

        let compacted = compact(&mut history, Anchor::Conversation, budget, &client, "m").await;

        assert_eq!(compacted.outcome, CompactOutcome::Summarized(9));
        assert_eq!(provider.calls(), 1);
        let seen = provider.seen.lock().unwrap();
        assert!(
            seen[0].contains("[execute `make s0p0`]"),
            "the summarizer is shown the calls, not only their output"
        );
        assert!(
            seen[0].len() < 16 * (PRUNE_RESULT_MAX_CHARS + 200),
            "and each result at its head and tail, not whole: {}",
            seen[0].len()
        );
    }

    /// A span larger than one call is still summarized whole, as a rolling
    /// summary, and the bar is told how many calls that is.
    #[tokio::test]
    async fn a_span_larger_than_one_call_rolls() {
        let provider = Counting::new(usize::MAX, Vec::new());
        let client: Arc<dyn LlmProvider> = provider.clone();
        let budget = Budget {
            window: Some(10_000),
            byte_threshold: 48_000,
        };
        let mut history = requested("do it", 20, 6_000);
        let reports = std::sync::Mutex::new(Vec::new());
        let report = |done: u32, total: u32| reports.lock().unwrap().push((done, total));

        let compacted = super::compact(
            &mut history,
            Pass {
                report: &report,
                ..pass(Anchor::Conversation, budget, &client, "m")
            },
        )
        .await;

        assert!(matches!(compacted.outcome, CompactOutcome::Summarized(_)));
        let calls = provider.calls();
        assert!(calls > 1, "{calls}");
        let seen = provider.seen.lock().unwrap();
        assert!(seen[1].starts_with("[Progress summary of the transcript so far]\na terse note"));
        let reports = reports.lock().unwrap();
        assert_eq!(reports.first(), Some(&(0, calls as u32)));
        assert_eq!(reports.last(), Some(&(calls as u32, calls as u32)));
    }

    /// The window a pass is told about can be wrong. When the summarizer
    /// itself says the prompt is too long, the chunks are halved and the
    /// summary starts again, a bounded number of times.
    #[tokio::test]
    async fn a_summary_refused_as_too_long_is_retried_in_smaller_chunks() {
        let budget = Budget {
            window: Some(128_000),
            byte_threshold: 48_000,
        };
        // The span renders to about 131k characters; the summarizer takes 100k.
        let provider = Counting::new(100_000, Vec::new());
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut history = batches(5, 4, 28_000);
        let compacted = compact(&mut history, Anchor::Conversation, budget, &client, "m").await;
        assert!(
            matches!(compacted.outcome, CompactOutcome::Summarized(_)),
            "{:?}",
            compacted.outcome
        );
        assert!(
            provider
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|blob| blob.len() > 100_000)
        );

        // A summarizer that takes nothing ends the pass after three sizes.
        let provider = Counting::new(10, Vec::new());
        let client: Arc<dyn LlmProvider> = provider.clone();
        let mut history = batches(5, 4, 28_000);
        let compacted = compact(&mut history, Anchor::Conversation, budget, &client, "m").await;
        assert!(matches!(
            compacted.outcome,
            CompactOutcome::Truncated { .. }
        ));
        assert_eq!(provider.calls(), 1 + SUMMARY_SHRINKS as usize);
    }

    /// A 429 or a 500 on the summary call is tried again. A 400 is not, and
    /// neither is a reply with nothing in it.
    #[tokio::test]
    async fn a_summary_is_retried_only_when_a_retry_can_help() {
        let run = |script: Vec<Result<(), u16>>| async move {
            let provider = Counting::new(usize::MAX, script);
            let client: Arc<dyn LlmProvider> = provider.clone();
            let mut history = requested("do it", 12, 2_000);
            let compacted =
                compact(&mut history, Anchor::Conversation, budget(), &client, "m").await;
            (compacted, provider.calls(), history)
        };

        let (compacted, calls, _) = run(vec![Err(429), Err(500), Ok(())]).await;
        assert!(matches!(compacted.outcome, CompactOutcome::Summarized(_)));
        assert_eq!(calls, 3);

        let (compacted, calls, _) = run(vec![Err(400)]).await;
        assert!(matches!(
            compacted.outcome,
            CompactOutcome::Truncated { .. }
        ));
        assert_eq!(calls, 1, "a bad request is not retried");

        let (compacted, calls, history) = run(vec![Err(503); 10]).await;
        assert_eq!(calls, 1 + SUMMARY_RETRIES as usize);
        let CompactOutcome::Truncated { count, .. } = compacted.outcome else {
            panic!("{:?}", compacted.outcome);
        };
        // The span is gone, and the note that replaced it says so.
        let note = compacted
            .note
            .expect("a failed summary still leaves a note");
        assert_eq!(history[1].text(), note.text());
        assert!(note.text().starts_with(COMPACT_SUMMARY_HEADING));
        assert!(
            note.text()
                .contains(&format!("{count} earlier messages were dropped")),
            "{}",
            note.text()
        );
        assert!(note.text().contains("scripted failure"), "{}", note.text());
        assert!(note.text().contains("do it"), "the request is still there");
    }

    /// What a note keeps besides the summary: the first user message always,
    /// then the newest that fit, with a mark where some did not; each block
    /// carried into the next note as it stands.
    #[test]
    fn a_note_repeats_what_the_user_said_within_a_budget() {
        let text = |blocks: &[ContentBlock]| -> Vec<String> {
            blocks
                .iter()
                .filter_map(ContentBlock::as_text)
                .map(str::to_string)
                .collect()
        };
        let span = vec![
            ChatMessage::user("the task: never touch protected.txt"),
            ChatMessage::assistant("on it"),
            ChatMessage::user(format!("Tool result for `execute`:\n{}", "o".repeat(900))),
            ChatMessage::user("b".repeat(300)),
            ChatMessage::user("the mission"),
            ChatMessage::user("c".repeat(300)),
            ChatMessage::user("also keep the API stable"),
            ChatMessage::user("also keep the API stable"),
        ];
        let blocks = text(&carried(&span, Some("the mission"), 600, None));
        assert_eq!(
            blocks,
            [
                format!("{REQUEST_TAG}the task: never touch protected.txt"),
                REQUESTS_LEFT_OUT.to_string(),
                format!("{REQUEST_TAG}{}", "c".repeat(300)),
                format!("{REQUEST_TAG}also keep the API stable"),
            ],
            "first, a mark for the gap, then the newest that fit; no tool output, no repeat, \
             not the pinned mission"
        );

        // The next pass reads them back off the note and adds what is new.
        let mut note_blocks = vec![ContentBlock::text(format!(
            "{COMPACT_SUMMARY_HEADING}\nsummary"
        ))];
        note_blocks.extend(carried(&span, None, 600, Some("▸ port it")));
        let next = vec![
            ChatMessage::new(Role::System, note_blocks),
            ChatMessage::user("one more thing"),
        ];
        let blocks = text(&carried(&next, None, 600, None));
        assert_eq!(
            blocks[0],
            format!("{REQUEST_TAG}the task: never touch protected.txt")
        );
        assert_eq!(blocks[1], REQUESTS_LEFT_OUT);
        assert_eq!(
            blocks[blocks.len() - 2],
            format!("{REQUEST_TAG}one more thing")
        );
        assert_eq!(
            blocks[blocks.len() - 1],
            format!("{TODO_TAG}▸ port it"),
            "with no list of the owner's, the one the last note carried stands"
        );
        let fresh = text(&carried(&next, None, 600, Some("✓ port it")));
        assert_eq!(fresh.last().unwrap(), &format!("{TODO_TAG}✓ port it"));
    }

    /// One pasted log must not fill the new context: it is cut to its head
    /// and tail, and the cut says how long the message was.
    #[test]
    fn a_huge_user_message_is_cut_to_half_the_budget() {
        let paste = format!("HEAD {} TAIL", "é".repeat(50_000));
        let span = vec![ChatMessage::user(paste.clone())];
        let blocks = carried(&span, None, 4_000, None);
        let kept = blocks[0]
            .as_text()
            .unwrap()
            .strip_prefix(REQUEST_TAG)
            .unwrap();
        assert_eq!(kept.chars().count(), 2_000);
        assert!(kept.starts_with("HEAD ") && kept.ends_with(" TAIL"));
        assert!(
            kept.contains(&format!(
                "This message was {} characters long",
                paste.chars().count()
            )),
            "{kept}"
        );
        // Carried again under the same budget, it is left as it is.
        let again = carried(
            &[ChatMessage::new(
                Role::System,
                vec![
                    ContentBlock::text(format!("{COMPACT_SUMMARY_HEADING}\ns")),
                    blocks[0].clone(),
                ],
            )],
            None,
            4_000,
            None,
        );
        assert_eq!(again[0].as_text(), blocks[0].as_text());
    }

    /// A history of a few messages can be a full window: four parallel reads
    /// are one message. Having ten messages or fewer does not exempt it from
    /// the budget.
    #[tokio::test]
    async fn a_short_history_over_the_budget_is_still_cut() {
        let mut history = requested("do it", 4, 60_000);
        assert!(history.len() <= KEEP_RECENT);
        let before = crate::llm::estimate_history_tokens(&history);
        let compacted = compact(
            &mut history,
            Anchor::Conversation,
            budget(),
            &stub(),
            "model",
        )
        .await;
        assert!(
            matches!(compacted.outcome, CompactOutcome::Summarized(_)),
            "{:?}",
            compacted.outcome
        );
        assert!(crate::llm::estimate_history_tokens(&history) < before * 2 / 3);
        assert_eq!(
            history[2].role,
            Role::Assistant,
            "the tail opens on the call"
        );
        assert_eq!(history[3].role, Role::Tool, "with its result behind it");
    }

    /// A pass that answers a refused prompt aims for half of what was refused
    /// and, when the tail is one batch of large results that no cut by message
    /// can shrink, cuts those results. Every result keeps its call.
    #[tokio::test]
    async fn a_refused_pass_cuts_into_the_newest_results() {
        let mut assistant = ChatMessage::assistant("");
        let mut results = Vec::new();
        for part in 0..4 {
            let call = ToolCall::new("read_file", json!({ "path": format!("f{part}.rs") }));
            results.push(ContentBlock::tool_result(
                &call.id,
                "read_file",
                "y".repeat(29_000),
            ));
            assistant.push_tool_call(call);
        }
        let mut history = vec![
            ChatMessage::system("you are wizard"),
            ChatMessage::user("read them"),
            assistant,
            ChatMessage::new(Role::Tool, results),
        ];
        let before = crate::llm::estimate_history_tokens(&history);
        let client = stub();

        // Not refused: the newest results are left whole.
        let mut untouched = history.clone();
        compact(&mut untouched, Anchor::Conversation, budget(), &client, "m").await;
        assert!(untouched[3].text().len() >= 4 * 29_000);

        let compacted = super::compact(
            &mut history,
            Pass {
                refused: Some(before),
                ..pass(Anchor::Conversation, budget(), &client, "m")
            },
        )
        .await;

        assert_ne!(compacted.outcome, CompactOutcome::Nothing);
        let after = crate::llm::estimate_history_tokens(&history);
        assert!(after <= before / 2 + 1_000, "{before} -> {after}");
        let calls = history
            .iter()
            .flat_map(ChatMessage::tool_calls)
            .map(|call| call.id.clone())
            .collect::<Vec<_>>();
        let answered = history
            .iter()
            .flat_map(ChatMessage::tool_results)
            .map(|result| result.tool_use_id.clone())
            .collect::<Vec<_>>();
        assert_eq!(calls, answered, "every call still has its result");
        assert!(
            history
                .iter()
                .any(|m| m.text().contains(PRUNE_OMISSION_MARKER))
        );

        // A second refusal of the smaller prompt halves it again.
        let compacted = super::compact(
            &mut history,
            Pass {
                refused: Some(after),
                ..pass(Anchor::Conversation, budget(), &client, "m")
            },
        )
        .await;
        assert_ne!(compacted.outcome, CompactOutcome::Nothing);
        assert!(crate::llm::estimate_history_tokens(&history) < after);
    }

    /// A summary stream that never says anything.
    struct Stalled;

    #[async_trait::async_trait]
    impl LlmProvider for Stalled {
        async fn health(&self) -> Result<()> {
            Ok(())
        }

        async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
            Ok(true)
        }

        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        async fn chat_stream(&self, _request: ChatRequest) -> Result<ChatStream> {
            Ok(Box::pin(futures_util::stream::pending()))
        }

        fn label(&self) -> String {
            "stalled".to_string()
        }
    }

    /// The free passes shrink results before the summary is asked for, so a
    /// cancel has something to undo even though the call returned nothing.
    #[tokio::test]
    async fn a_cancel_ends_a_stalled_summary_and_leaves_the_history_alone() {
        let client: Arc<dyn LlmProvider> = Arc::new(Stalled);
        let mut history = batches(12, 2, 40_000);
        let before = serde_json::to_value(&history).unwrap();
        let cancel = crate::agent::CancelHandle::default();

        let run = super::compact(
            &mut history,
            Pass {
                cancel: Some(&cancel),
                ..pass(Anchor::Conversation, budget(), &client, "m")
            },
        );
        let interrupt = async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            cancel.cancel();
        };
        let (compacted, ()) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            futures_util::future::join(run, interrupt),
        )
        .await
        .expect("the cancel ends the pass");

        assert_eq!(compacted.outcome, CompactOutcome::Cancelled);
        assert!(compacted.note.is_none());
        assert_eq!(serde_json::to_value(&history).unwrap(), before);
    }

    /// The whole note, as the model reads it after a pass.
    #[tokio::test]
    async fn a_note_is_the_summary_then_the_request_then_the_todo_list() {
        let client = stub();
        let mut history = requested("port the parser; never touch protected.txt", 12, 2_000);
        let compacted = super::compact(
            &mut history,
            Pass {
                todos: Some("▸ port the lexer\n☐ write the report".to_string()),
                ..pass(Anchor::Conversation, budget(), &client, "m")
            },
        )
        .await;
        let note = compacted.note.expect("a note");
        assert_eq!(
            block_texts(&note),
            [
                "[Compacted progress summary]\neverything so far",
                "\n\n[User message, word for word]\nport the parser; never touch protected.txt",
                "\n\n[Todo list when this note was written]\n▸ port the lexer\n☐ write the report",
            ]
        );
        assert_eq!(
            note_summary(&note),
            Some("[Compacted progress summary]\neverything so far")
        );
        assert_eq!(note_summary(&ChatMessage::user("hello")), None);
    }

    #[test]
    fn chunks_cut_on_character_boundaries_and_are_never_empty() {
        assert_eq!(chunks("", 10), [""]);
        assert_eq!(chunks("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(chunks("ééé", 3), ["é", "é", "é"]);
        assert_eq!(chunks("ééé", 1), ["é", "é", "é"]);
    }
}

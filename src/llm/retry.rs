//! When to try a failed request again: the server's `Retry-After`, and the
//! jittered backoff ladder when there is none.

use std::time::{Duration, SystemTime};

use super::ProviderError;

/// Hard cap on a server-stated `Retry-After`. A hostile or buggy header must
/// not be able to park a turn for an hour: past two minutes we stop believing
/// the header and fall back to our own backoff ladder, which will come round
/// again soon enough.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// A wait the server itself asked for (HTTP `Retry-After`), already capped at
/// [`MAX_RETRY_AFTER`]. The agent's retry loop treats it as a floor: retrying
/// before a 429's stated deadline just burns another billed prompt.
///
/// It rides the `anyhow` chain *underneath* the [`ProviderError`] rather than
/// living on it as a field, so the provider error stays the head of the chain
/// and the message users see is unchanged. Reach it with
/// `err.downcast_ref::<RetryAfter>()`, the same way `ProviderError` is
/// reached.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("server asked to wait {}s before retrying", .0.as_secs())]
pub struct RetryAfter(pub Duration);

/// Parse an HTTP `Retry-After` header value, in either form the spec allows:
/// delta-seconds (`120`) or an HTTP-date (`Wed, 21 Oct 2015 07:28:00 GMT`).
/// `now` is the reference the date form is measured against: the caller
/// passes `SystemTime::now()`; tests pass a fixed instant.
///
/// The result is always clamped into `0..=`[`MAX_RETRY_AFTER`]: a date in the
/// past means "retry now", and a date far in the future is not allowed to
/// park the turn. Anything unparseable yields `None`, which falls back to the
/// agent's own backoff.
pub fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    // delta-seconds: the overwhelmingly common form, and the only one most
    // APIs send.
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(MAX_RETRY_AFTER));
    }
    let deadline = parse_http_date(value)?;
    // A deadline already in the past is not an error, it is "go ahead".
    let wait = deadline.duration_since(now).unwrap_or(Duration::ZERO);
    Some(wait.min(MAX_RETRY_AFTER))
}

/// Parse an HTTP-date. IMF-fixdate is what servers actually send; the RFC
/// 2822 spellings with a numeric offset are accepted too because proxies
/// sometimes rewrite the zone.
pub(super) fn parse_http_date(value: &str) -> Option<SystemTime> {
    use chrono::{NaiveDateTime, TimeZone, Utc};

    let stamp = chrono::DateTime::parse_from_rfc2822(value)
        .map(|parsed| parsed.timestamp())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(value, "%a, %d %b %Y %H:%M:%S GMT")
                .map(|naive| Utc.from_utc_datetime(&naive).timestamp())
        })
        .ok()?;
    // Pre-epoch dates are nonsense here and would underflow the addition.
    let seconds = u64::try_from(stamp).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

/// The `Retry-After` a response carried, if it sent a usable one. Providers
/// call this before consuming the response body, then hand the result to
/// [`http_error_with_retry_after`].
pub fn retry_after_from_headers(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

/// Typed error for a non-success HTTP `status` that also carries the server's
/// `Retry-After` when it sent one. The [`ProviderError`] stays the head of
/// the chain (so `is_transient` and the user-facing message are unchanged);
/// the [`RetryAfter`] rides underneath for the agent's retry loop.
pub fn http_error_with_retry_after(
    status: u16,
    message: impl Into<String>,
    retry_after: Option<Duration>,
) -> anyhow::Error {
    let error = ProviderError::http(status, message);
    match retry_after {
        Some(delay) => anyhow::Error::new(RetryAfter(delay)).context(error),
        None => anyhow::Error::new(error),
    }
}

/// Extra window spread over a server-stated `Retry-After`. The server's time
/// is a floor we must not retry *before*, so the jitter is added on top of it
/// rather than sampled from zero; a second is enough to unbunch a fleet
/// without meaningfully delaying anyone.
pub const RETRY_AFTER_JITTER: Duration = Duration::from_millis(1_000);

/// How long to wait before retry attempt `attempt` (0-based) against an LLM
/// endpoint, given the configured backoff ladder and whatever the server said.
///
/// Two things happen here that a plain `min(max, base * 2^attempt)` does not.
///
/// **A server-stated [`RetryAfter`] raises the floor.** A 429 that names a
/// deadline is the endpoint telling us when it will serve us again; retrying
/// earlier just re-bills the whole prompt for another 429. So it is taken as
/// a lower bound on the wait, capped at [`MAX_RETRY_AFTER`] so a hostile or
/// buggy header cannot park a turn for an hour. It does not *replace* the
/// ladder: a `Retry-After: 0` (or an HTTP-date already in the past, which
/// parses to the same zero) would otherwise hand a misconfigured proxy full
/// control of the cadence and pin the loop at sub-second retries no matter
/// how many attempts had already failed.
///
/// **Jitter above a floor.** The ladder alone is deterministic, so a fleet of
/// workers or a batch of parallel subagents pointed at one endpoint retry in
/// lockstep: they fail together, sleep the same number of seconds, and hit it
/// together again. Sampling uniformly from `[base, ceiling]` spreads them
/// out. The draw starts at `base_secs` rather than at zero (AWS's "full
/// jitter") because full jitter assumes many callers sharing one endpoint: for
/// the single interactive user this usually is, it turns the configured
/// `retry_base_secs` into an average of half that and can re-hit a
/// rate-limited endpoint milliseconds after it said no.
pub fn retry_delay(
    attempt: u32,
    base_secs: u64,
    max_secs: u64,
    retry_after: Option<Duration>,
) -> Duration {
    let ladder = ladder_delay(attempt, base_secs, max_secs);
    match retry_after {
        // Capped when parsed; capped again here so a hand-built value cannot
        // slip past this function.
        Some(after) => {
            after.min(MAX_RETRY_AFTER).max(ladder) + scale(RETRY_AFTER_JITTER, unit_random())
        }
        None => ladder,
    }
}

/// The backoff ladder's own wait for `attempt`: a uniform draw from
/// `[base_secs, min(max_secs, base_secs * 2^attempt)]`.
pub(super) fn ladder_delay(attempt: u32, base_secs: u64, max_secs: u64) -> Duration {
    let ceiling = max_secs.min(base_secs.saturating_mul(2u64.saturating_pow(attempt)));
    // A ladder configured with `max < base` (and the zero ladder the tests
    // use) still has to produce a coherent window.
    let floor = base_secs.min(ceiling);
    Duration::from_secs(floor) + scale(Duration::from_secs(ceiling - floor), unit_random())
}

/// `window` scaled by `fraction` (`0.0..1.0`), at millisecond resolution,
/// fine enough that two retriers drawing at the same moment land on different
/// values.
pub(super) fn scale(window: Duration, fraction: f64) -> Duration {
    Duration::from_millis((window.as_millis() as f64 * fraction) as u64)
}

/// A uniform random `f64` in `[0.0, 1.0)`, drawn from the OS entropy source.
/// `getrandom` is already a dependency (OAuth PKCE, sync keys) and the project
/// takes no `rand` dependency, so this is the cheapest honest source.
pub(super) fn unit_random() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        // Entropy unavailable (a locked-down sandbox with no /dev/urandom):
        // take the full window rather than a fixed fraction, so a failed draw
        // becomes a longer wait and never a thundering herd at zero.
        return 1.0;
    }
    // 53 bits is the whole f64 mantissa, so the division is exact.
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

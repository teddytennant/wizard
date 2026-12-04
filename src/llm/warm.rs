//! The longest one tool call may hold the next model request back.
//!
//! A prompt cache entry lives a fixed time after its last use. When a run's
//! cache is the 5-minute kind (see the claude-code provider's
//! `prefer_short_cache`), a build that blocks one step past that lets the
//! whole conversation expire, and the next request writes all of it again:
//! one such step cost more than the short cache saved over a whole run. Tools
//! that wait (a foreground `execute`, `task_output` with a wait) stop at this
//! limit instead and hand back, so the next request reads the cache rather
//! than rewriting it. Unset, waits are what the tool asked for.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static LIMIT_SECS: AtomicU64 = AtomicU64::new(0);

/// Cap every tool wait in this process at `limit` from now on.
pub fn hold(limit: Duration) {
    LIMIT_SECS.store(limit.as_secs().max(1), Ordering::Relaxed);
}

/// `wait`, or less when a cache has to be kept warm.
pub fn cap(wait: Duration) -> Duration {
    capped(LIMIT_SECS.load(Ordering::Relaxed), wait)
}

fn capped(limit_secs: u64, wait: Duration) -> Duration {
    match limit_secs {
        0 => wait,
        secs => wait.min(Duration::from_secs(secs)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_is_capped_only_once_a_limit_is_held() {
        let ten = Duration::from_secs(600);
        assert_eq!(capped(0, ten), ten);
        assert_eq!(capped(200, ten), Duration::from_secs(200));
        assert_eq!(
            capped(200, Duration::from_secs(30)),
            Duration::from_secs(30)
        );
    }
}

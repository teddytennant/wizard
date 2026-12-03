//! A prompt that approves file or command access can open under the user's hands. A key that
//! was on its way to the composer must not answer it.

use std::time::{Duration, Instant};

/// How long a prompt has to be on screen, with nothing typed, before a key can answer it.
pub const QUIET: Duration = Duration::from_millis(500);

/// The wait in front of a prompt's keys. A look calls [`Quiet::opened`] when a prompt comes on
/// screen and asks [`Quiet::allows`] for each key and each paste before the prompt sees it.
/// Esc and Ctrl+C are not asked: refusing is always safe.
#[derive(Clone, Copy, Debug)]
pub struct Quiet {
    wait: Duration,
    until: Instant,
}

impl Default for Quiet {
    fn default() -> Self {
        Self::new(QUIET)
    }
}

impl Quiet {
    /// Nothing is guarded until a prompt opens. Tests pass `Duration::ZERO` for no wait.
    pub fn new(wait: Duration) -> Self {
        let until = Instant::now();
        Self { wait, until }
    }

    /// A prompt has just come on screen.
    pub fn opened(&mut self) {
        self.until = Instant::now() + self.wait;
    }

    /// Whether a key or paste arriving now may reach the prompt. One that comes too soon is
    /// dropped and starts the wait again, so typing through the moment answers nothing.
    pub fn allows(&mut self) -> bool {
        self.allows_at(Instant::now())
    }

    fn allows_at(&mut self, now: Instant) -> bool {
        if now < self.until {
            self.until = now + self.wait;
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_count_only_after_a_quiet_half_second() {
        let mut quiet = Quiet::default();
        assert!(quiet.allows(), "no prompt has opened, so nothing waits");
        quiet.opened();
        let opened = quiet.until - QUIET;
        // someone typing through the moment it opens: each key starts the wait again
        let mut at = opened;
        for _ in 0..6 {
            at += QUIET / 2;
            assert!(!quiet.allows_at(at));
        }
        assert!(!quiet.allows_at(at + QUIET - Duration::from_millis(1)));
        // that last key was early too, so the half second runs from it
        let at = at + QUIET - Duration::from_millis(1);
        assert!(quiet.allows_at(at + QUIET));
        assert!(quiet.allows_at(at + QUIET), "and it stays open");
    }

    #[test]
    fn no_wait_lets_the_first_key_through() {
        let mut quiet = Quiet::new(Duration::ZERO);
        quiet.opened();
        assert!(quiet.allows());
    }
}

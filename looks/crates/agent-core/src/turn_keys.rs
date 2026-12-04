//! The keys that act on a running turn, the same in every look: Ctrl+B moves the command the turn
//! waits on to the background, Ctrl+Enter sends what is typed now. Ctrl+X then Ctrl+B or Ctrl+S
//! are the same two for a terminal that cannot send Ctrl+Enter, and for tmux, which keeps
//! Ctrl+B for itself. These are Claude Code's keys.

/// A key as far as this module cares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chord {
    CtrlB,
    CtrlEnter,
    CtrlS,
    CtrlX,
    Other,
}

/// What a look does with a key it fed to [`TurnKeys::feed`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Feed {
    /// Not ours: handle the key as usual.
    Pass,
    /// Ours and nothing to do yet (the first half of a chord).
    Eat,
    /// Send what is typed to the running turn now: `Request::Steer`, then `Request::Background`.
    SendNow,
    /// `Request::Background`.
    Background,
}

/// Remembers a Ctrl+X while it waits for its second key.
#[derive(Default, Debug)]
pub struct TurnKeys {
    after_x: bool,
}

impl TurnKeys {
    /// Feed every key while a turn runs; keys outside a running turn are not ours.
    pub fn feed(&mut self, key: Chord) -> Feed {
        match (std::mem::take(&mut self.after_x), key) {
            (_, Chord::CtrlEnter) | (true, Chord::CtrlS) => Feed::SendNow,
            (_, Chord::CtrlB) | (true, Chord::CtrlX) => Feed::Background,
            (_, Chord::CtrlX) => {
                self.after_x = true;
                Feed::Eat
            }
            _ => Feed::Pass,
        }
    }
}

/// The hint under a running command. tmux swallows the first Ctrl+B, so there it is pressed twice.
pub fn background_hint() -> &'static str {
    if std::env::var_os("TMUX").is_some() {
        "ctrl+b ctrl+b to run in background"
    } else {
        "ctrl+b to run in background"
    }
}

/// The hint on a message waiting behind the turn.
pub const SEND_NOW_HINT: &str = "ctrl+x ctrl+s to send now";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_direct_keys_and_the_chords() {
        let mut keys = TurnKeys::default();
        assert_eq!(keys.feed(Chord::CtrlB), Feed::Background);
        assert_eq!(keys.feed(Chord::CtrlEnter), Feed::SendNow);
        assert_eq!(
            keys.feed(Chord::CtrlS),
            Feed::Pass,
            "Ctrl+S alone is not ours"
        );
        assert_eq!(keys.feed(Chord::CtrlX), Feed::Eat);
        assert_eq!(keys.feed(Chord::CtrlS), Feed::SendNow);
        assert_eq!(keys.feed(Chord::CtrlX), Feed::Eat);
        assert_eq!(keys.feed(Chord::CtrlX), Feed::Background);
    }

    #[test]
    fn a_key_between_breaks_the_chord() {
        let mut keys = TurnKeys::default();
        assert_eq!(keys.feed(Chord::CtrlX), Feed::Eat);
        assert_eq!(keys.feed(Chord::Other), Feed::Pass);
        assert_eq!(keys.feed(Chord::CtrlS), Feed::Pass);
    }
}

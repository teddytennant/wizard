//! A command's reply that arrives while a turn runs.
//!
//! A command typed mid-turn (`/usage`, wizard's `DuringTurn::Now` ones) is answered with a
//! notice. In the transcript it lands under the message the model is still writing into, which
//! keeps growing above it, so the answer stays pinned at the bottom for the rest of the turn.
//! A look shows it in a panel over the composer instead. Esc closes the panel and goes no
//! further, any other key closes it and is handled as usual, and so does the turn ending.
//! Outside a turn there is no panel: the reply goes in the transcript, where what comes after
//! buries it.

use crate::{commands, DuringTurn, NoticeLevel, SlashCommand};

#[derive(Debug, Default)]
pub struct ReplyPanel {
    /// Commands sent beside the turn whose reply has not come.
    waiting: usize,
    text: Option<String>,
}

impl ReplyPanel {
    /// The look is about to send `text` to wizard. When a turn is running (`busy`) and wizard
    /// answers that command beside it, its reply is next.
    pub fn sent(&mut self, advertised: &[SlashCommand], text: &str, busy: bool) {
        if busy && commands::during_turn(advertised, text) == DuringTurn::Now {
            self.waiting += 1;
        }
    }

    /// Take a notice for the panel. `false` means it is not the reply to a command sent
    /// beside the turn and belongs in the transcript.
    pub fn reply(&mut self, level: NoticeLevel, text: &str) -> bool {
        if self.waiting == 0 || level != NoticeLevel::Info || text.trim().is_empty() {
            return false;
        }
        self.waiting -= 1;
        self.text = Some(text.trim_end().to_string());
        true
    }

    /// What to show, if the panel is open.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Esc: closes the panel and returns `true`, so the key does nothing else. With no panel it
    /// returns `false` and the key is the look's.
    pub fn esc(&mut self) -> bool {
        self.text.take().is_some()
    }

    /// Any other key: the panel closes, and the key is handled as usual.
    pub fn close(&mut self) {
        self.text = None;
    }

    /// The turn or the session ended: the panel closes and no reply is waited for.
    pub fn end(&mut self) {
        self.text = None;
        self.waiting = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<SlashCommand> {
        let c = |name: &str, during_turn| SlashCommand {
            name: name.into(),
            during_turn,
            ..Default::default()
        };
        vec![
            c("usage", DuringTurn::Now),
            c("effort", DuringTurn::AtEnd),
            c("compact", DuringTurn::Wait),
        ]
    }

    #[test]
    fn a_reply_to_a_command_sent_mid_turn_opens_the_panel() {
        let mut p = ReplyPanel::default();
        p.sent(&table(), "/usage", true);
        assert!(p.reply(NoticeLevel::Info, "plan 1\nplan 2\n"));
        assert_eq!(p.text(), Some("plan 1\nplan 2"));
    }

    #[test]
    fn outside_a_turn_or_for_other_commands_there_is_no_panel() {
        let mut p = ReplyPanel::default();
        p.sent(&table(), "/usage", false);
        p.sent(&table(), "/effort high", true);
        p.sent(&table(), "/compact", true);
        p.sent(&table(), "hello", true);
        assert!(!p.reply(NoticeLevel::Info, "a\nb"));
        assert_eq!(p.text(), None);
    }

    #[test]
    fn only_info_takes_a_waiting_reply() {
        let mut p = ReplyPanel::default();
        p.sent(&table(), "/usage", true);
        assert!(!p.reply(NoticeLevel::Warn, "retrying"));
        assert!(p.reply(NoticeLevel::Info, "answer"));
        assert!(!p.reply(NoticeLevel::Info, "one more"));
    }

    #[test]
    fn esc_closes_once_a_key_closes_and_the_end_forgets_what_waits() {
        let mut p = ReplyPanel::default();
        assert!(!p.esc());
        p.sent(&table(), "/usage", true);
        p.close();
        assert!(p.reply(NoticeLevel::Info, "typed before the answer came"));
        assert!(p.esc());
        assert!(!p.esc());
        p.sent(&table(), "/usage", true);
        p.end();
        assert!(!p.reply(NoticeLevel::Info, "late"));
    }
}

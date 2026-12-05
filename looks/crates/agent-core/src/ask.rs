//! The smallest permission prompt: one line that names the call and takes `y`, `n` or `a`.
//!
//! For a look whose original has no approval dialog to copy. A look changes the screen, not
//! what wizard asks before it does: every [`Event::Permission`](crate::Event) is put to the
//! person, and this is the least a look can do about it. The look draws [`Asks::what`] and
//! [`Asks::keys`] in its own colours, and hands every key and paste here while
//! [`Asks::open`] says a prompt is up.

use std::collections::VecDeque;

use crate::permit;
use crate::quiet::Quiet;
use crate::{DecideScope, PermissionRequest, Request};

/// The requests waiting for an answer, oldest first, and the wait in front of their keys.
#[derive(Debug, Default)]
pub struct Asks {
    waiting: VecDeque<PermissionRequest>,
    quiet: Quiet,
}

impl Asks {
    /// A prompt whose keys count after `quiet`. Tests pass one with no wait.
    pub fn new(quiet: Quiet) -> Self {
        Self {
            waiting: VecDeque::new(),
            quiet,
        }
    }

    /// Wizard asked. The request joins the line, and comes on screen when it is first in it.
    pub fn push(&mut self, request: PermissionRequest) {
        if self.waiting.is_empty() {
            self.quiet.opened();
        }
        self.waiting.push_back(request);
    }

    /// A prompt is on screen and owns the keys.
    pub fn open(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// What is being asked about, on one line: `run rm -rf build`, `edit_file src/main.rs`.
    pub fn what(&self) -> Option<String> {
        let request = self.waiting.front()?;
        let target = request.title.lines().next().unwrap_or_default();
        Some(match request.tool.as_str() {
            "execute" | "Bash" | "bash" | "shell" => format!("run {target}"),
            // the plan itself is in the transcript above
            "ExitPlanMode" | "exit_plan" | "exit_plan_mode" => "build this plan".to_string(),
            "" => format!("allow {target}"),
            tool => format!("{tool} {target}"),
        })
    }

    /// The change the prompt would make to its file, cut at `room` rows, when it is an edit or a
    /// write: the same lines in every look.
    pub fn preview(&self, room: usize) -> Option<crate::permit::Preview> {
        crate::permit::preview(self.waiting.front()?, room)
    }

    /// The keys that answer it, as every look words them: `y/1 allow · a/2 always allow · n/3 deny`.
    /// `a` is offered only when wizard has a rule to remember.
    pub fn keys(&self) -> String {
        let Some(request) = self.waiting.front() else {
            return String::new();
        };
        permit::choices(request)
            .iter()
            .enumerate()
            .map(|(i, (answer, key, _))| format!("{key}/{} {}", i + 1, answer.label()))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// A key typed while the prompt is open. The answer to send, when the key gave one. Every
    /// key is taken: nothing typed at a prompt reaches the composer. One that comes before the
    /// prompt has been up for the quiet wait answers nothing and starts the wait again.
    pub fn key(&mut self, key: char) -> Option<Request> {
        if !self.quiet.allows() {
            return None;
        }
        let choices = permit::choices(self.waiting.front()?);
        let typed = key.to_ascii_lowercase();
        let picked = match typed.to_digit(10) {
            Some(n) => choices.get((n as usize).checked_sub(1)?),
            None => choices.iter().find(|(_, k, _)| *k == typed),
        }?;
        match picked.0 {
            permit::Answer::Allow => self.answer(true, DecideScope::Once),
            permit::Answer::Always => self.answer(true, DecideScope::Always),
            permit::Answer::Deny => self.answer(false, DecideScope::Once),
        }
    }

    /// Esc or Ctrl+C: no. Refusing is always safe, so it does not wait.
    pub fn refuse(&mut self) -> Option<Request> {
        self.answer(false, DecideScope::Once)
    }

    /// Pasted text never answers a prompt, and counts as typing through it.
    pub fn paste(&mut self) {
        self.quiet.opened();
    }

    /// The turn is over, so nothing is waiting on these any more.
    pub fn clear(&mut self) {
        self.waiting.clear();
    }

    fn answer(&mut self, allow: bool, scope: DecideScope) -> Option<Request> {
        let request = self.waiting.pop_front()?;
        // the next one has only now come on screen
        self.quiet.opened();
        Some(Request::Decide {
            id: request.id,
            allow,
            scope,
            note: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn rm(id: &str, rule: &str) -> PermissionRequest {
        PermissionRequest {
            id: id.to_string(),
            tool: "execute".to_string(),
            title: "rm -rf build && echo removed\nsecond line".to_string(),
            rule: rule.to_string(),
            ..Default::default()
        }
    }

    fn decided(request: Option<Request>) -> (String, bool, DecideScope) {
        match request {
            Some(Request::Decide {
                id, allow, scope, ..
            }) => (id, allow, scope),
            other => panic!("not an answer: {other:?}"),
        }
    }

    #[test]
    fn the_line_names_the_command_and_the_keys_that_answer_it() {
        let mut asks = Asks::new(Quiet::new(Duration::ZERO));
        assert!(!asks.open() && asks.what().is_none());
        asks.push(rm("1", ""));
        assert_eq!(
            asks.what().as_deref(),
            Some("run rm -rf build && echo removed")
        );
        assert_eq!(asks.keys(), "y/1 allow · n/2 deny");
        // with nothing to remember, `a` is not an answer
        assert!(asks.key('a').is_none() && asks.open());
        assert_eq!(
            decided(asks.key('n')),
            ("1".to_string(), false, DecideScope::Once)
        );
        assert!(!asks.open());
    }

    #[test]
    fn a_finished_plan_is_asked_about_too() {
        let mut asks = Asks::new(Quiet::new(Duration::ZERO));
        asks.push(PermissionRequest {
            id: "9".to_string(),
            tool: "exit_plan".to_string(),
            title: "Ready to code?".to_string(),
            ..Default::default()
        });
        assert_eq!(asks.what().as_deref(), Some("build this plan"));
        assert!(decided(asks.key('y')).1);
    }

    #[test]
    fn always_is_offered_with_a_rule_and_requests_are_answered_in_order() {
        let mut asks = Asks::new(Quiet::new(Duration::ZERO));
        asks.push(rm("1", "don't ask again for rm -rf build"));
        asks.push(rm("2", ""));
        assert_eq!(asks.keys(), "y/1 allow · a/2 always allow · n/3 deny");
        assert_eq!(
            decided(asks.key('A')),
            ("1".to_string(), true, DecideScope::Always)
        );
        assert_eq!(
            decided(asks.key('y')),
            ("2".to_string(), true, DecideScope::Once)
        );
        assert!(asks.key('y').is_none(), "nothing is left to answer");
    }

    #[test]
    fn a_key_or_paste_that_comes_with_the_prompt_answers_nothing() {
        let mut asks = Asks::default();
        asks.push(rm("1", ""));
        // typed through the moment it opened, then pasted into it
        assert!(asks.key('y').is_none());
        asks.paste();
        assert!(asks.key('y').is_none());
        assert!(asks.open(), "it is still waiting for an answer");
        // refusing does not wait
        assert_eq!(
            decided(asks.refuse()),
            ("1".to_string(), false, DecideScope::Once)
        );
    }

    #[test]
    fn the_end_of_the_turn_takes_the_prompt_down() {
        let mut asks = Asks::new(Quiet::new(Duration::ZERO));
        asks.push(rm("1", ""));
        asks.clear();
        assert!(!asks.open() && asks.key('y').is_none());
    }

    #[test]
    fn numbers_answer_like_letters() {
        let mut asks = Asks::new(Quiet::new(Duration::ZERO));
        asks.push(rm("a", "rm -rf build"));
        assert_eq!(
            decided(asks.key('2')),
            ("a".into(), true, DecideScope::Always)
        );
        asks.push(rm("b", ""));
        assert!(!decided(asks.key('2')).1, "without a rule, 2 is deny");
        asks.push(rm("c", "x"));
        assert!(asks.key('4').is_none() && asks.open());
    }
}

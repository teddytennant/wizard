//! The composer's line editor keys, readline's, in one table.
//!
//! A key maps to an [`Edit`]: move the caret to a [`Motion`]'s target, delete up to it, or kill
//! up to it (delete and keep the text for Ctrl-Y). `App::edit` applies one. Keys that mean more
//! than editing (Enter, Tab, Up, Esc) stay with the composer's other keys in `App::handle_key`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

/// Where an edit reaches from the caret. The caret is a character index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Motion {
    Left,
    Right,
    /// To the start of the word before the caret (letters, digits and `_`).
    WordLeft,
    /// To the end of the word after the caret.
    WordRight,
    /// To the whitespace before the caret, which is what Ctrl-W stops at.
    BlankLeft,
    LineStart,
    LineEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edit {
    Move(Motion),
    Delete(Motion),
    Kill(Motion),
    /// Put back the last killed text.
    Yank,
    Newline,
}

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

/// Every editing key. Alt+B/F/D/Backspace are also what a Mac terminal sends for Option with
/// the arrows and Backspace, and Ctrl+J is the newline byte itself.
const KEYS: &[(KeyModifiers, KeyCode, Edit)] = {
    use Edit::*;
    use KeyCode::{Backspace, Char, Delete as Del, End, Enter, Home, Left as L, Right as R};
    use Motion::*;
    &[
        (NONE, L, Move(Left)),
        (NONE, R, Move(Right)),
        (CTRL, L, Move(WordLeft)),
        (CTRL, R, Move(WordRight)),
        (ALT, L, Move(WordLeft)),
        (ALT, R, Move(WordRight)),
        (ALT, Char('b'), Move(WordLeft)),
        (ALT, Char('f'), Move(WordRight)),
        (NONE, Home, Move(LineStart)),
        (NONE, End, Move(LineEnd)),
        (CTRL, Char('a'), Move(LineStart)),
        (CTRL, Char('e'), Move(LineEnd)),
        (NONE, Backspace, Delete(Left)),
        (SHIFT, Backspace, Delete(Left)),
        (CTRL, Char('h'), Delete(Left)),
        (NONE, Del, Delete(Right)),
        (CTRL, Char('w'), Kill(BlankLeft)),
        (ALT, Backspace, Kill(WordLeft)),
        (CTRL, Backspace, Kill(WordLeft)),
        (ALT, Char('d'), Kill(WordRight)),
        (CTRL, Del, Kill(WordRight)),
        (CTRL, Char('u'), Kill(LineStart)),
        (CTRL, Char('k'), Kill(LineEnd)),
        (CTRL, Char('y'), Yank),
        (CTRL, Char('j'), Newline),
        (SHIFT, Enter, Newline),
        (ALT, Enter, Newline),
    ]
};

/// The edit `key` makes, if it is an editing key.
pub(super) fn edit_for(key: &KeyEvent) -> Option<Edit> {
    KEYS.iter()
        .find(|(mods, code, _)| *mods == key.modifiers && *code == key.code)
        .map(|(_, _, edit)| *edit)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where `motion` takes a caret at `at` in `text`.
pub(super) fn target(text: &[char], at: usize, motion: Motion) -> usize {
    let at = at.min(text.len());
    let back = |stop: &dyn Fn(char) -> bool| {
        let mut i = at;
        while i > 0 && stop(text[i - 1]) {
            i -= 1;
        }
        while i > 0 && !stop(text[i - 1]) {
            i -= 1;
        }
        i
    };
    match motion {
        Motion::Left => {
            let before: String = text[..at].iter().collect();
            at - before
                .graphemes(true)
                .next_back()
                .map_or(0, |g| g.chars().count())
        }
        Motion::Right => {
            let after: String = text[at..].iter().collect();
            at + after
                .graphemes(true)
                .next()
                .map_or(0, |g| g.chars().count())
        }
        Motion::WordLeft => back(&|c| !is_word(c)),
        Motion::BlankLeft => back(&|c| c.is_whitespace()),
        Motion::WordRight => {
            let mut i = at;
            while i < text.len() && !is_word(text[i]) {
                i += 1;
            }
            while i < text.len() && is_word(text[i]) {
                i += 1;
            }
            i
        }
        Motion::LineStart => text[..at]
            .iter()
            .rposition(|c| *c == '\n')
            .map_or(0, |i| i + 1),
        Motion::LineEnd => text[at..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(text.len(), |i| at + i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, caret: usize, motion: Motion) -> usize {
        target(&text.chars().collect::<Vec<_>>(), caret, motion)
    }

    #[test]
    fn word_motions_stop_where_readline_does() {
        let s = "alpha beta-gamma  delta";
        assert_eq!(at(s, s.len(), Motion::WordLeft), 18);
        assert_eq!(at(s, 18, Motion::WordLeft), 11);
        assert_eq!(at(s, 11, Motion::WordLeft), 6);
        assert_eq!(at(s, 0, Motion::WordLeft), 0);
        assert_eq!(at(s, 0, Motion::WordRight), 5);
        assert_eq!(at(s, 5, Motion::WordRight), 10);
        assert_eq!(at(s, 10, Motion::WordRight), 16);
        assert_eq!(at(s, s.len(), Motion::WordRight), s.len());
        assert_eq!(at(s, 16, Motion::BlankLeft), 6);
        assert_eq!(at("a/b/c ", 6, Motion::BlankLeft), 0);
    }

    #[test]
    fn left_and_right_step_over_a_whole_grapheme() {
        // a ZWJ family (5 scalars), a letter with a combining accent (2), a flag (2)
        let s = "x👨\u{200d}👩\u{200d}👧e\u{301}🇫🇷!";
        let n = s.chars().count();
        let mut stops = vec![0];
        while *stops.last().unwrap() < n {
            stops.push(at(s, *stops.last().unwrap(), Motion::Right));
        }
        assert_eq!(stops, [0, 1, 6, 8, 10, 11]);
        for pair in stops.windows(2).rev() {
            assert_eq!(at(s, pair[1], Motion::Left), pair[0]);
        }
    }

    #[test]
    fn line_motions_stay_on_the_caret_line() {
        let s = "one\ntwo\nthree";
        assert_eq!(at(s, 5, Motion::LineStart), 4);
        assert_eq!(at(s, 5, Motion::LineEnd), 7);
        assert_eq!(at(s, 0, Motion::LineEnd), 3);
        assert_eq!(at(s, s.len(), Motion::LineStart), 8);
    }

    #[test]
    fn every_key_has_one_meaning() {
        for (i, (mods, code, _)) in KEYS.iter().enumerate() {
            assert!(
                !KEYS[i + 1..].iter().any(|(m, c, _)| m == mods && c == code),
                "{mods:?} {code:?} is in the table twice"
            );
        }
    }
}

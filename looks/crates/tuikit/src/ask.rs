//! Keys for [`agent_core::ask::Asks`], the one-line permission prompt.

use agent_core::ask::Asks;
use agent_core::Request;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::width::{display_width, truncate};

/// The start of the prompt's line, `? run rm -rf build  `, cut so that the keys after it
/// still fit in `width` columns. `None` when no prompt is up.
pub fn what(asks: &Asks, width: usize) -> Option<String> {
    let room = width.saturating_sub(display_width(&asks.keys()) + 4);
    Some(format!("? {}  ", truncate(&asks.what()?, room)))
}

/// A key pressed while the prompt is up: `y`, `n`, `a` when it is on offer, and Esc or Ctrl+C
/// for no. The answer to send, when the key gave one. Any other key is swallowed.
pub fn key(asks: &mut Asks, key: &KeyEvent) -> Option<Request> {
    let held = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Esc => asks.refuse(),
        KeyCode::Char('c') if held == KeyModifiers::CONTROL => asks.refuse(),
        KeyCode::Char(c) if held.is_empty() => asks.key(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::quiet::Quiet;
    use agent_core::PermissionRequest;

    fn asked(command: &str) -> Asks {
        let mut asks = Asks::new(Quiet::new(std::time::Duration::ZERO));
        asks.push(PermissionRequest {
            id: "1".to_string(),
            tool: "execute".to_string(),
            title: command.to_string(),
            ..Default::default()
        });
        asks
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn a_long_command_is_cut_and_the_keys_stay() {
        let asks = asked(&"rm -rf build ".repeat(20));
        let what = what(&asks, 70).unwrap();
        assert!(what.starts_with("? run rm -rf build"), "{what}");
        assert!(
            display_width(&what) + display_width(&asks.keys()) <= 70,
            "{what}"
        );
    }

    #[test]
    fn esc_and_ctrl_c_refuse_and_other_keys_are_swallowed() {
        for no in [
            press(KeyCode::Esc, KeyModifiers::NONE),
            press(KeyCode::Char('c'), KeyModifiers::CONTROL),
            press(KeyCode::Char('n'), KeyModifiers::NONE),
        ] {
            let mut asks = asked("rm -rf build");
            let answer = key(&mut asks, &no);
            assert!(
                matches!(answer, Some(Request::Decide { allow: false, .. })),
                "{no:?}: {answer:?}"
            );
        }
        let mut asks = asked("rm -rf build");
        for other in [
            press(KeyCode::Enter, KeyModifiers::NONE),
            press(KeyCode::Char('y'), KeyModifiers::CONTROL),
            press(KeyCode::Char('x'), KeyModifiers::NONE),
        ] {
            assert!(key(&mut asks, &other).is_none() && asks.open(), "{other:?}");
        }
        let yes = key(&mut asks, &press(KeyCode::Char('y'), KeyModifiers::NONE));
        assert!(matches!(yes, Some(Request::Decide { allow: true, .. })));
    }
}

//! The backgrounds of changed lines: the terminal's own red and green, a little of each mixed
//! into its own background, so they fit whatever theme it has. Only where it says what those
//! are. Everything else here is palette entries, and these are named too (colors no one uses)
//! and looked up when a row is written, so rows that are kept follow a change of theme.

use std::sync::{PoisonError, RwLock};

use ratatui::style::Color;
use tuikit::input::{ColorTarget, Parser, Reply};

type Rgb = (u8, u8, u8);

pub const REMOVED: Color = Color::Rgb(1, 0, 1);
pub const ADDED: Color = Color::Rgb(1, 0, 2);
/// The words of the line that changed.
pub const REMOVED_WORDS: Color = Color::Rgb(1, 0, 3);
pub const ADDED_WORDS: Color = Color::Rgb(1, 0, 4);

/// Asks for the text color, the background, the red, the green and the accent.
pub const QUERY: &str =
    "\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b]4;1;?\x1b\\\x1b]4;2;?\x1b\\\x1b]4;5;?\x1b\\";

/// How many steps of light there are between the accent and its brightest.
const STEPS: u8 = 24;

/// The accent with `light` (0 to 1) on it: nearer to the color of text, so it stands out more
/// on a light theme too.
pub fn lit(light: f64) -> Color {
    Color::Rgb(
        2,
        0,
        (light.clamp(0.0, 1.0) * f64::from(STEPS)).round() as u8,
    )
}

#[derive(Clone, Copy, Debug)]
struct Colors {
    /// The terminal draws any color, not only palette entries.
    any: bool,
    background: Option<Rgb>,
    text: Option<Rgb>,
    accent: Option<Rgb>,
    red: Rgb,
    green: Rgb,
}

impl Colors {
    const fn new() -> Colors {
        Colors {
            any: false,
            background: None,
            text: None,
            accent: None,
            red: (205, 60, 60),
            green: (40, 160, 80),
        }
    }

    fn learn(&mut self, reply: &Reply) {
        if let Reply::Color { target, rgb } = reply {
            match (target, rgb) {
                (ColorTarget::Background, rgb) => self.background = *rgb,
                (ColorTarget::Foreground, rgb) => self.text = *rgb,
                (ColorTarget::Palette(5), rgb) => self.accent = *rgb,
                (ColorTarget::Palette(1), Some(rgb)) => self.red = *rgb,
                (ColorTarget::Palette(2), Some(rgb)) => self.green = *rgb,
                _ => {}
            }
        }
    }

    fn mix(&self, name: Color) -> Option<Color> {
        let between = |a: Rgb, b: Rgb, part: u32| {
            let one = |a, b| ((u32::from(a) * (100 - part) + u32::from(b) * part) / 100) as u8;
            Color::Rgb(one(a.0, b.0), one(a.1, b.1), one(a.2, b.2))
        };
        if let Color::Rgb(2, 0, step) = name {
            let (accent, text) = self.accent.zip(self.text).filter(|_| self.any)?;
            let part = 75 * u32::from(step.min(STEPS)) / u32::from(STEPS);
            return Some(between(accent, text, part));
        }
        let (with, part) = match name {
            REMOVED => (self.red, 16),
            ADDED => (self.green, 16),
            REMOVED_WORDS => (self.red, 38),
            ADDED_WORDS => (self.green, 38),
            _ => return None,
        };
        let background = self.background.filter(|_| self.any)?;
        Some(between(background, with, part))
    }
}

static COLORS: RwLock<Colors> = RwLock::new(Colors::new());

fn now() -> Colors {
    *COLORS.read().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the terminal draws any color.
pub fn set_any(any: bool) {
    COLORS.write().unwrap_or_else(PoisonError::into_inner).any = any;
}

pub fn learn(reply: &Reply) {
    let mut colors = COLORS.write().unwrap_or_else(PoisonError::into_inner);
    colors.learn(reply);
}

/// What the terminal said to [`QUERY`], before anything else read it.
pub fn learn_all(said: &[u8]) {
    let mut parser = Parser::new();
    parser.feed(said);
    parser.take_replies().iter().for_each(learn);
}

/// There are backgrounds for changed lines.
pub fn known() -> bool {
    now().mix(ADDED).is_some()
}

/// There are shades of the accent.
pub fn shades() -> bool {
    now().mix(lit(0.0)).is_some()
}

/// `c` as it is written: one of the names above as its color, if there is one.
pub fn resolve(c: Color) -> Option<Color> {
    match c {
        REMOVED | ADDED | REMOVED_WORDS | ADDED_WORDS | Color::Rgb(2, 0, _) => now().mix(c),
        c => Some(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tints_are_mixed_from_what_the_terminal_says() {
        let mut c = Colors::new();
        let hear = |c: &mut Colors, said: &[u8]| {
            let mut p = Parser::new();
            p.feed(said);
            p.take_replies().iter().for_each(|r| c.learn(r));
        };
        c.any = true;
        assert_eq!(
            c.mix(ADDED),
            None,
            "nothing is made up about the background"
        );
        let rgb = |c: Option<Color>| match c {
            Some(Color::Rgb(r, g, b)) => (i32::from(r), i32::from(g), i32::from(b)),
            other => panic!("{other:?}"),
        };
        // on a dark theme and on a light one
        for (said, light) in [
            (&b"\x1b]11;rgb:1010/1010/1010\x1b\\"[..], false),
            (
                &b"\x1b]11;rgb:fafa/fafa/fafa\x1b\\\x1b]4;1;rgb:c0/20/20\x07"[..],
                true,
            ),
        ] {
            hear(&mut c, said);
            for (line, words, red) in [(REMOVED, REMOVED_WORDS, true), (ADDED, ADDED_WORDS, false)]
            {
                let (l, w) = (rgb(c.mix(line)), rgb(c.mix(words)));
                let lean = |(r, g, _): (i32, i32, i32)| if red { r - g } else { g - r };
                assert!(lean(l) > 8 && lean(w) > 2 * lean(l) - 8, "{l:?} {w:?}");
                assert!(
                    if light {
                        l.1 > 200
                    } else {
                        l.0 < 60 && l.1 < 60
                    },
                    "{l:?}"
                );
            }
        }
        // a terminal with a palette only is not sent any other color
        c.any = false;
        assert_eq!(c.mix(ADDED), None);
        // what it stops saying is not kept
        c.any = true;
        hear(&mut c, b"\x1b]11;nonsense\x07");
        assert_eq!(c.mix(ADDED), None);
        assert_eq!(resolve(Color::Indexed(2)), Some(Color::Indexed(2)));
    }
}

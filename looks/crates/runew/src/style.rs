//! The palette: one accent, three status colors, and dim. All of them are terminal palette
//! entries, so the user's theme decides what they look like, and nothing ever paints a
//! background.

use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use tuikit::markdown::MarkdownOptions;
use tuikit::Theme;

pub fn accent() -> Style {
    Style::default().fg(Color::Indexed(5))
}

pub fn accent_bright() -> Style {
    Style::default()
        .fg(Color::Indexed(13))
        .add_modifier(Modifier::BOLD)
}

/// The accent with `light` (0 to 1) on it, in as many shades as the terminal lets us mix.
pub fn glow(light: f64) -> Style {
    if crate::tint::shades() {
        Style::default().fg(crate::tint::lit(light))
    } else if light >= 0.5 {
        accent_bright()
    } else {
        accent()
    }
}

pub fn ok() -> Style {
    Style::default().fg(Color::Indexed(2))
}

pub fn err() -> Style {
    Style::default().fg(Color::Indexed(1))
}

pub fn warn() -> Style {
    Style::default().fg(Color::Indexed(3))
}

pub fn dim() -> Style {
    Style::default().add_modifier(Modifier::DIM)
}

pub fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

pub fn italic_dim() -> Style {
    Style::default().add_modifier(Modifier::DIM | Modifier::ITALIC)
}

/// tuikit's renderers take an opencode theme and resolve palette numbers to fixed RGB. This
/// theme names each palette entry with a sentinel `#0000NN` instead, and [`to_palette`] turns
/// those back into the entry, so markdown and code follow the terminal's palette too.
const THEME: &str = r##"{
  "theme": {
    "primary": "#000005", "secondary": "#000004", "accent": "#000005",
    "error": "#000001", "warning": "#000003", "success": "#000002", "info": "#000006",
    "text": "none", "textMuted": "#000008", "selectedListItemText": "none",
    "background": "none", "backgroundPanel": "none", "backgroundElement": "none",
    "backgroundMenu": "none", "border": "#000008", "borderActive": "#000005",
    "borderSubtle": "#000008",
    "diffAdded": "#000002", "diffRemoved": "#000001", "diffContext": "#000008",
    "diffHunkHeader": "#000008", "diffHighlightAdded": "#000002",
    "diffHighlightRemoved": "#000001", "diffAddedBg": "none", "diffRemovedBg": "none",
    "diffContextBg": "none", "diffLineNumber": "#000008", "diffAddedLineNumberBg": "none",
    "diffRemovedLineNumberBg": "none",
    "markdownText": "none", "markdownHeading": "#000005", "markdownLink": "#000004",
    "markdownLinkText": "#000004", "markdownCode": "#000006", "markdownBlockQuote": "#000008",
    "markdownEmph": "none", "markdownStrong": "none", "markdownHorizontalRule": "#000008",
    "markdownListItem": "#000005", "markdownListEnumeration": "#000005",
    "markdownImage": "#000004", "markdownImageText": "#000004", "markdownCodeBlock": "none",
    "syntaxComment": "#000008", "syntaxKeyword": "#000005", "syntaxFunction": "#000004",
    "syntaxVariable": "none", "syntaxString": "#000002", "syntaxNumber": "#000003",
    "syntaxType": "#000006", "syntaxOperator": "none", "syntaxPunctuation": "#000008"
  }
}"##;

pub fn theme() -> &'static Theme {
    static T: OnceLock<Theme> = OnceLock::new();
    T.get_or_init(|| {
        Theme::from_json_named("rune", THEME, tuikit::Mode::Dark)
            .expect("the built-in theme parses")
    })
}

pub fn markdown_opts() -> MarkdownOptions {
    MarkdownOptions {
        conceal: true,
        code_bg: false,
        wrap_code: true,
        ..MarkdownOptions::default()
    }
}

/// A style from tuikit with its sentinel colors put back as palette entries. Entry 8 (muted)
/// becomes dim instead: bright black disappears on some dark themes.
pub fn to_palette(mut s: Style) -> Style {
    let map = |c: Option<Color>| -> (Option<Color>, bool) {
        match c {
            Some(Color::Rgb(0, 0, 8)) => (None, true),
            Some(Color::Rgb(0, 0, n)) if n < 16 => (Some(Color::Indexed(n)), false),
            Some(Color::Rgb(..)) => (None, false),
            other => (other, false),
        }
    };
    let (fg, dim_fg) = map(s.fg);
    s.fg = fg;
    // never a background
    s.bg = None;
    if dim_fg {
        s = s.add_modifier(Modifier::DIM);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_theme_loads_and_maps_back_to_the_palette() {
        let t = theme();
        assert_eq!(
            to_palette(Style::default().fg(t.syntax_keyword)).fg,
            Some(Color::Indexed(5))
        );
        let muted = to_palette(Style::default().fg(t.text_muted));
        assert!(muted.fg.is_none() && muted.add_modifier.contains(Modifier::DIM));
        assert_eq!(
            to_palette(Style::default().bg(Color::Rgb(9, 9, 9))).bg,
            None
        );
    }
}

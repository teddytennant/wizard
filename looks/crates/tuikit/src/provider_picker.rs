//! The provider picker for looks that draw into a ratatui buffer: `agent_core::provider_flow`
//! with crossterm keys in and a panel out. Each look passes its own colours.

use agent_core::provider_flow::{Body, Flow, Key, View};
use agent_core::{Event, NoticeLevel};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::paint::{fill, put_str};
use crate::width::{display_width, truncate, wrap};

/// Where the panel sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// A box in the middle of the screen.
    #[default]
    Centre,
    /// Full width at the bottom, under a rule, where the composer was.
    Bottom,
}

/// The styles a look draws the panel in. `plain` carries the background.
#[derive(Clone, Copy, Debug, Default)]
pub struct Palette {
    pub place: Place,
    pub plain: Style,
    pub dim: Style,
    pub title: Style,
    /// The row under the cursor.
    pub selected: Style,
}

/// What the look does after handing the picker a key or an event.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Out {
    /// Prompts for wizard, not echoed in the transcript.
    pub prompts: Vec<String>,
    /// What wizard said as the picker closed, for the look's own notice.
    pub said: Option<String>,
}

#[derive(Debug, Default)]
pub struct Picker {
    flow: Option<Flow>,
}

/// A key as the picker reads it. Ctrl and Alt chords are the look's.
pub fn key_of(key: KeyEvent) -> Option<Key> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    Some(match key.code {
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Delete => Key::Delete,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Char('c') if !plain => Key::Esc,
        KeyCode::Char('p') if !plain => Key::Up,
        KeyCode::Char('n') if !plain => Key::Down,
        KeyCode::Char(c) if plain => Key::Char(c),
        _ => return None,
    })
}

impl Picker {
    /// Open the picker.
    pub fn open(&mut self) {
        self.flow = Some(Flow::new());
    }

    /// The panel is on screen.
    pub fn showing(&self) -> bool {
        self.flow.as_ref().is_some_and(Flow::is_open)
    }

    /// A key for the panel. True when it was taken: every key is while the panel is up.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let Some(flow) = self.flow.as_mut().filter(|f| f.is_open()) else {
            return false;
        };
        if let Some(key) = key_of(key) {
            flow.key(key);
        }
        true
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let Some(flow) = self.flow.as_mut().filter(|f| f.is_open()) else {
            return false;
        };
        flow.paste(text);
        true
    }

    /// A backend event. True when it belongs to the picker's own command.
    pub fn event(&mut self, ev: &Event) -> bool {
        self.flow.as_mut().is_some_and(|f| f.intercept(ev))
    }

    /// What to send and say now. Call after `open`, `key`, `paste` and `event`.
    pub fn drain(&mut self) -> Out {
        let Some(flow) = self.flow.as_mut() else {
            return Out::default();
        };
        let prompts = flow.next_send().into_iter().collect();
        let said = flow.take_said();
        if flow.is_done() {
            self.flow = None;
        }
        Out { prompts, said }
    }

    /// The notice for what wizard said, as a look feeds it back through its own event path.
    pub fn notice(said: String) -> Event {
        Event::Notice {
            level: NoticeLevel::Info,
            text: said,
        }
    }

    pub fn view(&self) -> Option<View> {
        self.flow.as_ref().filter(|f| f.is_open()).map(Flow::view)
    }

    /// Rows a [`Place::Bottom`] panel needs at `width`: the rule, then what is drawn.
    pub fn height(&self, width: u16) -> u16 {
        let Some(view) = self.view() else {
            return 0;
        };
        let inner = (width as usize).saturating_sub(2).max(10);
        1 + lines(&view, inner, &Palette::default()).len() as u16
    }

    /// Draw the panel centred in `area`. Does nothing when it is closed.
    pub fn render(&self, buf: &mut Buffer, area: Rect, p: &Palette) {
        if let Some(view) = self.view() {
            draw(buf, area, &view, p);
        }
    }
}

/// Rows of the list on screen at once.
const ROWS: usize = 8;

/// A note on as few rows as `width` allows: the parts between its dots share a row while they
/// fit, and a part too long for a row breaks at its words.
pub fn note_rows(note: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for part in note.split(" · ").filter(|part| !part.is_empty()) {
        match rows.last_mut() {
            Some(last) if display_width(last) + 3 + display_width(part) <= width => {
                last.push_str(" · ");
                last.push_str(part);
            }
            _ => rows.push(part.to_string()),
        }
    }
    rows.into_iter().flat_map(|row| wrap(&row, width)).collect()
}

/// The panel's lines, before they are drawn.
fn lines(view: &View, width: usize, p: &Palette) -> Vec<(String, Style)> {
    let mut out = vec![(view.title.to_string(), p.title.add_modifier(Modifier::BOLD))];
    out.extend(
        note_rows(&view.note, width)
            .into_iter()
            .map(|row| (row, p.dim)),
    );
    match &view.body {
        Body::Wait => out.push(("loading…".to_string(), p.dim)),
        Body::Field { text } => out.push((format!("› {text}▏"), p.plain)),
        Body::Rows { rows, sel } => {
            let top = sel
                .saturating_sub(ROWS - 1)
                .min(rows.len().saturating_sub(ROWS));
            for (i, row) in rows.iter().enumerate().skip(top).take(ROWS) {
                let pointer = if i == *sel { "▸" } else { " " };
                let current = if row.current { " (current)" } else { "" };
                let text = match row.detail.is_empty() {
                    true => format!("{pointer} {}{current}", row.label),
                    false => format!("{pointer} {}{current}  {}", row.label, row.detail),
                };
                let style = if i == *sel { p.selected } else { p.plain };
                out.push((truncate(&text, width), style));
            }
        }
    }
    out.push((view.hint.to_string(), p.dim));
    out
}

fn draw(buf: &mut Buffer, area: Rect, view: &View, p: &Palette) {
    let width = match p.place {
        Place::Centre => (area.width as usize).saturating_sub(4).clamp(10, 72),
        Place::Bottom => (area.width as usize).saturating_sub(2).max(10),
    };
    let rows = lines(view, width, p);
    let (panel, inner) = match p.place {
        Place::Centre => {
            let h = (rows.len() as u16 + 2).min(area.height);
            let w = (width as u16 + 4).min(area.width);
            let panel = Rect::new(
                area.x + (area.width - w) / 2,
                area.y + (area.height - h) / 2,
                w,
                h,
            );
            let inner = Rect::new(
                panel.x + 2,
                panel.y + 1,
                panel.width.saturating_sub(4),
                h.saturating_sub(2),
            );
            (panel, inner)
        }
        Place::Bottom => {
            let h = (rows.len() as u16 + 1).min(area.height);
            let panel = Rect::new(area.x, area.bottom() - h, area.width, h);
            let inner = Rect::new(
                panel.x + 1,
                panel.y + 1,
                panel.width.saturating_sub(2),
                h.saturating_sub(1),
            );
            (panel, inner)
        }
    };
    fill(buf, panel, p.plain);
    if p.place == Place::Bottom {
        put_str(
            buf,
            panel.x,
            panel.y,
            &"─".repeat(panel.width as usize),
            p.dim,
            panel,
        );
    }
    for (i, (text, style)) in rows.iter().enumerate() {
        let y = inner.y + i as u16;
        if y >= inner.bottom() {
            break;
        }
        // the selected row is lit edge to edge
        if *style == p.selected {
            fill(buf, Rect::new(panel.x, y, panel.width, 1), *style);
        }
        put_str(
            buf,
            inner.x,
            y,
            &truncate(text, inner.width as usize),
            *style,
            panel,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_core::StopReason;
    use ratatui::style::Color;

    fn palette() -> Palette {
        Palette {
            place: Place::Centre,
            plain: Style::new(),
            dim: Style::new().fg(Color::Gray),
            title: Style::new().fg(Color::Cyan),
            selected: Style::new().bg(Color::Blue),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn text(buf: &Buffer) -> String {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_panel_draws_the_list_and_takes_every_key_while_up() {
        let mut picker = Picker::default();
        assert!(!picker.key(key(KeyCode::Enter)), "closed, so not its key");
        picker.open();
        assert_eq!(picker.drain().prompts, ["/provider"]);
        assert!(picker.event(&Event::TurnStart));
        assert!(picker.event(&Event::Notice {
            level: NoticeLevel::Info,
            text: "configured providers:\n- claude (anthropic) sonnet @ x · ready (current)".into(),
        }));
        assert!(picker.event(&Event::TurnEnd(StopReason::EndTurn)));
        let area = Rect::new(0, 0, 60, 14);
        let mut buf = Buffer::empty(area);
        picker.render(&mut buf, area, &palette());
        let shown = text(&buf);
        assert!(
            shown.contains("▸ claude (current)  sonnet · ready"),
            "{shown}"
        );
        assert!(shown.contains("+ add a provider"), "{shown}");
        assert!(picker.key(key(KeyCode::Char('x'))));
        assert!(picker.key(key(KeyCode::Esc)));
        assert!(!picker.showing());
        assert_eq!(picker.drain(), Out::default());
    }

    #[test]
    fn a_long_note_shares_a_row_while_it_fits_and_breaks_at_its_dots_and_words() {
        let note = "127.0.0.1:18081 rejected that key (401) \u{b7} its key \u{b7} or enter alone";
        assert_eq!(note_rows(note, 80), [note]);
        assert_eq!(
            note_rows(note, 40),
            [
                "127.0.0.1:18081 rejected that key (401)",
                "its key \u{b7} or enter alone"
            ]
        );
        assert!(note_rows(note, 20)
            .iter()
            .all(|row| row.chars().count() <= 20));
        assert!(note_rows("", 20).is_empty());
    }
}

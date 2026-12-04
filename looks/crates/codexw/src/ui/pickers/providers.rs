//! `/provider`: wizard's providers as a bottom-pane view, drawn by tuikit's picker in the
//! look's own dim and cyan.

use std::sync::{Arc, Mutex, MutexGuard};

use crossterm::event::KeyEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use tuikit::provider_picker::{Palette, Picker, Place};

use crate::ui::{AppAction, BottomView, ViewResult};

/// The picker the app and its view share: the app feeds it wizard's events, the view the keys.
pub type Shared = Arc<Mutex<Picker>>;

pub fn lock(picker: &Shared) -> MutexGuard<'_, Picker> {
    picker.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug)]
pub struct ProviderView(pub Shared);

fn palette() -> Palette {
    Palette {
        place: Place::Bottom,
        plain: Style::default(),
        dim: Style::default().dim(),
        title: Style::default().bold(),
        selected: Style::default().cyan().bold(),
    }
}

impl BottomView for ProviderView {
    fn desired_height(&self, width: u16) -> u16 {
        lock(&self.0).height(width)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        lock(&self.0).render(buf, area, &palette());
    }

    fn handle_key(&mut self, key: KeyEvent) -> ViewResult {
        let mut picker = lock(&self.0);
        picker.key(key);
        // the app sends what the key asked wizard, and drops the view when the picker is shut
        match picker.showing() {
            true => ViewResult::Action(AppAction::ProviderPump),
            false => ViewResult::CloseWith(AppAction::ProviderPump),
        }
    }

    fn handle_paste(&mut self, text: &str) {
        lock(&self.0).paste(text);
    }
}

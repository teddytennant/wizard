//! The TUI: Wizard's terminal UI that lives in the terminal instead of on top of it.

pub mod app;
pub mod checks;
pub mod edits;
pub mod feel;
pub mod files;
pub mod finder;
pub mod full;
mod jobs;
pub mod kept;
pub mod keys;
pub mod live;
pub mod menu;
pub mod modal;
pub mod motion;
pub mod news;
pub mod paste;
pub mod picture;
pub mod piece;
pub mod pop;
pub mod reference;
pub mod run;
pub mod screen;
pub mod select;
pub mod splash;
pub mod statusline;
#[path = "../../../../src/claude/statusline.rs"]
pub mod statusline_run;
pub mod style;
pub mod termcap;
pub mod text;
pub mod tint;
pub mod transcript;
pub mod view;
#[path = "../../../../src/tui/vim.rs"]
pub mod vim;

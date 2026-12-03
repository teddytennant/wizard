//! claudew: Claude Code 2.1.314's fullscreen terminal UI on the wizard backend. The binary in
//! `main.rs` is a thin shell around this library so tests can build an [`app::App`] and render
//! it. Captures of the real product are under `tests/fixtures/`; `tools/compare.sh` diffs a
//! live run of both cell by cell.

pub mod app;
#[path = "../../../../src/tui/fuse.rs"]
pub mod fuse;
#[path = "../../../../src/claude/keybindings.rs"]
pub mod keybindings;
pub mod paste;
pub mod replay;
#[path = "../../../../src/claude/statusline.rs"]
pub mod statusline_run;
pub mod term;
pub mod text;
pub mod theme;
pub mod truecolor;
pub mod ui;
#[path = "../../../../src/tui/vim.rs"]
pub mod vim;

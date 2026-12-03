//! The terminal UI: application state and the main loop ([`app`]), rendering
//! ([`ui`]), skins and [`theme`], the [`vim`] editor, the [`event`] stream, and
//! first-run [`onboarding`].

pub mod app;
pub mod event;
pub mod fuse;
pub mod image_view;
pub mod mux;
pub mod onboarding;
pub mod skin;
pub mod starter;
pub mod theme;
pub mod ui;
pub mod vim;
pub mod voice;

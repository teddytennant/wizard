//! Every integration test in one binary.
//!
//! These were five files directly under `tests/`, which is five targets:
//! cargo builds and links one test binary per file there, and each of those
//! links the whole crate. That bought nothing. The five of them run 38 tests
//! in about 1.5 seconds put together, so the cost was almost entirely the
//! linking, paid five times over on a 223k-line crate against 729
//! dependencies.
//!
//! Adding a test file here means adding a `mod` line below. A new file
//! directly under `tests/` still works and still gets its own target, so
//! reach for that only when a test genuinely needs its own process; nothing
//! here does, since the ones that shell out spawn a child anyway.

mod acp;
#[cfg(target_os = "linux")]
mod claude_children;
mod claude_settings;
mod claude_subcommands;
mod cli;
mod cloud_equivalents;
mod fallback;
mod gates;
#[cfg(target_os = "linux")]
mod harness;
mod headless_shapes;
#[cfg(unix)]
mod lab;
mod layers;
#[cfg(target_os = "linux")]
mod long_runs;
mod print_streams;
mod recorded_provider;
mod sample;
#[cfg(target_os = "linux")]
mod terminal;
mod workflow;

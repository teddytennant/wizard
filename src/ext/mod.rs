//! Ways to extend Wizard: the plugin [`kernel`] and the [`plugins`] loaded
//! into it, lifecycle [`hooks`], [`mcp`]
//! servers, self-[`evolve`], the skills and tools [`registry`], Pi packages
//! ([`pi`]) and [`harness`] bundles.

pub mod evolve;
pub mod harness;
pub mod hooks;
pub mod kernel;
pub mod mcp;
pub mod pi;
pub mod plugins;
pub mod registry;

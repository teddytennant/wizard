//! Background services: the cron scheduler, local triggers, cross-machine
//! sync, teleport, and the small HTTP listener the artifact viewer and the
//! trigger endpoint share.

#[cfg(feature = "acp")]
pub mod acp;
#[cfg(feature = "fleet")]
pub mod fleet;
#[cfg(feature = "gateway")]
pub mod gateway;
#[cfg(feature = "mesh")]
pub mod mesh;
pub mod minihttp;
pub mod schedule;
pub mod sync;
pub mod teleport;
pub mod trigger;

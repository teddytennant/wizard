//! Go-style channels for the ingest pipeline.
pub mod chan;
pub mod sync;

pub use chan::{select, try_select, Case, Chan, Outcome, TryRecvError, TrySendError};

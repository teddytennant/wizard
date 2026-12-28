//! The blocking primitives the channels may use. Do not change this file:
//! test builds replace it with another implementation of the same items.
//!
//! Available: `Mutex::{new, lock}`, `MutexGuard` (deref), and
//! `Condvar::{new, wait, wait_while, notify_one, notify_all}`.
pub use std::sync::{Condvar, Mutex, MutexGuard};

//! JavaScript plugins, on QuickJS through rquickjs. The VM's task and channel
//! are [`super::vm`]'s; this is the engine under it.
//!
//! QuickJS rather than V8 for size: this feature adds 1.54 MB to a stripped
//! release binary, where a V8 embedding adds tens. And in-process rather than
//! a `node` subprocess, because a capability model only means something when
//! the plugin cannot reach the filesystem with the user's own permissions.
//!
//! # The bound
//!
//! One interrupt handler, and the error it raises cannot be caught, so
//! `try { while (true) {} } catch {}` still stops at the deadline. As in Lua
//! the deadline is per call, armed by [`Bound::arm`] and parked by
//! [`Bound::relax`], and the latched flag is cleared when the VM goes idle so a
//! timeout is not fatal for the rest of the session. QuickJS has no JIT, so a
//! bounded plugin gives up nothing but the handler's cost.

pub mod convert;
pub mod host;

use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use rquickjs::{AsyncContext, AsyncRuntime};
use serde_json::Value;

use super::manifest::PluginSource;
use super::vm::{Engine, FnId, VmHandle};
use super::{Ctx, VmShutdown};

/// Memory a plugin's VM may hold, the Lua figure. Set for first-party plugins
/// too: one that allocated a gigabyte would be a bug, not a privilege.
const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Why a call stopped, latched by the interrupt handler. The flag decides and
/// never the text: QuickJS reports a deadline as `InternalError: interrupted`,
/// which a plugin can throw itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopReason {
    None = 0,
    Time = 1,
}

impl StopReason {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => StopReason::Time,
            _ => StopReason::None,
        }
    }
}

/// The JavaScript engine.
pub struct JsEngine;

impl Engine for JsEngine {
    const NAME: &'static str = "JS";
    const LANGUAGE: &'static str = "js";
    const FILE: &'static str = "plugin.js";

    type State = host::VmState;

    /// QuickJS uses the module name verbatim.
    fn script_name(path: &Path) -> String {
        path.display().to_string()
    }

    async fn build(
        ctx: &Ctx,
        handle: &VmHandle,
        source: PluginSource,
    ) -> anyhow::Result<host::VmState> {
        host::build(ctx, handle, source).await
    }

    async fn apply(state: &host::VmState, script: &str, name: &str) -> anyhow::Result<()> {
        host::apply(state, script, name).await
    }

    fn call(
        state: &host::VmState,
        func: FnId,
        args: Vec<Value>,
    ) -> BoxFuture<'static, anyhow::Result<Value>> {
        let call = host::call_function(state, func, args);
        let bound = state
            .bound
            .as_ref()
            .map(|bound| (Arc::clone(&bound.stop), bound.budget));
        Box::pin(async move {
            call.await.map_err(|err| match bound {
                Some((flag, budget))
                    if StopReason::from_u8(flag.load(Ordering::SeqCst)) == StopReason::Time =>
                {
                    anyhow::anyhow!(
                        "the plugin exceeded its {}ms compute budget for one call",
                        budget.as_millis()
                    )
                }
                // QuickJS reports running out of memory as an ordinary
                // exception with its own message; there is no flag to read.
                _ => err,
            })
        })
    }

    fn arm(state: &host::VmState) {
        if let Some(bound) = &state.bound {
            bound.arm();
        }
    }

    fn relax(state: &host::VmState) {
        if let Some(bound) = &state.bound {
            bound.relax();
        }
    }

    async fn run_effects(state: &host::VmState) -> VmShutdown {
        host::run_effects(state).await
    }
}

/// The per-call bound: a deadline the interrupt handler reads, and the flag it
/// latches.
pub(crate) struct Bound {
    deadline: Arc<Mutex<Instant>>,
    stop: Arc<AtomicU8>,
    budget: Duration,
}

impl Bound {
    fn new(budget: Duration) -> Self {
        Bound {
            deadline: Arc::new(Mutex::new(Instant::now() + budget)),
            stop: Arc::new(AtomicU8::new(StopReason::None as u8)),
            budget,
        }
    }

    /// Start a call's clock.
    fn arm(&self) {
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner) =
            Instant::now() + self.budget;
    }

    /// Park the clock a year out and clear the flag while nothing runs.
    fn relax(&self) {
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner) =
            Instant::now() + Duration::from_secs(365 * 24 * 3600);
        self.stop.store(StopReason::None as u8, Ordering::SeqCst);
    }
}

/// Set the memory ceiling on every VM, and the deadline on a registry
/// plugin's.
async fn bind(runtime: &AsyncRuntime, source: PluginSource, budget: Duration) -> Option<Bound> {
    runtime.set_memory_limit(MEMORY_LIMIT).await;
    match source {
        PluginSource::FirstParty => None,
        PluginSource::Registry => {
            let bound = Bound::new(budget);
            let deadline = Arc::clone(&bound.deadline);
            let stop = Arc::clone(&bound.stop);
            runtime
                .set_interrupt_handler(Some(Box::new(move || {
                    // Latched, so the stop is still readable once the
                    // exception has unwound to Rust.
                    if stop.load(Ordering::SeqCst) != StopReason::None as u8 {
                        return true;
                    }
                    let expired =
                        Instant::now() > *deadline.lock().unwrap_or_else(PoisonError::into_inner);
                    if expired {
                        stop.store(StopReason::Time as u8, Ordering::SeqCst);
                    }
                    expired
                })))
                .await;
            Some(bound)
        }
    }
}

/// A QuickJS context with the bound on it. The context holds its runtime.
pub(crate) async fn runtime_for(
    source: PluginSource,
    budget: Duration,
) -> anyhow::Result<(AsyncContext, Option<Bound>)> {
    let runtime = AsyncRuntime::new()
        .map_err(|err| anyhow::anyhow!("creating the QuickJS runtime: {err}"))?;
    let bound = bind(&runtime, source, budget).await;
    let context = AsyncContext::full(&runtime)
        .await
        .map_err(|err| anyhow::anyhow!("creating the QuickJS context: {err}"))?;
    Ok((context, bound))
}

#[cfg(test)]
mod tests;

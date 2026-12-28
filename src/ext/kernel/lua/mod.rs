//! Lua plugins, on LuaJIT through mlua. The VM's task and channel are
//! [`super::vm`]'s; this is the engine under it.
//!
//! # The bound
//!
//! A registry plugin runs under [`install_bounds`] from `src/tools/lua.rs`,
//! the same machinery scripted tools use (`disable_jit`, a global hook, and the
//! stop guard that re-raises through `pcall`). Two things change for a VM that
//! lives for hours. The deadline is behind a mutex, so [`Bound::arm`] resets it
//! at the start of every call and [`Bound::relax`] parks it while the VM is
//! idle; a fixed deadline would kill a plugin thirty seconds after it loaded.
//! And the latched stop flag is cleared when the VM goes idle, or the stop
//! guard would make the first timeout fatal for the rest of the session. The
//! memory ceiling is never pushed and applies at all times.
//!
//! A first-party plugin is code this repository ships, so it runs unbounded
//! and keeps the JIT.

pub mod host;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::tools::lua::{BoundsHandle, StopReason, install_bounds, json_to_lua, lua_to_json};

use super::manifest::PluginSource;
use super::vm::{Engine, FnId, VmHandle};
use super::{Ctx, VmShutdown};

/// Compute a bounded plugin may spend inside one call: plenty for policy and
/// orchestration, well short of a user thinking the agent hung.
pub const DEFAULT_CALL_BUDGET: Duration = Duration::from_secs(30);

/// Memory a bounded plugin's VM may hold, the figure sandboxed scripted tools
/// use.
const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// The wall ceiling for a plugin VM. [`BoundsHandle::wall`] cannot be pushed,
/// so it is set a session's length away rather than a call's.
const VM_LIFETIME: Duration = Duration::from_secs(365 * 24 * 3600);

/// The Lua engine.
pub struct LuaEngine;

impl Engine for LuaEngine {
    const NAME: &'static str = "Lua";
    const LANGUAGE: &'static str = "lua";
    const FILE: &'static str = "plugin.lua";

    type State = host::VmState;

    /// mlua's `@` prefix makes a traceback print the name as a file.
    fn script_name(path: &Path) -> String {
        format!("@{}", path.display())
    }

    async fn build(
        ctx: &Ctx,
        handle: &VmHandle,
        source: PluginSource,
    ) -> anyhow::Result<host::VmState> {
        host::build(ctx, handle, source)
    }

    async fn apply(state: &host::VmState, script: &str, name: &str) -> anyhow::Result<()> {
        let table: mlua::Table = state
            .lua
            .load(script)
            .set_name(name)
            .eval_async()
            .await
            .map_err(|err| anyhow::anyhow!("{name} did not return a plugin table: {err}"))?;
        let apply: mlua::Function = table
            .get("apply")
            .map_err(|_| anyhow::anyhow!("{name} returned a table with no `apply` function"))?;
        apply
            .call_async::<()>(state.ctx_table.clone())
            .await
            .map_err(|err| anyhow::anyhow!("{name}: apply() failed: {err}"))
    }

    fn call(
        state: &host::VmState,
        func: FnId,
        args: Vec<Value>,
    ) -> BoxFuture<'static, anyhow::Result<Value>> {
        let function = state.function(func);
        let lua = state.lua.clone();
        let bound = state
            .bound
            .as_ref()
            .map(|bound| (Arc::clone(&bound.handle.stop), bound.budget));
        Box::pin(async move {
            let Some(function) = function else {
                anyhow::bail!(
                    "the plugin has no function #{func}; it was unregistered or never existed"
                );
            };
            let values = args
                .iter()
                .map(|arg| json_to_lua(&lua, arg))
                .collect::<mlua::Result<Vec<_>>>()
                .map_err(|err| anyhow::anyhow!("converting arguments to Lua: {err}"))?;
            match function
                .call_async::<mlua::Value>(mlua::MultiValue::from_iter(values))
                .await
            {
                Ok(value) => lua_to_json(&lua, value)
                    .map_err(|err| anyhow::anyhow!("converting the result: {err}")),
                Err(err) => {
                    let (reason, budget) = bound
                        .map(|(flag, budget)| {
                            (StopReason::from_u8(flag.load(Ordering::SeqCst)), budget)
                        })
                        .unwrap_or((StopReason::None, DEFAULT_CALL_BUDGET));
                    Err(describe_failure(reason, budget, err))
                }
            }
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

/// The per-call bound on a registry plugin's VM.
pub(crate) struct Bound {
    handle: BoundsHandle,
    budget: Duration,
}

impl Bound {
    fn new(budget: Duration) -> Self {
        let now = Instant::now();
        Bound {
            budget,
            handle: BoundsHandle {
                deadline: Arc::new(Mutex::new(now + budget)),
                wall: now + VM_LIFETIME,
                memory_limit: MEMORY_LIMIT,
                stop: Arc::new(std::sync::atomic::AtomicU8::new(StopReason::None.as_u8())),
                cancel: None,
            },
        }
    }

    /// Start a call's clock.
    fn arm(&self) {
        *self
            .handle
            .deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now() + self.budget;
    }

    /// Park the clock and clear the stop flag while nothing runs.
    fn relax(&self) {
        *self
            .handle
            .deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now() + VM_LIFETIME;
        self.handle
            .stop
            .store(StopReason::None.as_u8(), Ordering::SeqCst);
    }
}

/// Say why a call failed. The latched flag decides, never the message: a
/// timeout, a memory cap and a plugin's own `error("exceeded its time
/// budget")` all look the same as text.
fn describe_failure(reason: StopReason, budget: Duration, err: mlua::Error) -> anyhow::Error {
    match reason {
        StopReason::Time => anyhow::anyhow!(
            "the plugin exceeded its {}ms compute budget for one call",
            budget.as_millis()
        ),
        StopReason::Memory => anyhow::anyhow!(
            "the plugin exceeded its {} MB memory budget",
            MEMORY_LIMIT / (1024 * 1024)
        ),
        StopReason::Interrupted => anyhow::anyhow!("the plugin was interrupted by the user"),
        StopReason::Calls | StopReason::None => anyhow::anyhow!("{err}"),
    }
}

/// Bound a registry plugin's VM with the scripted tools' machinery. Call this
/// rather than its parts: [`install_bounds`] holds the three details
/// (`jit.flush()` after `jit.off()`, `set_global_hook`, the stop guard) that
/// each failed when reimplemented.
pub(crate) fn bind(
    lua: &mlua::Lua,
    source: PluginSource,
    budget: Duration,
) -> mlua::Result<Option<Bound>> {
    match source {
        PluginSource::FirstParty => Ok(None),
        PluginSource::Registry => {
            let bound = Bound::new(budget);
            install_bounds(lua, &bound.handle)?;
            Ok(Some(bound))
        }
    }
}

#[cfg(test)]
mod tests;

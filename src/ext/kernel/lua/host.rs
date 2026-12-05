//! The tables a Lua plugin sees: `ctx` and `wizard`.
//!
//! What they do is [`host_api`]; this file converts Lua values to JSON and
//! back and holds Lua functions by [`FnId`]. `ctx` methods take `self` so
//! `ctx:tool{...}` works, and ignore it: the closures carry the [`Ctx`], so
//! copying the table cannot reach another plugin's context.
//!
//! `filesystem` and `process` name functions inside `os` and `io`, and
//! [`Stdlib`] is all or nothing, so declaring either opens both libraries and
//! [`narrow_stdlib`] blanks the names of the one not declared. The
//! confinement of `wizard.fs` follows `filesystem` alone: a `process`-only
//! plugin runs under `Stdlib::Full` and still has its file helpers pinned to
//! the project directory.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mlua::{Lua, LuaOptions, StdLib, Table, Value as LuaValue};
use serde_json::Value;

use super::super::host_api::{self, Effects, ToolSpec};
use super::super::manifest::{Capability, CapabilitySet, PluginSource};
use super::super::services::Service;
use super::super::vm::{FnId, VmHandle};
use super::super::{Ctx, VmShutdown};
use super::{Bound, LuaEngine, bind};
use crate::tools::lua::{
    Stdlib, blank_globals, install_wizard_lib, json_to_lua, lua_to_json, sandboxed_libs,
};

/// Everything one plugin's VM owns.
pub(crate) struct VmState {
    pub(crate) ctx_table: Table,
    /// Tool bodies, command bodies, event handlers and teardowns, by number.
    functions: Arc<Mutex<HashMap<FnId, mlua::Function>>>,
    effects: Effects,
    pub(crate) bound: Option<Bound>,
    pub(crate) lua: Lua,
}

impl Drop for VmState {
    /// The closures in `ctx_table` hold `functions`, and every function in it
    /// holds the state, so the cycle is broken here.
    fn drop(&mut self) {
        self.functions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl VmState {
    pub(crate) fn function(&self, id: FnId) -> Option<mlua::Function> {
        self.functions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned()
    }
}

/// Holds Lua functions for the host closures to hand out by number.
#[derive(Clone)]
struct Registry {
    functions: Arc<Mutex<HashMap<FnId, mlua::Function>>>,
    next: Arc<AtomicU64>,
}

impl Registry {
    fn hold(&self, function: mlua::Function) -> FnId {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.functions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, function);
        id
    }
}

/// Build a plugin's VM: sandbox, `wizard`, `ctx`. The bound goes on first
/// (inside [`bind`]) because a hook on a JIT-compiled state crashes and
/// `disable_jit` is what takes the `jit` switch away from the chunk.
pub(crate) fn build(ctx: &Ctx, handle: &VmHandle, source: PluginSource) -> anyhow::Result<VmState> {
    let caps = ctx.capabilities().clone();
    let stdlib = caps.stdlib();
    let libs = match stdlib {
        Stdlib::Full => StdLib::ALL_SAFE,
        Stdlib::Sandboxed => sandboxed_libs(),
    };
    let lua = Lua::new_with(libs, LuaOptions::default())
        .map_err(|err| anyhow::anyhow!("creating the LuaJIT state: {err}"))?;

    let bound = bind(&lua, source, ctx.kernel().call_budget())
        .map_err(|err| anyhow::anyhow!("installing the plugin's bounds: {err}"))?;

    match stdlib {
        Stdlib::Sandboxed => blank_globals(&lua)
            .map_err(|err| anyhow::anyhow!("sandboxing the LuaJIT state: {err}"))?,
        Stdlib::Full => narrow_stdlib(&lua, &caps)
            .map_err(|err| anyhow::anyhow!("narrowing the standard library: {err}"))?,
    }

    install_print(&lua, ctx.name()).map_err(|err| anyhow::anyhow!("installing print(): {err}"))?;

    let fs_profile = if caps.contains(Capability::Filesystem) {
        Stdlib::Full
    } else {
        Stdlib::Sandboxed
    };
    install_wizard_lib(&lua, ctx.kernel().project_root(), fs_profile)
        .map_err(|err| anyhow::anyhow!("installing wizard.*: {err}"))?;
    install_host(&lua, ctx, &caps)
        .map_err(|err| anyhow::anyhow!("installing the capability tables: {err}"))?;

    let registry = Registry {
        functions: Arc::new(Mutex::new(HashMap::new())),
        next: Arc::new(AtomicU64::new(1)),
    };
    let effects = Effects::default();
    let ctx_table = build_ctx_table(&lua, ctx, handle, &registry, &effects)
        .map_err(|err| anyhow::anyhow!("building the ctx table: {err}"))?;

    Ok(VmState {
        ctx_table,
        functions: registry.functions,
        effects,
        bound,
        lua,
    })
}

/// `print` goes to the log. A plugin's VM never ends, so the buffer a scripted
/// tool's `print` fills would only grow; `wizard.ui.notify` talks to the user.
fn install_print(lua: &Lua, plugin: &str) -> mlua::Result<()> {
    let plugin = plugin.to_string();
    let print = lua.create_function(move |lua, values: mlua::MultiValue| {
        let mut line = String::new();
        for (i, value) in values.into_iter().enumerate() {
            if i > 0 {
                line.push('\t');
            }
            line.push_str(&crate::tools::lua::lua_value_to_string(lua, value)?);
        }
        tracing::debug!(plugin = %plugin, "{line}");
        Ok(())
    })?;
    lua.globals().set("print", print)
}

/// Blank the `os` and `io` names belonging to a capability the plugin did not
/// declare, and `require`/`package` for everyone. Only reached under
/// [`Stdlib::Full`]; setting an absent name to nil is a no-op, so the lists
/// may over-reach.
pub(crate) fn narrow_stdlib(lua: &Lua, caps: &CapabilitySet) -> mlua::Result<()> {
    let globals = lua.globals();
    let os: Option<Table> = globals.get("os").ok();
    let io: Option<Table> = globals.get("io").ok();

    if !caps.contains(Capability::Process) {
        if let Some(os) = &os {
            for name in ["execute", "getenv", "exit"] {
                os.set(name, LuaValue::Nil)?;
            }
        }
        if let Some(io) = &io {
            io.set("popen", LuaValue::Nil)?;
        }
    }

    if !caps.contains(Capability::Filesystem) {
        if let Some(os) = &os {
            for name in ["remove", "rename", "tmpname"] {
                os.set(name, LuaValue::Nil)?;
            }
        }
        if let Some(io) = &io {
            for name in [
                "open", "lines", "input", "output", "read", "write", "close", "popen", "tmpfile",
            ] {
                io.set(name, LuaValue::Nil)?;
            }
        }
        // `dofile` and `loadfile` open a path and run it.
        for name in ["dofile", "loadfile"] {
            globals.set(name, LuaValue::Nil)?;
        }
    }

    // `package.loadlib` maps a `.so` into this process and calls it, and no
    // capability means "run native code". Scripted tools keep it: their author
    // is the user. A plugin can come from the registry, where `filesystem`
    // would otherwise carry native execution in with it.
    globals.set("require", LuaValue::Nil)?;
    globals.set("package", LuaValue::Nil)?;

    Ok(())
}

/// Add the rest of `wizard` to the table [`install_wizard_lib`] created.
fn install_host(lua: &Lua, ctx: &Ctx, caps: &CapabilitySet) -> mlua::Result<()> {
    let wizard: Table = lua.globals().get("wizard")?;
    wizard.set("plugin", ctx.name())?;

    // `wizard.fs` is the spec's name for the two helpers already there.
    let fs = lua.create_table()?;
    fs.set("read", wizard.get::<mlua::Function>("read_file")?)?;
    fs.set("write", wizard.get::<mlua::Function>("write_file")?)?;
    wizard.set("fs", fs)?;

    let sleep = lua.create_async_function(|_, millis: u64| async move {
        tokio::time::sleep(Duration::from_millis(millis).min(host_api::MAX_SLEEP)).await;
        Ok(())
    })?;
    wizard.set("sleep", sleep)?;

    let plugin = ctx.name().to_string();
    let log = lua.create_function(move |_, message: String| {
        tracing::info!(plugin = %plugin, "{message}");
        Ok(())
    })?;
    wizard.set("log", log)?;

    wizard.set("limits", to_lua(lua, &host_api::limits())?)?;
    let truncate_host = ctx.host();
    let truncate = lua.create_function(move |_, (text, max_bytes): (String, Option<usize>)| {
        Ok(host_api::truncate(&*truncate_host, text, max_bytes))
    })?;
    wizard.set("truncate", truncate)?;

    if caps.contains(Capability::Filesystem) {
        wizard.set("paths", to_lua(lua, &host_api::paths(ctx))?)?;
    }

    for call in host_api::HOST_CALLS {
        if !caps.contains(call.capability) {
            continue;
        }
        let table = match wizard.get::<Option<Table>>(call.table)? {
            Some(table) => table,
            None => {
                let table = lua.create_table()?;
                wizard.set(call.table, &table)?;
                table
            }
        };
        let host = ctx.host();
        let plugin = ctx.name().to_string();
        let function = lua.create_async_function(move |lua, args: mlua::Variadic<LuaValue>| {
            let host = Arc::clone(&host);
            let plugin = plugin.clone();
            let args: mlua::Result<Vec<Value>> =
                args.into_iter().map(|arg| lua_to_json(&lua, arg)).collect();
            async move {
                let out = host_api::call_host(&host, &plugin, call, args?)
                    .await
                    .map_err(external)?;
                to_lua(&lua, &out)
            }
        })?;
        table.set(call.name, function)?;
    }
    Ok(())
}

/// JSON to Lua where a plugin reads the result with `if x then`: `null` is
/// nil, at the top and in an object's own fields, not mlua's truthy NULL.
fn to_lua(lua: &Lua, value: &Value) -> mlua::Result<LuaValue> {
    match value {
        Value::Null => Ok(LuaValue::Nil),
        Value::Object(map) => {
            let table = lua.create_table()?;
            for (key, value) in map.iter().filter(|(_, value)| !value.is_null()) {
                table.set(key.as_str(), json_to_lua(lua, value)?)?;
            }
            Ok(LuaValue::Table(table))
        }
        other => json_to_lua(lua, other),
    }
}

/// A host error as a Lua error, with the whole cause chain: a host call's
/// reason is usually underneath its top line.
fn external(err: anyhow::Error) -> mlua::Error {
    mlua::Error::external(Box::<dyn std::error::Error + Send + Sync>::from(format!(
        "{err:#}"
    )))
}

/// Build the `ctx` table `apply` is handed.
fn build_ctx_table(
    lua: &Lua,
    ctx: &Ctx,
    handle: &VmHandle,
    registry: &Registry,
    effects: &Effects,
) -> mlua::Result<Table> {
    let table = lua.create_table()?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let tool = lua.create_function(move |lua, (_this, spec): (Table, Table)| {
        let name: String = spec.get("name")?;
        let execute: mlua::Function = spec.get("execute").map_err(|_| {
            mlua::Error::external(format!("ctx:tool{{name='{name}'}} has no execute function"))
        })?;
        let parameters = match spec.get::<LuaValue>("parameters") {
            Ok(LuaValue::Nil) | Err(_) => None,
            Ok(value) => Some(lua_to_json(lua, value)?),
        };
        let spec = ToolSpec {
            description: spec.get("description").unwrap_or_default(),
            access: spec.get("access").ok(),
            parameters,
            execute: r.hold(execute),
            name,
        };
        host_api::tool(&c, &h, spec).map_err(external)
    })?;
    table.set("tool", tool)?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let command = lua.create_function(move |_, (_this, spec): (Table, Table)| {
        let name: String = spec.get("name")?;
        let run: mlua::Function = spec.get("run").map_err(|_| {
            mlua::Error::external(format!("ctx:command{{name='{name}'}} has no run function"))
        })?;
        let surfaces = match spec.get::<Table>("surfaces") {
            Ok(list) => Some(
                list.sequence_values::<String>()
                    .collect::<mlua::Result<_>>()?,
            ),
            Err(_) => None,
        };
        let description = spec.get("description").unwrap_or_default();
        let args = spec.get("args").unwrap_or_default();
        host_api::command(&c, &h, name, description, args, surfaces, r.hold(run)).map_err(external)
    })?;
    table.set("command", command)?;

    let c = ctx.clone();
    let provider = lua.create_function(move |_, (_this, _spec): (Table, LuaValue)| {
        Err::<(), _>(external(host_api::provider(&c, "Lua")))
    })?;
    table.set("provider", provider)?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let on =
        lua.create_function(
            move |_,
                  (_this, event, callback, priority): (
                Table,
                String,
                mlua::Function,
                Option<i32>,
            )| {
                let event = host_api::subscription(&event).map_err(external)?;
                host_api::on(&c, &h, event, r.hold(callback), priority);
                Ok(())
            },
        )?;
    table.set("on", on)?;

    let c = ctx.clone();
    let emit = lua.create_async_function(
        move |lua, (_this, event, payload): (Table, String, LuaValue)| {
            let ctx = c.clone();
            let event = host_api::parse_event(&event);
            let payload = lua_to_json(&lua, payload);
            async move {
                let dispatch = ctx.emit(event.map_err(external)?, payload?).await;
                to_lua(&lua, &host_api::emit_result(dispatch))
            }
        },
    )?;
    table.set("emit", emit)?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let provide = lua.create_function(
        move |lua, (_this, name, value): (Table, String, LuaValue)| {
            let service = match value {
                LuaValue::Function(func) => host_api::callable(&h, r.hold(func)),
                other => Service::data(lua_to_json(lua, other)?),
            };
            c.provide(name, service);
            Ok(())
        },
    )?;
    table.set("provide", provide)?;

    let c = ctx.clone();
    let inject = lua.create_function(move |lua, (_this, name): (Table, String)| {
        // A Rust service stays nil: Lua cannot call a trait object.
        let Some(service) = c.inject(&name) else {
            return Ok(LuaValue::Nil);
        };
        if let Some(value) = service.as_data() {
            return json_to_lua(lua, value);
        }
        let Some(call) = service.as_callable() else {
            return Ok(LuaValue::Nil);
        };
        let call = Arc::clone(call);
        let func = lua.create_async_function(move |lua, args: LuaValue| {
            let call = Arc::clone(&call);
            let args = lua_to_json(&lua, args);
            async move {
                let out = call(args?).await.map_err(mlua::Error::external)?;
                json_to_lua(&lua, &out)
            }
        })?;
        Ok(LuaValue::Function(func))
    })?;
    table.set("inject", inject)?;

    let c = ctx.clone();
    let plugin = lua.create_async_function(
        move |lua, (_this, name, config): (Table, String, LuaValue)| {
            let ctx = c.clone();
            let config = match config {
                LuaValue::Nil => Ok(None),
                other => lua_to_json(&lua, other).map(Some),
            };
            async move {
                host_api::load_child::<LuaEngine>(&ctx, &name, config?)
                    .await
                    .map_err(external)
            }
        },
    )?;
    table.set("plugin", plugin)?;

    let (r, e) = (registry.clone(), effects.clone());
    let effect = lua.create_function(
        move |_, (_this, dispose, label): (Table, mlua::Function, Option<String>)| {
            e.push(label, "lua", r.hold(dispose));
            Ok(())
        },
    )?;
    table.set("effect", effect)?;

    let config = ctx.config().clone();
    table.set(
        "config",
        lua.create_function(move |lua, _: Table| json_to_lua(lua, &config))?,
    )?;

    let name = ctx.name().to_string();
    table.set(
        "name",
        lua.create_function(move |_, _: Table| Ok(name.clone()))?,
    )?;

    Ok(table)
}

/// Run the plugin's teardowns, newest first.
pub(crate) async fn run_effects(state: &VmState) -> VmShutdown {
    state
        .effects
        .run(|id| {
            let function = state.function(id);
            async move {
                let Some(function) = function else {
                    anyhow::bail!("gone before it ran");
                };
                function
                    .call_async::<()>(())
                    .await
                    .map_err(|err| anyhow::anyhow!("{err}"))
            }
        })
        .await
}

//! The globals a JavaScript plugin sees: `ctx` and `wizard`.
//!
//! What they do is [`host_api`]; this file converts QuickJS values to JSON and
//! back and holds JS functions by [`FnId`]. Methods take their spec as the
//! first argument where Lua's `ctx:tool{...}` passes the table as `self`.
//!
//! What is blocked, and why:
//!
//! - **Modules.** `import` resolves through a loader the embedder installs.
//!   Neither of rquickjs's loaders (`loader`, `dyn-load`) is enabled and
//!   [`runtime_for`] never calls `set_loader`, so both forms of `import` have
//!   nothing to resolve against.
//! - **`Atomics` and `SharedArrayBuffer`.** `Atomics.wait` blocks a thread
//!   without running bytecode, where the interrupt handler that bounds a
//!   plugin never fires.
//! - **`FinalizationRegistry`.** Its callback runs at garbage collection,
//!   outside any call and so outside any deadline. `WeakRef` stays; it
//!   schedules nothing.
//!
//! `eval` and `Function` stay, as Lua keeps `load`: compiled text runs in the
//! same VM under the same bound, and QuickJS exposes no bytecode loader. `Date`
//! stays because the language needs it, so unlike sandboxed Lua every JS
//! plugin can read the clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rquickjs::prelude::{Async, Opt, Rest};
use rquickjs::{
    AsyncContext, Ctx as JsCtx, Exception, Function, JobError, Module, Object, Value as JsValue,
};
use serde_json::Value;

use super::super::host_api::{self, Effects, ToolSpec};
use super::super::manifest::{Capability, CapabilitySet, PluginSource};
use super::super::services::Service;
use super::super::vm::{FnId, VmHandle};
use super::super::{Ctx, VmShutdown};
use super::convert::{js_to_json, json_to_js};
use super::{Bound, JsEngine, runtime_for};
use crate::tools::lua::{Stdlib, resolve_plugin_path};

/// Where a plugin's callbacks live: a JavaScript array on the VM's own
/// globals, indexed by [`FnId`]. `rquickjs::Persistent` is not `Send`, so a
/// Rust-side table of them could not live on the VM's spawned task. The array
/// is non-enumerable and non-writable; a plugin that corrupts it anyway breaks
/// only its own VM.
const REGISTRY: &str = "__wizard_callbacks__";

/// Everything one plugin's VM owns. `AsyncContext` holds the runtime, so
/// dropping this stops the VM.
pub(crate) struct VmState {
    context: AsyncContext,
    effects: Effects,
    pub(crate) bound: Option<Bound>,
}

/// Hands out [`REGISTRY`] indices.
#[derive(Clone, Default)]
struct Registry {
    next: Arc<AtomicU64>,
}

impl Registry {
    fn hold<'js>(&self, ctx: &JsCtx<'js>, function: Function<'js>) -> rquickjs::Result<FnId> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let table: rquickjs::Array = ctx.globals().get(REGISTRY)?;
        table.set(id as usize, function)?;
        Ok(id)
    }
}

/// Build a plugin's VM: runtime, bound, sandbox, `wizard`, `ctx`.
pub(crate) async fn build(
    ctx: &Ctx,
    handle: &VmHandle,
    source: PluginSource,
) -> anyhow::Result<VmState> {
    let (context, bound) = runtime_for(source, ctx.kernel().call_budget()).await?;

    let caps = ctx.capabilities().clone();
    let effects = Effects::default();
    let built: Result<anyhow::Result<()>, JobError> = context
        .async_with(async |js| {
            narrow_globals(&js).map_err(|err| anyhow::anyhow!("narrowing the globals: {err}"))?;
            install_callback_table(&js)
                .map_err(|err| anyhow::anyhow!("installing the callback table: {err}"))?;
            install_console(&js, ctx.name())
                .map_err(|err| anyhow::anyhow!("installing console: {err}"))?;
            install_wizard(&js, ctx, &caps)
                .map_err(|err| anyhow::anyhow!("installing wizard.*: {err}"))?;
            install_ctx(&js, ctx, handle, &Registry::default(), &effects)
                .map_err(|err| anyhow::anyhow!("building the ctx object: {err}"))?;
            Ok(())
        })
        .await;
    settled(&context, built).await?;

    Ok(VmState {
        context,
        effects,
        bound,
    })
}

/// Run the plugin module and call its default export's `apply`. A module, so
/// the `export default {...}` that `tsc` and `esbuild` emit loads as is.
pub(crate) async fn apply(state: &VmState, script: &str, module_name: &str) -> anyhow::Result<()> {
    let script = script.to_string();
    let module_name = module_name.to_string();
    let applied: Result<anyhow::Result<()>, JobError> = state
        .context
        .async_with(async |js| {
            let declared = Module::declare(js.clone(), module_name.as_str(), script.as_str())
                .map_err(|err| {
                    anyhow::anyhow!("{module_name} did not parse: {}", thrown(&js, err))
                })?;
            let (module, promise) = declared.eval().map_err(|err| {
                anyhow::anyhow!("{module_name} failed to evaluate: {}", thrown(&js, err))
            })?;
            promise.into_future::<()>().await.map_err(|err| {
                anyhow::anyhow!("{module_name} failed to evaluate: {}", thrown(&js, err))
            })?;

            let default: Object = module.get("default").map_err(|_| {
                anyhow::anyhow!("{module_name} has no default export; a plugin is `export default {{ name, apply }}`")
            })?;
            let apply: Function = default.get("apply").map_err(|_| {
                anyhow::anyhow!("{module_name}'s default export has no `apply` function")
            })?;
            let ctx_object: Object = js.globals().get("ctx").map_err(|err| {
                anyhow::anyhow!("the ctx object went missing before apply(): {err}")
            })?;

            let answer: JsValue = apply
                .call((ctx_object,))
                .map_err(|err| anyhow::anyhow!("{module_name}: apply() failed: {}", thrown(&js, err)))?;
            // `apply` may be async; a rejection is a load failure.
            if let Some(promise) = answer.into_promise() {
                promise.into_future::<()>().await.map_err(|err| {
                    anyhow::anyhow!("{module_name}: apply() failed: {}", thrown(&js, err))
                })?;
            }
            Ok(())
        })
        .await;
    settled(&state.context, applied).await
}

/// Call a held callback with JSON arguments and read its answer as JSON. The
/// future is owned, so the VM loop can run several: `AsyncContext` releases
/// its lock whenever a call parks on a host future, which lets a tool's
/// `ctx.emit` reach a handler in the same VM.
pub(crate) fn call_function(
    state: &VmState,
    func: FnId,
    args: Vec<Value>,
) -> impl std::future::Future<Output = anyhow::Result<Value>> + use<> {
    let context = state.context.clone();
    async move {
        // Flattened to a `String` while the context is in hand; see `thrown`.
        let answer: Result<anyhow::Result<Value>, JobError> = context
            .async_with(async |js| {
                let inner = async {
                    let table: rquickjs::Array = js.globals().get(REGISTRY)?;
                    let function: Function = table.get(func as usize).map_err(|_| {
                        rquickjs::Error::new_from_js_message(
                            "undefined",
                            "function",
                            "the plugin has no callback with that id",
                        )
                    })?;

                    let mut converted = Vec::with_capacity(args.len());
                    for arg in &args {
                        converted.push(json_to_js(&js, arg)?);
                    }
                    let answer: JsValue = function.call((Rest(converted),))?;
                    // Checked before consuming, because `into_promise` takes
                    // ownership and a non-promise has to survive it untouched.
                    let answer = if answer.is_promise() {
                        answer
                            .into_promise()
                            .expect("checked")
                            .into_future::<JsValue>()
                            .await?
                    } else {
                        answer
                    };
                    js_to_json(&answer)
                };
                inner
                    .await
                    .map_err(|err| anyhow::anyhow!("{}", thrown(&js, err)))
            })
            .await;
        settled(&context, answer).await
    }
}

/// Run the plugin's teardowns, newest first.
pub(crate) async fn run_effects(state: &VmState) -> VmShutdown {
    state
        .effects
        .run(|id| {
            let call = call_function(state, id, Vec::new());
            async move { call.await.map(drop) }
        })
        .await
}

// ---------------------------------------------------------------------------
// The sandbox
// ---------------------------------------------------------------------------

/// Remove the globals the module docs list. Everything else a plugin reaches
/// is pure computation or something the host put there behind a capability.
fn narrow_globals(js: &JsCtx<'_>) -> rquickjs::Result<()> {
    let globals = js.globals();
    for name in ["Atomics", "SharedArrayBuffer", "FinalizationRegistry"] {
        globals.remove(name)?;
    }
    Ok(())
}

/// Create this VM's callback array, hidden from `Object.keys`.
fn install_callback_table<'js>(js: &JsCtx<'js>) -> rquickjs::Result<()> {
    let table = rquickjs::Array::new(js.clone())?;
    // `prop` with an explicit descriptor rather than `set`, so a plugin
    // enumerating its own globals does not see the host's bookkeeping and a
    // plugin assigning to the name cannot replace the array wholesale.
    js.globals().prop(
        REGISTRY,
        // `Property::from` sets only HAS_VALUE, so the property is born
        // non-writable, non-enumerable and non-configurable. Naming the three
        // flags would *grant* them.
        rquickjs::object::Property::from(table),
    )
}

/// `console.log`, `.warn` and `.error` write to the log, as Lua's `print`
/// does: a VM that never ends would only grow a buffer. `wizard.ui.notify`
/// talks to the user.
fn install_console<'js>(js: &JsCtx<'js>, plugin: &str) -> rquickjs::Result<()> {
    let console = Object::new(js.clone())?;
    for (name, level) in [
        ("log", 0u8),
        ("info", 0),
        ("debug", 0),
        ("warn", 1),
        ("error", 2),
    ] {
        let plugin = plugin.to_string();
        let function = Function::new(js.clone(), move |args: Rest<JsValue>| {
            let line = args
                .0
                .iter()
                .map(display_value)
                .collect::<Vec<_>>()
                .join(" ");
            match level {
                1 => tracing::warn!(plugin = %plugin, "{line}"),
                2 => tracing::error!(plugin = %plugin, "{line}"),
                _ => tracing::debug!(plugin = %plugin, "{line}"),
            }
        })?;
        console.set(name, function)?;
    }
    js.globals().set("console", console)
}

/// One `console.log` argument, rendered the way a JavaScript author expects.
///
/// A bare string prints as itself rather than as `"itself"`, which is what
/// every `console` does and what makes the difference between a readable log
/// line and a quoted one.
fn display_value(value: &JsValue<'_>) -> String {
    if let Some(text) = value.as_string() {
        return text.to_string().unwrap_or_default();
    }
    match js_to_json(value) {
        Ok(Value::String(text)) => text,
        Ok(json) => json.to_string(),
        Err(_) => "<unreadable>".to_string(),
    }
}

// ---------------------------------------------------------------------------
// `wizard.*`
// ---------------------------------------------------------------------------

/// Build the `wizard` global: the ungated helpers, then the host calls the
/// manifest's capabilities allow.
fn install_wizard<'js>(js: &JsCtx<'js>, ctx: &Ctx, caps: &CapabilitySet) -> rquickjs::Result<()> {
    let wizard = Object::new(js.clone())?;
    wizard.set("plugin", ctx.name())?;
    // The sibling of Lua's `wizard.runtime == "luajit"`.
    wizard.set("runtime", "quickjs")?;

    install_fs(js, &wizard, ctx, caps)?;
    wizard.set("limits", json_to_js(js, &host_api::limits())?)?;
    let truncate_host = ctx.host();
    let truncate = Function::new(js.clone(), move |text: String, max_bytes: Opt<usize>| {
        host_api::truncate(&*truncate_host, text, max_bytes.0)
    })?;
    wizard.set("truncate", truncate)?;

    let sleep = Function::new(
        js.clone(),
        Async(|millis: u64| async move {
            tokio::time::sleep(Duration::from_millis(millis).min(host_api::MAX_SLEEP)).await;
            Ok::<(), rquickjs::Error>(())
        }),
    )?;
    wizard.set("sleep", sleep)?;

    let plugin = ctx.name().to_string();
    let log = Function::new(js.clone(), move |message: String| {
        tracing::info!(plugin = %plugin, "{message}");
    })?;
    wizard.set("log", log)?;

    if caps.contains(Capability::Filesystem) {
        wizard.set("paths", json_to_js(js, &host_api::paths(ctx))?)?;
    }

    for call in host_api::HOST_CALLS {
        if !caps.contains(call.capability) {
            continue;
        }
        let table = match wizard.get::<_, Option<Object>>(call.table)? {
            Some(table) => table,
            None => {
                let table = Object::new(js.clone())?;
                wizard.set(call.table, table.clone())?;
                table
            }
        };
        let host = ctx.host();
        let plugin = ctx.name().to_string();
        let function = Function::new(
            js.clone(),
            Async(move |cx: JsCtx<'js>, args: Rest<JsValue<'js>>| {
                let host = Arc::clone(&host);
                let plugin = plugin.clone();
                let args: rquickjs::Result<Vec<Value>> = args.0.iter().map(js_to_json).collect();
                async move {
                    let out = host_api::call_host(&host, &plugin, call, args?)
                        .await
                        .map_err(|err| external(&cx, err))?;
                    if out.is_null() {
                        return Ok(JsValue::new_undefined(cx.clone()));
                    }
                    json_to_js(&cx, &out)
                }
            }),
        )?;
        table.set(call.name, function)?;
    }

    js.globals().set("wizard", wizard)
}

/// `wizard.fs.read` / `.write`, confined to the project root without
/// [`Capability::Filesystem`].
///
/// The confinement decision itself is [`resolve_plugin_path`], which is the
/// function the Lua host's `wizard.read_file` goes through. Two copies of that
/// walk would be two places for a `..` to stop being caught, which is the
/// argument for keeping `src/tools/http.rs` as one shared module.
fn install_fs<'js>(
    js: &JsCtx<'js>,
    wizard: &Object<'js>,
    ctx: &Ctx,
    caps: &CapabilitySet,
) -> rquickjs::Result<()> {
    // Follows `filesystem` and not the standard-library profile, exactly as the
    // Lua host does: there is no library profile here to follow.
    let profile = if caps.contains(Capability::Filesystem) {
        Stdlib::Full
    } else {
        Stdlib::Sandboxed
    };
    let root = ctx.kernel().project_root().to_path_buf();

    let fs = Object::new(js.clone())?;
    let read_root = root.clone();
    let read = Function::new(js.clone(), move |cx: JsCtx<'js>, path: String| {
        let resolved = resolve_plugin_path(&read_root, &path, profile)
            .map_err(|reason| external(&cx, anyhow::anyhow!(reason)))?;
        std::fs::read_to_string(&resolved).map_err(|err| external(&cx, anyhow::anyhow!("{err}")))
    })?;
    fs.set("read", read)?;

    let write = Function::new(
        js.clone(),
        move |cx: JsCtx<'js>, path: String, contents: String| {
            let resolved = resolve_plugin_path(&root, &path, profile)
                .map_err(|reason| external(&cx, anyhow::anyhow!(reason)))?;
            if let Some(parent) = resolved.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| external(&cx, anyhow::anyhow!("{err}")))?;
            }
            std::fs::write(&resolved, contents)
                .map_err(|err| external(&cx, anyhow::anyhow!("{err}")))
        },
    )?;
    fs.set("write", write)?;

    wizard.set("fs", fs)
}

/// A host error as a plain thrown `Error` whose `.message` is the whole cause
/// chain. A returned `rquickjs::Error` would be thrown as a `TypeError` with
/// "Error converting from js..." in front, and a plugin that hands
/// `e.message` back puts that in front of the model.
fn external(js: &JsCtx<'_>, err: anyhow::Error) -> rquickjs::Error {
    Exception::throw_message(js, &format!("{err:#}"))
}

/// What a QuickJS failure said. `rquickjs::Error::Exception` carries nothing;
/// the thrown value stays in the context, so it has to be read here, while the
/// context is in hand, or the plugin's own message is lost.
fn thrown(js: &JsCtx<'_>, err: rquickjs::Error) -> String {
    if !matches!(err, rquickjs::Error::Exception) {
        return err.to_string();
    }
    described(&js.catch())
}

/// What [`thrown`] says about one value.
fn described(caught: &JsValue<'_>) -> String {
    if let Some(exception) = caught.as_exception() {
        let message = exception.message().unwrap_or_default();
        return match exception.stack() {
            Some(stack) if !stack.trim().is_empty() => format!("{message}\n{}", stack.trim_end()),
            _ if message.is_empty() => "an uncaught exception".to_string(),
            _ => message,
        };
    }
    match js_to_json(caught) {
        Ok(Value::String(text)) => text,
        Ok(json) => json.to_string(),
        Err(_) => "an uncaught exception".to_string(),
    }
}

/// The answer of an `async_with`, with a queued job that threw as its error.
/// An ordinary exception in a promise callback is a rejection and never gets
/// here; what does is the uncatchable kind, the interrupt above all.
async fn settled<T>(
    context: &AsyncContext,
    outcome: Result<anyhow::Result<T>, JobError>,
) -> anyhow::Result<T> {
    match outcome {
        Ok(answer) => answer,
        Err(job) => Err(anyhow::anyhow!("{}", job_threw(context, &job).await)),
    }
}

pub(crate) async fn job_threw(context: &AsyncContext, job: &JobError) -> String {
    context
        .with(|js| match job.into_value(&js) {
            Ok(value) => described(&value),
            Err(err) => err.to_string(),
        })
        .await
}

// ---------------------------------------------------------------------------
// `ctx`
// ---------------------------------------------------------------------------

/// Build the `ctx` object. A global, because a module is evaluated before
/// anything can be passed to it; [`apply`] hands the same object to `apply`.
fn install_ctx<'js>(
    js: &JsCtx<'js>,
    ctx: &Ctx,
    handle: &VmHandle,
    registry: &Registry,
    effects: &Effects,
) -> rquickjs::Result<()> {
    let object = Object::new(js.clone())?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let tool = Function::new(js.clone(), move |cx: JsCtx<'js>, spec: Object<'js>| {
        let name: String = spec.get("name")?;
        let execute: Function = spec.get("execute").map_err(|_| {
            external(
                &cx,
                anyhow::anyhow!("ctx.tool({{ name: '{name}' }}) has no execute function"),
            )
        })?;
        let parameters = match spec.get::<_, JsValue>("parameters") {
            Ok(value) if !value.is_undefined() && !value.is_null() => Some(js_to_json(&value)?),
            _ => None,
        };
        let spec = ToolSpec {
            description: spec.get("description").unwrap_or_default(),
            access: spec.get("access").ok(),
            parameters,
            execute: r.hold(&cx, execute)?,
            name,
        };
        host_api::tool(&c, &h, spec).map_err(|err| external(&cx, err))
    })?;
    object.set("tool", tool)?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let command = Function::new(js.clone(), move |cx: JsCtx<'js>, spec: Object<'js>| {
        let name: String = spec.get("name")?;
        let run: Function = spec.get("run").map_err(|_| {
            external(
                &cx,
                anyhow::anyhow!("ctx.command({{ name: '{name}' }}) has no run function"),
            )
        })?;
        let surfaces = match spec.get::<_, rquickjs::Array>("surfaces") {
            Ok(list) => Some(list.iter::<String>().collect::<rquickjs::Result<_>>()?),
            Err(_) => None,
        };
        let description = spec.get("description").unwrap_or_default();
        let args = spec.get("args").unwrap_or_default();
        let run = r.hold(&cx, run)?;
        host_api::command(&c, &h, name, description, args, surfaces, run)
            .map_err(|err| external(&cx, err))
    })?;
    object.set("command", command)?;

    let c = ctx.clone();
    let provider = Function::new(
        js.clone(),
        move |cx: JsCtx<'js>, _spec: Opt<JsValue<'js>>| {
            Err::<(), _>(external(&cx, host_api::provider(&c, "JavaScript")))
        },
    )?;
    object.set("provider", provider)?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let on = Function::new(
        js.clone(),
        move |cx: JsCtx<'js>, event: String, callback: Function<'js>, priority: Opt<i32>| {
            let event = host_api::subscription(&event).map_err(|err| external(&cx, err))?;
            host_api::on(&c, &h, event, r.hold(&cx, callback)?, priority.0);
            Ok::<(), rquickjs::Error>(())
        },
    )?;
    object.set("on", on)?;

    let c = ctx.clone();
    let emit = Function::new(
        js.clone(),
        Async(
            move |cx: JsCtx<'js>, event: String, payload: Opt<JsValue<'js>>| {
                let ctx = c.clone();
                let event = host_api::parse_event(&event);
                let payload = payload
                    .0
                    .map(|value| js_to_json(&value))
                    .transpose()
                    .map(|value| value.unwrap_or(Value::Null));
                async move {
                    let event = event.map_err(|err| external(&cx, err))?;
                    let dispatch = ctx.emit(event, payload?).await;
                    json_to_js(&cx, &host_api::emit_result(dispatch))
                }
            },
        ),
    )?;
    object.set("emit", emit)?;

    let (c, h, r) = (ctx.clone(), handle.clone(), registry.clone());
    let provide = Function::new(
        js.clone(),
        move |cx: JsCtx<'js>, name: String, value: JsValue<'js>| {
            let service = match value.as_function() {
                Some(func) => host_api::callable(&h, r.hold(&cx, func.clone())?),
                None => Service::data(js_to_json(&value)?),
            };
            c.provide(name, service);
            Ok::<(), rquickjs::Error>(())
        },
    )?;
    object.set("provide", provide)?;

    let c = ctx.clone();
    let inject = Function::new(js.clone(), move |cx: JsCtx<'js>, name: String| {
        // A Rust service stays `undefined`: JS cannot call a trait object.
        let Some(service) = c.inject(&name) else {
            return Ok(JsValue::new_undefined(cx.clone()));
        };
        if let Some(value) = service.as_data() {
            return json_to_js(&cx, value);
        }
        let Some(call) = service.as_callable() else {
            return Ok(JsValue::new_undefined(cx.clone()));
        };
        let call = Arc::clone(call);
        let func = Function::new(
            cx.clone(),
            Async(move |cx: JsCtx<'js>, args: Opt<JsValue<'js>>| {
                let call = Arc::clone(&call);
                let args = args
                    .0
                    .filter(|value| !value.is_undefined() && !value.is_null())
                    .map(|value| js_to_json(&value))
                    .unwrap_or(Ok(Value::Null));
                async move {
                    let out = call(args?).await.map_err(|err| external(&cx, err))?;
                    json_to_js(&cx, &out)
                }
            }),
        )?;
        Ok(func.into_value())
    })?;
    object.set("inject", inject)?;

    let c = ctx.clone();
    let plugin = Function::new(
        js.clone(),
        Async(
            move |cx: JsCtx<'js>, name: String, config: Opt<JsValue<'js>>| {
                let ctx = c.clone();
                let config = config
                    .0
                    .filter(|value| !value.is_undefined() && !value.is_null())
                    .map(|value| js_to_json(&value))
                    .transpose();
                async move {
                    host_api::load_child::<JsEngine>(&ctx, &name, config?)
                        .await
                        .map_err(|err| external(&cx, err))
                }
            },
        ),
    )?;
    object.set("plugin", plugin)?;

    let (r, e) = (registry.clone(), effects.clone());
    let effect = Function::new(
        js.clone(),
        move |cx: JsCtx<'js>, dispose: Function<'js>, label: Opt<String>| {
            e.push(label.0, "js", r.hold(&cx, dispose)?);
            Ok::<(), rquickjs::Error>(())
        },
    )?;
    object.set("effect", effect)?;

    let config = ctx.config().clone();
    let config = Function::new(js.clone(), move |cx: JsCtx<'js>| json_to_js(&cx, &config))?;
    object.set("config", config)?;

    let name = ctx.name().to_string();
    object.set("name", Function::new(js.clone(), move || name.clone())?)?;

    js.globals().set("ctx", object)
}

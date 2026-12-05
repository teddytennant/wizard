//! The plugin API both script engines expose, written once.
//!
//! `ctx` and `wizard` mean the same in Lua and JavaScript. Each engine's host
//! converts its values to JSON, holds script functions by [`FnId`], and calls
//! into this module for everything else: the tools, commands and handlers a
//! plugin registers, the capability-gated `wizard.*` calls, and the shapes of
//! what comes back.
//!
//! A capability a plugin did not declare is absent, not refusing:
//! `wizard.http == nil` in Lua, `=== undefined` in JavaScript, so a plugin can
//! ask whether it may fetch without trying.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::bus::{Dispatch, Event, EventHandler, HandlerFuture, Verdict};
use super::manifest::{Capability, PluginSource};
use super::services::Service;
use super::vm::Engine;
use super::vm::{FnId, VmHandle};
use super::{Ctx, ExecRequest, HostBridge, VmShutdown};
use crate::commands::surface::Surface;
use crate::commands::{CommandFuture, CommandHandler, PluginCommand};
use crate::tools::{
    MAX_OUTPUT_BYTES, Tool, ToolAccess, ToolContext, ToolError, ToolKind, ToolOutput,
    truncate_output_without_spill,
};

/// Longest a plugin may park in `wizard.sleep`. A sleeping plugin costs no CPU
/// so the bound never stops it, and one that slept for a day would look wedged.
pub(crate) const MAX_SLEEP: Duration = Duration::from_secs(60);

/// Budget a `wizard.process.exec` gets when it names none: the shell tool's
/// foreground default, which is also the host's ceiling.
const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(30);

/// One capability-gated `wizard.<table>.<name>` function.
pub(crate) struct HostCall {
    pub table: &'static str,
    pub name: &'static str,
    pub capability: Capability,
}

/// Every host call, in the order the tables are built.
pub(crate) const HOST_CALLS: &[HostCall] = &[
    HostCall {
        table: "http",
        name: "get",
        capability: Capability::Network,
    },
    HostCall {
        table: "http",
        name: "post",
        capability: Capability::Network,
    },
    HostCall {
        table: "http",
        name: "put",
        capability: Capability::Network,
    },
    HostCall {
        table: "model",
        name: "complete",
        capability: Capability::Model,
    },
    HostCall {
        table: "ui",
        name: "notify",
        capability: Capability::Ui,
    },
    HostCall {
        table: "agent",
        name: "spawn",
        capability: Capability::Agent,
    },
    HostCall {
        table: "process",
        name: "run",
        capability: Capability::Process,
    },
    HostCall {
        table: "process",
        name: "exec",
        capability: Capability::Process,
    },
];

/// Run one host call. Arguments and result are JSON; `null` means nothing
/// came back, which an engine turns into its own nil.
pub(crate) async fn call_host(
    host: &Arc<dyn HostBridge>,
    plugin: &str,
    call: &HostCall,
    args: Vec<Value>,
) -> anyhow::Result<Value> {
    let name = format!("wizard.{}.{}", call.table, call.name);
    let text = |i: usize| string_arg(&name, &args, i);
    Ok(match (call.table, call.name) {
        ("http", method) => {
            let body = match args.get(1) {
                None | Some(Value::Null) => None,
                Some(_) => Some(text(1)?),
            };
            Value::String(host.http(&method.to_uppercase(), &text(0)?, body).await?)
        }
        ("model", _) => Value::String(host.model(plugin, &text(0)?).await?),
        ("ui", _) => {
            host.notify(plugin, &text(0)?).await?;
            Value::Null
        }
        ("agent", _) => Value::String(host.spawn_agent(plugin, &text(0)?).await?),
        ("process", "run") => Value::String(host.run(plugin, &text(0)?).await?),
        ("process", _) => {
            let request = exec_request(args.first().unwrap_or(&Value::Null))?;
            let outcome = host.exec(plugin, request).await?;
            // `null` for no exit code and no timeout: a sentinel like -1 is a
            // number a plugin will compare against zero and get wrong.
            json!({
                "stdout": outcome.stdout,
                "stderr": outcome.stderr,
                "code": outcome.code,
                "timed_out": outcome.timed_out,
            })
        }
        _ => unreachable!("{name} is not in HOST_CALLS"),
    })
}

/// Argument `i` as a string. A number is accepted and printed, as both
/// engines' own string coercion does.
fn string_arg(call: &str, args: &[Value], i: usize) -> anyhow::Result<String> {
    match args.get(i) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Number(number)) => Ok(number.to_string()),
        _ => anyhow::bail!("{call}: argument {} must be a string", i + 1),
    }
}

/// One `wizard.process.exec{ argv, cwd, timeout_ms }`. Each mistake is refused
/// rather than defaulted, because both are silent otherwise: an `argv` given
/// as a string runs a program whose name has spaces in it.
fn exec_request(spec: &Value) -> anyhow::Result<ExecRequest> {
    let empty = Vec::new();
    let argv = match spec.get("argv") {
        Some(Value::Array(argv)) => Some(argv),
        // Lua's `{}` has no array or object to it and arrives as an object.
        Some(Value::Object(map)) if map.is_empty() => Some(&empty),
        _ => None,
    };
    let Some(argv) = argv else {
        anyhow::bail!(
            "wizard.process.exec needs argv, a list of the program and its arguments; a shell \
             line goes to wizard.process.run"
        );
    };
    let argv = argv
        .iter()
        .enumerate()
        .map(|(i, _)| string_arg("wizard.process.exec argv", argv, i))
        .collect::<anyhow::Result<Vec<_>>>()?;
    if argv.is_empty() {
        anyhow::bail!("wizard.process.exec was given an empty argv");
    }
    let cwd = spec
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty());
    // LuaJIT numbers are floats, so a whole number can arrive as 3000.0.
    let millis = spec
        .get("timeout_ms")
        .and_then(|ms| ms.as_u64().or_else(|| ms.as_f64().map(|ms| ms as u64)));
    Ok(ExecRequest {
        argv,
        cwd: cwd.map(std::path::PathBuf::from),
        timeout: millis.map_or(DEFAULT_EXEC_TIMEOUT, Duration::from_millis),
    })
}

/// `wizard.limits`: the byte budgets native tools use, so a ported tool caps
/// its answer the way the native one did.
pub(crate) fn limits() -> Value {
    json!({
        "output": MAX_OUTPUT_BYTES,
        "diff": crate::tools::MAX_DIFF_BYTES,
        "search": crate::tools::MAX_SEARCH_BYTES,
        "listing": crate::tools::MAX_LISTING_BYTES,
        "error": crate::tools::MAX_ERROR_BYTES,
    })
}

/// `wizard.truncate(text, max_bytes)`, the head/tail framing a native tool's
/// output gets (a script has no session sink to spill into).
pub(crate) fn truncate(text: String, max_bytes: Option<usize>) -> String {
    truncate_output_without_spill(text, max_bytes.unwrap_or(MAX_OUTPUT_BYTES).max(1))
}

/// `wizard.paths`, for plugins with `filesystem`. Built from `Config`'s own
/// accessors so the test-time redirect of `~/.wizard` holds for plugins too;
/// a plugin deriving the path from `HOME` would write to the real one. An
/// accessor that fails leaves its key out.
pub(crate) fn paths(ctx: &Ctx) -> Value {
    use crate::config::Config;
    let mut paths = serde_json::Map::new();
    paths.insert(
        "project".into(),
        ctx.kernel().project_root().to_string_lossy().into(),
    );
    for (key, path) in [
        ("home", Config::wizard_dir()),
        ("source", Config::source_dir()),
        ("evolution_log", Config::evolution_log_path()),
    ] {
        if let Ok(path) = path {
            paths.insert(key.into(), path.to_string_lossy().into());
        }
    }
    Value::Object(paths)
}

/// What `ctx.emit` returns.
pub(crate) fn emit_result(dispatch: Dispatch) -> Value {
    let mut result = json!({
        "payload": dispatch.payload,
        "vetoed": dispatch.veto.is_some(),
        "veto": null,
        "ran": dispatch.ran,
        "failures": dispatch.failures.len(),
    });
    if let Some(veto) = dispatch.veto {
        result["veto"] = veto.reason.into();
        result["veto_by"] = veto.plugin.into();
    }
    result
}

/// The event `ctx.emit` named.
pub(crate) fn parse_event(name: &str) -> anyhow::Result<Event> {
    Event::parse(name).ok_or_else(|| anyhow::anyhow!("'{name}' is not an event"))
}

/// The event `ctx.on` named. Refused at load rather than never firing.
pub(crate) fn subscription(name: &str) -> anyhow::Result<Event> {
    Event::parse(name).ok_or_else(|| {
        anyhow::anyhow!(
            "'{name}' is not an event; a subscription to a name nothing emits would silently \
             never fire"
        )
    })
}

/// Subscribe a held function to `event`.
pub(crate) fn on(ctx: &Ctx, handle: &VmHandle, event: Event, func: FnId, priority: Option<i32>) {
    let handler = ScriptHandler {
        handle: handle.clone(),
        func,
    };
    ctx.on(
        event,
        priority.unwrap_or(super::bus::DEFAULT_PRIORITY),
        Arc::new(handler),
    );
}

/// What `ctx.tool{...}` declared, with its body already held.
pub(crate) struct ToolSpec {
    pub name: String,
    pub description: String,
    /// `None` when the plugin gave no schema.
    pub parameters: Option<Value>,
    pub access: Option<String>,
    pub execute: FnId,
}

/// Register a tool whose body is a held function.
pub(crate) fn tool(ctx: &Ctx, handle: &VmHandle, spec: ToolSpec) -> anyhow::Result<()> {
    let access = match spec.access.as_deref() {
        Some("read_only") => ToolAccess::ReadOnly,
        Some("edit") => ToolAccess::Edit,
        // Anything else is the conservative answer: `ToolAccess` drives plan
        // mode's read-only gate.
        _ => ToolAccess::Execute,
    };
    ctx.tool(Arc::new(ScriptTool {
        name: spec.name,
        description: spec.description,
        parameters: spec.parameters.map_or_else(empty_schema, object_schema),
        access,
        handle: handle.clone(),
        func: spec.execute,
    }))
    .map_err(anyhow::Error::from)
}

/// Register a slash command whose body is a held function. `surfaces` absent
/// means every surface; present and empty means none, so a typo cannot
/// silently mean the opposite.
pub(crate) fn command(
    ctx: &Ctx,
    handle: &VmHandle,
    name: String,
    description: String,
    args: String,
    surfaces: Option<Vec<String>>,
    run: FnId,
) -> anyhow::Result<()> {
    let body = ScriptCommand {
        handle: handle.clone(),
        func: run,
    };
    let mut command = PluginCommand::new(name.clone(), description, Arc::new(body)).args(args);
    if let Some(surfaces) = surfaces {
        let named = surfaces
            .iter()
            .map(|value| surface_named(&name, value))
            .collect::<anyhow::Result<Vec<_>>>()?;
        command = command.only(&named);
    }
    ctx.command(command).map_err(anyhow::Error::from)
}

/// An unknown surface is refused rather than skipped, or the command would be
/// missing from exactly the surface its author meant.
fn surface_named(command: &str, value: &str) -> anyhow::Result<Surface> {
    match value {
        "tui" => Ok(Surface::Tui),
        "gui" => Ok(Surface::Gui),
        "gateway" => Ok(Surface::Gateway),
        "acp" => Ok(Surface::Acp),
        other => anyhow::bail!("command '{command}' names surface '{other}' (tui|gui|gateway|acp)"),
    }
}

/// `ctx.provider` exists so the API has the same shape in every language, and
/// always refuses: a provider is TLS and SSE framing, which stays in Rust.
pub(crate) fn provider(ctx: &Ctx, language: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "plugin '{}': a provider cannot be registered from {language}. Providers are transport \
         code and stay in Rust; see docs/plugins.md.",
        ctx.name()
    )
}

/// `ctx.provide(name, fn)`: other plugins call the held function with one
/// JSON argument.
pub(crate) fn callable(handle: &VmHandle, func: FnId) -> Service {
    let handle = handle.clone();
    Service::callable(move |args| {
        let handle = handle.clone();
        async move { handle.call(func, vec![args]).await }
    })
}

/// `ctx.plugin(name, config)`: load a child plugin of the same language from
/// the plugin root, unloaded with its parent. Takes a name, never a path.
pub(crate) async fn load_child<E: Engine>(
    ctx: &Ctx,
    name: &str,
    config: Option<Value>,
) -> anyhow::Result<String> {
    if name.contains(['/', '\\']) || name.contains("..") {
        anyhow::bail!(
            "'{name}' is not a plugin name; ctx.plugin takes a name under the plugin directory, \
             not a path"
        );
    }
    let dir = ctx.kernel().plugin_root().join(name);
    let parent = Some(ctx.id().clone());
    let id = super::vm::load_dir::<E>(ctx.kernel(), &dir, PluginSource::Registry, parent, config)
        .await?;
    ctx.record_child(id.clone());
    Ok(id.to_string())
}

/// `ctx.effect(dispose, label)` teardowns, run at unload newest first.
#[derive(Clone, Default)]
pub(crate) struct Effects(Arc<Mutex<Vec<(String, FnId)>>>);

impl Effects {
    pub fn push(&self, label: Option<String>, language: &str, func: FnId) {
        let label = label.unwrap_or_else(|| format!("{language} effect #{func}"));
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((label, func));
    }

    /// Run every teardown, newest first. A failure is recorded and the next
    /// one still runs.
    pub async fn run<F, Fut>(&self, call: F) -> VmShutdown
    where
        F: Fn(FnId) -> Fut,
        Fut: std::future::Future<Output = anyhow::Result<()>>,
    {
        let effects = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        let mut shutdown = VmShutdown::default();
        for (label, func) in effects.into_iter().rev() {
            match call(func).await {
                Ok(()) => shutdown.effects += 1,
                Err(err) => {
                    tracing::error!(effect = %label, error = %err, "a plugin teardown failed");
                    shutdown.failures.push(format!("{label}: {err:#}"));
                }
            }
        }
        shutdown
    }
}

/// The schema for a tool that declared no parameters: every provider wants an
/// object here.
fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// Lua has no empty object, so `properties = {}` arrives as `[]`, which a
/// provider rejects or reads as "unspecified arguments". Turn it back.
fn object_schema(mut schema: Value) -> Value {
    if schema.as_array().is_some_and(Vec::is_empty) {
        return empty_schema();
    }
    if let Some(properties) = schema.get_mut("properties")
        && properties.as_array().is_some_and(Vec::is_empty)
    {
        *properties = Value::Object(serde_json::Map::new());
    }
    schema
}

/// The second argument a tool body gets. Only `cwd` can cross into a script;
/// the rest of [`ToolContext`] is Rust handles, reached through `wizard.*`.
fn tool_context(ctx: &ToolContext) -> Value {
    json!({ "cwd": ctx.cwd.to_string_lossy() })
}

/// A tool whose body is a script function.
struct ScriptTool {
    name: String,
    description: String,
    parameters: Value,
    access: ToolAccess,
    handle: VmHandle,
    func: FnId,
}

#[async_trait]
impl Tool for ScriptTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> Value {
        self.parameters.clone()
    }

    fn access(&self) -> ToolAccess {
        self.access
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Scripted
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let value = self
            .handle
            .call(self.func, vec![args, tool_context(ctx)])
            .await
            .map_err(|source| ToolError::Execution {
                tool: self.name.clone(),
                source,
            })?;
        Ok(tool_output(value, ctx))
    }
}

/// A tool body's return value as a [`ToolOutput`]:
///
/// - a string is the content, `null` is empty;
/// - `{ content = "...", is_error = true }` says which it is, so a tool can
///   report bad news without a marker word in the text the model reads;
/// - anything else is JSON text.
///
/// Without an explicit `is_error`, content starting `error:` is a failure,
/// the convention scripted tools already use.
pub(crate) fn tool_output(value: Value, ctx: &ToolContext) -> ToolOutput {
    let (content, declared) = match value {
        Value::Null => (String::new(), None),
        Value::String(text) => (text, None),
        Value::Object(map) if map.get("content").is_some_and(Value::is_string) => {
            let content = map["content"].as_str().unwrap_or_default().to_string();
            (content, map.get("is_error").and_then(Value::as_bool))
        }
        other => (other.to_string(), None),
    };
    let is_error = declared.unwrap_or_else(|| {
        let trimmed = content.trim_start();
        trimmed.starts_with("error:") || trimmed.starts_with("Error:")
    });
    let content = ctx.truncate(content, MAX_OUTPUT_BYTES);
    if is_error {
        ToolOutput::error(content)
    } else {
        ToolOutput::ok(content)
    }
}

/// A slash command whose body is a script function.
struct ScriptCommand {
    handle: VmHandle,
    func: FnId,
}

impl CommandHandler for ScriptCommand {
    fn run(&self, args: String) -> CommandFuture {
        let handle = self.handle.clone();
        let func = self.func;
        Box::pin(async move {
            let value = handle.call(func, vec![Value::String(args)]).await?;
            Ok(match value {
                Value::Null => String::new(),
                Value::String(text) => text,
                other => other.to_string(),
            })
        })
    }
}

/// An event handler whose body is a script function.
struct ScriptHandler {
    handle: VmHandle,
    func: FnId,
}

impl EventHandler for ScriptHandler {
    fn handle(&self, event: Event, payload: Value) -> HandlerFuture {
        let handle = self.handle.clone();
        let func = self.func;
        Box::pin(async move {
            let answer = handle
                .call(func, vec![Value::String(event.name().to_string()), payload])
                .await?;
            Ok(verdict_of(answer))
        })
    }
}

/// A handler's answer: nothing observes, `{ payload }` rewrites, `{ veto }`
/// refuses. A table with neither key observes, so `return {}` does not blank
/// the payload for everything after it.
pub(crate) fn verdict_of(answer: Value) -> Verdict {
    let Value::Object(map) = &answer else {
        return Verdict::Continue;
    };
    if let Some(Value::String(reason)) = map.get("veto") {
        return Verdict::Veto(reason.clone());
    }
    match map.get("payload") {
        Some(payload) => Verdict::Rewrite(payload.clone()),
        None => Verdict::Continue,
    }
}

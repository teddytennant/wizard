//! Installed pi extensions, each run by Node through `host.mjs`.
//!
//! One process per extension entry, started at boot. Its tools and commands
//! go into the plugin kernel like any plugin's; its event handlers become hook
//! specs ([`hook_specs`]) that the hook engine fires through [`fire`], so a pi
//! `tool_call` handler blocks the way an exit-2 hook does.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::oneshot;

use crate::commands::PluginCommand;
use crate::hooks::{Handler, HookEvent, HookSpec, Origin};
use crate::kernel::{Ctx, Kernel, Plugin, PluginManifest, PluginSource};
use crate::tools::{Tool, ToolContext, ToolError, ToolKind, ToolOutput};

const HOST: &str = include_str!("host.mjs");

/// Importing TypeScript and running the factory; past this it counts as hung.
const START_TIMEOUT: Duration = Duration::from_secs(20);

/// The pi events Wizard fires, and the hook event each one rides on.
const EVENTS: [(&str, HookEvent); 6] = [
    ("session_start", HookEvent::SessionStart),
    ("session_shutdown", HookEvent::SessionEnd),
    ("before_agent_start", HookEvent::UserPromptSubmit),
    ("tool_call", HookEvent::PreToolUse),
    ("tool_result", HookEvent::PostToolUse),
    ("agent_end", HookEvent::TurnEnd),
];

#[derive(Debug, Deserialize)]
struct Ready {
    tools: Vec<ToolDef>,
    commands: Vec<CommandDef>,
    events: Vec<String>,
    #[serde(default)]
    ignored: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ToolDef {
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct CommandDef {
    name: String,
    description: String,
}

/// Requests waiting for an answer, and why the process is gone once it is.
/// One lock for both, so a request can't be queued after the drain.
#[derive(Default)]
struct Calls {
    pending: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    exited: Option<String>,
}

/// One running extension.
pub struct Extension {
    /// `<package>/<entry>`, for messages.
    name: String,
    ready: Ready,
    stdin: tokio::sync::Mutex<ChildStdin>,
    calls: Arc<Mutex<Calls>>,
    next: AtomicU64,
}

impl Extension {
    /// Start `node host.mjs <entry>` in `cwd` and wait for its `ready` line.
    pub async fn start(name: &str, entry: &Path, host: &Path, cwd: &Path) -> Result<Arc<Self>> {
        let mut child = Command::new("node")
            .arg(host)
            .arg(entry)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("couldn't run node; pi extensions need Node 22.18 or newer")?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            bail!("node started without pipes");
        };
        let last_err = Arc::new(Mutex::new(String::new()));
        let label = name.to_string();
        let keep = last_err.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::info!("pi extension {label}: {line}");
                *keep.lock().unwrap_or_else(PoisonError::into_inner) = line;
            }
        });

        let mut lines = BufReader::new(stdout).lines();
        let first = tokio::time::timeout(START_TIMEOUT, lines.next_line())
            .await
            .map_err(|_| anyhow!("it didn't start within {}s", START_TIMEOUT.as_secs()))??;
        let first: Value = match first {
            Some(line) => serde_json::from_str(&line).context("its first line wasn't JSON")?,
            None => {
                let status = child.wait().await?;
                let why = last_err
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                bail!("node exited ({status}) before the extension loaded: {why}");
            }
        };
        if let Some(error) = first.get("error").and_then(Value::as_str) {
            bail!("{error}");
        }
        let ready: Ready = serde_json::from_value(first).context("unexpected ready line")?;

        let calls = Arc::new(Mutex::new(Calls::default()));
        let shared = calls.clone();
        let label = name.to_string();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                    tracing::warn!("pi extension {label} wrote a line that isn't JSON: {line}");
                    continue;
                };
                let Some(id) = reply.get("id").and_then(Value::as_u64) else {
                    continue;
                };
                let answer = match reply.get("error") {
                    Some(error) => Err(error.as_str().unwrap_or("failed").to_string()),
                    None => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
                };
                let waiter = shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending
                    .remove(&id);
                if let Some(waiter) = waiter {
                    let _ = waiter.send(answer);
                }
            }
            let status = child.wait().await.map(|s| s.to_string());
            let why = last_err
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let message = format!(
                "pi extension {label} exited ({}){}",
                status.unwrap_or_else(|e| e.to_string()),
                if why.is_empty() {
                    String::new()
                } else {
                    format!(": {why}")
                }
            );
            tracing::warn!("{message}");
            let mut calls = shared.lock().unwrap_or_else(PoisonError::into_inner);
            for (_, waiter) in calls.pending.drain() {
                let _ = waiter.send(Err(message.clone()));
            }
            calls.exited = Some(message);
        });

        Ok(Arc::new(Self {
            name: name.to_string(),
            ready,
            stdin: tokio::sync::Mutex::new(stdin),
            calls,
            next: AtomicU64::new(1),
        }))
    }

    /// Send one request and wait for its answer.
    async fn call(&self, mut request: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        request["id"] = json!(id);
        let (tx, rx) = oneshot::channel();
        {
            let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(why) = &calls.exited {
                return Err(why.clone());
            }
            calls.pending.insert(id, tx);
        }
        let line = format!("{request}\n");
        // A failed write means the process is gone; the reader answers `rx`.
        let _ = self.stdin.lock().await.write_all(line.as_bytes()).await;
        rx.await
            .unwrap_or_else(|_| Err(format!("pi extension {} stopped", self.name)))
    }

    /// The pi events this extension listens for that Wizard never fires.
    fn unfired(&self) -> Vec<&str> {
        self.ready
            .events
            .iter()
            .map(String::as_str)
            .filter(|e| !EVENTS.iter().any(|(name, _)| name == e))
            .collect()
    }
}

static RUNNING: Mutex<Vec<Arc<Extension>>> = Mutex::new(Vec::new());

fn running() -> Vec<Arc<Extension>> {
    RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Start every installed extension and load it into `kernel`.
pub async fn boot(kernel: &Kernel) {
    let Ok(home) = super::wizard_home() else {
        return;
    };
    let entries = super::installed_extensions(&home);
    if entries.is_empty() {
        return;
    }
    let host = home.join("extensions").join(".host.mjs");
    if std::fs::read_to_string(&host).ok().as_deref() != Some(HOST)
        && let Err(err) = std::fs::write(&host, HOST)
    {
        tracing::warn!("couldn't write {}: {err}", host.display());
        return;
    }
    let root = kernel.project_root().to_path_buf();
    let started = futures_util::future::join_all(
        entries
            .iter()
            .map(|(name, entry)| Extension::start(name, entry, &host, &root)),
    )
    .await;
    for ((name, _), result) in entries.iter().zip(started) {
        match result {
            Ok(ext) => load(kernel, ext),
            Err(err) => tracing::warn!("pi extension {name} didn't start: {err:#}"),
        }
    }
}

fn load(kernel: &Kernel, ext: Arc<Extension>) {
    let unfired = ext.unfired();
    if !unfired.is_empty() {
        tracing::warn!(
            "pi extension {} listens for events Wizard doesn't fire: {}",
            ext.name,
            unfired.join(", ")
        );
    }
    if !ext.ready.ignored.is_empty() {
        tracing::info!(
            "pi extension {}: ignored {}",
            ext.name,
            ext.ready.ignored.join(", ")
        );
    }
    let id: String = format!("pi-{}", ext.name)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let plugin = Arc::new(PiPlugin {
        manifest: PluginManifest::new(id),
        ext: ext.clone(),
    });
    match kernel.load_with_source(plugin, PluginSource::Registry, None, None) {
        Ok(_) => RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ext),
        Err(err) => tracing::warn!("pi extension {} didn't load: {err}", ext.name),
    }
}

struct PiPlugin {
    manifest: PluginManifest,
    ext: Arc<Extension>,
}

impl Plugin for PiPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn apply(&self, ctx: &mut Ctx) -> anyhow::Result<()> {
        for def in &self.ext.ready.tools {
            let tool = PiTool {
                ext: self.ext.clone(),
                def: def.clone(),
            };
            if let Err(err) = ctx.tool(Arc::new(tool)) {
                tracing::warn!("pi extension {}: {err}", self.ext.name);
            }
        }
        for def in &self.ext.ready.commands {
            let ext = self.ext.clone();
            let name = def.name.clone();
            let run = move |args: String| {
                let (ext, name) = (ext.clone(), name.clone());
                async move {
                    let reply = ext
                        .call(json!({ "method": "command", "name": name, "args": args }))
                        .await
                        .map_err(anyhow::Error::msg)?;
                    Ok(notes(&reply).join("\n"))
                }
            };
            let command = PluginCommand::new(&def.name, &def.description, Arc::new(run));
            if let Err(err) = ctx.command(command) {
                tracing::warn!("pi extension {}: {err}", self.ext.name);
            }
        }
        Ok(())
    }
}

fn notes(reply: &Value) -> Vec<&str> {
    reply["notes"]
        .as_array()
        .map(|lines| lines.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// A tool an extension registered.
struct PiTool {
    ext: Arc<Extension>,
    def: ToolDef,
}

#[async_trait]
impl Tool for PiTool {
    fn name(&self) -> &str {
        &self.def.name
    }

    fn description(&self) -> &str {
        &self.def.description
    }

    fn parameters(&self) -> Value {
        self.def.parameters.clone()
    }

    fn kind(&self) -> ToolKind {
        ToolKind::Scripted
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let request = json!({ "method": "tool", "name": self.def.name, "args": args });
        Ok(match self.ext.call(request).await {
            Ok(reply) => {
                let text = reply["text"].as_str().unwrap_or_default();
                if reply["isError"] == true {
                    ToolOutput::error(text)
                } else {
                    ToolOutput::ok(text)
                }
            }
            Err(err) => ToolOutput::error(err),
        })
    }
}

/// A hook spec for every event a running extension listens for and Wizard
/// fires. A failed `tool_call` blocks the call, as it does in pi.
pub fn hook_specs() -> Vec<HookSpec> {
    specs_for(&running())
}

pub(crate) fn specs_for(extensions: &[Arc<Extension>]) -> Vec<HookSpec> {
    let mut specs = Vec::new();
    for ext in extensions {
        for (name, event) in EVENTS {
            if ext.ready.events.iter().any(|e| e == name) {
                specs.push(HookSpec {
                    event,
                    matcher: None,
                    handler: Handler::Pi {
                        extension: ext.name.clone(),
                        event: name.to_string(),
                    },
                    timeout_secs: None,
                    origin: Origin::Native,
                    json: false,
                    condition: None,
                    is_async: false,
                    block_on_failure: name == "tool_call",
                    source: format!("pi extension {}", ext.name),
                });
            }
        }
    }
    specs
}

/// What one extension's handlers made of a hook payload.
pub enum Fired {
    /// Block, with the reason.
    Block(String),
    /// Hook stdout: `{"updated_args": ...}` or context text.
    Stdout(String),
}

/// Run `event`'s handlers in `extension` on a hook payload.
pub async fn fire(extension: &str, event: &str, payload: &Value) -> Result<Fired, String> {
    let all = running();
    #[cfg(test)]
    let all = [
        all,
        TESTING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
    ]
    .concat();
    let ext = all
        .into_iter()
        .find(|ext| ext.name == extension)
        .ok_or_else(|| format!("pi extension {extension} isn't running"))?;
    let reply = ext
        .call(json!({ "method": "event", "event": event, "payload": payload }))
        .await
        .map_err(|err| format!("pi extension {extension}: {err}"))?;
    for line in notes(&reply) {
        tracing::info!("pi extension {extension}: {line}");
    }
    Ok(match reply["block"].as_str() {
        Some(reason) => Fired::Block(reason.to_string()),
        None => Fired::Stdout(reply["stdout"].as_str().unwrap_or_default().to_string()),
    })
}

/// Extensions tests started. [`fire`] finds them; [`hook_specs`] doesn't, so
/// a test's extension never reaches another test's hook engine.
#[cfg(test)]
static TESTING: Mutex<Vec<Arc<Extension>>> = Mutex::new(Vec::new());

/// Start `entry` as extension `name` and register it for [`fire`].
#[cfg(test)]
pub(crate) async fn start_for_test(name: &str, entry: &Path) -> Result<Arc<Extension>> {
    let dir = tempfile::tempdir()?;
    let host = dir.path().join("host.mjs");
    std::fs::write(&host, HOST)?;
    let ext = Extension::start(name, entry, &host, dir.path()).await?;
    TESTING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(ext.clone());
    Ok(ext)
}

#[cfg(test)]
impl Extension {
    pub(crate) async fn request(&self, request: Value) -> Result<Value, String> {
        self.call(request).await
    }

    pub(crate) fn tool_names(&self) -> Vec<&str> {
        self.ready.tools.iter().map(|t| t.name.as_str()).collect()
    }

    pub(crate) fn command_names(&self) -> Vec<&str> {
        self.ready
            .commands
            .iter()
            .map(|c| c.name.as_str())
            .collect()
    }
}

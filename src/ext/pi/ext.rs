//! Installed pi extensions, each run by Node through `host.mjs`.
//!
//! One process per extension entry, started at boot. Its tools and commands
//! go into the plugin kernel like any plugin's; its event handlers become hook
//! specs ([`hook_specs`]) that the hook engine fires through [`fire`], so a pi
//! `tool_call` handler blocks the way an exit-2 hook does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

use crate::agent::{InterviewGate, InterviewQuestion};
use crate::commands::PluginCommand;
use crate::ext::hooks::{Handler, HookEvent, HookSpec, Origin};
use crate::ext::kernel::{Ctx, Kernel, Plugin, PluginId, PluginManifest, PluginSource};
use crate::tools::{Tool, ToolContext, ToolError, ToolKind, ToolOutput};

const HOST: &str = include_str!("host.mjs");

/// Importing TypeScript and running the factory; past this it counts as hung.
const START_TIMEOUT: Duration = Duration::from_secs(20);

/// The pi events Wizard fires as hooks, and the hook event each one rides on.
/// `host.mjs` itself fires `session_start` and `session_shutdown` when it
/// starts and stops.
const EVENTS: [(&str, HookEvent); 4] = [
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
    /// `None` once [`shutdown`] closed it.
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    calls: Arc<Mutex<Calls>>,
    next: AtomicU64,
}

impl Extension {
    /// Start `node host.mjs <entry>` in `cwd` and wait for its `ready` line.
    /// `entries` is where `pi.appendEntry` writes.
    pub async fn start(
        name: &str,
        entry: &Path,
        host: &Path,
        cwd: &Path,
        entries: &Path,
    ) -> Result<Arc<Self>> {
        let mut child = Command::new("node")
            .arg(host)
            .arg(entry)
            .current_dir(cwd)
            .env("NODE_NO_WARNINGS", "1")
            .env("WIZARD_PI_UI", if has_inbox() { "1" } else { "0" })
            .env("WIZARD_PI_SESSION", session().unwrap_or_default())
            .env("WIZARD_PI_ENTRIES", entries)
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
        let stdin = Arc::new(tokio::sync::Mutex::new(Some(stdin)));
        // Weak, so dropping the extension still closes the host's stdin.
        let answers = Arc::downgrade(&stdin);
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                    tracing::warn!("pi extension {label} wrote a line that isn't JSON: {line}");
                    continue;
                };
                if let Some(message) = reply.get("message").and_then(Value::as_str) {
                    if !to_user(ToUser::Message(message.to_string())) {
                        tracing::warn!(
                            "pi extension {label} called pi.sendUserMessage, which this \
                             front end can't deliver; dropped: {message}"
                        );
                    }
                    continue;
                }
                if let Some(dialog) = reply.get("dialog").and_then(Value::as_u64) {
                    let question = InterviewQuestion {
                        question: reply["question"].as_str().unwrap_or_default().to_string(),
                        options: serde_json::from_value(reply["options"].clone())
                            .unwrap_or_default(),
                    };
                    let answers = answers.clone();
                    tokio::spawn(async move {
                        let answer = ask(question).await;
                        let line = format!("{}\n", json!({ "dialog": dialog, "answer": answer }));
                        if let Some(stdin) = answers.upgrade()
                            && let Some(stdin) = stdin.lock().await.as_mut()
                        {
                            let _ = stdin.write_all(line.as_bytes()).await;
                        }
                    });
                    continue;
                }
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
            stdin,
            calls,
            next: AtomicU64::new(1),
        }))
    }

    /// Send one request and wait for its answer.
    async fn call(&self, mut request: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        request["id"] = json!(id);
        if request.get("session").is_none()
            && let Some(session) = session()
        {
            request["session"] = json!(session);
        }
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
        if let Some(stdin) = self.stdin.lock().await.as_mut() {
            let _ = stdin.write_all(line.as_bytes()).await;
        }
        rx.await
            .unwrap_or_else(|_| Err(format!("pi extension {} stopped", self.name)))
    }

    /// The pi events this extension listens for that Wizard never fires.
    fn unfired(&self) -> Vec<&str> {
        self.ready
            .events
            .iter()
            .map(String::as_str)
            .filter(|e| !matches!(*e, "session_start" | "session_shutdown"))
            .filter(|e| !EVENTS.iter().any(|(name, _)| name == e))
            .collect()
    }
}

static RUNNING: Mutex<Vec<Arc<Extension>>> = Mutex::new(Vec::new());

/// What an extension asks of the person at the TUI.
#[derive(Debug)]
pub enum ToUser {
    /// `pi.sendUserMessage`: queue it as their next message.
    Message(String),
    /// A `ctx.ui` dialog, answered through the question modal.
    Ask(Vec<InterviewQuestion>, InterviewGate),
    /// What a command run in the background had to say.
    Notice(String),
}

/// The TUI's end of [`ToUser`], once it has [`set_inbox`]ed one.
static INBOX: Mutex<Option<tokio::sync::mpsc::UnboundedSender<ToUser>>> = Mutex::new(None);

/// Send extensions' messages and dialogs to `inbox`. Extensions started
/// afterwards are told they have a UI (`ctx.hasUI`).
pub fn set_inbox(inbox: tokio::sync::mpsc::UnboundedSender<ToUser>) {
    *INBOX.lock().unwrap_or_else(PoisonError::into_inner) = Some(inbox);
}

fn has_inbox() -> bool {
    INBOX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// False when there is no TUI to take it.
fn to_user(item: ToUser) -> bool {
    let inbox = INBOX.lock().unwrap_or_else(PoisonError::into_inner).clone();
    inbox.is_some_and(|inbox| inbox.send(item).is_ok())
}

/// Put one question to the user. `None` when it was dismissed or skipped.
async fn ask(question: InterviewQuestion) -> Option<String> {
    let (gate, wait) = InterviewGate::open();
    if !to_user(ToUser::Ask(vec![question], gate)) {
        return None;
    }
    let answers = wait.await.ok().flatten()?;
    answers
        .into_iter()
        .next()
        .filter(|answer| !answer.is_empty())
}

/// The session the extensions' `pi.appendEntry` entries belong to. The
/// extension host is one per process, so it follows the newest session.
static SESSION: Mutex<Option<String>> = Mutex::new(None);

/// Point the extension host at the session `id`.
pub fn set_session(id: &str) {
    *SESSION.lock().unwrap_or_else(PoisonError::into_inner) = Some(id.to_string());
}

fn session() -> Option<String> {
    SESSION
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn running() -> Vec<Arc<Extension>> {
    RUNNING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Set by [`defer`]: tool registries are built without starting Node until
/// [`start_deferred`].
static DEFERRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Build tool registries without starting extensions, so the TUI's first
/// frame never waits on Node. [`start_deferred`] starts them afterwards.
pub fn defer() {
    DEFERRED.store(true, Ordering::Relaxed);
}

/// Start what [`defer`] held back. Returns how many extensions are running,
/// so the caller knows whether the registry needs rebuilding, and why any
/// didn't start.
pub async fn start_deferred() -> (usize, Vec<String>) {
    DEFERRED.store(false, Ordering::Relaxed);
    let failed = ensure().await;
    (running().len(), failed)
}

/// Serializes [`ensure`], so two sessions starting at once start each
/// extension once.
static SYNCING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Make the running extensions match what may run: start new ones and load
/// them into the plugin kernel, unload and stop removed ones, and restart
/// ones whose files changed (a reinstall, an edit). Called when a session
/// builds its tools, so commands that run no session never start Node. One
/// that failed to start is not tried again until its files change or
/// [`reload`]. Does nothing while [`defer`]red. Returns why any didn't start.
pub async fn ensure() -> Vec<String> {
    sync(false).await
}

/// [`ensure`] for `/reload`: also retries extensions that failed before.
pub async fn reload() -> Vec<String> {
    sync(true).await
}

/// Each extension's name, its files' fingerprint when last started, and
/// whether that start worked.
static TRIED: Mutex<Vec<(String, String, bool)>> = Mutex::new(Vec::new());

/// Bumped whenever the running set changes, so a surface can tell its tool
/// registry is stale.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// See [`GENERATION`].
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

async fn sync(retry: bool) -> Vec<String> {
    if DEFERRED.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let _syncing = SYNCING.lock().await;
    let Ok(home) = super::wizard_home() else {
        return Vec::new();
    };
    let kernel = crate::ext::plugins::kernel();
    let wanted: Vec<(String, PathBuf, String)> =
        super::runnable_extensions(&home, kernel.project_root())
            .into_iter()
            .map(|(name, entry)| {
                let fingerprint = super::found::fingerprint(&entry);
                (name, entry, fingerprint)
            })
            .collect();
    let tried = std::mem::take(&mut *TRIED.lock().unwrap_or_else(PoisonError::into_inner));
    // How the last try of `name` went, if its files are unchanged since.
    let last = |name: &str, fingerprint: &str| {
        tried
            .iter()
            .find(|(n, f, _)| n == name && f == fingerprint)
            .map(|(.., ok)| *ok)
    };
    let gone: Vec<Arc<Extension>> = {
        let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        let (keep, gone) = running.drain(..).partition(|ext| {
            wanted
                .iter()
                .any(|(name, _, f)| *name == ext.name && last(name, f).is_some())
        });
        *running = keep;
        gone
    };
    let mut changed = !gone.is_empty();
    // Dropping the last handle closes the host's stdin, which ends it.
    for ext in gone {
        let _ = kernel.unload(&plugin_id(&ext.name)).await;
    }
    let mut now = Vec::new();
    let mut new = Vec::new();
    for (name, entry, fingerprint) in wanted {
        if running().iter().any(|ext| ext.name == name) {
            now.push((name, fingerprint, true));
        } else if !retry && last(&name, &fingerprint) == Some(false) {
            now.push((name, fingerprint, false));
        } else {
            new.push((name, entry, fingerprint));
        }
    }
    let mut failed = Vec::new();
    if !new.is_empty() {
        let host = home.join("extensions").join(".host.mjs");
        let _ = std::fs::create_dir_all(home.join("extensions"));
        if std::fs::read_to_string(&host).ok().as_deref() != Some(HOST)
            && let Err(err) = std::fs::write(&host, HOST)
        {
            failed.push(format!("couldn't write {}: {err}", host.display()));
            new.clear();
        }
        let root = kernel.project_root().to_path_buf();
        let entries = home.join("pi-entries");
        let started = futures_util::future::join_all(
            new.iter()
                .map(|(name, entry, _)| Extension::start(name, entry, &host, &root, &entries)),
        )
        .await;
        for ((name, _, fingerprint), result) in new.into_iter().zip(started) {
            let ok = match result {
                Ok(ext) => {
                    load(kernel, ext);
                    changed = true;
                    true
                }
                Err(err) => {
                    let why = format!("pi extension {name} didn't start: {err:#}");
                    tracing::warn!("{why}");
                    failed.push(why);
                    false
                }
            };
            now.push((name, fingerprint, ok));
        }
    }
    *TRIED.lock().unwrap_or_else(PoisonError::into_inner) = now;
    if changed {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    failed
}

/// Close every host's stdin and give its `session_shutdown` handlers up to
/// two seconds to finish. Called once, as Wizard exits.
pub async fn shutdown() {
    let all = std::mem::take(&mut *RUNNING.lock().unwrap_or_else(PoisonError::into_inner));
    for ext in &all {
        ext.stdin.lock().await.take();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let exited = |ext: &Arc<Extension>| {
        ext.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .exited
            .is_some()
    };
    while !all.iter().all(exited) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The plugin kernel's name for an extension.
fn plugin_id(name: &str) -> PluginId {
    let id: String = format!("pi-{name}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    PluginId::new(id)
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
    let plugin = Arc::new(PiPlugin {
        manifest: PluginManifest::new(plugin_id(&ext.name).as_str()),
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
                    let request = json!({ "method": "command", "name": name, "args": args });
                    if !has_inbox() {
                        let reply = ext.call(request).await.map_err(anyhow::Error::msg)?;
                        return Ok(notes(&reply).join("\n"));
                    }
                    // The TUI runs a command on its event loop, which also
                    // answers the command's dialogs, so it must not wait here.
                    tokio::spawn(async move {
                        let notice = match ext.call(request).await {
                            Ok(reply) => notes(&reply).join("\n"),
                            Err(err) => format!("error: /{name}: {err}"),
                        };
                        if !notice.trim().is_empty() {
                            to_user(ToUser::Notice(notice));
                        }
                    });
                    Ok(String::new())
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

/// One hook spec per pi event Wizard fires. Each runs that event's handlers
/// in every extension listening for it, so installs and removals need no new
/// hook engine; [`listening`] hides the spec while nobody listens. A failed
/// `tool_call` blocks the call, as in pi.
pub fn hook_specs() -> Vec<HookSpec> {
    EVENTS
        .iter()
        .map(|&(name, event)| HookSpec {
            event,
            matcher: None,
            handler: Handler::Pi {
                event: name.to_string(),
            },
            // A handler may be waiting on the user's answer to a dialog.
            timeout_secs: Some(600),
            origin: Origin::Native,
            json: false,
            condition: None,
            is_async: false,
            block_on_failure: name == "tool_call",
            source: "pi extensions".to_string(),
        })
        .collect()
}

/// The running extensions, or in a test, the ones that test started.
fn scope() -> Vec<Arc<Extension>> {
    #[cfg(test)]
    if let Some(scope) = SCOPE.with(|scope| scope.borrow().clone()) {
        return scope;
    }
    running()
}

/// Whether any extension listens for pi `event`.
pub fn listening(event: &str) -> bool {
    scope()
        .iter()
        .any(|ext| ext.ready.events.iter().any(|e| e == event))
}

/// What the extensions' handlers made of a hook payload.
pub enum Fired {
    /// Block, with the reason.
    Block(String),
    /// Hook stdout: `{"updated_args": ...}` or context text.
    Stdout(String),
}

/// Run pi `event`'s handlers on a hook payload, extension by extension in
/// install order. The first block wins, argument changes carry over to the
/// next extension, and added context is joined.
pub async fn fire(event: &str, payload: &Value) -> Result<Fired, String> {
    let mut payload = payload.clone();
    let mut changed = false;
    let mut added = Vec::new();
    for ext in scope() {
        if !ext.ready.events.iter().any(|e| e == event) {
            continue;
        }
        let reply = ext
            .call(json!({ "method": "event", "event": event, "payload": payload }))
            .await
            .map_err(|err| format!("pi extension {}: {err}", ext.name))?;
        for line in notes(&reply) {
            tracing::info!("pi extension {}: {line}", ext.name);
        }
        if let Some(reason) = reply["block"].as_str() {
            return Ok(Fired::Block(reason.to_string()));
        }
        let stdout = reply["stdout"].as_str().unwrap_or_default();
        match serde_json::from_str::<Value>(stdout) {
            Ok(Value::Object(out)) if out.contains_key("updated_args") => {
                payload["args"] = out["updated_args"].clone();
                changed = true;
            }
            _ if !stdout.is_empty() => added.push(stdout.to_string()),
            _ => {}
        }
    }
    Ok(Fired::Stdout(if changed {
        json!({ "updated_args": payload["args"] }).to_string()
    } else {
        added.join("\n")
    }))
}

#[cfg(test)]
thread_local! {
    /// The extensions a test runs [`fire`] against, instead of the running ones.
    static SCOPE: std::cell::RefCell<Option<Vec<Arc<Extension>>>> = const { std::cell::RefCell::new(None) };
}

/// Run [`fire`] and [`listening`] on this thread against `extensions` only.
#[cfg(test)]
pub(crate) fn scope_for_test(extensions: Vec<Arc<Extension>>) {
    SCOPE.with(|scope| *scope.borrow_mut() = Some(extensions));
}

/// Start `entry` as extension `name`.
#[cfg(test)]
pub(crate) async fn start_for_test(name: &str, entry: &Path) -> Result<Arc<Extension>> {
    let dir = tempfile::tempdir()?.keep();
    let host = dir.join("host.mjs");
    std::fs::write(&host, HOST)?;
    Extension::start(name, entry, &host, &dir, &dir.join("entries")).await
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

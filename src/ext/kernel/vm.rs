//! A scripted plugin's VM: one long-lived engine on a task of its own.
//!
//! A plugin's VM is created once at load and dropped at unload, so state in
//! `apply` survives between calls and `ctx.effect` has something to tear down.
//! The engine lives on one tokio task; callers (a tool the model called, an
//! event the bus dispatched, a slash command) send a [`VmRequest`] through a
//! [`VmHandle`] and await the answer. When the task is gone every call fails
//! with a message saying so rather than hanging.
//!
//! The loop drives requests through a `FuturesUnordered`, not one at a time: a
//! tool that calls `ctx.emit` reaches a handler in its own VM, and a sequential
//! loop would wait forever for the second request. Each engine resumes one
//! coroutine at a time, so this buys re-entrancy without a data race.
//!
//! [`Engine`] is what differs between Lua and JavaScript: building the state,
//! running the script, calling a held function, and the per-call bound.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::lifecycle::PluginId;
use super::manifest::{PluginManifest, PluginSource};
use super::{Ctx, Kernel, KernelError, Ledger, LoadedPlugin, PluginKind, VmShutdown};

/// A script function the host holds by number, so a `Tool` in the agent's
/// registry can name one without borrowing the VM.
pub type FnId = u64;

/// How long an unload waits for a VM's teardowns before abandoning it. The VM
/// being wedged is the state an unload is most likely to find it in.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// One scripting engine.
pub(crate) trait Engine: 'static {
    /// The engine's name in messages: "Lua", "JS".
    const NAME: &'static str;
    /// The backend as `wizard builtins` prints it: "lua", "js".
    const LANGUAGE: &'static str;
    /// The script file in a plugin directory.
    const FILE: &'static str;

    type State: Send + Sync + 'static;

    /// The name a traceback shows for the script at `path`.
    fn script_name(path: &Path) -> String;

    /// Build the VM with `ctx` and `wizard` installed.
    fn build(
        ctx: &Ctx,
        handle: &VmHandle,
        source: PluginSource,
    ) -> impl Future<Output = anyhow::Result<Self::State>> + Send;

    /// Run the script and call its `apply(ctx)`.
    fn apply(
        state: &Self::State,
        script: &str,
        name: &str,
    ) -> impl Future<Output = anyhow::Result<()>> + Send;

    /// Call a held function with JSON arguments.
    fn call(
        state: &Self::State,
        func: FnId,
        args: Vec<Value>,
    ) -> BoxFuture<'static, anyhow::Result<Value>>;

    /// Start a call's clock, when the VM is bounded.
    fn arm(state: &Self::State);

    /// Park the clock while nothing runs, when the VM is bounded.
    fn relax(state: &Self::State);

    /// Run the plugin's `ctx.effect` teardowns, newest first.
    fn run_effects(state: &Self::State) -> impl Future<Output = VmShutdown> + Send;
}

/// What a caller asks the VM task to do.
enum VmRequest {
    Invoke {
        func: FnId,
        args: Vec<Value>,
        reply: oneshot::Sender<anyhow::Result<Value>>,
    },
    Shutdown {
        reply: oneshot::Sender<VmShutdown>,
    },
}

/// A cheap, clonable way to call into one plugin's VM.
#[derive(Clone)]
pub struct VmHandle {
    plugin: Arc<str>,
    engine: &'static str,
    tx: mpsc::Sender<VmRequest>,
}

impl VmHandle {
    /// Call a held function. A dead task, a dropped reply and a script error
    /// all come back as `Err`; none of them hangs.
    pub async fn call(&self, func: FnId, args: Vec<Value>) -> anyhow::Result<Value> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(VmRequest::Invoke { func, args, reply })
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "the {} VM for plugin '{}' is gone",
                    self.engine,
                    self.plugin
                )
            })?;
        answer.await.map_err(|_| {
            anyhow::anyhow!(
                "the {} VM for plugin '{}' dropped a call without answering",
                self.engine,
                self.plugin
            )
        })?
    }

    pub fn plugin(&self) -> &str {
        &self.plugin
    }
}

/// A loaded scripted plugin, from the kernel's side. Dropping it stops the VM.
pub struct ScriptPlugin {
    handle: VmHandle,
    language: &'static str,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ScriptPlugin {
    pub fn handle(&self) -> &VmHandle {
        &self.handle
    }

    /// "lua" or "js".
    pub fn language(&self) -> &'static str {
        self.language
    }

    /// Run the plugin's teardowns and stop the VM. A VM that does not answer
    /// within [`SHUTDOWN_GRACE`] is abandoned and reported; `Drop` aborts its
    /// task either way.
    pub async fn shutdown(self) -> VmShutdown {
        let (reply, answer) = oneshot::channel();
        if self
            .handle
            .tx
            .send(VmRequest::Shutdown { reply })
            .await
            .is_err()
        {
            return VmShutdown::default();
        }
        match tokio::time::timeout(SHUTDOWN_GRACE, answer).await {
            Ok(Ok(shutdown)) => shutdown,
            Ok(Err(_)) => VmShutdown::default(),
            Err(_) => {
                tracing::warn!(
                    plugin = %self.handle.plugin,
                    "a {} plugin did not finish its teardowns in time; abandoning its VM",
                    self.handle.engine
                );
                VmShutdown {
                    effects: 0,
                    failures: vec![format!(
                        "{}: teardowns did not finish within {}s",
                        self.handle.plugin,
                        SHUTDOWN_GRACE.as_secs()
                    )],
                }
            }
        }
    }
}

impl Drop for ScriptPlugin {
    fn drop(&mut self) {
        // Abort rather than wait: `Drop` cannot await, and a VM spinning in a
        // script never reaches a yield point to be cancelled at.
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Load a plugin from a directory holding `manifest.toml` and the engine's
/// script file.
pub(crate) async fn load_dir<E: Engine>(
    kernel: &Kernel,
    dir: &Path,
    source: PluginSource,
    parent: Option<PluginId>,
    config: Option<Value>,
) -> Result<PluginId, KernelError> {
    let manifest_path = dir.join("manifest.toml");
    let raw = std::fs::read_to_string(&manifest_path).map_err(|err| KernelError::Apply {
        plugin: dir.display().to_string(),
        source: anyhow::anyhow!("reading {}: {err}", manifest_path.display()),
    })?;
    let manifest = PluginManifest::parse(&raw)?;

    let script_path = dir.join(E::FILE);
    let script = std::fs::read_to_string(&script_path).map_err(|err| KernelError::Apply {
        plugin: manifest.name.clone(),
        source: anyhow::anyhow!("reading {}: {err}", script_path.display()),
    })?;

    load_source::<E>(
        kernel,
        manifest,
        source,
        &script,
        &E::script_name(&script_path),
        parent,
        config,
    )
    .await
}

/// Load a plugin from source already in hand. `name` is what a traceback
/// shows, so it should be a real path when there is one.
pub(crate) async fn load_source<E: Engine>(
    kernel: &Kernel,
    manifest: PluginManifest,
    source: PluginSource,
    script: &str,
    name: &str,
    parent: Option<PluginId>,
    config: Option<Value>,
) -> Result<PluginId, KernelError> {
    manifest.validate()?;
    let id = PluginId::new(&manifest.name);
    kernel.reserve(&id)?;

    let manifest = Arc::new(manifest);
    let ctx = kernel.context(&id, Arc::clone(&manifest), config);
    let (tx, rx) = mpsc::channel(32);
    let handle = VmHandle {
        plugin: Arc::from(id.as_str()),
        engine: E::NAME,
        tx,
    };

    let (ready, started) = oneshot::channel();
    let task = tokio::spawn(vm_task::<E>(VmSetup {
        ctx,
        handle: handle.clone(),
        script: script.to_string(),
        name: name.to_string(),
        source,
        rx,
        ready,
    }));

    let plugin = ScriptPlugin {
        handle,
        language: E::LANGUAGE,
        task: Some(task),
    };

    match started.await {
        Ok((ledger, Ok(()))) => {
            kernel.finish_load(LoadedPlugin {
                id: id.clone(),
                manifest,
                source,
                parent,
                kind: PluginKind::Script(plugin),
                ledger,
            });
            Ok(id)
        }
        Ok((ledger, Err(err))) => {
            // Dispose of whatever the plugin registered before failing.
            // Children first: each is a plugin whose own unload stops its VM.
            drop(plugin);
            for child in ledger.children() {
                let _ = kernel.unload(child).await;
            }
            super::lifecycle::dispose(kernel.slots(), &id, ledger, |_| None);
            kernel.release(&id);
            Err(KernelError::Apply {
                plugin: id.to_string(),
                source: err,
            })
        }
        Err(_) => {
            drop(plugin);
            kernel.release(&id);
            Err(KernelError::Apply {
                plugin: id.to_string(),
                source: anyhow::anyhow!("the plugin's {} VM panicked while starting", E::NAME),
            })
        }
    }
}

struct VmSetup {
    ctx: Ctx,
    handle: VmHandle,
    script: String,
    name: String,
    source: PluginSource,
    rx: mpsc::Receiver<VmRequest>,
    ready: oneshot::Sender<(Ledger, anyhow::Result<()>)>,
}

/// The VM's whole life: build, apply, serve, tear down.
async fn vm_task<E: Engine>(setup: VmSetup) {
    let VmSetup {
        ctx,
        handle,
        script,
        name,
        source,
        mut rx,
        ready,
    } = setup;

    let plugin = ctx.name().to_string();
    let state = match E::build(&ctx, &handle, source).await {
        Ok(state) => state,
        Err(err) => {
            let _ = ready.send((ctx.into_ledger(), Err(err)));
            return;
        }
    };

    E::arm(&state);
    let applied = E::apply(&state, &script, &name).await;
    E::relax(&state);

    // The ledger goes back whether `apply` succeeded or not: a plugin that
    // registered two tools and then failed on the third has two tools to take
    // out again.
    let ledger = ctx.into_ledger();
    if let Err(err) = applied {
        let _ = ready.send((ledger, Err(err)));
        return;
    }
    if ready.send((ledger, Ok(()))).is_err() {
        return;
    }

    let mut inflight = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            Some(()) = inflight.next(), if !inflight.is_empty() => {
                if inflight.is_empty() {
                    E::relax(&state);
                }
            }
            request = rx.recv() => match request {
                Some(VmRequest::Invoke { func, args, reply }) => {
                    E::arm(&state);
                    let call = E::call(&state, func, args);
                    inflight.push(async move {
                        let _ = reply.send(call.await);
                    });
                }
                Some(VmRequest::Shutdown { reply }) => {
                    // Calls still in flight are abandoned; their callers see a
                    // closed oneshot, which reads as "the VM is gone".
                    E::arm(&state);
                    let _ = reply.send(E::run_effects(&state).await);
                    break;
                }
                None => break,
            },
        }
    }

    tracing::debug!(plugin = %plugin, "a plugin's {} VM stopped", E::NAME);
}

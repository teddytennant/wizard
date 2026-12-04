//! The table of compiled-in plugins ([`compiled_in`]) and the one process
//! kernel they load into.
//!
//! - Rust plugins load inside [`kernel`]'s `OnceLock` on first use. That is
//!   synchronous and needs no runtime, so [`crate::llm::registry`] can reach
//!   it from `ProviderConfig::build` in a unit test or `wizard doctor`.
//! - Script plugins need an async VM, so they load outside it: the bundled
//!   ones from [`bundled::ensure`] (called by [`boot`] and by
//!   [`crate::agent::build_tool_registry`]), the user's from [`boot`] alone.
//!
//! [`boot`] runs from [`crate::run`], above every subcommand, so no surface can
//! miss it. A plugin that fails to load, or panics in `apply`, costs its own
//! registrations and a warning; Wizard still starts. [`host::WizardHost`] is
//! the kernel's host bridge, so `wizard.*` calls reach a running agent once
//! one binds itself through [`host::bind`].

#[cfg(test)]
mod bench;
pub mod bundled;
pub mod host;
pub mod inventory;

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde_json::Value;

use crate::ext::kernel::{Kernel, KernelOptions, Plugin, PluginSource};
use crate::tools::registry::ToolRegistry;

/// Every Rust plugin this build ships, in load order. Providers register their
/// `kind`, `web` three tools, `mcp` the connector every surface's `McpManager`
/// dials through, and `llamacpp` the local server. The command-line surfaces
/// (`wizard acp`, `fleet`, `gateway`, `mcp-serve`) are called directly from
/// [`crate::run`]; their plugins only carry a manifest for `wizard builtins`.
fn compiled_in() -> Vec<Arc<dyn Plugin>> {
    vec![
        Arc::new(crate::services::acp::AcpPlugin::new()),
        Arc::new(crate::llm::providers::anthropic::AnthropicPlugin::new()),
        Arc::new(crate::llm::providers::chatgpt::ChatGptPlugin::new()),
        Arc::new(crate::llm::providers::claude_code::ClaudeCodePlugin::new()),
        Arc::new(crate::llm::providers::cloudflare::CloudflarePlugin::new()),
        Arc::new(crate::llm::providers::cursor::CursorPlugin::new()),
        Arc::new(crate::services::fleet::FleetPlugin::new()),
        Arc::new(crate::services::gateway::plugin::GatewayPlugin::new()),
        Arc::new(crate::llm::providers::llamacpp::LlamaCppPlugin::new()),
        Arc::new(crate::ext::mcp::protocol::plugin::McpPlugin::new()),
        Arc::new(crate::llm::providers::ollama::OllamaPlugin::new()),
        Arc::new(crate::llm::providers::openai::OpenAiPlugin::new()),
        Arc::new(crate::llm::providers::xai::XaiPlugin::new()),
        Arc::new(crate::tools::web::WebPlugin::new()),
    ]
}

static KERNEL: OnceLock<Kernel> = OnceLock::new();
/// The bridge behind this process's `wizard.*`, kept beside the kernel so
/// [`host::bind`] can reach it as a `WizardHost` rather than as the
/// `dyn HostBridge` the kernel stores.
static HOST: OnceLock<Arc<host::WizardHost>> = OnceLock::new();
/// Set by [`boot`] before the kernel is built, so `--cwd` reaches the sandbox
/// confinement. Absent when something touched the kernel first, in which case
/// the process's working directory is the honest answer.
static PROJECT_ROOT: OnceLock<PathBuf> = OnceLock::new();
/// Latched by [`boot`] so the Lua half runs once even if two surfaces call it.
static LUA_LOADED: OnceLock<()> = OnceLock::new();

/// The process kernel, with every compiled-in Rust plugin loaded.
///
/// Idempotent and cheap after the first call. Safe to call from anywhere,
/// including outside a tokio runtime and from a unit test, which is the
/// point, because [`crate::llm::registry`] calls it before answering what a
/// `kind = "..."` means.
pub fn kernel() -> &'static Kernel {
    KERNEL.get_or_init(|| {
        let mut options = KernelOptions::default();
        if let Some(root) = PROJECT_ROOT.get() {
            options.project_root = root.clone();
        }
        options.config = crate::config::Config::plugins_on_disk();
        // The host is built from the same root the kernel confines file
        // helpers to, so a `wizard.process.run` with no agent bound runs where
        // a sandboxed plugin can already read and write.
        let host = Arc::new(host::WizardHost::new(options.project_root.clone()));
        let _ = HOST.set(Arc::clone(&host));
        options.host = host;
        let kernel = Kernel::new(options);
        LOADING.set(true);
        for plugin in compiled_in() {
            load_rust(&kernel, plugin);
        }
        LOADING.set(false);
        kernel
    })
}

/// The process kernel if something already built it, without building one.
pub fn built_kernel() -> Option<&'static Kernel> {
    KERNEL.get()
}

thread_local! {
    /// True on the thread that is inside [`kernel`]'s initializer.
    ///
    /// `OnceLock::get_or_init` deadlocks if its own closure calls it again, and
    /// the closure above does exactly the thing that would: it loads plugins,
    /// and a provider plugin's registration calls `llm::registry::install`,
    /// which ensures. Thread-local rather than a global flag because the
    /// re-entrancy is per-thread by construction, a *different* thread
    /// arriving during the load must block on the `OnceLock` and see the
    /// finished kernel, which is exactly what skipping the ensure would break.
    static LOADING: Cell<bool> = const { Cell::new(false) };
}

/// Load one Rust plugin, surviving anything it does.
///
/// `catch_unwind` rather than trust, because the promise this module makes is
/// that a broken plugin cannot stop Wizard from starting, and an `apply` that
/// panics is a broken plugin exactly as much as one that returns `Err`. The
/// `AssertUnwindSafe` is sound here for a narrow reason: everything the closure
/// touches is behind a `Mutex` the kernel already recovers from poisoning
/// (`unwrap_or_else(PoisonError::into_inner)` at every lock site), so an
/// interrupted `apply` leaves a partially-filled registry that the next
/// operation reads normally rather than a torn one.
fn load_rust(kernel: &Kernel, plugin: Arc<dyn Plugin>) {
    let name = plugin.manifest().name.clone();
    match std::panic::catch_unwind(AssertUnwindSafe(|| kernel.load(plugin))) {
        Ok(Ok(_)) => tracing::debug!("plugin '{name}' loaded"),
        Ok(Err(err)) => tracing::warn!("plugin '{name}' did not load: {err}"),
        Err(_) => tracing::warn!("plugin '{name}' panicked while loading; it is not available"),
    }
}

/// Bring the plugin set up for this process. Call once, from [`crate::run`].
///
/// `project_root` is `--cwd` when it was given, before the chdir any single
/// dispatch arm performs: the kernel confines a sandboxed plugin's file
/// helpers to it, and a confinement computed from the wrong directory is worse
/// than none because it looks like it is working.
///
/// Returns nothing and fails at nothing. Every outcome a caller could branch
/// on, no plugin directory, a plugin whose manifest will not parse, a script
/// that errors on its first line, is a warning in the log and a session that
/// starts anyway.
pub async fn boot(project_root: Option<&Path>) {
    if let Some(root) = project_root {
        let _ = PROJECT_ROOT.set(root.to_path_buf());
    }
    let kernel = kernel();
    // The plugins that ship in the binary, before the ones that arrived by
    // being dropped in a directory. Order is the conflict policy: the first
    // claim on a tool name wins, so a user plugin cannot silently take
    // `git_diff` out from under the model by being alphabetically earlier.
    // (It is also its own latch, so a surface that reaches
    // `build_tool_registry` before `boot` does not load them twice.)
    bundled::ensure().await;
    // `set` is the latch: exactly one caller gets `Ok`, so a second `boot`
    // (a test, a surface that calls it defensively) is a no-op rather than a
    // second copy of every user plugin failing to claim its own tool names.
    if LUA_LOADED.set(()).is_err() {
        return;
    }
    load_user_plugins(kernel).await;
}

/// Load every `~/.wizard/plugins/<name>/` that looks like a plugin.
///
/// Sorted, so two plugins that both want a name are refused in the same order
/// on every machine and the error message is reproducible. Loaded as
/// [`PluginSource::Registry`], which is the bounded profile: a plugin that
/// arrived by being dropped in a directory has not been read by anybody, so it
/// runs interpreted under the deadline hook. First-party status is a property
/// of shipping in the binary, and the binary is [`compiled_in`].
///
/// **The file name picks the backend.** A directory holding `plugin.lua` is a
/// Lua plugin and one holding `plugin.js` is a JavaScript plugin, which is the
/// whole of the dispatch, there is no `language =` key in the manifest, and
/// there should not be, because it would be a second place to say a thing the
/// directory already says and a place for the two to disagree. A directory
/// holding both is loaded as Lua and warned about, since which one the author
/// meant is genuinely unknowable and silently picking is worse than saying so.
async fn load_user_plugins(kernel: &Kernel) {
    let root = kernel.plugin_root().to_path_buf();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        // No plugin directory is the common case on a fresh install and says
        // nothing worth logging at warning level.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            tracing::warn!("plugin directory {} unreadable: {err}", root.display());
            return;
        }
    };

    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        // A directory with neither script is not a broken plugin, it is not a
        // plugin: `~/.wizard/plugins` is a place people leave notes and
        // half-finished checkouts, and warning about those trains the warning
        // out of usefulness.
        .filter(|path| path.join("plugin.lua").is_file() || path.join("plugin.js").is_file())
        .collect();
    dirs.sort();

    for dir in dirs {
        let loaded = if dir.join("plugin.lua").is_file() {
            if dir.join("plugin.js").is_file() {
                tracing::warn!(
                    "plugin at {} has both plugin.lua and plugin.js; loading the Lua one",
                    dir.display()
                );
            }
            kernel.load_lua(&dir, PluginSource::Registry).await
        } else {
            kernel.load_js(&dir, PluginSource::Registry).await
        };
        match loaded {
            Ok(id) => tracing::info!("plugin '{id}' loaded from {}", dir.display()),
            Err(err) => tracing::warn!("plugin at {} did not load: {err:#}", dir.display()),
        }
    }
}

/// Copy every plugin-registered tool into `registry`, and say how many went.
///
/// The bridge from the kernel's registries to the agent's. Called from
/// [`crate::agent::build_tool_registry`], which every agent-bearing surface
/// goes through, and from `mcp serve`, which builds its own.
pub fn install_tools_into(registry: &mut ToolRegistry) -> usize {
    kernel().install_tools_into(registry)
}

/// Run a plugin-registered tool by name, for a surface that is not an agent
/// (`publish` is a tool and also the body of `/publish`).
///
/// The context is the kernel's project root rather than the caller's cwd, and
/// deliberately: it is the same directory [`host::WizardHost`] gives a host
/// call with no agent bound, so a tool invoked from a command and the same
/// tool invoked from a plugin see one answer to "where am I".
///
/// `Err` is the tool's own bad news, already worded by the tool, so a caller
/// prints it rather than wrapping it.
pub async fn run_tool(name: &str, args: Value) -> Result<String, String> {
    bundled::ensure().await;
    let kernel = kernel();
    let Some(tool) = kernel.tool(name) else {
        return Err(format!("the `{name}` tool is not loaded"));
    };
    let ctx = crate::tools::ToolContext::new(kernel.project_root());
    match tool.execute(args, &ctx).await {
        Ok(output) if output.is_error => Err(output.content),
        Ok(output) => Ok(output.content),
        Err(err) => Err(format!("{:#}", anyhow::Error::new(err))),
    }
}

/// This process's host bridge, once the kernel exists.
///
/// Ensures the kernel first, for the same reason `llm::registry` does: a
/// binding made before anything had looked the kernel up would land in a
/// `OnceLock` nobody had filled. `None` only on the thread that is inside the
/// initializer, which cannot be an agent binding itself.
pub(crate) fn host_bridge() -> Option<Arc<host::WizardHost>> {
    if LOADING.get() {
        return None;
    }
    let _ = kernel();
    HOST.get().cloned()
}

/// True on the thread that is currently inside the kernel's initializer.
///
/// The one thing anybody outside this module needs to know about [`LOADING`],
/// and it is needed for the same reason [`ensure_providers`] checks it:
/// [`kernel`] is a `OnceLock::get_or_init`, so a call that re-enters it from
/// inside its own closure deadlocks.
pub(crate) fn loading() -> bool {
    LOADING.get()
}

/// Make sure the compiled-in plugins have registered before a provider kind is
/// resolved.
///
/// Called by [`crate::llm::registry`] and by nothing else. It exists because a
/// provider plugin's registration has to be visible to `ProviderConfig::build`
/// no matter who calls it, including callers that run long before [`boot`],
/// or in a process where `run` is never entered at all, which is every unit
/// test in the tree.
///
/// Safe to call from anywhere in the registry, reads and writes alike: the
/// one call that would otherwise re-enter, a loading plugin's own
/// `registry::install` — is short-circuited by [`LOADING`], because that
/// thread is already inside the initializer and the plugins it is waiting on
/// are itself.
pub(crate) fn ensure_providers() {
    if LOADING.get() {
        return;
    }
    let _ = kernel();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::registry::{self, ProviderKind};

    /// Whatever this build ships, the table and the kernel agree about it, and
    /// every plugin in it actually loaded. A plugin that panicked or was
    /// refused a name would show up here as a missing id.
    #[test]
    fn every_compiled_in_plugin_is_loaded() {
        let kernel = kernel();
        for plugin in compiled_in() {
            let name = &plugin.manifest().name;
            assert!(
                kernel.loaded().iter().any(|id| id.as_str() == name),
                "plugin '{name}' is in the table but did not load"
            );
        }
    }

    /// Every provider kind is present because a plugin registered it, and the
    /// kernel holds nothing that no row here accounts for.
    ///
    /// Written out rather than derived from [`compiled_in`], so a plugin that
    /// quietly stopped registering one of its kinds still fails.
    #[test]
    fn every_provider_kind_comes_from_a_plugin() {
        const EXPECTED: &[(&str, &[ProviderKind])] = &[
            ("anthropic", &[ProviderKind::ANTHROPIC]),
            ("chatgpt", &[ProviderKind::CHATGPT_OAUTH]),
            ("claude-code", &[ProviderKind::CLAUDE_CODE]),
            ("cloudflare", &[ProviderKind::CLOUDFLARE]),
            ("cursor", &[ProviderKind::CURSOR]),
            ("llamacpp", &[ProviderKind::LLAMACPP]),
            ("ollama", &[ProviderKind::OLLAMA]),
            ("openai", &[ProviderKind::OPENAI, ProviderKind::OPENROUTER]),
            ("xai", &[ProviderKind::XAI, ProviderKind::XAI_OAUTH]),
        ];

        let loaded = kernel().provider_names();
        for (name, kinds) in EXPECTED {
            for kind in *kinds {
                assert!(
                    loaded.iter().any(|n| n == kind.as_str()),
                    "the kernel should hold the kind plugin '{name}' registered: {kind}"
                );
                let descriptor =
                    registry::installed(kind).expect("a config can select an installed kind");
                assert_eq!(descriptor.kind(), kind);
                assert!(!descriptor.display_name().is_empty(), "{kind}");
            }
        }
        // Swept over the kernel's slot rather than `registry::kinds()`: the
        // process registry is shared with every other test in the binary.
        for name in &loaded {
            assert!(
                EXPECTED
                    .iter()
                    .any(|(_, kinds)| kinds.iter().any(|k| k.as_str() == name)),
                "kind '{name}' is in the process kernel but no plugin claims it"
            );
        }
    }

    /// The nine kinds ever written into a `config.toml`, as literal strings so
    /// a kind cannot change spelling.
    #[test]
    fn the_shipped_kinds_keep_their_spelling() {
        let installed = registry::kinds();
        for id in [
            "anthropic",
            "chatgptoauth",
            "cloudflare",
            "llamacpp",
            "ollama",
            "openai",
            "openrouter",
            "xai",
            "xaioauth",
        ] {
            let kind = ProviderKind::new(id);
            assert!(installed.contains(&kind), "{id} is not installed");
            let descriptor = registry::installed(&kind).expect("installed");
            assert_eq!(descriptor.kind().as_str(), id);
        }
    }

    /// Plugin tools reach the registry every agent-bearing surface composes
    /// from, and nothing sits in the kernel's tool slot that no row accounts for.
    #[tokio::test]
    async fn plugin_tools_reach_the_agents_registry() {
        const EXPECTED: &[(&str, &[&str])] = &[
            ("web", &["web_fetch", "web_search", "x_search"]),
            ("git", &["git_status", "git_diff"]),
            ("publish", &["publish"]),
            ("json", &["json_query"]),
        ];

        // The script plugins load outside the kernel, see `bundled`.
        bundled::ensure().await;
        let registered = kernel().tool_names();
        for (name, tools) in EXPECTED {
            for tool in *tools {
                assert!(
                    registered.iter().any(|n| n == tool),
                    "tool '{tool}' from plugin '{name}'"
                );
            }
        }
        for name in &registered {
            assert!(
                EXPECTED
                    .iter()
                    .any(|(_, tools)| tools.contains(&name.as_str())),
                "tool '{name}' is in the process kernel but no plugin claims it"
            );
        }

        let mut registry = ToolRegistry::with_native_tools();
        let native = registry.len();
        let installed = install_tools_into(&mut registry);
        assert_eq!(registry.len(), native + installed);
        let advertised: Vec<String> = registry
            .specs()
            .into_iter()
            .map(|spec| spec.function.name)
            .collect();
        for tool in ["web_fetch", "web_search", "x_search"] {
            assert!(advertised.iter().any(|name| name == tool), "{tool}");
        }
    }

    /// An MCP tool reaches the model through the manager a surface holds,
    /// never through the kernel's tool slot: what is on the far end of
    /// `mcp.toml` is chosen per machine and per session.
    #[test]
    fn the_mcp_client_is_present_and_registers_no_tools() {
        let kernel = kernel();
        assert!(kernel.loaded().iter().any(|id| id.as_str() == "mcp"));
        assert!(crate::ext::mcp::installed().is_some());
        for name in kernel.tool_names() {
            assert!(!name.starts_with("mcp"), "{name}");
        }
        for name in kernel.command_names() {
            assert!(!name.starts_with("mcp"), "{name}");
        }
    }

    /// Exactly one backend has a process `/server` manages. Ollama runs
    /// locally too and must not be caught by that flag.
    #[test]
    fn only_llamacpp_owns_a_local_server() {
        for kind in registry::kinds() {
            let descriptor = registry::installed(&kind).expect("installed");
            assert_eq!(
                descriptor.manages_local_server(),
                kind == ProviderKind::LLAMACPP,
                "{kind}"
            );
        }
    }

    /// `manages_local_server` is a claim on a descriptor and
    /// [`crate::llm::server::LOCAL_SERVER`] is the code that makes it true;
    /// one plugin registers both in one `apply`.
    #[test]
    fn the_local_server_seam_ships_with_the_descriptor_that_claims_it() {
        let claimed = registry::kinds()
            .into_iter()
            .filter_map(|kind| registry::installed(&kind))
            .any(|descriptor| descriptor.manages_local_server());
        let registered = kernel()
            .services()
            .inject_as::<crate::llm::server::LocalServerHandle>(crate::llm::server::LOCAL_SERVER)
            .is_some();
        assert!(
            claimed && registered,
            "claimed {claimed}, registered {registered}"
        );
    }
}

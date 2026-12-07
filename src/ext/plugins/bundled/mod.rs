//! The scripted half of [`super::compiled_in`]: first-party plugins, Lua and JavaScript,
//! that ship inside the binary. One line per plugin; which engine loads a row is a field
//! on the row ([`Language`]), so the load order stays one list and the first claim on a
//! tool name wins by position.
//!
//! Scripts are `include_str!`d rather than installed under `~/.wizard/plugins`: a test
//! binary, `cargo install` and a downloaded release never run `install.sh`, so the tool
//! would exist or not depending on how the binary arrived. And [`PluginSource::FirstParty`]
//! (no instruction hook, JIT on) claims who wrote the code, which is only true of bytes
//! in the repository, not of a file anyone can edit.
//!
//! They load from [`ensure`], which is idempotent: a scripted plugin's `load_source` is
//! `async`, so it cannot run inside the kernel's `OnceLock`. [`super::boot`] and
//! [`crate::agent::build_tool_registry`] call it, which covers every surface and every
//! test that composes a registry. `mcp serve` and `harness export` are arms of
//! `crate::run`, so [`boot`] already ran; their tests call [`ensure`] themselves.
//!
//! [`boot`]: super::boot

use tokio::sync::OnceCell;

use crate::ext::kernel::manifest::{PluginManifest, PluginSource};
use crate::ext::kernel::{Kernel, lua};

/// Which backend loads a bundled plugin's script.
///
/// The kernel cannot tell a Lua plugin from a JavaScript one once either is
/// loaded, that is the whole point of one `Ctx`, but *loading* has to pick a
/// VM, and this is where the choice is written down. It is a field on the
/// table row rather than two tables, so the load order below stays one list
/// and the first claim on a tool name still wins by position.
#[derive(Clone, Copy)]
enum Language {
    Lua,
    Js,
}

/// One first-party scripted plugin, as it exists in the binary.
struct BundledPlugin {
    /// Path under `src/ext/plugins/`, used as the chunk or module name so a
    /// traceback names a file somebody can open.
    origin: &'static str,
    language: Language,
    manifest: &'static str,
    script: &'static str,
}

/// Every scripted plugin this build ships, in load order. The only place in
/// the tree that names one.
fn bundled() -> Vec<BundledPlugin> {
    vec![
        BundledPlugin {
            origin: "src/ext/plugins/lua/git/plugin.lua",
            language: Language::Lua,
            manifest: include_str!("../lua/git/manifest.toml"),
            script: include_str!("../lua/git/plugin.lua"),
        },
        BundledPlugin {
            origin: "src/ext/plugins/lua/publish/plugin.lua",
            language: Language::Lua,
            manifest: include_str!("../lua/publish/manifest.toml"),
            script: include_str!("../lua/publish/plugin.lua"),
        },
        BundledPlugin {
            origin: "src/ext/plugins/js/json/plugin.js",
            language: Language::Js,
            manifest: include_str!("../js/json/manifest.toml"),
            script: include_str!("../js/json/plugin.js"),
        },
    ]
}

/// Latch, so two surfaces calling [`ensure`] do not load every plugin twice
/// and lose the second copy to a name conflict.
static LOADED: OnceCell<()> = OnceCell::const_new();

/// Load the bundled scripted plugins into the process kernel. Cheap after the
/// first call, and safe to call from anywhere with a runtime under it.
pub async fn ensure() {
    let kernel = super::kernel();
    LOADED.get_or_init(|| load_into(kernel)).await;
}

/// Load every bundled plugin into `kernel`.
///
/// Separate from [`ensure`] because the tests load them into a kernel of their
/// own, one rooted in a temp directory, with a host they control, and a
/// bundled plugin that could only be exercised through the process singleton
/// would be a plugin whose tests could not run twice.
///
/// A plugin that will not load costs its own registrations and nothing else,
/// which is [`super::load_rust`]'s rule applied to the other half. The failure
/// is loud in the log because a *bundled* plugin failing is a bug in this
/// repository rather than in somebody's install.
pub(crate) async fn load_into(kernel: &Kernel) {
    for plugin in bundled() {
        let manifest = match PluginManifest::parse(plugin.manifest) {
            Ok(manifest) => manifest,
            Err(err) => {
                tracing::error!("bundled plugin {} has a bad manifest: {err}", plugin.origin);
                continue;
            }
        };
        let name = manifest.name.clone();
        let loaded = match plugin.language {
            // The `@` prefix is mlua's spelling for "this chunk name is a file
            // path"; QuickJS takes the module name verbatim and needs none.
            Language::Lua => {
                crate::ext::kernel::vm::load_source::<lua::LuaEngine>(
                    kernel,
                    manifest,
                    PluginSource::FirstParty,
                    plugin.script,
                    &format!("@{}", plugin.origin),
                    None,
                    None,
                )
                .await
            }
            Language::Js => {
                crate::ext::kernel::vm::load_source::<crate::ext::kernel::js::JsEngine>(
                    kernel,
                    manifest,
                    PluginSource::FirstParty,
                    plugin.script,
                    plugin.origin,
                    None,
                    None,
                )
                .await
            }
        };
        match loaded {
            Ok(id) => tracing::debug!("bundled plugin '{id}' loaded"),
            Err(err) => tracing::error!("bundled plugin '{name}' did not load: {err:#}"),
        }
    }
}

/// A host for the bundled plugins that reaches the real implementations, on a
/// kernel of the test's own.
///
/// [`super::host::WizardHost`] unbound is exactly what a plugin gets in a
/// process with no agent in front of it, so this is not a stub: `exec` runs
/// real programs through the real runner, and the only thing it lacks is the
/// agent-shaped half no bundled plugin asks for.
#[cfg(test)]
pub(crate) fn test_kernel(root: &std::path::Path) -> Kernel {
    Kernel::new(crate::ext::kernel::KernelOptions {
        project_root: root.to_path_buf(),
        plugin_root: root.join("plugins"),
        host: std::sync::Arc::new(super::host::WizardHost::new(root)),
        ..crate::ext::kernel::KernelOptions::default()
    })
}

#[cfg(test)]
mod tests;

//! `mesh`, as a plugin: the session tee factory and a manifest. `wizard peers`
//! calls [`super::cli::run_args`] directly.
//!
//! `apply` opens no socket. The tee binds one at session start, and only with
//! `[mesh] listen = true`; a wizard that was merely started is never on the
//! network.

use crate::ext::kernel::{Capability, Ctx, Plugin, PluginManifest, Service};
use crate::tui::app::tee;

/// The P2P mesh, as a plugin.
///
/// Behind `--features mesh`, on by default. Leaving it out removes
/// `wizard peers`, the session tee, quinn, rustls and mdns-sd from the build:
/// `App::mesh` is a `None` nothing can fill, and `wizard peers` says the build
/// has no mesh.
pub struct MeshPlugin {
    manifest: PluginManifest,
}

impl MeshPlugin {
    pub fn new() -> Self {
        Self {
            manifest: PluginManifest {
                name: "mesh".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: "Peer-to-peer mesh: identity, QUIC transport, trust, `wizard peers`"
                    .to_string(),
                capabilities: vec![
                    // A UDP socket, mDNS multicast, and dialling peers by
                    // address. The one plugin whose network use is not HTTP.
                    Capability::Network,
                    // `~/.wizard/node.key` and `~/.wizard/mesh/peers.json`:
                    // this node's identity and every decision made about a
                    // peer.
                    Capability::Filesystem,
                    // A watched peer's turns render in this machine's
                    // transcript, which is `wizard.ui`'s territory even though
                    // the tee reaches it directly rather than through the
                    // bridge. Declared because the manifest is what a reader
                    // consults, and one that omitted this would say the mesh
                    // never writes on somebody's screen.
                    Capability::Ui,
                ],
                optional_deps: Vec::new(),
                // The one plugin that is in the stock build and in no smaller
                // profile, and the reason is what it does at rest rather than
                // what it costs. `server` leaves it out: mDNS multicast and a
                // listening QUIC socket are not what a box in a datacenter
                // should be doing because nobody turned them off, and dropping
                // it also takes `quinn`, `rustls` and `mdns-sd` out of that
                // build. `pi` and `minimal` have no room for the largest plugin
                // in the tree. See `src/ext/plugins/profile.rs`.
                profiles: vec!["default".to_string()],
            },
        }
    }
}

impl Default for MeshPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for MeshPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn apply(&self, ctx: &mut Ctx) -> anyhow::Result<()> {
        ctx.provide(tee::SESSION_TEE, Service::native(super::tee::factory()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::TeeFactory;

    /// `apply` registers the tee factory under the name core looks up. A kernel
    /// of its own rather than the process one, so this still means something
    /// in a binary where another test booted plugins first.
    #[test]
    fn applying_the_plugin_registers_the_tee_factory() {
        let kernel = crate::ext::kernel::Kernel::new(crate::ext::kernel::KernelOptions::default());
        kernel
            .load(std::sync::Arc::new(MeshPlugin::new()))
            .expect("the mesh plugin loads");
        assert!(
            kernel
                .services()
                .inject_as::<TeeFactory>(tee::SESSION_TEE)
                .is_some(),
            "the mesh registered its tee factory"
        );
    }

    /// Unload withdraws it: a tee factory that outlived the plugin would be a
    /// registration the ledger lost track of.
    #[tokio::test]
    async fn unloading_the_plugin_withdraws_the_tee_factory() {
        let kernel = crate::ext::kernel::Kernel::new(crate::ext::kernel::KernelOptions::default());
        let id = kernel
            .load(std::sync::Arc::new(MeshPlugin::new()))
            .expect("the mesh plugin loads");
        kernel.unload(&id).await.expect("it unloads");
        assert!(
            kernel
                .services()
                .inject_as::<TeeFactory>(tee::SESSION_TEE)
                .is_none(),
            "the tee factory outlived the plugin that registered it"
        );
    }
}

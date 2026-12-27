//! The gateway's entry in `wizard builtins`. It registers nothing:
//! `wizard --gateway` and `wizard gateway <verb>` call [`super::run`] and
//! [`super::run_service`] directly.

use crate::ext::kernel::{Capability, Ctx, Plugin, PluginManifest};

/// The messaging gateway, as a plugin.
///
/// Owns the Telegram transport, the setup wizard and the service installer.
/// `[gateway]` in `config.toml` is parsed by core, so the config file stays
/// readable by tools that never run the gateway.
pub struct GatewayPlugin {
    manifest: PluginManifest,
}

impl GatewayPlugin {
    pub fn new() -> Self {
        Self {
            manifest: PluginManifest {
                name: "gateway".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: "Messaging gateway: drive an agent from a chat app".to_string(),
                capabilities: vec![
                    // Long-polling the platform's HTTP API, and downloading
                    // the photos and documents a message carries.
                    Capability::Network,
                    // Those downloads land on disk, and `gateway install`
                    // writes a unit file and a 0600 token file for a process
                    // that inherits no environment.
                    Capability::Filesystem,
                    // A gateway turn is an unattended turn: it runs `execute`
                    // on this machine on behalf of whoever is in an allowed
                    // chat. Declaring less would be the manifest lying about
                    // the blast radius, which is what the grant prompt is
                    // generated from.
                    Capability::Process,
                    // One headless agent per chat, spending the user's tokens.
                    Capability::Model,
                ],
                optional_deps: Vec::new(),
                ..Default::default()
            },
        }
    }
}

impl Default for GatewayPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for GatewayPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn apply(&self, _ctx: &mut Ctx) -> anyhow::Result<()> {
        Ok(())
    }
}

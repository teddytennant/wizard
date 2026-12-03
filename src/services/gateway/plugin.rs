//! The gateway's entry in `wizard builtins`. It registers nothing:
//! `wizard --gateway` and `wizard gateway <verb>` call [`super::run`] and
//! [`super::run_service`] directly.

use crate::ext::kernel::{Capability, Ctx, Plugin, PluginManifest};

/// The messaging gateway, as a plugin.
///
/// Behind `--features gateway`, on by default. Leaving it out removes the
/// Telegram transport, the setup wizard and the service installer: both
/// `wizard --gateway` and `wizard gateway <verb>` say the build has no gateway, and `[gateway]` in
/// `config.toml` still parses and round-trips — which is the same promise
/// `[web]`, `[mesh]` and `[fleet]` make, and for the same reason. A config
/// file that was valid yesterday does not become invalid because somebody
/// built without a feature.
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
                    // A gateway turn is a sovereign turn: it runs `execute`
                    // on this machine on behalf of whoever is in an allowed
                    // chat. Declaring less would be the manifest lying about
                    // the blast radius, which is what the grant prompt is
                    // generated from.
                    Capability::Process,
                    // One headless agent per chat, spending the user's tokens.
                    Capability::Model,
                ],
                optional_deps: Vec::new(),
                // `server` above all: a long-lived headless process with no
                // terminal is the shape of machine this is for. Out of `pi` and
                // `minimal`, where there is nobody to have set a bot up.
                profiles: vec!["server".to_string(), "default".to_string()],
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

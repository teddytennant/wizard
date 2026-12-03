//! The fleet's entry in `wizard builtins`. It registers nothing: `wizard fleet`
//! calls [`super::run`] directly.

use crate::ext::kernel::{Capability, Ctx, Plugin, PluginManifest};

/// Parallel sovereign workers over git worktrees, as a plugin.
pub struct FleetPlugin {
    manifest: PluginManifest,
}

impl FleetPlugin {
    pub fn new() -> Self {
        Self {
            manifest: PluginManifest {
                name: "fleet".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: "`wizard fleet`: decompose a mission and run it as parallel headless \
                     workers over git worktrees"
                    .to_string(),
                // A surface over the agent core declares everything the agent
                // core can do, because that is what it can do: this one plans
                // and synthesizes with real turns on the user's key (`Model`),
                // spawns `wizard --mode sovereign` children and drives git
                // (`Process`), lays out worktrees and result JSON under
                // `.wizard/fleet/` (`Filesystem`), draws a progress bar per
                // slot (`Ui`), and every worker it starts has the whole tool
                // set including the network (`Network`, `Agent`).
                //
                // Nothing enforces this — see `native/plugin.rs` for the long
                // version. `Capability` gates the Lua host bridge, and a
                // compiled-in Rust plugin reaches past it into the crate. The
                // declaration is what a reader consults to find out what a
                // plugin touches, and one that claims less than it does is a
                // manifest that lies.
                capabilities: vec![
                    Capability::Filesystem,
                    Capability::Process,
                    Capability::Network,
                    Capability::Model,
                    Capability::Ui,
                    Capability::Agent,
                ],
                optional_deps: Vec::new(),
                // In `server` as well as `full`: a fleet run is headless by
                // construction — its workers are `wizard --mode sovereign`
                // children with no terminal — so a box with no display is
                // where it makes the most sense, not the least. Out of `pi`
                // and `minimal`, where N parallel agents and N git worktrees
                // are not what the machine is for.
                profiles: vec!["server".to_string(), "default".to_string()],
            },
        }
    }
}

impl Default for FleetPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for FleetPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn apply(&self, _ctx: &mut Ctx) -> anyhow::Result<()> {
        Ok(())
    }
}

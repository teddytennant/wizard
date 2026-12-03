//! `mcp`, as a plugin: the connector and a manifest.
//!
//! [`crate::ext::mcp::MCP_CONNECTOR`] is the client that
//! [`McpManager`](crate::ext::mcp::McpManager) injects to dial the servers in
//! `mcp.toml`, and that `wizard doctor` injects to probe one. `wizard mcp-serve`
//! calls [`super::serve::run`] directly.
//!
//! `apply` spawns nothing and dials nothing: the first `initialize` handshake is
//! issued by whoever asks an `McpManager` to connect.

use crate::ext::kernel::{Capability, Ctx, Plugin, PluginManifest, Service};
use crate::ext::mcp::{self, McpConnectorHandle};

/// The Model Context Protocol, in both directions, as a plugin.
///
/// Behind `--features mcp`, on by default. Leaving it out removes the client
/// (so `mcp.toml` reaches nothing and the model is offered no MCP tools) and
/// `wizard mcp-serve` (which then says which feature it needs). `mcp.toml` itself still parses, still round-trips, and is still
/// written by `wizard import-claude` and by `/evolve` — the same promise
/// `[web]`, `[mesh]`, `[fleet]` and `[gateway]` make about a config section,
/// applied to a config *file*.
pub struct McpPlugin {
    manifest: PluginManifest,
}

impl McpPlugin {
    pub fn new() -> Self {
        Self {
            manifest: PluginManifest {
                name: "mcp".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: "Model Context Protocol: use other servers' tools, and serve ours"
                    .to_string(),
                capabilities: vec![
                    // The HTTP transport dials an operator-supplied URL, and
                    // an `env:VAR` header carries a bearer token to it.
                    Capability::Network,
                    // The stdio transport spawns `command args...` — `uvx`,
                    // `npx`, a binary on `PATH` — as a child of this process.
                    // This is the widest grant on the manifest and it is the
                    // honest one: what an MCP server may do is whatever the
                    // person who wrote the `[[server]]` entry chose.
                    Capability::Process,
                    // `wizard mcp-serve` hands another client this machine's
                    // `read_file`/`write_file`/`execute`, and a remote tool's
                    // result may carry an image this process decodes.
                    Capability::Filesystem,
                ],
                optional_deps: Vec::new(),
                // `server` as much as `full`: a headless box serving its tools
                // to an editor over stdio is exactly what `mcp-serve` is for,
                // and a gateway turn reaching a browser-automation server is
                // what the client is for.
                profiles: vec!["server".to_string(), "default".to_string()],
            },
        }
    }
}

impl Default for McpPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Plugin for McpPlugin {
    fn apply(&self, ctx: &mut Ctx) -> anyhow::Result<()> {
        ctx.provide(
            mcp::MCP_CONNECTOR,
            Service::native(McpConnectorHandle::new(super::Connector)),
        );
        Ok(())
    }

    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::mcp::McpConnector;

    /// The connector lands under the name and at the type core looks it up
    /// with. A kernel of its own rather than the process one, so this
    /// still means something in a binary where another test booted plugins
    /// first.
    #[test]
    fn applying_the_plugin_registers_the_client() {
        let kernel = crate::ext::kernel::Kernel::new(crate::ext::kernel::KernelOptions::default());
        kernel
            .load(std::sync::Arc::new(McpPlugin::new()))
            .expect("the mcp plugin loads");
        let services = kernel.services();
        assert!(
            services
                .inject_as::<McpConnectorHandle>(mcp::MCP_CONNECTOR)
                .is_some(),
            "the client did not register"
        );
    }

    /// Unload withdraws it: a connector that outlived the plugin would keep
    /// spawning child processes on behalf of a plugin that is gone.
    #[tokio::test]
    async fn unloading_the_plugin_withdraws_the_client() {
        let kernel = crate::ext::kernel::Kernel::new(crate::ext::kernel::KernelOptions::default());
        let id = kernel
            .load(std::sync::Arc::new(McpPlugin::new()))
            .expect("the mcp plugin loads");
        kernel.unload(&id).await.expect("it unloads");
        let services = kernel.services();
        assert!(
            services
                .inject_as::<McpConnectorHandle>(mcp::MCP_CONNECTOR)
                .is_none(),
            "the client outlived the plugin that registered it"
        );
    }

    /// The connector really dials: a probe of a stdio server whose command
    /// does not exist fails with the spawn's own words rather than with a
    /// timeout, which is what tells a `wizard doctor` reader to fix their
    /// `command =` line instead of their network.
    #[tokio::test]
    async fn probing_a_server_that_cannot_be_spawned_says_so_quickly() {
        let server = crate::ext::mcp::McpServerConfig {
            name: "nope".to_string(),
            transport: crate::ext::mcp::McpTransport::Stdio,
            command: Some("wizard-no-such-mcp-server-binary".to_string()),
            args: Vec::new(),
            url: None,
            env: std::collections::HashMap::new(),
            headers: std::collections::HashMap::new(),
        };
        let err = super::super::Connector
            .probe(server)
            .await
            .expect_err("nothing to spawn")
            .to_string();
        assert!(!err.contains("no handshake within"), "{err}");
    }
}

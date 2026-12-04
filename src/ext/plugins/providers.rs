//! The model providers as kernel plugins: a manifest and the descriptors each
//! one registers. The provider modules know how to talk to their API; this is
//! the only place that knows they are plugins.

use std::sync::Arc;

use anyhow::Result;

use crate::ext::kernel::{Capability, Ctx, KernelError, Plugin, PluginManifest};
use crate::llm::providers::{
    anthropic, chatgpt, claude_code, cloudflare, cursor, llamacpp, ollama, openai, xai,
};

/// One provider plugin. `register` hands the kernel what the provider offers.
struct ProviderPlugin {
    manifest: PluginManifest,
    register: fn(&mut Ctx) -> Result<(), KernelError>,
}

impl Plugin for ProviderPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn apply(&self, ctx: &mut Ctx) -> Result<()> {
        Ok((self.register)(ctx)?)
    }
}

fn provider(
    name: &str,
    description: &str,
    capability: Capability,
    register: fn(&mut Ctx) -> Result<(), KernelError>,
) -> Arc<dyn Plugin> {
    Arc::new(ProviderPlugin {
        manifest: PluginManifest {
            name: name.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: description.to_string(),
            capabilities: vec![capability],
            ..Default::default()
        },
        register,
    })
}

/// Anthropic, ChatGPT, Claude Code, Cloudflare, Cursor, llama.cpp, Ollama,
/// OpenAI and xAI, in the order the kernel loads them. `network` or `process`
/// is declared for what the provider does, since the grant prompt is
/// generated from the manifest.
pub fn all() -> Vec<Arc<dyn Plugin>> {
    use Capability::{Network, Process};
    vec![
        provider("anthropic", "Anthropic Messages API", Network, |ctx| {
            ctx.provider(anthropic::descriptor())
        }),
        provider(
            "chatgpt",
            "ChatGPT subscription via account sign-in",
            Network,
            |ctx| ctx.provider(chatgpt::oauth::descriptor()),
        ),
        provider(
            "claude-code",
            "Claude on a subscription, through Claude Code",
            Process,
            |ctx| ctx.provider(claude_code::descriptor()),
        ),
        provider("cloudflare", "Cloudflare Workers AI", Network, |ctx| {
            ctx.provider(cloudflare::descriptor())
        }),
        provider(
            "cursor",
            "Cursor models on a subscription, through cursor-agent",
            Process,
            |ctx| ctx.provider(cursor::descriptor()),
        ),
        provider("llamacpp", "Local llama.cpp llama-server", Network, |ctx| {
            ctx.provider(llamacpp::descriptor())?;
            ctx.provide(
                crate::llm::server::LOCAL_SERVER,
                crate::ext::kernel::Service::native(crate::llm::server::LocalServerHandle::new(
                    llamacpp::server::LlamaCppServer,
                )),
            );
            Ok(())
        }),
        provider("ollama", "Local Ollama, native /api/chat", Network, |ctx| {
            ctx.provider(ollama::descriptor())
        }),
        provider(
            "openai",
            "OpenAI-compatible Chat Completions, and OpenRouter",
            Network,
            |ctx| {
                ctx.provider(openai::descriptor())?;
                ctx.provider(openai::openrouter::descriptor())
            },
        ),
        provider(
            "xai",
            "xAI Grok, by API key or account sign-in",
            Network,
            |ctx| {
                ctx.provider(xai::key_descriptor())?;
                ctx.provider(xai::oauth_descriptor())
            },
        ),
    ]
}

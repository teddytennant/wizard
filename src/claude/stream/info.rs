//! What the `system` init line lists, read off the live agent and config.

use crate::agent::permissions::PermissionMode;
use std::path::Path;

use serde_json::json;

use super::{Price, RunInfo};
use crate::config::Config;
use crate::ext::hooks::toolmap;

/// Flags that change the stream, as the headless runner reads them.
#[derive(Debug, Clone, Default)]
pub struct StreamFlags {
    pub partial: bool,
    pub hook_events: bool,
    pub max_budget_usd: Option<f64>,
    pub max_turns: Option<u32>,
    pub additional_directories: Vec<String>,
}

impl StreamFlags {
    pub fn from_flags(flags: &crate::claude::flags::ClaudeFlags) -> Self {
        Self {
            partial: flags.include_partial_messages,
            hook_events: flags.include_hook_events,
            max_budget_usd: flags.max_budget_usd,
            max_turns: flags.max_turns,
            additional_directories: flags
                .add_dir
                .iter()
                .map(|dir| dir.display().to_string())
                .collect(),
        }
    }
}

impl RunInfo {
    /// Name the mode the run's policy is in, settings files and rules
    /// included. Plan mode is Wizard's own loop, not the policy's, so it
    /// stays as the flags said it.
    pub fn name_mode(&mut self, policy: &crate::agent::permissions::Policy) {
        if self.permission_mode != PermissionMode::Plan.as_str() {
            self.permission_mode = policy.reported_mode().as_str().to_string();
        }
    }
}

/// Build the init details for a run. `tools` are Wizard's tool names; they are
/// listed under their Claude Code names, the ones the `tool_use` blocks carry.
/// `mcp` is each server the agent was built with and whether it connected.
pub fn describe(
    config: &Config,
    project_root: &Path,
    session_id: &str,
    tools: &[String],
    mcp: &[(String, bool)],
    flags: StreamFlags,
) -> RunInfo {
    let active = config.active();
    let mut skills: Vec<String> = crate::agent::load_skills()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    skills.sort();
    let mut slash_commands: Vec<String> = crate::commands::load(project_root)
        .into_iter()
        .map(|command| command.name)
        .chain(skills.iter().cloned())
        .collect();
    slash_commands.sort();
    slash_commands.dedup();
    let mut agents: Vec<String> = crate::agent::subagent::builtin_configs()
        .into_iter()
        .chain(crate::claude::dir::agents::available(project_root))
        .map(|agent| agent.name)
        .collect();
    agents.sort();
    agents.dedup();
    let plugins = crate::claude::dir::plugins::enabled(project_root)
        .into_iter()
        .map(|plugin| {
            json!({
                "name": plugin.name,
                "path": plugin.root.display().to_string(),
                "source": plugin.origin,
            })
        })
        .collect();
    // What the agent actually connected, then the project's `.mcp.json`
    // servers that are waiting for approval and so were not started.
    let mcp_servers = mcp
        .iter()
        .map(|(name, up)| json!({"name": name, "status": if *up { "connected" } else { "failed" }}))
        .chain(
            crate::claude::dir::mcp::discover(project_root)
                .pending
                .into_iter()
                .map(|name| json!({"name": name, "status": "pending"})),
        )
        .collect();
    let mode = config
        .run_permissions
        .mode
        .or(config.permissions.mode)
        .unwrap_or_default();
    let (usd_per_mtok_in, usd_per_mtok_out) = active.list_rates();
    RunInfo {
        session_id: session_id.to_string(),
        cwd: project_root.display().to_string(),
        model: active.model.clone(),
        permission_mode: mode.as_str().to_string(),
        output_style: crate::claude::dir::styles::active_name(project_root),
        tools: {
            // A native tool and its Claude-named twin share a name here.
            let mut seen = std::collections::HashSet::new();
            tools
                .iter()
                .map(|tool| toolmap::claude_name(tool))
                .filter(|name| seen.insert(name.clone()))
                .collect()
        },
        slash_commands,
        skills,
        agents,
        plugins,
        mcp_servers,
        price: Price {
            endpoint: active.base_url.clone(),
            usd_per_mtok_in,
            usd_per_mtok_out,
            self_hosted: crate::llm::usage::self_hosted(&active.kind),
        },
        partial: flags.partial,
        hook_events: flags.hook_events,
        max_budget_usd: flags.max_budget_usd,
        max_turns: flags.max_turns,
        additional_directories: flags.additional_directories,
    }
}

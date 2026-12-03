//! Agent wiring and provider startup: building the tool registry and
//! [`Agent`], resolving a working LLM client, and the background rebuild
//! tasks (`/model`, crash recovery).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::{Mutex, mpsc};

use crate::agent::skills::Skill;
use crate::agent::{Agent, session::Session, subagent};
use crate::config::{Config, ProviderConfig, ProviderKind};
use crate::ext::hooks::HookEngine;
use crate::ext::mcp::McpManager;
use crate::llm::provider::LlmProvider;
use crate::tools::CommandDispatch;
use crate::tools::registry::ToolRegistry;
use crate::tui::event::Event;

use super::{AgentRebuild, App};

/// Load skills from the canonical roots (repo checkout, bundled beside the
/// binary, `~/.wizard/skills/`; later roots shadow earlier ones).
pub(super) fn load_skill_roots() -> Vec<Skill> {
    let roots = crate::agent::skills::default_roots();
    match crate::agent::skills::load_skills(&roots) {
        Ok(skills) => skills,
        Err(err) => {
            tracing::warn!("loading skills: {err:#}");
            Vec::new()
        }
    }
}

/// The TUI's registry, which is [`crate::agent::build_tool_registry`] and
/// nothing else.
///
/// It used to be a second copy of that function — same native/scripted/MCP
/// composition, same subagent spawner — with `evolve` and `publish` bolted on
/// afterwards by a helper of its own. Every tool added to the shared builder had
/// to be remembered here too, and `run_code` was not: `code_mode = true` in
/// `~/.wizard/config.toml` gave the tool to `wizard -p`, ACP, the gateway and the
/// GUI, and silently gave the interactive TUI nothing — not refused, not
/// explained, and `/reload` did not fix it, because `/reload` came back through
/// the same copy. The duplication was the defect; deleting it is the fix.
pub(super) async fn build_registry(
    config: &Config,
    manager: &McpManager,
    client: &Arc<dyn LlmProvider>,
    hooks: &Arc<HookEngine>,
) -> Result<(ToolRegistry, subagent::SharedActiveModel)> {
    crate::agent::build_tool_registry(config, client, hooks, manager).await
}

/// Which session a freshly built [`Agent`] attaches to.
#[derive(Debug, Clone)]
pub(super) enum SessionTarget {
    /// Start a brand-new session file.
    Fresh,
    /// Reopen the most recent session (`--resume`).
    Latest,
    /// Reopen a specific session by id (`/resume`, and crash/interrupt
    /// recovery of the active session so it survives a prior `/resume`).
    Id(String),
}

pub(super) async fn build_agent(
    client: &Arc<dyn LlmProvider>,
    config: &Config,
    skills: &[Skill],
    project_root: &Path,
    manager: &McpManager,
    resume: SessionTarget,
) -> Result<Agent> {
    // Session first: the hook engine carries its id in every payload.
    let sessions_dir = Config::sessions_dir()?;
    let open_latest_or_fresh = || match Session::open_latest(&sessions_dir)? {
        Some(session) => Ok(session),
        None => Session::create(&sessions_dir),
    };
    let session = match resume {
        SessionTarget::Fresh => Session::create(&sessions_dir)?,
        SessionTarget::Latest => open_latest_or_fresh()?,
        SessionTarget::Id(id) => match Session::open_by_id(&sessions_dir, &id)? {
            Some(session) => session,
            // The id vanished (deleted, or empty after a fallback) — degrade
            // to the latest session rather than silently starting blank.
            None => open_latest_or_fresh()?,
        },
    };
    let hooks = Arc::new(crate::ext::hooks::engine_for(
        config,
        project_root,
        session.id.clone(),
    ));
    crate::ext::hooks::set_ambient(&hooks);
    let (registry, subagent_model) = build_registry(config, manager, client, &hooks).await?;
    let model = config.active().model;
    crate::ext::hooks::backend::attach(&hooks, client, model.clone(), manager, project_root).await;
    let native_tools = crate::llm::provider::probe_native_tools(client.as_ref(), &model).await;
    let mut agent = Agent::new(
        Arc::clone(client),
        registry,
        config.clone(),
        skills.to_vec(),
        project_root.to_path_buf(),
        session,
        native_tools,
        hooks,
    )?;
    // The TUI has a home for every command the agent may queue, so it dispatches
    // all of them (the GUI runs the subset its executor implements; headless and
    // gateway runs, none).
    agent.set_command_dispatch(CommandDispatch::All);
    // The TUI is the one surface with a person at a keyboard, so it is the one
    // surface where a shell command that asks a question can be answered: its
    // composer claims the console gate and relays what is typed. Everywhere
    // else leaves this at `None` and keeps `/dev/null` on fd 0.
    agent.set_console_access(crate::tools::ConsoleAccess::Interactive);
    agent.bind_subagent_model(subagent_model);
    Ok(agent)
}

/// Rebuild the agent from the current session on a background task (crash and
/// forced-interrupt recovery), so the TUI stays responsive. The outcome lands
/// via [`Event::AgentRebuilt`]: `success_notice` on success, a "/quit and
/// relaunch" notice on failure.
pub(super) fn spawn_session_rebuild(
    app: &mut App,
    client: &Arc<dyn LlmProvider>,
    skills: &[Skill],
    project_root: &Path,
    manager: &Arc<Mutex<McpManager>>,
    notify: mpsc::Sender<Event>,
    success_notice: &str,
) {
    app.rebuilding = Some("restarting agent".to_string());
    let client = Arc::clone(client);
    let config = app.config.clone();
    let skills = skills.to_vec();
    let project_root = project_root.to_path_buf();
    let manager = Arc::clone(manager);
    let session = SessionTarget::Id(app.session_id.clone());
    let success_notice = success_notice.to_string();
    // `App::rebuilding` is cleared only by the `AgentRebuilt` below, and while
    // it is set the main loop refuses to start any turn. A panic in here
    // (session decode, a provider client's model probe) therefore did not just
    // lose the rebuild — it made every later message queue silently, forever.
    // See [`crate::tui::app::recover::spawn_answering`].
    super::recover::spawn_answering(
        notify,
        Event::AgentRebuilt(Box::new(AgentRebuild {
            agent: None,
            model: None,
            pin_model: false,
            notice: "the agent rebuild crashed".to_string(),
        })),
        async move {
            // Bounded, because the `McpManager` lock below is shared with the
            // startup connect: a stdio server that never answers its handshake
            // would otherwise park this rebuild forever, and a rebuild that
            // never lands is a session that never runs another turn.
            let built = super::recover::within(
                "restarting the agent",
                super::recover::AGENT_REBUILD_DEADLINE,
                async {
                    let manager = manager.lock().await;
                    build_agent(&client, &config, &skills, &project_root, &manager, session).await
                },
            )
            .await;
            let rebuild = match built {
                Ok(Ok(agent)) => AgentRebuild {
                    agent: Some(agent),
                    model: None,
                    pin_model: false,
                    notice: success_notice,
                },
                Ok(Err(err)) => AgentRebuild {
                    agent: None,
                    model: None,
                    pin_model: false,
                    notice: format!("could not restart the agent: {err:#}"),
                },
                Err(timed_out) => AgentRebuild {
                    agent: None,
                    model: None,
                    pin_model: false,
                    notice: timed_out,
                },
            };
            Some(Event::AgentRebuilt(Box::new(rebuild)))
        },
    );
}

/// Re-arm `/ultra` on a freshly built agent, and a no-op when ultra is off.
///
/// [`build_agent`] hands back an agent with ultra unset, so every rebuild — a
/// `/model` switch, a provider switch, a `/resume` — silently drops the
/// mixture-of-agents pre-phase while [`App::ultra`] keeps the badge lit and the
/// user keeps paying attention to a fan-out that is no longer happening. Call
/// this at every site that installs a rebuilt agent.
///
/// The engine holds no client: the agent supplies the live one at run time. So
/// the same handle re-arms unchanged across a model switch, and the candidates
/// simply follow whatever model is now active — which is the whole point of
/// ultra being agent-level rather than model-level.
pub(super) fn restore_ultra(app: &App, agent: &mut Agent) {
    agent.set_ultra(app.ultra.clone());
}

/// True for backends that run on this machine (no API key, no cloud).
///
/// A backend nothing has registered counts as cloud, which is what makes the
/// fallback chain below still terminate: an unknown kind must not be treated
/// as a local backend whose failure is recoverable, because there is no local
/// process to blame and no reason to think another provider will do better.
pub(super) fn is_local_kind(kind: &ProviderKind) -> bool {
    crate::llm::registry::installed(kind)
        .is_some_and(|descriptor| descriptor.credentials().is_local())
}

/// Build `provider`'s client and prove it usable: run whatever readiness step
/// the backend declares (llama.cpp spawns its server, Ollama pulls the model),
/// then the provider's own health probe.
///
/// The readiness step used to be two open-coded `if provider.kind == …` blocks
/// here and two identical ones in [`crate::agent::build_client`]. It is now
/// [`ProviderConfig::prepare`], so the startup path no longer knows which
/// backends have a local process at all.
pub(super) async fn try_provider(provider: &ProviderConfig) -> Result<Arc<dyn LlmProvider>> {
    let client = provider
        .build()
        .with_context(|| format!("building provider '{}'", provider.name))?;
    provider.prepare(&provider.model).await?;
    client
        .health()
        .await
        .with_context(|| format!("LLM health check failed for {}", client.label()))?;
    Ok(client)
}

/// Cloud providers synthesized from standard API-key env vars when the local
/// backend is unavailable and nothing usable is configured:
/// `(key env var, kind, base URL, model, provider name)`.
const BYOP_ENV_FALLBACKS: &[(&str, ProviderKind, &str, &str, &str)] = &[
    (
        "ANTHROPIC_API_KEY",
        ProviderKind::ANTHROPIC,
        "https://api.anthropic.com",
        "claude-fable-5",
        "anthropic",
    ),
    (
        "OPENAI_API_KEY",
        ProviderKind::OPENAI,
        "https://api.openai.com/v1",
        "gpt-4o",
        "openai",
    ),
    (
        "XAI_API_KEY",
        ProviderKind::XAI,
        "https://api.x.ai/v1",
        crate::llm::xai_oauth::DEFAULT_MODEL,
        "xai",
    ),
    (
        "OPENROUTER_API_KEY",
        ProviderKind::OPENROUTER,
        "https://openrouter.ai/api/v1",
        "openrouter/auto",
        "openrouter",
    ),
];

/// Resolve a working LLM client at startup. The active provider is tried
/// first. A failing *local* backend (llama.cpp not installed, server not
/// running, no model file, …) is not fatal: Wizard falls back to
/// bring-your-own-provider — any configured cloud provider, then one
/// synthesized from a standard API-key env var, then (interactively) the
/// onboarding wizard. The chosen fallback becomes the active provider in the
/// in-memory config so the session's picker and status bar reflect it; only
/// onboarding persists anything to disk.
pub(super) async fn startup_client(config: &mut Config) -> Result<Arc<dyn LlmProvider>> {
    let active = config.active();
    // Cloud provider: build the client (cheap — it just reads cached
    // credentials) and return immediately. The health probe is a network
    // round-trip that would block the first paint, so `run_tui` runs it in the
    // background and surfaces a failure as a notice. A *build* error is a config
    // error (e.g. malformed base URL), so it stays fatal. The local fallback
    // chain below only matters when a local backend is the active provider.
    if !is_local_kind(&active.kind) {
        return active
            .build()
            .with_context(|| format!("building provider '{}'", active.name));
    }
    let local_err = match try_provider(&active).await {
        Ok(client) => return Ok(client),
        Err(err) => err,
    };
    println!("local model unavailable: {local_err:#}");

    // Any other configured cloud provider.
    for provider in config.providers.clone() {
        if is_local_kind(&provider.kind) || provider.name == active.name {
            continue;
        }
        match try_provider(&provider).await {
            Ok(client) => {
                println!(
                    "falling back to provider '{}' ({})",
                    provider.name, provider.model
                );
                config.active_provider = Some(provider.name);
                return Ok(client);
            }
            Err(err) => println!("provider '{}' is also unavailable: {err:#}", provider.name),
        }
    }

    // A provider synthesized from a standard API-key env var.
    for (key_env, kind, base_url, model, name) in BYOP_ENV_FALLBACKS {
        if !std::env::var(key_env).is_ok_and(|v| !v.trim().is_empty()) {
            continue;
        }
        // The kind is a name, and a name is not a backend: a provider that
        // lives in a plugin this build was compiled without has nothing to
        // build. Synthesizing an entry for it would replace a real failure
        // ("llama.cpp is not running") with a confusing one ("unknown provider
        // kind 'anthropic'") about a provider the user never configured.
        if crate::llm::registry::installed(kind).is_none() {
            continue;
        }
        let provider = ProviderConfig {
            name: name.to_string(),
            kind: kind.clone(),
            base_url: base_url.to_string(),
            model: model.to_string(),
            api_key_env: Some(key_env.to_string()),
            gguf_path: None,
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        };
        match try_provider(&provider).await {
            Ok(client) => {
                println!("falling back to {model} via ${key_env}");
                // Replace any same-named (failed) entry so active() resolves
                // to this one.
                config.providers.retain(|p| p.name != provider.name);
                config.active_provider = Some(provider.name.clone());
                config.providers.push(provider);
                return Ok(client);
            }
            Err(err) => println!("{name} via ${key_env} is also unavailable: {err:#}"),
        }
    }

    // Nothing usable: let the user bring their own provider interactively.
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        println!("no working provider — opening setup so you can pick one (Esc to cancel).");
        if let Some((picked, _)) = crate::tui::onboarding::run().await? {
            let active = picked.active();
            let client = try_provider(&active).await?;
            // The first-run screen wrote a default config with that one
            // provider. Everything else here (gateway, mode, skin, the other
            // providers) still stands, so the pick is merged in and the file
            // rewritten from the merge.
            adopt_provider(config, &picked);
            // Merged into the file as it is, not into `config`, which may be
            // carrying what a look handed over.
            let mut saved = Config::load().context("reading the config to save the pick")?;
            adopt_provider(&mut saved, &picked);
            saved.save().context("saving the picked provider")?;
            return Ok(client);
        }
    }

    Err(local_err.context(
        "the local model is unavailable and no fallback provider is configured — \
         run `wizard --onboard` to set one up",
    ))
}

/// Make `picked`'s active provider the active one in `config`, replacing a
/// same-named entry and carrying the legacy Ollama mirror fields with it.
fn adopt_provider(config: &mut Config, picked: &Config) {
    let provider = picked.active();
    config.providers.retain(|p| p.name != provider.name);
    config.active_provider = Some(provider.name.clone());
    if provider.kind == ProviderKind::OLLAMA {
        config.model = picked.model.clone();
        config.ollama_host = picked.ollama_host.clone();
    }
    config.providers.push(provider);
}

/// Why `/model <tag>` did not switch, and what would. Only Ollama pulls.
fn unknown_model(tag: &str, config: &Config) -> String {
    let active = config.active();
    if let Some((provider, _)) = tag.split_once('/')
        && provider != active.name
        && config.providers.iter().any(|p| p.name == provider)
    {
        return format!(
            "'{provider}' is another provider: /provider use {provider} switches to it, then \
             /model picks its model"
        );
    }
    match active.kind == ProviderKind::OLLAMA {
        true => format!("model '{tag}' is not installed (try `ollama pull {tag}`)"),
        false => format!(
            "model '{tag}' is not offered by provider '{}' (/model lists what it has)",
            active.name
        ),
    }
}

/// Background half of `/model <tag>`: validate the tag against the
/// installed models, probe native tool support, then either retag the live
/// agent (context preserved) or build a fresh one.
pub(super) async fn switch_model_task(
    agent: Option<Agent>,
    tag: String,
    client: &Arc<dyn LlmProvider>,
    mut config: Config,
    skills: Vec<Skill>,
    project_root: PathBuf,
    manager: Arc<Mutex<McpManager>>,
) -> AgentRebuild {
    if let Ok(models) = client.list_models().await {
        let known = models
            .iter()
            .any(|m| *m == tag || m.split(':').next() == Some(tag.as_str()));
        if !known && !client.takes_unlisted(&tag) {
            // Hand the untouched agent straight back.
            return AgentRebuild {
                agent,
                model: None,
                pin_model: false,
                notice: unknown_model(&tag, &config),
            };
        }
    }
    let native_tools = crate::llm::provider::probe_native_tools(client.as_ref(), &tag).await;
    match agent {
        Some(mut agent) => {
            agent.set_model(tag.clone(), native_tools);
            AgentRebuild {
                agent: Some(agent),
                model: Some(tag.clone()),
                pin_model: true,
                notice: format!("switched to model {tag} (context preserved)"),
            }
        }
        None => {
            config.model = tag.clone();
            let manager = manager.lock().await;
            match build_agent(
                client,
                &config,
                &skills,
                &project_root,
                &manager,
                SessionTarget::Fresh,
            )
            .await
            {
                Ok(agent) => AgentRebuild {
                    agent: Some(agent),
                    model: Some(tag.clone()),
                    pin_model: true,
                    notice: format!("switched to model {tag}"),
                },
                Err(err) => AgentRebuild {
                    agent: None,
                    model: None,
                    pin_model: false,
                    notice: format!("failed to switch model: {err:#}"),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A provider the agent under test never has to call.
    struct IdleProvider;

    #[async_trait::async_trait]
    impl LlmProvider for IdleProvider {
        async fn health(&self) -> Result<()> {
            Ok(())
        }

        async fn supports_native_tools(&self, _model: &str) -> Result<bool> {
            Ok(true)
        }

        async fn list_models(&self) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        async fn chat_stream(
            &self,
            _request: crate::llm::ChatRequest,
        ) -> Result<crate::llm::ChatStream> {
            anyhow::bail!("never called")
        }

        fn label(&self) -> String {
            "idle:test".to_string()
        }
    }

    /// `prompt`, `agent` and `mcp_tool` hooks, the auto-mode judge and
    /// `--permission-prompt-tool` all run through the hook engine's backend.
    /// Only the headless builder attached one, so in the TUI every one of
    /// them failed with "no model is attached".
    #[tokio::test]
    async fn the_tui_agent_gives_its_hooks_a_model() {
        let root = tempfile::tempdir().unwrap();
        let client: Arc<dyn LlmProvider> = Arc::new(IdleProvider);
        let agent = build_agent(
            &client,
            &Config::default(),
            &[],
            root.path(),
            &McpManager::empty(),
            SessionTarget::Fresh,
        )
        .await
        .expect("agent builds");
        assert!(agent.hooks().has_backend());
    }

    fn provider(name: &str, kind: ProviderKind) -> ProviderConfig {
        ProviderConfig {
            name: name.to_string(),
            kind,
            base_url: format!("http://{name}.test"),
            model: "m".to_string(),
            api_key_env: None,
            gguf_path: None,
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        }
    }

    #[test]
    fn adopting_a_provider_keeps_the_rest_of_the_config() {
        let mut config = Config {
            mode: crate::config::Mode::Sovereign,
            providers: vec![provider("dead", ProviderKind::OPENAI)],
            active_provider: Some("dead".to_string()),
            ..Config::default()
        };
        config.ui.skin = Some("codex".to_string());

        let picked = Config {
            providers: vec![provider("fresh", ProviderKind::OLLAMA)],
            active_provider: Some("fresh".to_string()),
            model: "qwen".to_string(),
            ollama_host: "http://fresh.test".to_string(),
            ..Config::default()
        };

        adopt_provider(&mut config, &picked);

        assert_eq!(config.mode, crate::config::Mode::Sovereign);
        assert_eq!(config.ui.skin.as_deref(), Some("codex"));
        assert_eq!(config.active().name, "fresh");
        assert_eq!(config.providers.len(), 2, "the old entry stays");
        assert_eq!(config.model, "qwen");
        assert_eq!(config.ollama_host, "http://fresh.test");
    }

    #[test]
    fn adopting_replaces_a_same_named_entry() {
        let mut config = Config {
            providers: vec![provider("xai", ProviderKind::OPENAI)],
            ..Config::default()
        };
        let mut fresh = provider("xai", ProviderKind::OPENAI);
        fresh.model = "grok-5".to_string();
        let picked = Config {
            providers: vec![fresh],
            ..Config::default()
        };
        adopt_provider(&mut config, &picked);
        assert_eq!(config.providers.len(), 1);
        assert_eq!(config.active().model, "grok-5");
    }

    #[test]
    fn an_unknown_model_names_what_would_switch_to_it() {
        let config = Config {
            providers: vec![
                provider("alpha", ProviderKind::OPENAI),
                provider("beta", ProviderKind::OPENAI),
            ],
            active_provider: Some("alpha".into()),
            ..Config::default()
        };
        assert!(unknown_model("beta/m", &config).contains("/provider use beta"));
        let other = unknown_model("gpt-9", &config);
        assert!(other.contains("not offered by provider 'alpha'"), "{other}");
        assert!(!other.contains("ollama"), "{other}");

        let config = Config {
            providers: vec![provider("local", ProviderKind::OLLAMA)],
            active_provider: Some("local".into()),
            ..Config::default()
        };
        assert!(unknown_model("qwen3:8b", &config).contains("ollama pull qwen3:8b"));
    }
}

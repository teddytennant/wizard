//! Agent wiring and provider startup: building the tool registry and
//! [`Agent`], resolving a working LLM client, and the background rebuild
//! tasks (`/model`, crash recovery).

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::{Mutex, mpsc};

use crate::agent::skills::Skill;
use crate::agent::{Agent, session::Session};
use crate::config::{Config, ProviderConfig, ProviderKind};
use crate::ext::mcp::McpManager;
use crate::llm::provider::LlmProvider;
use crate::tools::CommandDispatch;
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
    let reopened = !matches!(resume, SessionTarget::Fresh);
    let open_latest_or_fresh = || match Session::open_latest(&sessions_dir)? {
        Some(session) => Ok(session),
        None => Session::create(&sessions_dir),
    };
    let session = match resume {
        SessionTarget::Fresh => Session::create(&sessions_dir)?,
        SessionTarget::Latest => open_latest_or_fresh()?,
        SessionTarget::Id(id) => match Session::open_by_id(&sessions_dir, &id)? {
            Some(session) => session,
            // The id vanished (deleted, or empty after a fallback), degrade
            // to the latest session rather than silently starting blank.
            None => open_latest_or_fresh()?,
        },
    };
    if reopened {
        crate::agent::left::close(&session)?;
    }
    let model = config.active().model;
    let native_tools = crate::llm::provider::probe_native_tools(client.as_ref(), &model).await;
    let mut agent = crate::agent::assemble_agent(
        Arc::clone(client),
        config,
        project_root,
        session,
        manager,
        skills.to_vec(),
        native_tools,
    )
    .await?;
    // The TUI has a home for every command the agent may queue, so it dispatches
    // all of them (the GUI runs the subset its executor implements; headless and
    // gateway runs, none).
    agent.set_command_dispatch(CommandDispatch::All);
    // The TUI is the one surface with a person at a keyboard, so it is the one
    // surface where a shell command that asks a question can be answered: its
    // composer claims the console gate and relays what is typed. Everywhere
    // else leaves this at `None` and keeps `/dev/null` on fd 0.
    agent.set_console_access(crate::tools::ConsoleAccess::Interactive);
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
    // lose the rebuild, it made every later message queue silently, forever.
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

/// Re-arm `/ultra` on a rebuilt agent; a no-op when ultra is off. [`build_agent`]
/// returns an agent with ultra unset, so every site that installs a rebuilt
/// agent calls this, or the badge stays lit over a fan-out that stopped.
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

/// Resolve a working LLM client at startup. The active provider is tried
/// first. A failing *local* backend (llama.cpp not installed, server not
/// running, no model file, …) is not fatal: Wizard falls back to
/// bring-your-own-provider, any configured cloud provider, then one
/// synthesized from a standard API-key env var, then (interactively) the
/// onboarding wizard. The chosen fallback becomes the active provider in the
/// in-memory config so the session's picker and status bar reflect it; only
/// onboarding persists anything to disk.
pub(super) async fn startup_client(config: &mut Config) -> Result<Arc<dyn LlmProvider>> {
    let active = config.active();
    // Cloud provider: build the client (cheap, it just reads cached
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
    let local_err = match crate::agent::ready_client(&active).await {
        Ok(client) => return Ok(client),
        Err(err) => err,
    };
    println!("local model unavailable: {local_err:#}");

    // Any other configured cloud provider.
    for provider in config.providers.clone() {
        if is_local_kind(&provider.kind) || provider.name == active.name {
            continue;
        }
        match crate::agent::ready_client(&provider).await {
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

    // A provider from a key that is exported: `ANTHROPIC_API_KEY`,
    // `OPENAI_API_KEY` and the rest of the key list.
    let env = &crate::config::providers::process_env;
    for found in crate::config::providers::found(config, env) {
        let Ok(add) = crate::config::providers::plan_add(found.add, &[], config, env) else {
            continue;
        };
        let provider = add.provider;
        let Some(key_env) = provider.api_key_env.clone().filter(|var| !var.is_empty()) else {
            continue;
        };
        match crate::agent::ready_client(&provider).await {
            Ok(client) => {
                println!("falling back to {} via ${key_env}", provider.model);
                config.active_provider = Some(provider.name.clone());
                config.providers.push(provider);
                return Ok(client);
            }
            Err(err) => println!(
                "{} via ${key_env} is also unavailable: {err:#}",
                provider.name
            ),
        }
    }

    // Nothing usable: let the user bring their own provider interactively.
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        println!("no working provider — opening setup so you can pick one (Esc to cancel).");
        if let Some((picked, _)) = crate::tui::onboarding::run().await? {
            let active = picked.active();
            let client = crate::agent::ready_client(&active).await?;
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

/// `tag` read as `<provider>/<model>` on a configured provider that is not
/// the active one, which is how the model picker names another provider's
/// rows. `None` for a tag on the active provider, slashes and all
/// (`anthropic/claude-sonnet-5` on OpenRouter).
pub(super) fn on_another_provider<'a>(tag: &'a str, config: &Config) -> Option<(&'a str, &'a str)> {
    let (name, model) = tag.split_once('/')?;
    let other = name != config.active().name
        && !model.is_empty()
        && config.providers.iter().any(|p| p.name == name);
    other.then_some((name, model))
}

/// What another provider lists for the model picker, at most
/// [`ProviderConfig::model_list_cap`] and never nothing: its configured model
/// is offered even when it does not answer.
pub(super) async fn models_of(provider: &ProviderConfig) -> Vec<String> {
    let listed = async { provider.build()?.list_models().await };
    let mut models = match tokio::time::timeout(std::time::Duration::from_secs(8), listed).await {
        Ok(Ok(models)) => models,
        _ => Vec::new(),
    };
    models.truncate(provider.model_list_cap());
    if !models.contains(&provider.model) && !provider.model.is_empty() {
        models.insert(0, provider.model.clone());
    }
    models
}

/// Why `/model <tag>` did not switch, and what would. Only Ollama pulls.
fn unknown_model(tag: &str, config: &Config) -> String {
    let active = config.active();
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
pub(super) mod idle {
    use super::*;

    /// A provider the agent under test never has to call.
    pub(crate) struct IdleProvider;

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
}

#[cfg(test)]
mod tests {
    use super::idle::IdleProvider;
    use super::*;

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
        assert_eq!(on_another_provider("beta/m", &config), Some(("beta", "m")));
        assert_eq!(
            on_another_provider("beta/vendor/m", &config),
            Some(("beta", "vendor/m"))
        );
        let active = config.active().name;
        assert_eq!(on_another_provider(&format!("{active}/m"), &config), None);
        assert_eq!(on_another_provider("vendor/m", &config), None);
        assert_eq!(on_another_provider("gpt-9", &config), None);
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

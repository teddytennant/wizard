//! Slash commands over ACP: what `wizard acp` advertises in
//! `available_commands_update`, and the [`CommandSurface`] a `/command` prompt
//! is dispatched through.
//!
//! The same `dispatch` the terminal and the gateway run, so `/effort high`
//! means one thing everywhere. This file supplies the verbs for one ACP
//! session: its agent, its [`Selection`], and a string to answer with. What
//! the client cannot use is `Execution::Unavailable` in the `acp` column of
//! [`crate::commands::COMMANDS`] and refused by name before it reaches a verb.
//!
//! A model switch is recorded here rather than applied: the session's agent is
//! rebuilt over its file (see `run_slash_command` in the parent), which needs the
//! sessions map this surface does not hold.

use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::schema::v1::{
    AvailableCommand, AvailableCommandInput, UnstructuredCommandInput,
};
use anyhow::Result;
use async_trait::async_trait;

use super::models::{self, Selection};
use crate::agent::session::Session;
use crate::agent::{Agent, AgentView, RewindCandidate, RewindWhat, ultra};
use crate::commands::surface::{
    Chooser, CommandSurface, Panel, PlanState, SessionSnapshot, Surface,
};
use crate::commands::{ProviderAction, ServerAction};
use crate::config::defaults::DefaultPick;
use crate::config::providers::{self, Check};
use crate::config::{Config, Mode, ProviderConfig, ReasoningEffort};
use crate::ext::mcp::McpManager;
use crate::llm::provider::{LlmProvider, probe_native_tools};
use crate::tools::tasks::Task;
use crate::tui::skin::Skin;
use crate::tui::skin::handoff::{Handoff, Window};

/// Cap on a command's answer, the same as a tool result's: `/diff` on a big
/// tree should not flood the thread.
const ANSWER_CAP: usize = super::TOOL_OUTPUT_CAP * 4;

/// The commands an ACP session advertises: every row of the table and every
/// plugin command this surface runs, with the argument hint as the input hint.
/// `/providers` is not listed: it parses as `/provider`, one command with an alias. `/login` is
/// only for a client that can wait out a sign-in (`signs_in`).
pub(super) fn available_commands(cwd: &std::path::Path, signs_in: bool) -> Vec<AvailableCommand> {
    let mut commands: Vec<AvailableCommand> = crate::commands::available(Surface::Acp)
        .into_iter()
        .filter(|row| signs_in || row.name != "login")
        .map(|row| {
            // What typing it while a turn runs does, so a client need not know the table.
            let mut meta = serde_json::Map::new();
            let during = crate::commands::during_turn(&row.name).key();
            meta.insert("duringTurn".into(), during.into());
            let command = AvailableCommand::new(row.name, row.description).meta(meta);
            match row.args.is_empty() {
                true => command,
                false => command.input(AvailableCommandInput::Unstructured(
                    UnstructuredCommandInput::new(row.args),
                )),
            }
        })
        .collect();
    // Claude Code's names (`/tasks` for `/bashes`) are listed as the command they run, so a menu
    // finds them and a client knows what typing one mid-turn does.
    for (alias, target, prefix) in crate::commands::claude::ALIASES {
        let Some(real) = commands
            .iter()
            .find(|c| c.name == *target && prefix.is_empty())
        else {
            continue;
        };
        let mut row = real.clone();
        row.name = (*alias).into();
        commands.push(row);
    }
    // The user's own `/commands` (global, then the project's) and the skills, marked in
    // `_meta` because a prompt naming one goes to the model, where a built-in is answered here.
    let mut custom = serde_json::Map::new();
    custom.insert("custom".into(), serde_json::Value::Bool(true));
    let home = Config::wizard_dir().ok().map(|dir| dir.join("commands"));
    for command in crate::commands::load(cwd) {
        if commands.iter().any(|c| c.name == command.name) {
            continue;
        }
        let first_line = || {
            command
                .template
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("")
                .trim_start_matches('#')
                .trim()
                .to_string()
        };
        let whose = match &home {
            Some(home) if command.path.starts_with(home) => "user",
            _ => "project",
        };
        let description = format!(
            "{} ({whose})",
            command.description.clone().unwrap_or_else(first_line)
        );
        let mut row = AvailableCommand::new(command.name.clone(), description).meta(custom.clone());
        if command.expects_args() {
            row = row.input(AvailableCommandInput::Unstructured(
                UnstructuredCommandInput::new("[args]"),
            ));
        }
        commands.push(row);
    }
    let mut skill = custom.clone();
    skill.insert("skill".into(), serde_json::Value::Bool(true));
    for loaded in crate::agent::load_skills() {
        if commands.iter().any(|c| c.name == loaded.name) {
            continue;
        }
        let description = loaded.meta.description.clone().unwrap_or_default();
        commands.push(AvailableCommand::new(loaded.name, description).meta(skill.clone()));
    }
    commands
}

/// The command line in a prompt, when the prompt is one: a `/` followed by a
/// word this build knows as a command. Anything else (`/etc/hosts`, a typo, a
/// custom command) goes to the model as it did before commands ran here.
pub(super) fn command_line(text: &str) -> Option<&str> {
    let line = text.trim();
    let rest = line.strip_prefix('/')?;
    let name = rest.split_whitespace().next()?;
    crate::commands::is_known(name).then_some(line)
}

/// One session's half of the dispatcher.
pub(super) struct AcpSurface<'a> {
    pub agent: &'a mut Agent,
    /// The user's config, for the provider list and `/model`'s provider names.
    pub base: &'a Config,
    /// The config with this session's selection applied: what its agent was
    /// built from.
    pub config: Config,
    pub selection: Selection,
    pub mcp: &'a McpManager,
    pub cwd: PathBuf,
    /// Whether turns run through the fusion panel.
    pub fusion: bool,
    /// A `/model` switch waiting on a rebuild.
    pub model_change: Option<(String, String)>,
    /// The provider, model or effort the command picked, which is the default
    /// too when the client asks for that. Void if `model_change` fails.
    pub pick: Option<DefaultPick>,
    /// The user's config after `/provider add` or `remove`, already saved,
    /// for the parent to serve later sessions and the model menu from.
    pub base_change: Option<Config>,
    /// The prompt `/goal` wants run as a turn once the command has answered.
    pub goal_turn: Option<String>,
    /// Whether the client can run a browser sign-in and be waited on.
    pub signs_in: bool,
    /// A sign-in to ask the client for: the provider, and whether to replace a
    /// session that is already signed in.
    pub sign_in: Option<(String, bool)>,
    /// Set for a client that is one of Wizard's looks, which `/ui` makes quit.
    pub look: Option<Look>,
    /// Everything the command said, in order. This is the answer.
    pub out: String,
}

/// What `/ui` has to know to ask before a look quits over running work.
pub(super) struct Look {
    /// A turn is running, in this session or another of the connection's.
    pub replying: bool,
    /// Background commands and subagents of the connection's other sessions, which quitting
    /// ends too.
    pub others: (usize, usize),
    /// The look the last `/ui` asked about.
    pub asked: Arc<std::sync::Mutex<Option<Skin>>>,
}

impl Look {
    /// What to say instead of switching to `skin`, once per switch.
    fn ask(&self, skin: Skin, (commands, subagents): (usize, usize)) -> Option<String> {
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        if asked.take() == Some(skin) {
            return None;
        }
        let warning = crate::tui::skin::switch_warning(
            skin,
            self.replying,
            commands + self.others.0,
            subagents + self.others.1,
        )?;
        *asked = Some(skin);
        Some(warning)
    }
}

impl AcpSurface<'_> {
    /// Ask Wizard's own terminal to sign in to `provider`. Another editor has
    /// no way to wait for that here.
    fn start_sign_in(&mut self, provider: &str, force: bool) {
        if self.signs_in {
            self.sign_in = Some((provider.to_string(), force));
        } else {
            self.say(format!(
                "signing in opens a browser and waits for it, which this editor cannot: run \
                 `wizard --login {provider}` in a shell"
            ));
        }
    }

    fn say(&mut self, text: impl Into<String>) {
        let text = text.into();
        let text = text.trim_end();
        if text.trim().is_empty() {
            return;
        }
        if !self.out.is_empty() {
            self.out.push_str("\n\n");
        }
        self.out.push_str(text);
    }

    /// The seats an `/ultra` roster is dealt across: the fusion panel's when
    /// fusion is on, none otherwise. The same rule as the other surfaces.
    fn ultra_seats(&self) -> Result<Vec<ultra::Seat>> {
        if !self.fusion {
            return Ok(Vec::new());
        }
        let Some(fusion) = self.config.effective_fusion() else {
            return Ok(Vec::new());
        };
        crate::agent::fusion::panel_seats(&fusion, &self.config.providers)
    }

    fn build_ultra(&self) -> Result<ultra::UltraEngine> {
        Ok(self.config.build_ultra()?.with_seats(self.ultra_seats()?))
    }

    fn provider_list(&mut self) {
        let mut listing = providers::listing(
            self.base_change.as_ref().unwrap_or(self.base),
            &self.selection.provider,
            &providers::process_env,
        );
        if self.signs_in {
            listing = providers::in_place(listing);
        }
        self.say(listing);
    }

    /// Apply `edit` to `config.toml` and to the config this server runs on,
    /// and return what it said about the file. `None`, with the reason said,
    /// when the edit refuses or the file is not written.
    fn edit_config<T>(&mut self, edit: impl Fn(&mut Config) -> Result<T, String>) -> Option<T> {
        let mut file = match Config::load() {
            Ok(config) => config,
            Err(err) => {
                self.say(format!("error: could not read config: {err:#}"));
                return None;
            }
        };
        let done = match edit(&mut file) {
            Ok(done) => done,
            Err(message) => {
                self.say(message);
                return None;
            }
        };
        if let Err(err) = file.save() {
            self.say(format!("error: could not save config: {err:#}"));
            return None;
        }
        let mut base = self.base_change.take().unwrap_or_else(|| self.base.clone());
        let _ = edit(&mut base);
        self.base_change = Some(base);
        Some(done)
    }

    /// Save `provider` and switch this session to it.
    fn add_provider(&mut self, provider: ProviderConfig) -> bool {
        let (name, model) = (provider.name.clone(), provider.model.clone());
        let saved = self.edit_config(|config| {
            config.providers.retain(|p| p.name != provider.name);
            config.providers.push(provider.clone());
            Ok(())
        });
        if saved.is_some() {
            self.pick = Some(DefaultPick::Provider(name.clone()));
            self.model_change = Some((name, model));
        }
        saved.is_some()
    }

    /// `/provider add <what> [key] [model]`: one request to the provider
    /// first, so a refused key is never stored.
    async fn provider_connect(&mut self, what: String, args: Vec<String>) {
        if what.is_empty() {
            let base = self.base_change.as_ref().unwrap_or(self.base);
            let menu = providers::add_menu(base, &providers::process_env);
            return self.say(menu);
        }
        // The subscription signs in through the browser; once that lands, the
        // provider is added and switched to.
        if what == "chatgpt" && !providers::chatgpt_signed_in() {
            return self.start_sign_in(&what, false);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let base = self.base_change.as_ref().unwrap_or(self.base);
        let mut add = match providers::plan_add(&what, &args, base, &providers::process_env) {
            Ok(add) => add,
            Err(message) => return self.say(message),
        };
        let unchecked = match providers::check(&mut add).await {
            Check::Ok => None,
            Check::Rejected(reason) => {
                let kept = if add.rekeys { "changed" } else { "added" };
                return self.say(format!("{reason}. Nothing was {kept}."));
            }
            Check::Unreachable(reason) => Some(reason),
        };
        let name = add.provider.name.clone();
        if let Some(key) = &add.key
            && let Err(err) = crate::platform::credentials::store(&name, key)
        {
            return self.say(format!("error: could not store the key: {err:#}"));
        }
        let did = if add.rekeys { "new key for" } else { "added" };
        if self.add_provider(add.provider) {
            self.say(match unchecked {
                Some(reason) => format!("{did} {name}, unchecked: {reason}"),
                None => format!("{did} {name}"),
            });
        }
    }

    /// `/provider remove <name>`. Removing the session's own provider moves
    /// the session to the one that becomes active.
    fn provider_remove(&mut self, name: String) {
        let Some(said) = self.edit_config(|config| providers::remove(config, &name)) else {
            return;
        };
        self.say(said);
        let base = self.base_change.as_ref().unwrap_or(self.base);
        let next = (!base.providers.is_empty()).then(|| base.active());
        if let Some(next) = next.filter(|_| self.selection.provider == name) {
            self.model_change = Some((next.name, next.model));
        }
    }
}

#[async_trait]
impl CommandSurface for AcpSurface<'_> {
    fn surface(&self) -> Surface {
        Surface::Acp
    }

    async fn login(&mut self, provider: String, force: bool) {
        self.start_sign_in(&provider, force);
    }

    fn project_root(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn notice(&mut self, text: String) {
        self.say(text);
    }

    fn error(&mut self, message: String) {
        self.say(message);
    }

    fn snapshot(&self) -> SessionSnapshot {
        snapshot_of(
            &self.config,
            &self.selection,
            (self.agent.model(), self.agent.mode()),
            self.agent.session().id.clone(),
            &self.agent.view(),
        )
    }

    fn policy(&self) -> Option<crate::agent::permissions::Policy> {
        Some(self.agent.hooks().policy())
    }

    fn plan(&self) -> PlanState {
        PlanState {
            plan: self.agent.plan_mode(),
            omakase: self.agent.omakase(),
        }
    }

    fn background_tasks(&self) -> Result<Vec<Task>, String> {
        Ok(self.agent.tasks())
    }

    fn rewind_candidates(&self) -> Vec<RewindCandidate> {
        self.agent.rewind_candidates(20)
    }

    /// `<provider>/<model>` as the model menu names it, or a bare tag on this
    /// session's provider. A tag with a slash that names no provider
    /// (`anthropic/claude-sonnet-5` on OpenRouter) is the bare-tag case.
    async fn set_model(&mut self, tag: String) {
        let change = models::parse_model_id(&tag, self.base)
            .unwrap_or_else(|| (self.selection.provider.clone(), tag));
        self.pick = Some(DefaultPick::Model {
            provider: change.0.clone(),
            model: change.1.clone(),
        });
        self.model_change = Some(change);
    }

    async fn set_mode(&mut self, mode: Mode) -> bool {
        self.agent.set_mode(mode);
        self.selection.mode = mode;
        true
    }

    async fn set_effort(&mut self, effort: Option<ReasoningEffort>) -> bool {
        self.agent.set_reasoning_effort(effort);
        self.selection.effort = effort;
        self.pick = Some(DefaultPick::Effort(effort));
        true
    }

    async fn set_plan(&mut self, plan: PlanState) -> bool {
        self.agent.set_plan_mode(plan.plan);
        self.agent.set_omakase(plan.omakase);
        true
    }

    async fn compact(&mut self) {
        let outcome = self.agent.compact_now().await;
        self.say(outcome.describe());
    }

    /// Skills and scripted tools. MCP servers are connected once per `wizard
    /// acp` process and shared by every session, so they stay as they are.
    async fn reload(&mut self) {
        let hooks = Arc::clone(self.agent.hooks());
        let client = Arc::clone(self.agent.client());
        if let Some(computer) = Config::computer_on_disk() {
            self.config.computer = computer;
        }
        let built =
            crate::agent::build_tool_registry(&self.config, &client, &hooks, self.mcp).await;
        match built {
            Ok((registry, subagent_model)) => {
                let tools = registry.len();
                let skills = crate::agent::load_skills();
                let count = skills.len();
                self.agent.set_registry(registry);
                self.agent.bind_subagent_model(subagent_model);
                self.agent.set_skills(skills);
                self.say(format!(
                    "reloaded: {tools} tools, {count} skills (MCP servers reconnect when the \
                     client restarts wizard acp)"
                ));
            }
            Err(err) => self.say(format!("reload failed: {err:#}")),
        }
    }

    async fn rewind(&mut self, turn: u64, what: RewindWhat) {
        match self.agent.rewind(turn, what).await {
            Ok(said) => self.say(said),
            Err(err) => self.say(format!("rewind failed: {err:#}")),
        }
    }

    async fn btw(&mut self, question: String) {
        match self.agent.answer_side_question(&question).await {
            Ok(answer) => self.say(answer),
            Err(err) => self.say(format!("/btw failed: {err:#}")),
        }
    }

    /// The fork's report lands in history at the top of the next turn.
    async fn fork(&mut self, task: String) {
        match self.agent.spawn_fork(&task, None).await {
            Ok(id) => self.say(format!("fork #{id} started: {task}")),
            Err(err) => self.say(format!("/fork failed: {err:#}")),
        }
    }

    /// The goal becomes this prompt's turn, run by the caller after the answer.
    async fn start_goal(&mut self, goal: String) -> bool {
        self.goal_turn = Some(crate::agent::critic::goal_start_prompt(&goal));
        true
    }

    async fn evolve(&mut self, deep: bool, description: String) {
        let tier = match deep {
            true => crate::ext::evolve::EvolveTier::Deep,
            false => crate::ext::evolve::EvolveTier::Runtime,
        };
        let request = crate::ext::evolve::EvolveRequest { description, tier };
        let mut evolver = crate::ext::evolve::Evolver::new(self.config.clone())
            .with_env(&self.agent.tool_context().env);
        match evolver.run(request).await {
            Ok(outcome) => self.say(crate::ext::evolve::describe_outcome(&outcome)),
            Err(err) => self.say(format!("evolve failed: {err:#}")),
        }
    }

    async fn publish(&mut self, branch: Option<String>) {
        let args = serde_json::json!({ "branch": branch });
        match crate::ext::plugins::run_tool("publish", args).await {
            Ok(summary) | Err(summary) => self.say(summary),
        }
    }

    /// Swaps this session's client in place, so the conversation survives.
    /// A model switch rebuilds the agent on the new model and leaves fusion.
    async fn toggle_fusion(&mut self) {
        let (client, label) = match self.fusion {
            true => match self.config.active().build() {
                Ok(client) => (
                    client,
                    format!("fusion off, back to {}", self.selection.model),
                ),
                Err(err) => return self.say(format!("could not rebuild the provider: {err:#}")),
            },
            false => {
                let Some(fusion) = self.config.effective_fusion() else {
                    return self.say(format!(
                        "fusion needs at least one configured provider; set [fusion] in \
                         {}, then /fusion",
                        crate::platform::paths::shown("config.toml")
                    ));
                };
                match self.config.build_fusion_from(&fusion) {
                    Ok(provider) => {
                        let label = provider.label();
                        (
                            Arc::new(provider) as Arc<dyn LlmProvider>,
                            format!("{label}: every turn now fuses the panel; /fusion to turn off"),
                        )
                    }
                    Err(err) => return self.say(format!("could not start fusion: {err:#}")),
                }
            }
        };
        let model = self.agent.model().to_string();
        let native = probe_native_tools(client.as_ref(), &model).await;
        self.agent.set_client(Arc::clone(&client), native);
        // The spawn tool holds the old client until the registry is rebuilt.
        let hooks = Arc::clone(self.agent.hooks());
        match crate::agent::build_tool_registry(&self.config, &client, &hooks, self.mcp).await {
            Ok((registry, subagent_model)) => {
                self.agent.set_registry(registry);
                self.agent.bind_subagent_model(subagent_model);
            }
            Err(err) => tracing::warn!("acp: rebuilding the registry for /fusion: {err:#}"),
        }
        self.fusion = !self.fusion;
        if self.agent.ultra() {
            match self.build_ultra() {
                Ok(engine) => self.agent.set_ultra(Some(Arc::new(engine))),
                Err(err) => self.say(format!("ultra roster could not be re-seated: {err:#}")),
            }
        }
        self.say(label);
    }

    async fn toggle_ultra(&mut self) {
        if self.agent.ultra() {
            self.agent.set_ultra(None);
            return self.say("ultra off: one agent per turn again");
        }
        match self.build_ultra() {
            Ok(engine) => {
                let engine = Arc::new(engine);
                let label = engine.label();
                self.agent.set_ultra(Some(engine));
                self.say(format!(
                    "{label}: each turn now drafts, compares, then acts; /ultra to turn off"
                ));
            }
            Err(err) => self.say(format!("could not start ultra: {err:#}")),
        }
    }

    async fn server(&mut self, action: ServerAction) {
        let provider = self.config.active();
        if !provider
            .descriptor()
            .is_some_and(|descriptor| descriptor.manages_local_server())
        {
            return self.say(crate::llm::server::not_managed(
                &provider.name,
                provider.kind.as_str(),
            ));
        }
        let managed = crate::llm::server::local_server();
        let text = match action {
            ServerAction::Status => managed.status(&provider).await,
            ServerAction::Start => {
                let wait = Arc::new(crate::platform::progress::ServerSpinner::start());
                let outcome = managed.start(provider, Box::new(Arc::clone(&wait))).await;
                wait.finish(outcome.is_ok());
                match outcome {
                    Ok(line) | Err(line) => line,
                }
            }
            ServerAction::Stop => managed.stop(),
        };
        self.say(text);
    }

    /// Bare `/provider` answers with the list: the client's model menu is
    /// where a session switches.
    async fn open(&mut self, chooser: Chooser) -> bool {
        match chooser {
            Chooser::Provider => {
                self.provider_list();
                true
            }
            _ => false,
        }
    }

    /// `use` switches this session, the way the model menu does. `add` and
    /// `remove` write `config.toml`; `add` switches to what it added, and
    /// `remove` switches away from what it removed.
    async fn provider(&mut self, action: ProviderAction) {
        match action {
            ProviderAction::List | ProviderAction::Menu => self.provider_list(),
            ProviderAction::Use(name) => {
                match self.base.providers.iter().find(|p| p.name == name) {
                    Some(provider) => {
                        self.pick = Some(DefaultPick::Provider(name.clone()));
                        self.model_change = Some((name, provider.model.clone()));
                    }
                    None => self.say(format!("no provider named '{name}', try /provider list")),
                }
            }
            ProviderAction::Connect { what, args } => self.provider_connect(what, args).await,
            ProviderAction::Add {
                name,
                kind,
                base_url,
                model,
                api_key_env,
            } => {
                let added = self.add_provider(ProviderConfig {
                    name: name.clone(),
                    kind,
                    base_url,
                    model,
                    api_key_env: api_key_env.clone(),
                    ..ProviderConfig::default()
                });
                if let Some(env) = api_key_env.filter(|_| added) {
                    self.say(format!(
                        "added provider '{name}'; remember to `export {env}=<key>` where \
                         wizard runs"
                    ));
                }
            }
            ProviderAction::Remove(name) => self.provider_remove(name),
        }
    }

    /// `/ui [name]`: the looks, or which one `wizard` starts in.
    async fn set_ui(&mut self, name: Option<String>) {
        let said = switch_ui(
            Window::started_in(),
            name,
            &self.selection,
            self.agent.session(),
            self.agent.plan_mode(),
            self.agent.omakase(),
            |skin| {
                let running = (self.agent.running_tasks(), self.agent.running_subagents());
                self.look.as_ref().and_then(|look| look.ask(skin, running))
            },
        );
        self.say(said);
    }

    /// No panels here: the panel's contents are the answer.
    async fn toggle_panel(&mut self, panel: Panel) {
        let said = match panel {
            Panel::Diff => diff_answer(&self.cwd).await,
            Panel::Todos => todos_answer(&self.agent.todos()),
            // Refused by the table before it gets here.
            Panel::Dashboard => "`wizard agents` in a shell shows them".to_string(),
        };
        self.say(said);
    }
}

/// `/ui [name]`: the looks, or which one `wizard` starts in. A full look is this server's
/// client, so a switch made from inside one lands when it quits: the `wizard` that started it
/// finds the look asked for in its `window`, with the handoff that carries this session into it.
fn switch_ui(
    window: Option<&Window>,
    name: Option<String>,
    selection: &Selection,
    session: &Session,
    plan: bool,
    omakase: bool,
    ask: impl FnOnce(Skin) -> Option<String>,
) -> String {
    let mut config = match Config::load() {
        Ok(config) => config,
        Err(err) => return format!("error: could not read config: {err:#}"),
    };
    let saved = config
        .ui
        .skin
        .as_deref()
        .and_then(crate::tui::skin::Skin::from_key)
        .unwrap_or_default();
    // Another window may have saved another look since this one started.
    let current = window.map_or(saved, |window| window.look);
    let Some(name) = name else {
        return crate::tui::skin::listing(current);
    };
    let Some(skin) = crate::tui::skin::Skin::from_key(&name) else {
        return format!("error: unknown skin '{name}'. /ui lists them.");
    };
    if (window.is_some() || config.ui.skin.is_some()) && skin == current {
        return format!("already on the {} look", skin.key());
    }
    if let Some(warning) = ask(skin) {
        return warning;
    }
    config.ui.skin = Some(skin.key().to_string());
    let handoff = Handoff {
        session: (!super::session_file_unused(session.path())).then(|| session.id.clone()),
        provider: selection.provider.clone(),
        model: selection.model.clone(),
        mode: selection.mode,
        effort: selection.effort,
        plan,
        omakase,
    };
    if let Some(window) = window
        && let Err(err) = window.leave(skin, &handoff)
    {
        return format!("error: could not switch looks: {err:#}");
    }
    let applies = match window {
        Some(_) => "Quit this look to switch now.",
        None => "It applies the next time wizard starts.",
    };
    match config.save() {
        Ok(()) => format!("saved [ui] skin = \"{}\". {applies}", skin.key()),
        Err(err) => format!("error: could not save config: {err:#}"),
    }
}

async fn diff_answer(cwd: &std::path::Path) -> String {
    let text = match crate::tui::app::git_diff_text(cwd).await {
        Ok(text) => super::truncate(&text, ANSWER_CAP),
        Err(err) => format!("could not read git diff: {err:#}"),
    };
    format!("```diff\n{}\n```", text.trim_end())
}

fn todos_answer(todos: &[crate::tools::todo::TodoItem]) -> String {
    match todos.is_empty() {
        true => "todo list is empty".to_string(),
        false => crate::tools::todo::render(todos),
    }
}

/// `/status` and `/cost` as this session stands: `(model, mode)` is what its agent runs, `view`
/// what the turn is doing to it.
fn snapshot_of(
    config: &Config,
    selection: &Selection,
    (model, mode): (&str, Mode),
    session: String,
    view: &AgentView,
) -> SessionSnapshot {
    let provider = config.active();
    let (prompt_tokens, completion_tokens) = view.usage.session_totals();
    SessionSnapshot {
        model: model.to_string(),
        provider_name: provider.name.clone(),
        provider_kind: provider.kind,
        provider_base_url: provider.base_url.clone(),
        mode,
        effort: selection.effort,
        max_steps: Some(config.max_steps),
        session: Some(session),
        prompt_tokens,
        completion_tokens,
        cache_tokens: Some(view.usage.session_cache_totals()),
        apart: view.usage.session_apart(),
        resumed: view.usage.resumed(),
        reasoning_tokens: Some(view.usage.session_reasoning_tokens()),
        context_tokens: Some(view.context_tokens),
        background_tasks: Some(view.running_tasks()),
        todos: crate::tools::todo::progress(&view.todos()),
        plan: PlanState {
            plan: view.plan,
            omakase: view.omakase,
        },
        ultra: view.ultra.then(|| "on".to_string()),
        usd_per_mtok_in: provider.usd_per_mtok_in,
        usd_per_mtok_out: provider.usd_per_mtok_out,
    }
}

/// The commands the table lets run while a turn holds the agent, against what the turn leaves in
/// the open: shared handles, the selection, the files. What would change the agent is
/// `DuringTurn::AtEnd` and never gets here.
pub(super) struct BusySurface<'a> {
    pub view: &'a AgentView,
    pub config: Config,
    pub selection: Selection,
    pub session: Session,
    pub cwd: PathBuf,
    pub look: Option<Look>,
    pub out: String,
}

impl BusySurface<'_> {
    fn say(&mut self, text: impl Into<String>) {
        let text = text.into();
        if !self.out.is_empty() {
            self.out.push_str("\n\n");
        }
        self.out.push_str(text.trim_end());
    }

    /// For a verb the table keeps off a running turn. A command not in the table never gets here.
    fn later(&mut self) {
        self.say("this runs when the turn ends");
    }
}

#[async_trait]
impl CommandSurface for BusySurface<'_> {
    fn surface(&self) -> Surface {
        Surface::Acp
    }

    fn project_root(&self) -> PathBuf {
        self.cwd.clone()
    }

    fn notice(&mut self, text: String) {
        self.say(text);
    }

    fn error(&mut self, message: String) {
        self.say(message);
    }

    fn snapshot(&self) -> SessionSnapshot {
        snapshot_of(
            &self.config,
            &self.selection,
            (&self.selection.model, self.selection.mode),
            self.session.id.clone(),
            self.view,
        )
    }

    fn plan(&self) -> PlanState {
        PlanState {
            plan: self.view.plan,
            omakase: self.view.omakase,
        }
    }

    fn background_tasks(&self) -> Result<Vec<Task>, String> {
        Ok(self.view.tasks())
    }

    fn rewind_candidates(&self) -> Vec<RewindCandidate> {
        Vec::new()
    }

    async fn set_model(&mut self, _tag: String) {
        self.later();
    }

    async fn set_mode(&mut self, _mode: Mode) -> bool {
        self.later();
        false
    }

    async fn set_effort(&mut self, _effort: Option<ReasoningEffort>) -> bool {
        self.later();
        false
    }

    async fn set_plan(&mut self, _plan: PlanState) -> bool {
        self.later();
        false
    }

    async fn compact(&mut self) {
        self.later();
    }

    async fn reload(&mut self) {
        self.later();
    }

    async fn rewind(&mut self, _turn: u64, _what: RewindWhat) {
        self.later();
    }

    /// Answers from the conversation as the turn found it.
    async fn btw(&mut self, question: String) {
        let Some(side) = &self.view.side else {
            return self.later();
        };
        match side.ask(&question).await {
            Ok(answer) => self.say(answer),
            Err(err) => self.say(format!("/btw failed: {err:#}")),
        }
    }

    async fn fork(&mut self, _task: String) {
        self.later();
    }

    async fn start_goal(&mut self, _goal: String) -> bool {
        false
    }

    async fn evolve(&mut self, _deep: bool, _description: String) {
        self.later();
    }

    async fn publish(&mut self, _branch: Option<String>) {
        self.later();
    }

    async fn toggle_fusion(&mut self) {
        self.later();
    }

    async fn toggle_ultra(&mut self) {
        self.later();
    }

    async fn server(&mut self, _action: ServerAction) {
        self.later();
    }

    async fn toggle_panel(&mut self, panel: Panel) {
        let said = match panel {
            Panel::Diff => diff_answer(&self.cwd).await,
            Panel::Todos => todos_answer(&self.view.todos()),
            Panel::Dashboard => "`wizard agents` in a shell shows them".to_string(),
        };
        self.say(said);
    }

    async fn set_ui(&mut self, name: Option<String>) {
        let said = switch_ui(
            Window::started_in(),
            name,
            &self.selection,
            &self.session,
            self.view.plan,
            self.view.omakase,
            |skin| {
                let running = (
                    self.view.running_tasks(),
                    self.view.subagents.pending_count(),
                );
                self.look.as_ref().and_then(|look| look.ask(skin, running))
            },
        );
        self.say(said);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_command_word_is_a_command_and_anything_else_is_a_prompt() {
        assert_eq!(command_line("  /effort high \n"), Some("/effort high"));
        assert_eq!(command_line("/help"), Some("/help"));
        assert_eq!(command_line("/genie"), Some("/genie"));
        assert_eq!(command_line("/frobnicate the widget"), None);
        assert_eq!(command_line("/etc/hosts is wrong"), None);
        assert_eq!(command_line("what does /help do?"), None);
        assert_eq!(command_line("/"), None);
    }

    #[test]
    fn the_advertised_commands_are_what_acp_runs() {
        let names: Vec<String> = available_commands(std::path::Path::new("/nonexistent"), false)
            .into_iter()
            .map(|c| c.name)
            .collect();
        for name in [
            "tasks", "model", "effort", "mode", "plan", "compact", "usage", "help", "diff", "ui",
            "provider",
        ] {
            assert!(
                names.iter().any(|n| n == name),
                "/{name} missing: {names:?}"
            );
        }
        for name in [
            "vim",
            "view",
            "quit",
            "clear",
            "resume",
            "settings",
            "login",
            "providers",
        ] {
            assert!(
                !names.iter().any(|n| n == name),
                "/{name} advertised: {names:?}"
            );
        }
        let own = available_commands(std::path::Path::new("/nonexistent"), true);
        assert!(own.iter().any(|c| c.name == "login"));
        let effort = available_commands(std::path::Path::new("/nonexistent"), false)
            .into_iter()
            .find(|c| c.name == "effort")
            .expect("effort");
        assert!(matches!(
            effort.input,
            Some(AvailableCommandInput::Unstructured(ref input)) if input.hint.contains("high")
        ));
    }
}
